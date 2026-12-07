use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{ffi::c_void, fmt, mem::size_of, path::Path, ptr::null_mut, slice};
use windows_sys::{
    Wdk::System::Threading::NtQueryInformationProcess,
    Win32::{
        Foundation::{CloseHandle, LocalFree, HANDLE, UNICODE_STRING},
        System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::{
            Shell::CommandLineToArgvW,
            WindowsAndMessaging::{GetAncestor, GetWindowThreadProcessId, GA_ROOT},
        },
    },
};

struct ProcessHandle(HANDLE);
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

// The Windows process command-line information class returns the string in the
// caller's buffer. Unsupported systems fail closed; nothing reads Firefox data
// such as its cookies, page storage or preferences.
fn arguments(pid: u32) -> Result<Vec<String>> {
    let h = ProcessHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    ensure!(!h.0.is_null(), "无法读取 Firefox 进程身份");
    const COMMAND_LINE_INFORMATION: i32 = 60;
    let mut wanted = 0u32;
    unsafe {
        NtQueryInformationProcess(h.0, COMMAND_LINE_INFORMATION, null_mut(), 0, &mut wanted);
    }
    ensure!(
        (size_of::<UNICODE_STRING>() as u32..=131_072).contains(&wanted),
        "无法核实运行进程的启动参数"
    );
    let mut aligned = vec![0usize; (wanted as usize).div_ceil(size_of::<usize>())];
    let status = unsafe {
        NtQueryInformationProcess(
            h.0,
            COMMAND_LINE_INFORMATION,
            aligned.as_mut_ptr().cast(),
            wanted,
            &mut wanted,
        )
    };
    ensure!(status >= 0, "Windows 未能核实 Firefox 启动参数");
    let resolved = unsafe { aligned.as_ptr().cast::<UNICODE_STRING>().read() };
    let start = aligned.as_ptr() as usize;
    let end = start + aligned.len() * size_of::<usize>();
    let buf = resolved.Buffer as usize;
    let len = resolved.Length as usize;
    ensure!(
        len > 0
            && len % 2 == 0
            && buf % 2 == 0
            && (start..end).contains(&buf)
            && buf.checked_add(len).is_some_and(|limit| limit <= end),
        "Firefox 启动参数的范围异常"
    );
    let mut raw = unsafe { slice::from_raw_parts(resolved.Buffer, len / 2) }.to_vec();
    raw.push(0);
    let mut count = 0;
    let argv = unsafe { CommandLineToArgvW(raw.as_ptr(), &mut count) };
    ensure!(!argv.is_null() && count > 0, "Firefox 启动参数无法解析");
    let result = unsafe {
        slice::from_raw_parts(argv, count as usize)
            .iter()
            .map(|&arg| {
                let mut end = 0;
                while *arg.add(end) != 0 {
                    end += 1;
                }
                String::from_utf16(slice::from_raw_parts(arg, end))
            })
            .collect::<std::result::Result<Vec<_>, _>>()
    };
    unsafe {
        LocalFree(argv.cast());
    }
    Ok(result?)
}

fn profile_arg(args: &[String]) -> Option<&str> {
    let mut found = None;
    for (i, arg) in args.iter().enumerate().skip(1) {
        let lower = arg.to_ascii_lowercase();
        let candidate = if matches!(lower.as_str(), "-profile" | "--profile") {
            args.get(i + 1).map(String::as_str)
        } else if lower.starts_with("--profile=") || lower.starts_with("-profile=") {
            arg.split_once('=').map(|(_, value)| value)
        } else {
            continue;
        };
        if found.is_some() {
            return None;
        }
        found = candidate;
    }
    found.filter(|value| Path::new(value).is_absolute())
}

#[derive(Debug)]
pub(crate) struct ImageUnconfirmed;
impl fmt::Display for ImageUnconfirmed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("系统报告的进程映像无法核为 Firefox")
    }
}
impl std::error::Error for ImageUnconfirmed {}

pub fn inspect(pid: u32, window: u64, profile: &Path) -> Result<Value> {
    let hwnd = usize::try_from(window)? as *mut c_void;
    let match_window = || {
        let mut owner = 0;
        let ok = unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
        ok != 0 && owner == pid && unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd
    };
    ensure!(match_window(), "指定窗口已关闭或不属于该 Firefox 进程");
    let before = crate::process::inspect(pid)?;
    let image = before["image"].as_str().context("进程已退出")?;
    if !Path::new(image)
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("firefox.exe"))
    {
        return Err(ImageUnconfirmed.into());
    }
    let args = arguments(pid)?;
    ensure!(
        !args.iter().any(|s| s == "-contentproc"),
        "指定的是 Firefox 内容子进程"
    );
    let actual = profile_arg(&args).context("此 Firefox 未显式绑定唯一持久 profile")?;
    ensure!(
        Path::new(actual).canonicalize()? == profile.canonicalize()?,
        "Firefox 启动时的 profile 与此业务不一致"
    );
    ensure!(
        match_window() && crate::process::inspect(pid)? == before,
        "Firefox 窗口或进程身份刚刚变化"
    );
    Ok(before)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_implicit_or_ambiguous_profile() {
        let argv = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(super::profile_arg(&argv(&["firefox.exe", "-P", "v2ex"])).is_none());
        assert!(super::profile_arg(&argv(&["firefox.exe", "-profile", "path"])).is_none());
        assert!(super::profile_arg(&argv(&[
            "firefox.exe",
            "-profile",
            "C:\\fixture",
            "--profile=C:\\other"
        ]))
        .is_none());
        assert_eq!(
            super::profile_arg(&argv(&["firefox.exe", "--profile", "C:\\one user"])),
            Some("C:\\one user")
        );
        assert!(!super::arguments(std::process::id()).unwrap().is_empty());
    }
}
