#[cfg(windows)]
mod platform {
    use anyhow::{ensure, Result};
    use serde_json::{json, Value};
    use std::{
        ffi::OsStr,
        io,
        os::windows::{ffi::OsStrExt, process::CommandExt},
        path::{Path, PathBuf},
        process::Command,
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        System::Threading::{
            CreateProcessW, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, ResumeThread,
            TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
            PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE, STARTUPINFOW,
        },
    };

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn open(pid: u32, extra: u32) -> Result<Option<Handle>> {
        let h = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | extra,
                0,
                pid,
            )
        };
        if !h.is_null() {
            return Ok(Some(Handle(h)));
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(None);
        }
        Err(err.into())
    }
    fn from_handle(h: &Handle) -> Result<Value> {
        let signal = unsafe { WaitForSingleObject(h.0, 0) };
        if signal == WAIT_OBJECT_0 {
            return Ok(Value::Null);
        }
        ensure!(
            signal == WAIT_TIMEOUT,
            "无法读取进程等待状态：{}",
            io::Error::last_os_error()
        );
        let mut born: FILETIME = unsafe { std::mem::zeroed() };
        let mut exit = born;
        let mut kernel = born;
        let mut user = born;
        ensure!(
            unsafe { GetProcessTimes(h.0, &mut born, &mut exit, &mut kernel, &mut user) } != 0,
            "无法读取 Windows 进程创建时间：{}",
            io::Error::last_os_error()
        );
        let mut storage = vec![0u16; 32768];
        let mut length = storage.len() as u32;
        ensure!(
            unsafe { QueryFullProcessImageNameW(h.0, 0, storage.as_mut_ptr(), &mut length) } != 0,
            "无法识别 Windows 执行文件：{}",
            io::Error::last_os_error()
        );
        let image = String::from_utf16(&storage[..length as usize])?;
        let ticks = ((born.dwHighDateTime as u64) << 32) | born.dwLowDateTime as u64;
        Ok(json!({"born":format!("{ticks}"),"image":image}))
    }
    pub fn inspect(pid: u32) -> Result<Value> {
        match open(pid, 0)? {
            Some(h) => from_handle(&h),
            None => Ok(Value::Null),
        }
    }
    pub fn same_image(v: &Value) -> Result<bool> {
        let Some(image) = v["image"].as_str() else {
            return Ok(false);
        };
        Ok(PathBuf::from(image).canonicalize()? == std::env::current_exe()?.canonicalize()?)
    }
    pub fn terminate_fixture(pid: u32, expected_birth: &str) -> Result<()> {
        let Some(h) = open(pid, PROCESS_TERMINATE)? else {
            anyhow::bail!("隔离监看进程已退出");
        };
        let probe = from_handle(&h)?;
        ensure!(
            probe["born"] == expected_birth && same_image(&probe)?,
            "隔离监看进程身份已变"
        );
        ensure!(
            unsafe { TerminateProcess(h.0, 1) } != 0,
            "无法结束隔离监看进程：{}",
            io::Error::last_os_error()
        );
        ensure!(
            unsafe { WaitForSingleObject(h.0, 5000) } == WAIT_OBJECT_0,
            "隔离监看进程未退出"
        );
        Ok(())
    }
    pub fn hidden(cmd: &mut Command) {
        cmd.creation_flags(0x08000000);
    }

    fn quote(out: &mut Vec<u16>, arg: &OsStr) {
        const QUOTE: u16 = b'"' as u16;
        const SLASH: u16 = b'\\' as u16;
        out.push(QUOTE);
        let mut slashes = 0;
        for ch in arg.encode_wide() {
            if ch == SLASH {
                slashes += 1;
                continue;
            }
            let n = if ch == QUOTE {
                slashes * 2 + 1
            } else {
                slashes
            };
            out.extend(std::iter::repeat_n(SLASH, n));
            out.push(ch);
            slashes = 0;
        }
        out.extend(std::iter::repeat_n(SLASH, slashes * 2));
        out.push(QUOTE);
    }

    pub(crate) struct ManagedProcess {
        handle: isize,
        pub(crate) pid: u32,
    }
    impl ManagedProcess {
        pub(crate) fn exited(&self, timeout_ms: u32) -> Result<bool> {
            match unsafe { WaitForSingleObject(self.handle as HANDLE, timeout_ms) } {
                WAIT_OBJECT_0 => Ok(true),
                WAIT_TIMEOUT => Ok(false),
                _ => Err(io::Error::last_os_error().into()),
            }
        }
    }
    impl Drop for ManagedProcess {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle as HANDLE);
            }
        }
    }

    pub(crate) fn start_in_job(exe: &Path, args: &[&OsStr], job: HANDLE) -> Result<ManagedProcess> {
        let info = create(exe, args, CREATE_SUSPENDED)?;
        let main = Handle(info.hThread);
        let process = ManagedProcess {
            handle: info.hProcess as isize,
            pid: info.dwProcessId,
        };
        let assigned = unsafe {
            windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(job, info.hProcess)
        };
        if assigned == 0 || unsafe { ResumeThread(main.0) } == u32::MAX {
            let error = io::Error::last_os_error();
            unsafe {
                TerminateProcess(info.hProcess, 1);
            }
            return Err(error.into());
        }
        Ok(process)
    }

    // The monitor must not retain an automation's output pipe after the launcher exits.
    pub fn detached(exe: &Path, args: &[&OsStr]) -> Result<u32> {
        let info = create(exe, args, CREATE_NO_WINDOW)?;
        let _process = Handle(info.hProcess);
        let _thread = Handle(info.hThread);
        Ok(info.dwProcessId)
    }

    fn create(exe: &Path, args: &[&OsStr], flags: u32) -> Result<PROCESS_INFORMATION> {
        let app: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
        let mut cmd = Vec::new();
        quote(&mut cmd, exe.as_os_str());
        for arg in args {
            cmd.push(b' ' as u16);
            quote(&mut cmd, arg);
        }
        cmd.push(0);
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            CreateProcessW(
                app.as_ptr(),
                cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                flags,
                std::ptr::null(),
                std::ptr::null(),
                &startup,
                &mut info,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(info)
    }
}

#[cfg(windows)]
pub use platform::*;
