use crate::public_read::{loopback_targets, ok, utf16, Handle};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    io,
    mem::size_of,
    path::Path,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
        TCP_TABLE_OWNER_PID_LISTENER,
    },
    Networking::{
        WinHttp::*,
        WinSock::{AF_INET, AF_INET6},
    },
    System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
};

pub struct Lease(HANDLE);
impl Lease {
    pub fn acquire(fixture_port: Option<u16>) -> Result<Self> {
        let name = fixture_port.map_or_else(
            || r"Global\Yangmao-X-Intake-Local".into(),
            |p| format!("Local\\Yangmao-Ops-Test-X-{p}"),
        );
        let h = unsafe { CreateMutexW(null(), 0, utf16(&name).as_ptr()) };
        ensure!(
            !h.is_null(),
            "无法打开原采集互斥锁：{}",
            io::Error::last_os_error()
        );
        match unsafe { WaitForSingleObject(h, 0) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(h)),
            _ => {
                unsafe { CloseHandle(h) };
                bail!("原名单浏览器正在被另一采集占用");
            }
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

fn tcp_listeners<T: Copy>(family: u16) -> Result<Vec<T>> {
    let mut size = 0;
    let rc = unsafe {
        GetExtendedTcpTable(
            null_mut(),
            &mut size,
            0,
            family as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    ensure!(
        rc == 122 && (4..=4 * 1024 * 1024).contains(&size),
        "无法确定 Edge 监听端口归属"
    );
    let mut buf = vec![0u32; (size as usize).div_ceil(4)];
    let rc = unsafe {
        GetExtendedTcpTable(
            buf.as_mut_ptr().cast(),
            &mut size,
            0,
            family as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    ensure!(
        rc == 0 && size >= 4 && buf[0] as usize <= (size as usize - 4) / size_of::<T>(),
        "无法读取 Edge 监听端口清单"
    );
    Ok((0..buf[0] as usize)
        .map(|i| unsafe { buf.as_ptr().add(1).cast::<T>().add(i).read_unaligned() })
        .collect())
}

pub(crate) fn loopback_owner(port: u16) -> Result<u32> {
    let rows: Vec<_> = tcp_listeners::<MIB_TCPROW_OWNER_PID>(AF_INET)?
        .into_iter()
        .filter(|r| u16::from_be(r.dwLocalPort as u16) == port)
        .collect();
    let extra = tcp_listeners::<MIB_TCP6ROW_OWNER_PID>(AF_INET6)?
        .into_iter()
        .any(|r| u16::from_be(r.dwLocalPort as u16) == port);
    ensure!(
        rows.len() == 1
            && !extra
            && rows[0].dwLocalAddr.to_ne_bytes() == [127, 0, 0, 1],
        "不是唯一的 IPv4 回环监听"
    );
    Ok(rows[0].dwOwningPid)
}

pub fn identity(port: u16, pid: u32) -> Result<Value> {
    ensure!(loopback_owner(port)? == pid, "原 Edge 端口不是所指定的唯一回环监听进程");
    let info = crate::process::inspect(pid)?;
    ensure!(
        info["born"].is_string()
            && info["image"]
                .as_str()
                .and_then(|p| Path::new(p).file_name())
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("msedge.exe")),
        "指定进程不是运行中的 Edge"
    );
    Ok(info)
}

pub fn valid_target(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Clone, Debug)]
pub struct AccessStop {
    pub reason: &'static str,
    pub status: u32,
    pub retry_after: Option<String>,
}

pub struct Tab {
    // Keeping both WinHTTP parents alive retains the upgraded connection.
    socket: Handle,
    _conn: Handle,
    _session: Handle,
    id: u64,
    pub stop: Option<AccessStop>,
    pub navigated: bool,
    pub blank: bool,
    main_frame: String,
    requested_start: Option<String>,
    startup_loader: Option<String>,
    fixture: bool,
}

impl Tab {
    pub fn attach(
        port: u16,
        pid: u32,
        birth: &str,
        target: &str,
        url: &str,
        allow_blank: bool,
        fixture: bool,
    ) -> Result<Self> {
        ensure!(
            valid_target(target) && identity(port, pid)?["born"] == birth,
            "Edge 标签或进程身份已变"
        );
        let all = loopback_targets(port)?;
        let entries = all.as_array().context("Edge 标签清单无效")?;
        let row = entries
            .iter()
            .find(|r| r["type"] == "page" && r["id"] == target)
            .context("指定标签已关闭或不是网页")?;
        let blank = allow_blank && row["url"] == "about:blank";
        ensure!(row["url"] == url || blank, "指定标签不在约定的名单页");
        if blank {
            ensure!(
                entries.iter().filter(|r| r["type"] == "page").count() == 1,
                "首次起步只允许专用窗口唯一的已指定空白页"
            );
        }
        if !fixture {
            ensure!(
                entries
                    .iter()
                    .filter(|r| r["type"] == "page"
                        && r["url"]
                            .as_str()
                            .is_some_and(|url| url.starts_with("https://x.com/")
                                || url.starts_with("https://twitter.com/")))
                    .count()
                    == usize::from(!blank),
                "原专用窗口存在多个 X 网页，不能确认独占读取对象"
            );
        }
        let path = format!("/devtools/page/{target}");
        ensure!(
            row["webSocketDebuggerUrl"] == format!("ws://127.0.0.1:{port}{path}"),
            "标签未返回原回环 CDP 地址"
        );
        ensure!(
            identity(port, pid)?["born"] == birth,
            "准备连接时 Edge 进程已变"
        );
        let (socket, conn, session) = cdp_socket(port, &path, 4000, 9000)?;
        let mut tab = Self {
            socket,
            _conn: conn,
            _session: session,
            id: 0,
            stop: None,
            navigated: false,
            blank,
            main_frame: String::new(),
            requested_start: None,
            startup_loader: None,
            fixture,
        };
        tab.call("Network.enable", json!({}))?;
        tab.call("Page.enable", json!({}))?;
        let root = tab.call("Page.getFrameTree", json!({}))?;
        let frame = &root["frameTree"]["frame"];
        ensure!(
            frame["url"] == if blank { "about:blank" } else { url },
            "连接后原名单页已变化"
        );
        tab.main_frame = frame["id"]
            .as_str()
            .context("缺原名单页顶层 frame")?
            .to_string();
        Ok(tab)
    }
}

fn cdp_socket(port: u16, path: &str, timeout: i32, receive: i32) -> Result<(Handle, Handle, Handle)> {
    unsafe {
        let session = Handle::checked(WinHttpOpen(
            utf16("Yangmao Ops").as_ptr(),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            null(),
            null(),
            0,
        ))?;
        ok(WinHttpSetTimeouts(session.0, timeout, timeout, timeout, receive))?;
        let conn = Handle::checked(WinHttpConnect(
            session.0,
            utf16("127.0.0.1").as_ptr(),
            port,
            0,
        ))?;
        let req = Handle::checked(WinHttpOpenRequest(
            conn.0,
            utf16("GET").as_ptr(),
            utf16(path).as_ptr(),
            null(),
            null(),
            null(),
            0,
        ))?;
        let flags = WINHTTP_DISABLE_REDIRECTS
            | WINHTTP_DISABLE_AUTHENTICATION
            | WINHTTP_DISABLE_COOKIES;
        ok(WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_DISABLE_FEATURE,
            (&flags as *const u32).cast(),
            4,
        ))?;
        ok(WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
            null(),
            0,
        ))?;
        ok(WinHttpSendRequest(req.0, null(), 0, null(), 0, 0, 0))?;
        ok(WinHttpReceiveResponse(req.0, null_mut()))?;
        let socket = Handle::checked(WinHttpWebSocketCompleteUpgrade(req.0, 0))?;
        Ok((socket, conn, session))
    }
}

pub(crate) fn close_owned_browser(port: u16, path: &str, pid: u32) -> Result<()> {
    ensure!(loopback_owner(port)? == pid, "不关闭其它进程的浏览器");
    let (socket, _conn, _session) = cdp_socket(port,path,750,750)?;
    ensure!(loopback_owner(port)? == pid, "浏览器监听进程已变");
    let frame = br#"{"id":1,"method":"Browser.close"}"#;
    ws_result(unsafe {
        WinHttpWebSocketSend(socket.0,WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,frame.as_ptr().cast(),frame.len() as u32)
    })
}

impl Tab {
    pub fn navigate_once(&mut self, url: &str) -> Result<()> {
        ensure!(
            self.blank && self.requested_start.is_none(),
            "本次不能重新导航"
        );
        self.blank = false;
        self.requested_start = Some(url.to_owned());
        let reply = self.call(
            "Page.navigate",
            json!({"url":url,"frameId":self.main_frame}),
        )?;
        ensure!(
            reply["frameId"] == self.main_frame
                && reply["errorText"].is_null()
                && reply["isDownload"] != true,
            "原空白页的一次导航结果未确认"
        );
        Ok(())
    }

    pub fn confirm_current(&mut self) {
        self.requested_start = None;
        self.startup_loader = None;
    }

    fn evaluate(&mut self, script: &str) -> Result<Value> {
        let result = self.call(
            "Runtime.evaluate",
            json!({"expression":script,
            "returnByValue":true,"silent":true}),
        )?;
        ensure!(
            result["exceptionDetails"].is_null() && result["result"]["value"].is_object(),
            "无法读取名单视图"
        );
        Ok(result["result"]["value"].clone())
    }

    pub fn snapshot(&mut self) -> Result<Value> {
        self.evaluate(include_str!("x_view.js"))
    }

    pub fn scroll(&mut self, expected: &Value) -> Result<bool> {
        let check = serde_json::to_string(&json!({
            "url":expected["url"], "epoch":expected["epoch"], "y":expected["y"]
        }))?;
        let script = format!(
            r#"(() => {{
          const expect = {check};
          if (location.href !== expect.url || performance.timeOrigin !== expect.epoch ||
              Math.abs(window.scrollY - expect.y) > 1 || document.visibilityState !== 'visible')
            return {{moved:false}};
          window.scrollBy({{top:Math.min(480,Math.trunc(innerHeight*0.50)), behavior:'instant'}});
          return {{moved:true}};
        }})()"#
        );
        Ok(self.evaluate(&script)?["moved"] == true)
    }

    fn call(&mut self, method: &str, args: Value) -> Result<Value> {
        ensure!(self.stop.is_none() && !self.navigated, "名单访问已停止");
        self.id += 1;
        let data = serde_json::to_vec(&json!({"id":self.id,"method":method,"params":args}))?;
        ws_result(unsafe {
            WinHttpWebSocketSend(
                self.socket.0,
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                data.as_ptr().cast(),
                data.len() as u32,
            )
        })?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(12) {
            let frame = self.receive()?;
            if frame["id"].as_u64() == Some(self.id) {
                ensure!(frame["error"].is_null(), "Edge 拒绝 {method}");
                return Ok(frame["result"].clone());
            }
            self.observe(&frame);
        }
        bail!("原名单视图未在期限内响应")
    }

    fn receive(&self) -> Result<Value> {
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        let start = Instant::now();
        loop {
            let mut count = 0;
            let mut kind = 0;
            ws_result(unsafe {
                WinHttpWebSocketReceive(
                    self.socket.0,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut count,
                    &mut kind,
                )
            })?;
            ensure!(
                matches!(
                    kind,
                    WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE
                        | WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE
                ),
                "原 Edge 标签连接已断开或返回了未知消息"
            );
            ensure!(
                out.len() + count as usize <= 4 * 1024 * 1024
                    && start.elapsed() < Duration::from_secs(12),
                "Edge 消息超出大小或时间上限"
            );
            out.extend_from_slice(&buf[..count as usize]);
            if kind == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE {
                return Ok(serde_json::from_slice(&out)?);
            }
        }
    }

    fn observe(&mut self, event: &Value) {
        let e = &event["params"];
        match event["method"].as_str() {
            Some("Page.frameNavigated" | "Page.navigatedWithinDocument")
                if e["frame"]["id"] == self.main_frame || e["frameId"] == self.main_frame =>
            {
                let url = e["frame"]["url"]
                    .as_str()
                    .or_else(|| e["url"].as_str())
                    .unwrap_or_default();
                let loader = e["frame"]["loaderId"].as_str();
                if self.requested_start.as_deref() == Some(url)
                    && loader
                        .zip(self.startup_loader.as_deref())
                        .is_none_or(|(seen, expected)| seen == expected)
                {
                    if let Some(loader) = loader {
                        self.startup_loader = Some(loader.to_owned());
                    }
                } else {
                    self.navigated = true;
                    if self.stop.is_none() {
                        if let Some(reason) = crate::x_source::visible_stop(
                            &json!({"url":url,"shell":"","challenge":false,"dialogs":false}),
                        ) {
                            self.stop = Some(AccessStop {
                                reason,
                                status: 0,
                                retry_after: None,
                            });
                        }
                    }
                }
            }
            Some("Network.responseReceived") if self.stop.is_none() => {
                let response = &e["response"];
                let Some(url) = response["url"].as_str() else {
                    return;
                };
                let Some((host, path)) = url.split_once("://").and_then(|(_, u)| u.split_once('/'))
                else {
                    return;
                };
                let private_fixture = self.fixture
                    && host.starts_with("127.0.0.1:")
                    && matches!(path, "list-response" | "list");
                if !private_fixture
                    && !(matches!(
                        host,
                        "x.com" | "api.x.com" | "twitter.com" | "api.twitter.com"
                    ) && ((e["type"] == "Document"
                        && (self.main_frame.is_empty() || e["frameId"] == self.main_frame))
                        || (path.starts_with("i/api/graphql/")
                            && path
                                .split('?')
                                .next()
                                .and_then(|p| p.rsplit('/').next())
                                .is_some_and(|p| {
                                    matches!(
                                        p,
                                        "ListTweets"
                                            | "ListLatestTweets"
                                            | "ListTweetsTimeline"
                                            | "ListLatestTweetsTimeline"
                                    )
                                }))))
                {
                    return;
                }
                let status = response["status"].as_f64().unwrap_or_default() as u32;
                let reason = match status {
                    401 => "x_login_required",
                    403 => "x_forbidden",
                    429 => "x_rate_limited",
                    _ => return,
                };
                let retry_after = response["headers"]
                    .as_object()
                    .and_then(|h| {
                        h.iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
                            .and_then(|(_, v)| v.as_str())
                    })
                    .filter(|s| s.len() <= 128)
                    .map(str::to_owned);
                self.stop = Some(AccessStop {
                    reason,
                    status,
                    retry_after,
                });
            }
            _ => {}
        }
    }
}

fn ws_result(code: u32) -> Result<()> {
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32).into());
    }
    Ok(())
}
