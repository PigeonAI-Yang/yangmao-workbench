use super::{Address, Sink};
use anyhow::{ensure, Result};
use sha2::{Digest, Sha256};
use std::{
    io,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{Networking::WinHttp::*, Security::Cryptography::*};

pub(super) fn verify(key: &[u8], payload: &[u8], signature: &[u8]) -> bool {
    if key.len() != 64 || signature.len() != 64 {
        return false;
    }
    let digest = Sha256::digest(payload);
    let mut blob = [0u8; 72];
    blob[..4].copy_from_slice(&BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
    blob[4..8].copy_from_slice(&32u32.to_le_bytes());
    blob[8..].copy_from_slice(key);
    // CNG accepts a P-256 public blob and the fixed 64-byte r||s signature.
    unsafe {
        let mut algorithm = null_mut();
        if BCryptOpenAlgorithmProvider(&mut algorithm, BCRYPT_ECDSA_P256_ALGORITHM, null(), 0) != 0
        {
            return false;
        }
        let mut handle = null_mut();
        let imported = BCryptImportKeyPair(
            algorithm,
            null_mut(),
            BCRYPT_ECCPUBLIC_BLOB,
            &mut handle,
            blob.as_ptr(),
            blob.len() as u32,
            0,
        ) == 0;
        let verified = imported
            && BCryptVerifySignature(
                handle,
                null(),
                digest.as_ptr(),
                32,
                signature.as_ptr(),
                64,
                0,
            ) == 0;
        if imported {
            BCryptDestroyKey(handle);
        }
        BCryptCloseAlgorithmProvider(algorithm, 0);
        verified
    }
}

struct Handle(*mut core::ffi::c_void);
impl Handle {
    fn new(handle: *mut core::ffi::c_void) -> io::Result<Self> {
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}
fn ok(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn get(a: &Address, sink: &mut Sink<'_>) -> Result<()> {
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    let started = Instant::now();
    let mut address = a.clone();
    unsafe {
        let session = Handle::new(WinHttpOpen(
            windows_sys::core::w!("Yangmao Workbench Update"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        ok(WinHttpSetTimeouts(session.0, 8000, 8000, 10000, 10000))?;
        for hop in 0..=2 {
            let host = wide(&address.host);
            let path = wide(&address.path);
            let connect = Handle::new(WinHttpConnect(session.0, host.as_ptr(), address.port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                connect.0,
                windows_sys::core::w!("GET"),
                path.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            let flags = WINHTTP_DISABLE_COOKIES
                | WINHTTP_DISABLE_AUTHENTICATION
                | WINHTTP_DISABLE_REDIRECTS;
            ok(WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&flags as *const u32).cast(),
                4,
            ))?;
            ok(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
            ok(WinHttpReceiveResponse(request.0, null_mut()))?;
            let mut status: u32 = 0;
            let mut length = 4;
            ok(WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut status as *mut u32).cast(),
                &mut length,
                null_mut(),
            ))?;
            if matches!(status, 301 | 302 | 303 | 307 | 308) && hop < 2 {
                let mut location = [0u16; 8193];
                let mut size = std::mem::size_of_val(&location) as u32;
                ok(WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_LOCATION,
                    null(),
                    location.as_mut_ptr().cast(),
                    &mut size,
                    null_mut(),
                ))?;
                let value = String::from_utf16(&location[..size as usize / 2])?;
                address = address
                    .github_redirect(value.trim_end_matches('\0'))
                    .ok_or_else(|| anyhow::anyhow!("发行源重定向不受信任"))?;
                continue;
            }
            ensure!(status == 200, "发行源 HTTP {status}");
            let mut buffer = [0u8; 32 * 1024];
            loop {
                ensure!(
                    started.elapsed() < Duration::from_secs(15 * 60),
                    "更新下载超时"
                );
                let mut count = 0;
                ok(WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    &mut count,
                ))?;
                if count == 0 {
                    return Ok(());
                }
                sink(&buffer[..count as usize])?;
            }
        }
    }
    anyhow::bail!("发行源重定向次数超限")
}
