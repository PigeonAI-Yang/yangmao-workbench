use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Read},
    os::windows::{fs::MetadataExt, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};
#[path = "../../src/installed_version.rs"]
mod installed_version;
use installed_version::{next_shell, rollback_shell, version, DATA_DIR, PRODUCT_DIR};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK},
    },
};

struct Job(HANDLE);
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
pub(super) struct Host {
    _job: Job,
    child: Child,
    pub(super) port: u16,
    pub(super) updates: Option<mpsc::Receiver<String>>,
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn local() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("无法确定当前用户数据目录"))
}
fn data() -> io::Result<PathBuf> {
    Ok(local()?.join(DATA_DIR))
}
fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.file_attributes() & 0x400 == 0)
}
pub(super) fn redirect() -> io::Result<bool> {
    let current = std::env::current_exe()?.canonicalize()?;
    let Some(program) = current.parent() else {
        return Ok(false);
    };
    let local = local()?.canonicalize()?;
    let mut versions = local;
    for name in ["Programs", "Yangmao", PRODUCT_DIR, "versions"] {
        versions.push(name);
        if !fs::symlink_metadata(&versions)
            .is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0)
        {
            return Ok(false);
        }
    }
    let versions = versions.canonicalize()?;
    if program.parent() != Some(versions.as_path()) {
        return Ok(false);
    }
    let Some(own) = program.file_name().and_then(|n| n.to_str()) else {
        return Ok(false);
    };
    let data = data()?;
    if !fs::symlink_metadata(&data).is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0) {
        return Ok(false);
    }
    let marker = data.join("active-version");
    if !regular(&marker) {
        return Ok(false);
    }
    let mut selected = String::new();
    fs::File::open(marker)?
        .take(65)
        .read_to_string(&mut selected)?;
    if selected.len() > 64 {
        return Ok(false);
    }
    let selected = selected.trim();
    let backward = || {
        let override_path = data.join("local-rollback");
        if !regular(&override_path) {
            return None;
        }
        let mut text = String::new();
        fs::File::open(override_path)
            .ok()?
            .take(128)
            .read_to_string(&mut text)
            .ok()?;
        (text.len() < 128)
            .then(|| rollback_shell(&versions, own, selected, &text))
            .flatten()
    };
    let Some(new_shell) = next_shell(&versions, own, selected).or_else(backward) else {
        return Ok(false);
    };
    Command::new(&new_shell)
        .arg("--installed")
        .current_dir(new_shell.parent().unwrap())
        .spawn()?;
    Ok(true)
}

impl Host {
    pub(super) fn start() -> Result<Self, Box<dyn std::error::Error>> {
        let exe = std::env::current_exe()?;
        let bundle = exe.parent().ok_or("安装目录无效")?.join("workbench");
        let data = data()?;
        fs::create_dir_all(&data)?;
        let job = Job(unsafe { CreateJobObjectW(None, PCWSTR::null())? });
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )?;
        }
        let log = data.join("host.log");
        let stderr = OpenOptions::new().append(true).create(true).open(&log)?;
        let mut child = Command::new(bundle.join("yangmao-ops.exe"))
            .args([
                OsString::from("serve"),
                "--installed".into(),
                "--app-root".into(),
                bundle.clone().into_os_string(),
                "--data-root".into(),
                data.into_os_string(),
                "--port".into(),
                "0".into(),
            ])
            .current_dir(&bundle)
            .env("YANGMAO_INSTALLED_SHELL", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .creation_flags(0x08000000)
            .spawn()?;
        if let Err(e) = unsafe { AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())) } {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.into());
        }
        let (update_tx, update_rx) = mpsc::channel();
        let mut host = Self {
            _job: job,
            child,
            port: 0,
            updates: Some(update_rx),
        };
        let out = host.child.stdout.take().ok_or("工作台没有就绪输出")?;
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut lines = BufReader::new(out);
            let mut first = String::new();
            if lines.read_line(&mut first).is_ok() {
                let port = first
                    .trim_end()
                    .strip_prefix("YANGMAO_HOST_READY ")
                    .and_then(|p| p.parse::<u16>().ok())
                    .filter(|p| *p != 0);
                let _ = tx.send(port);
            }
            for line in lines.lines().map_while(Result::ok) {
                if line == "YANGMAO_REOPEN" {
                    let _ = update_tx.send(String::new());
                    break;
                }
                if let Some(release) = line
                    .strip_prefix("YANGMAO_UPDATE_READY ")
                    .filter(|v| version(v).is_some())
                {
                    let _ = update_tx.send(release.to_owned());
                    break;
                }
            }
        });
        host.port = rx
            .recv_timeout(Duration::from_secs(45))
            .ok()
            .flatten()
            .ok_or_else(|| io::Error::other(format!("工作台未能启动，请查看 {}", log.display())))?;
        if host.child.try_wait()?.is_some() {
            return Err("工作台进程启动后退出".into());
        }
        Ok(host)
    }
}

pub(super) fn watch_updates(updates: mpsc::Receiver<String>, app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let Ok(version) = updates.recv() else {
            return;
        };
        let action = (|| -> Result<(), Box<dyn std::error::Error>> {
            let exe = std::env::current_exe()?;
            let program = exe.parent().ok_or("安装目录无效")?;
            let bundle = program.join("workbench");
            let result = (|| -> io::Result<()> {
                if version.is_empty() {
                    return Ok(());
                }
                let log = OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(data()?.join("host.log"))?;
                // The helper and Setup must run outside the old host's process job.
                let status = Command::new(bundle.join("yangmao-ops.exe"))
                    .args(["apply-installed-update", &version])
                    .current_dir(bundle)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(log)
                    .creation_flags(0x08000000)
                    .status()?;
                if !status.success() {
                    return Err(io::Error::other("详情见工作台数据目录的 host.log"));
                }
                Ok(())
            })();
            if let Err(e) = result {
                message(&io::Error::other(format!(
                    "更新未生效，将重新打开原版本。{e}"
                )));
            }
            // The existing shell entry reads active-version, including on future shortcut launches.
            Command::new(&exe)
                .arg("--installed")
                .current_dir(program)
                .spawn()?;
            Ok(())
        })();
        if let Err(e) = action {
            message(e.as_ref());
        }
        app.exit(0);
    });
}

pub(super) fn message(error: &dyn std::error::Error) {
    let text: Vec<_> = error.to_string().encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("羊毛团工作台"),
            MB_OK | MB_ICONERROR,
        );
    }
}
