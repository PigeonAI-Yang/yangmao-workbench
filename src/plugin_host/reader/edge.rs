use super::{contained, Job};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) struct Edge {
    process: crate::process::ManagedProcess,
    job: Job,
    _profile_lock: File,
    profile: PathBuf,
    executable: PathBuf,
    endpoint: Option<(u16, String)>,
}

fn marker(path: &Path) -> Option<(u16, String)> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let port = lines.next()?.parse::<u16>().ok().filter(|p| *p != 0)?;
    let path = lines.next()?;
    let id = path.strip_prefix("/devtools/browser/")?;
    (lines.next().is_none()
        && id.len() == 36
        && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
    .then(|| (port, path.to_owned()))
}
fn confirmed(port: u16, path: &str) -> Result<bool> {
    let v = crate::public_read::loopback_browser_version(port)?;
    Ok(
        v["webSocketDebuggerUrl"] == format!("ws://127.0.0.1:{port}{path}")
            && v["Browser"].as_str().is_some_and(|b| b.starts_with("Edg/")),
    )
}

impl Edge {
    pub(super) fn start(data: &Path, profile: &Path, headless: bool) -> Result<Self> {
        let executable =
            crate::browser_routing::find_engine("edge").context("未找到已选择的 Edge")?;
        let lock = contained(data, &profile.join(".yangmao-reader-edge.lock"), false)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock)?;
        file.try_lock()
            .context("专用 Edge profile 已由其它工作台占用")?;
        let marker_file = contained(data, &profile.join("DevToolsActivePort"), false)?;
        if let Some((port, path)) = marker(&marker_file) {
            ensure!(
                crate::x_edge::loopback_owner(port).is_err()
                    || !confirmed(port, &path).unwrap_or(false),
                "该专用 profile 已有 Edge 在运行；宿主不会接管，请先关闭该实例"
            );
        }
        let mut user_data = OsString::from("--user-data-dir=");
        user_data.push(profile);
        let mut args = vec![
            user_data.as_os_str(),
            OsStr::new("--remote-debugging-port=0"),
            OsStr::new("--remote-debugging-address=127.0.0.1"),
            OsStr::new("--no-first-run"),
            OsStr::new("--no-default-browser-check"),
            OsStr::new("--disable-background-networking"),
        ];
        if headless {
            args.push(OsStr::new("--headless=new"));
        }
        args.push(OsStr::new("about:blank"));
        let job = Job::new()?;
        let process = crate::process::start_in_job(&executable, &args, job.0 as _)
            .context("无法启动受管 Edge")?;
        let mut edge = Self {
            process,
            job,
            _profile_lock: file,
            profile: profile.to_owned(),
            executable,
            endpoint: None,
        };
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            ensure!(
                !edge.process.exited(0)?,
                "专用 Edge 进程未持续运行，请确认没有其它浏览器正在使用该 profile"
            );
            if let Some((port, path)) = marker(&marker_file) {
                if crate::x_edge::loopback_owner(port).ok() == Some(edge.process.pid)
                    && confirmed(port, &path).unwrap_or(false)
                {
                    edge.endpoint = Some((port, path));
                    return Ok(edge);
                }
            }
            ensure!(
                Instant::now() < until,
                "专用 Edge 未在限时内建立本机调试连接"
            );
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    pub(super) fn process_running(&self) -> bool {
        self.process.exited(0).ok() != Some(true)
    }
    pub(super) fn running(&self) -> bool {
        self.process_running()
            && self.endpoint.as_ref().is_some_and(|(port, _)| {
                crate::x_edge::loopback_owner(*port).ok() == Some(self.process.pid)
            })
    }

    pub(super) fn view(&self) -> Value {
        json!({"engine":"edge","pid":self.process.pid,"profile":self.profile,"executable":self.executable,
            "running":self.running(),"managed_by":"yangmao-ops"})
    }
}
impl Drop for Edge {
    fn drop(&mut self) {
        if self.running() {
            if let Some((port, path)) = &self.endpoint {
                let _ = crate::x_edge::close_owned_browser(*port, path, self.process.pid);
                if self.process.exited(3000).ok() == Some(true) {
                    return;
                }
            }
        }
        self.job.terminate();
        let _ = self.process.exited(3000);
    }
}
