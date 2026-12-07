use crate::{
    firefox_identity,
    public_read::{ok, utf16, Handle},
    x_edge::loopback_owner,
};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    mem::size_of,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND, LPARAM},
    Networking::WinHttp::*,
    System::{
        JobObjects::{
            CreateJobObjectW, IsProcessInJob,
            JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible,
    },
};

const ARTICLE_HOME: &str = "https://x.com/compose/articles";
const BILI_CREATOR_ORIGIN: &str = "https://member.bilibili.com";
const BILI_LIST_LANE: &str = "bilibili-metrics";
const BILI_ANALYSIS_LANE: &str = "bilibili-analysis";
const CONNECT_WAIT: Duration = Duration::from_secs(20);
const IO_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(crate) struct Config {
    executable: PathBuf,
    fixture: Option<String>,
}

fn article_id(value: &str) -> Option<&str> {
    let id = value.strip_prefix("/edit/")?;
    (!id.starts_with('0') && (1..=24).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit()))
        .then_some(id)
}

impl Config {
    pub(crate) fn executable(&self) -> &Path {
        &self.executable
    }
    pub(crate) fn fixture_origin(&self) -> Option<&str> {
        self.fixture.as_deref()
    }
    pub(crate) fn with_executable(&self, path: &Path, db: &Path) -> Result<Self> {
        Self::new(
            path.to_str().context("Firefox 路径不可读")?,
            self.fixture.as_deref(),
            crate::daily_database(db),
        )
    }

    pub(crate) fn new(
        executable: &str,
        fixture: Option<&str>,
        production_db: bool,
    ) -> Result<Self> {
        let image = Path::new(executable);
        ensure!(
            image.is_absolute()
                && image.is_file()
                && image
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case("firefox.exe")),
            "请指定本机 Firefox 可执行文件"
        );
        if let Some(origin) = fixture {
            ensure!(
                !production_db
                    && origin
                        .strip_prefix("http://127.0.0.1:")
                        .and_then(|p| p.parse::<u16>().ok())
                        .is_some_and(|p| p > 0),
                "仅隔离数据库允许使用明确的本机样页来源"
            );
        }
        Ok(Self {
            executable: image.canonicalize()?,
            fixture: fixture.map(str::to_owned),
        })
    }

    pub(crate) fn home(&self) -> String {
        self.fixture
            .as_ref()
            .map(|origin| format!("{origin}/compose/articles"))
            .unwrap_or_else(|| ARTICLE_HOME.into())
    }

    pub(crate) fn valid_object(&self, url: &str) -> bool {
        url.strip_prefix(&self.home())
            .is_some_and(|s| s.is_empty() || article_id(s).is_some())
    }
    pub(crate) fn short_home(&self) -> String {
        format!(
            "{}/compose/post",
            self.fixture.as_deref().unwrap_or("https://x.com")
        )
    }

    pub(crate) fn bili_creator_observation(
        &self,
        profile: &Path,
        db: &Path,
        uid: &str,
        bvid: Option<&str>,
        allow_menu: bool,
    ) -> Result<Value> {
        self.check_profile(profile, db)?;
        let mut session = Session::start(
            self.clone(),
            profile.to_path_buf(),
            Arc::new(AtomicBool::new(false)),
        )?;
        session.bili_creator(uid, bvid, allow_menu, false)
    }

    pub(crate) fn x_video_observation(
        &self,
        profile: &Path,
        db: &Path,
        post: &str,
        published: &str,
    ) -> Result<Value> {
        if let Some(hold) = crate::video_x::hold(db)? {
            return Ok(hold);
        }
        self.check_profile(profile, db)?;
        let mut session = Session::start(
            self.clone(),
            profile.to_path_buf(),
            Arc::new(AtomicBool::new(false)),
        )?;
        session.x_video_metrics(db, post, published, false)
    }

    pub(crate) fn growth_observation(
        &self,
        profile: &Path,
        db: &Path,
        policy: &crate::growth_policy::GrowthPolicy,
        guard: &dyn Fn() -> Result<Option<Value>>,
        plan: &crate::growth_observation::BatchRead,
    ) -> Result<Value> {
        self.check_profile(profile, db)?;
        if let Some(stop) = guard()? {
            return Ok(stop);
        }
        let mut session = Session::start_with_host(
            self.clone(),
            profile.to_path_buf(),
            Arc::new(AtomicBool::new(false)),
            true,
        )?;
        session.growth_observation(policy, guard, "about:blank", plan)
    }

    pub(crate) fn verify_metric_group(
        &self,
        db: &Path,
        profile: &Path,
        tabs: std::collections::BTreeMap<String, String>,
        mismatch: Option<String>,
    ) -> Result<Value> {
        let origin = self
            .fixture
            .as_deref()
            .context("真实平台共享窗口尚未启用")?;
        self.check_profile(profile, db)?;
        let mut session = Session::start(
            self.clone(),
            profile.to_path_buf(),
            Arc::new(AtomicBool::new(false)),
        )?;
        session.verify_metric_group(origin, tabs, mismatch)
    }

    pub(crate) fn check_profile(&self, profile: &Path, db: &Path) -> Result<()> {
        if self.fixture.is_some() {
            let folder = db.parent().context("隔离库目录不存在")?.canonicalize()?;
            ensure!(
                profile
                    .canonicalize()?
                    .strip_prefix(folder)?
                    .components()
                    .count()
                    == 1,
                "样页只能使用隔离库旁新建的测试 profile"
            );
        }
        Ok(())
    }
}

struct Native(HANDLE);
impl Native {
    fn new(handle: HANDLE) -> Result<Self> {
        ensure!(
            !handle.is_null(),
            "Windows 无法取得进程或作业句柄：{}",
            std::io::Error::last_os_error()
        );
        Ok(Self(handle))
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
struct Job {
    handle: Native,
    preserve_on_release: Arc<AtomicBool>,
}
impl Drop for Job {
    fn drop(&mut self) {
        if !self.preserve_on_release.load(Ordering::Acquire) {
            unsafe {
                TerminateJobObject(self.handle.0, 1);
            }
        }
    }
}

fn launch(
    cfg: &Config,
    profile: &Path,
    port: u16,
    preserve_on_release: Arc<AtomicBool>,
    close_with_owner: bool,
) -> Result<Job> {
    ensure!(
        std::env::var_os("MOZ_REMOTE_ALLOW_SYSTEM_ACCESS").is_none(),
        "拒绝使用允许 Firefox 系统访问的启动环境"
    );
    let job = Job {
        handle: Native::new(unsafe { CreateJobObjectW(null(), null()) })?,
        preserve_on_release,
    };
    if close_with_owner {
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        ok(unsafe {
            SetInformationJobObject(
                job.handle.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        })?;
    }
    let exe = cfg.executable.to_str().context("Firefox 路径不能编码")?;
    let profile = profile.to_str().context("Firefox profile 路径不能编码")?;
    // Fixed arguments and a validated URL only. Neither path can contain a quote or end in a separator.
    for path in [exe, profile] {
        ensure!(
            !path.contains('"') && !path.ends_with(['\\', '/']),
            "Firefox 路径非法"
        );
    }
    let debug = format!("--remote-debugging-port={port}");
    let args = ["-no-remote", "-profile", profile, &debug, "about:blank"]
        .map(std::ffi::OsStr::new);
    crate::process::start_in_job(&cfg.executable, &args, job.handle.0)
        .context("Firefox 无法绑定到工作台自己的 Windows 作业并启动")?;
    Ok(job)
}

fn owned(job: &Job, pid: u32) -> Result<()> {
    let p = Native::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    let mut member = 0;
    ok(unsafe { IsProcessInJob(p.0, job.handle.0, &mut member) })?;
    ensure!(member != 0, "回环进程不属于本次工作台启动");
    Ok(())
}

fn window(pid: u32) -> Result<u64> {
    unsafe extern "system" fn count(hwnd: HWND, arg: LPARAM) -> i32 {
        let (pid, windows) = &mut *(arg as *mut (u32, Vec<u64>));
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner == *pid && IsWindowVisible(hwnd) != 0 {
            let mut class = [0u16; 64];
            let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            if n > 0 && String::from_utf16_lossy(&class[..n as usize]) == "MozillaWindowClass" {
                windows.push(hwnd as usize as u64);
            }
        }
        1
    }
    let mut found: (u32, Vec<u64>) = (pid, Vec::new());
    ok(unsafe { EnumWindows(Some(count), (&mut found as *mut _) as LPARAM) })?;
    ensure!(found.1.len() == 1, "Firefox 没有唯一可确认的业务窗口");
    Ok(found.1[0])
}

struct Socket {
    socket: Handle,
    _connection: Handle,
    _session: Handle,
    sequence: u64,
    stop: Option<(u64, &'static str)>,
    origin: String,
    context: String,
    scoped_origins: std::collections::BTreeMap<String, String>,
    scoped_stops: std::collections::BTreeMap<String, (u64, &'static str)>,
    scoped_stop_details: std::collections::BTreeMap<String, Value>,
}

fn network_timing(headers: &Value, name: &str, at: chrono::DateTime<chrono::Utc>) -> Value {
    let Some(headers)=headers.as_array() else {return json!({"state":"not_collected"});};
    let mut found=headers.iter().filter(|h|h["name"].as_str().is_some_and(|n|n.eq_ignore_ascii_case(name)));
    let Some(header)=found.next() else {return json!({"state":"not_seen"});};
    if found.next().is_some() {return json!({"state":"invalid"});}
    let Some(raw)=header["value"]["value"].as_str().filter(|s| s.len()<=80 && header["value"]["type"]=="string") else {
        return json!({"state":"invalid"});
    };
    let s=raw.trim();
    let number=(!s.is_empty() && s.bytes().all(|b|b.is_ascii_digit())).then(||s.parse::<i64>().ok()).flatten();
    let (kind,time)=if name=="retry-after" {
        if let Some(seconds)=number {
            ("delay_seconds",chrono::Duration::try_seconds(seconds).and_then(|v|at.checked_add_signed(v)))
        } else {
            ("http_date",chrono::NaiveDateTime::parse_from_str(s,"%a, %d %b %Y %H:%M:%S GMT").ok().map(|v|v.and_utc()))
        }
    } else {("epoch_seconds",number.and_then(|v|chrono::DateTime::from_timestamp(v,0)))};
    match time.filter(|t|chrono::Datelike::year(t) <= 9999) {
        Some(t)=>json!({"state":"reported","format":kind,"seconds":number,"time":t.to_rfc3339()}),
        None=>json!({"state":"invalid"}),
    }
}

impl Socket {
    fn connect(port: u16) -> Result<Self> {
        unsafe {
            let session = Handle::checked(WinHttpOpen(
                utf16("Yangmao Ops").as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                null(),
                null(),
                0,
            ))?;
            ok(WinHttpSetTimeouts(session.0, 2000, 2000, 2000, 2500))?;
            let conn = Handle::checked(WinHttpConnect(
                session.0,
                utf16("127.0.0.1").as_ptr(),
                port,
                0,
            ))?;
            let request = Handle::checked(WinHttpOpenRequest(
                conn.0,
                utf16("GET").as_ptr(),
                utf16("/session").as_ptr(),
                null(),
                null(),
                null(),
                0,
            ))?;
            let flags = WINHTTP_DISABLE_REDIRECTS
                | WINHTTP_DISABLE_AUTHENTICATION
                | WINHTTP_DISABLE_COOKIES;
            ok(WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&flags as *const u32).cast(),
                4,
            ))?;
            ok(WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
                null(),
                0,
            ))?;
            ok(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
            ok(WinHttpReceiveResponse(request.0, null_mut()))?;
            Ok(Self {
                socket: Handle::checked(WinHttpWebSocketCompleteUpgrade(request.0, 0))?,
                _connection: conn,
                _session: session,
                sequence: 0,
                stop: None,
                origin: String::new(),
                context: String::new(),
                scoped_origins: std::collections::BTreeMap::new(),
                scoped_stops: std::collections::BTreeMap::new(),
                scoped_stop_details: std::collections::BTreeMap::new(),
            })
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.sequence += 1;
        let data =
            serde_json::to_vec(&json!({"id":self.sequence,"method":method,"params":params}))?;
        ensure!(
            unsafe {
                WinHttpWebSocketSend(
                    self.socket.0,
                    WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                    data.as_ptr().cast(),
                    data.len() as u32,
                )
            } == 0,
            "Firefox 观察会话已断开"
        );
        let start = Instant::now();
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let (mut bytes, mut kind) = (0, 0);
            ensure!(
                unsafe {
                    WinHttpWebSocketReceive(
                        self.socket.0,
                        buf.as_mut_ptr().cast(),
                        buf.len() as u32,
                        &mut bytes,
                        &mut kind,
                    )
                } == 0,
                "Firefox 观察会话未响应"
            );
            ensure!(
                matches!(
                    kind,
                    WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE
                        | WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE
                ) && out.len() + bytes as usize <= 1024 * 1024
                    && start.elapsed() < IO_WAIT,
                "Firefox 观察回执超出限制"
            );
            out.extend_from_slice(&buf[..bytes as usize]);
            if kind == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE {
                let reply: Value = serde_json::from_slice(&out)?;
                if reply["id"].as_u64() == Some(self.sequence) {
                    ensure!(reply["type"] == "success", "Firefox 拒绝观察命令：{method}");
                    return Ok(reply["result"].clone());
                }
                let e = &reply["params"];
                if reply["method"] == "network.responseStarted" {
                    let ctx = e["context"].as_str().unwrap_or_default();
                    let origin = if ctx == self.context {
                        Some(self.origin.as_str())
                    } else {
                        self.scoped_origins.get(ctx).map(String::as_str)
                    };
                    let in_scope = e["response"]["url"].as_str().is_some_and(|url| {
                        origin
                            .and_then(|root| url.strip_prefix(root))
                            .is_some_and(|path| {
                                path.starts_with('/')
                                    && (e["navigation"].is_string()
                                        || path.starts_with("/i/api/")
                                        || matches!(origin,Some("https://linux.do"|"https://www.v2ex.com"|"https://www.reddit.com"|"https://news.ycombinator.com"))
                                        || origin == Some(BILI_CREATOR_ORIGIN)
                                            && path.starts_with("/x/web/"))
                            })
                    });
                    if in_scope {
                        if let Some(status) = e["response"]["status"].as_u64() {
                            let reason = match status {
                                401 => Some("login"),
                                403 => Some("forbidden"),
                                429 => Some("rate_limit"),
                                _ => None,
                            };
                            if let Some(reason) = reason {
                                let at=chrono::Utc::now();
                                self.scoped_stop_details.entry(ctx.to_owned()).or_insert_with(|| {
                                    let headers=&e["response"]["headers"];
                                    json!({"observed_at":at.to_rfc3339(),"http_status":status,
                                        "request_type":if e["navigation"].is_string() {"document"} else {"same_origin_api"},
                                        "retry_after":network_timing(headers,"retry-after",at),
                                        "reset":network_timing(headers,"x-rate-limit-reset",at)})
                                });
                                if ctx == self.context {
                                    self.stop.get_or_insert((status, reason));
                                }
                                if self.scoped_origins.contains_key(ctx) {
                                    self.scoped_stops
                                        .entry(ctx.to_owned())
                                        .or_insert((status, reason));
                                }
                            }
                        }
                    }
                }
                out.clear();
            }
        }
    }

    fn tab(&mut self) -> Result<(String, String)> {
        let tree = self.call("browsingContext.getTree", json!({"maxDepth":0}))?;
        let contexts = tree["contexts"]
            .as_array()
            .context("Firefox 未返回页面清单")?;
        ensure!(contexts.len() == 1, "专窗存在多个标签，无法确认本单页面");
        Ok((
            contexts[0]["context"]
                .as_str()
                .context("未知页面身份")?
                .to_owned(),
            contexts[0]["url"]
                .as_str()
                .context("未知页面地址")?
                .to_owned(),
        ))
    }
}

pub(crate) struct Observer {
    pub(crate) pid: u32,
    pub(crate) hwnd: u64,
    pub(crate) birth: String,
    read: DraftTransport,
    preserve_on_release: Arc<AtomicBool>,
    fixture: bool,
}

enum DraftTransport {
    Dedicated(SyncSender<(DraftCommand, String, SyncSender<Result<Value>>)>),
    Shared(SyncSender<SharedRequest>, i64),
}

enum SharedRequest {
    Bili(
        String,
        Option<String>,
        bool,
        bool,
        SyncSender<Result<Value>>,
    ),
    ReleaseBili(String, String, SyncSender<Result<Value>>),
    XVideo(PathBuf, String, String, SyncSender<Result<Value>>),
    CreatorMetrics(PathBuf, crate::video_creator::Read, SyncSender<Result<Value>>),
    Growth(
        PathBuf,
        crate::growth_policy::GrowthPolicy,
        crate::growth_observation::BatchRead,
        SyncSender<Result<Value>>,
    ),
    Relationship(
        crate::growth_observation::CaseRead,
        SyncSender<Result<Value>>,
    ),
    Draft(i64, DraftCommand, String, SyncSender<Result<Value>>),
}

pub(crate) struct SharedMetricsObserver {
    pub(crate) profile: PathBuf,
    _lease: std::fs::File,
    read: SyncSender<SharedRequest>,
    pid: u32,
    hwnd: u64,
    birth: String,
    fixture: bool,
    preserve: Arc<AtomicBool>,
}

impl SharedMetricsObserver {
    pub(crate) fn ended(&self) -> Result<bool> {
        Ok(crate::process::inspect(self.pid)?["born"] != self.birth)
    }

    pub(crate) fn start(cfg: Config, profile: PathBuf) -> Result<Self> {
        let lease = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(profile.join("yangmao-shared-window.lock"))?;
        lease
            .try_lock()
            .context("正式统计 profile 已被工作台占用")?;
        let (ready, started) = mpsc::sync_channel(0);
        let (send, recv) = mpsc::sync_channel::<SharedRequest>(1);
        let owner = profile.clone();
        let fixture = cfg.fixture.is_some();
        let preserve = Arc::new(AtomicBool::new(false));
        let keep = preserve.clone();
        thread::Builder::new().name("workbench-metrics-window".into()).spawn(move||{
            let mut session=match Session::start_with_host(cfg,owner,keep,fixture){
                Ok(v)=>v,Err(e)=>{let _=ready.send(Err(e));return;}
            };
            if let Err(error)=session.socket.call("session.subscribe",json!({"events":["network.responseStarted"]})){
                let _=ready.send(Err(error)); return;
            }
            if ready.send(Ok((session.pid,session.hwnd,session.birth.clone()))).is_err(){return;}
            while let Ok(request)=recv.recv(){
                match request {
                SharedRequest::Bili(uid,id,allow_menu,fresh,response)=>{
                let result=(||{
                    let origin=session.cfg.fixture.as_deref().unwrap_or(BILI_CREATOR_ORIGIN).to_owned();
                    let target=format!("{origin}/platform/upload-manager/article");
                    let reused=session.select_owned_tab("bilibili-metrics",&origin,&target,true)?;
                    let mut value=session.bili_creator(&uid,id.as_deref(),allow_menu,fresh && reused)?;
                    value["managed_tab"]=json!({"lane":"bilibili-metrics","window":session.hwnd.to_string(),
                        "context":session.context,"reused":reused});
                    Ok(value)
                })();
                let _=response.send(result);
                }
                SharedRequest::ReleaseBili(window,context,response)=>{
                    let origin=session.cfg.fixture.as_deref().unwrap_or(BILI_CREATOR_ORIGIN).to_owned();
                    let target=format!("{origin}/platform/upload-manager/article");
                    let result=session.release_metric_tab("bilibili-metrics",&window,&context,&origin,&target,true);
                    let _=response.send(result);
                }
                SharedRequest::XVideo(db,post,published,response)=>{
                    let result=(||{
                        if let Some(hold)=crate::video_x::hold(&db)?{return Ok(hold);}
                        let (origin,target)=session.x_video_target(&post)?;
                        if let Some((context,old))=session.metric_tabs.get("x-metrics").cloned(){
                            if old!=target {
                                ensure!(session.x_video_verified.as_deref()==Some(old.as_str()),
                                    "原 X 统计标签未核实，不能切换至另一作品");
                                if let Some(hold)=crate::video_x::hold(&db)?{return Ok(hold);}
                                let window=session.hwnd.to_string();
                                session.release_metric_tab("x-metrics",&window,&context,&origin,&old,true)?;
                                session.x_video_verified=None;
                            }
                        }
                        if let Some(hold)=crate::video_x::hold(&db)?{return Ok(hold);}
                        let reused=session.select_owned_tab("x-metrics",&origin,&target,true)?;
                        let mut value=session.x_video_metrics(&db,&post,&published,reused)?;
                        session.x_video_verified=matches!(value["status"].as_str(),
                            Some("observed"|"metrics_unconfirmed")).then_some(target);
                        value["managed_tab"]=json!({"lane":"x-metrics","window":session.hwnd.to_string(),
                            "context":session.context,"reused":reused});
                        Ok(value)
                    })();
                    let _=response.send(result);
                }
                SharedRequest::Growth(db,policy,plan,response)=>{
                    let result=session.shared_growth(&db,&policy,&plan);
                    let _=response.send(result);
                }
                SharedRequest::CreatorMetrics(db,request,response)=>{
                    let _=response.send(session.creator_metrics(&db,&request));
                }
                SharedRequest::Relationship(case,response)=>{
                    let result=session.shared_relationship(&case);
                    let _=response.send(result);
                }
                SharedRequest::Draft(task,command,object,response)=>{
                    let result=(||{
                        let origin=session.cfg.fixture.as_deref().unwrap_or("https://x.com").to_owned();
                        let reused=session.select_owned_tab(&format!("draft-{task}"),&origin,&object,false)?;
                        let mut value=session.perform(command,&object)?;
                        value["managed_tab"]=json!({"task":task,"window":session.hwnd.to_string(),
                            "context":session.context,"reused":reused});
                        Ok(value)
                    })();
                    let _=response.send(result);
                }
                }
            }
        })?;
        let (pid, hwnd, birth) = started.recv_timeout(CONNECT_WAIT + Duration::from_secs(8))??;
        Ok(Self {
            profile,
            read: send,
            pid,
            hwnd,
            birth,
            fixture,
            preserve,
            _lease: lease,
        })
    }
    pub(crate) fn draft(&self, task: i64) -> Observer {
        Observer {
            pid: self.pid,
            hwnd: self.hwnd,
            birth: self.birth.clone(),
            fixture: self.fixture,
            preserve_on_release: self.preserve.clone(),
            read: DraftTransport::Shared(self.read.clone(), task),
        }
    }
    pub(crate) fn bili(
        &self,
        uid: &str,
        bvid: Option<&str>,
        allow_menu: bool,
        fresh: bool,
    ) -> Result<Value> {
        let (response, recv) = mpsc::sync_channel(1);
        self.read
            .try_send(SharedRequest::Bili(
                uid.into(),
                bvid.map(str::to_owned),
                allow_menu,
                fresh,
                response,
            ))
            .map_err(|_| anyhow::anyhow!("共享统计窗口未连接或正在处理原业务"))?;
        recv.recv_timeout(IO_WAIT * 5)?
    }

    pub(crate) fn release_bili(&self, window: String, context: String) -> Result<Value> {
        let (response, recv) = mpsc::sync_channel(1);
        self.read
            .try_send(SharedRequest::ReleaseBili(window, context, response))
            .map_err(|_| anyhow::anyhow!("原共享窗口未连接或正在处理业务"))?;
        recv.recv_timeout(IO_WAIT * 4)?
    }
    pub(crate) fn x_video(&self, db: &Path, post: &str, published: &str) -> Result<Value> {
        let (response, recv) = mpsc::sync_channel(1);
        self.read
            .try_send(SharedRequest::XVideo(
                db.to_path_buf(),
                post.into(),
                published.into(),
                response,
            ))
            .map_err(|_| anyhow::anyhow!("共享统计窗口正在处理原业务"))?;
        recv.recv_timeout(IO_WAIT * 5)?
    }

    pub(crate) fn growth(
        &self,
        db: &Path,
        policy: crate::growth_policy::GrowthPolicy,
        plan: crate::growth_observation::BatchRead,
    ) -> Result<Value> {
        let (send, recv) = mpsc::sync_channel(1);
        self.read
            .try_send(SharedRequest::Growth(db.to_owned(), policy, plan, send))
            .map_err(|_| anyhow::anyhow!("共享业务窗正在处理另一项读取"))?;
        // The original explicit pacing can traverse the home, thread and three profiles.
        recv.recv_timeout(Duration::from_secs(120))?
    }

    pub(crate) fn creator(&self, db: &Path, request: crate::video_creator::Read) -> Result<Value> {
        let (send,recv)=mpsc::sync_channel(1);
        self.read.try_send(SharedRequest::CreatorMetrics(db.to_owned(),request,send))
            .map_err(|_|anyhow::anyhow!("原共享统计窗口未连接或正在处理业务"))?;
        recv.recv_timeout(Duration::from_secs(60))?
    }

    pub(crate) fn relationship(&self, case: crate::growth_observation::CaseRead) -> Result<Value> {
        let (send, recv) = mpsc::sync_channel(1);
        self.read
            .try_send(SharedRequest::Relationship(case, send))
            .map_err(|_| anyhow::anyhow!("共享业务窗正在处理另一项读取"))?;
        recv.recv_timeout(IO_WAIT * 4)?
    }
}
pub(crate) enum DraftCommand {
    Observe,
    ObserveMatch { title: String, first: bool },
    Open { title: Option<String>, first: bool },
    OpenMatch { pack: Value },
    PlanCreate { request: Value },
    Create { request: Value },
    ReconcileCreate { prior_ids: Value },
    Layout { pack: Value },
    ResumeLayout { pack: Value },
    ApplyCover { pack: Value },
    ApplyInline { pack: Value },
    CheckLayout { pack: Value },
    PreviewLayout { pack: Value },
    ShortOpen,
    ShortObserve { pack: Value },
    ShortFill { pack: Value },
    ShortMedia { pack: Value },
    Public { pack: Value },
    FixtureSubmit { pack: Value, dispatch: bool },
    FixtureReceipt { pack: Value },
    ResumeGuard,
}
impl Observer {
    pub(crate) fn start(cfg: Config, profile: PathBuf) -> Result<Self> {
        let (init_tx, init_rx) = mpsc::sync_channel(0);
        let (read, requests) =
            mpsc::sync_channel::<(DraftCommand, String, SyncSender<Result<Value>>)>(1);
        let preserve_on_release = Arc::new(AtomicBool::new(false));
        let keep = preserve_on_release.clone();
        let fixture = cfg.fixture.is_some();
        thread::Builder::new()
            .name("firefox-draft-observer".into())
            .spawn(move || {
                let opened = Session::start(cfg, profile, keep);
                match opened {
                    Ok(mut session) => {
                        if init_tx
                            .send(Ok((session.pid, session.hwnd, session.birth.clone())))
                            .is_err()
                        {
                            return;
                        }
                        while let Ok((action, object, response)) = requests.recv() {
                            let _ = response.send(session.perform(action, &object));
                        }
                    }
                    Err(error) => {
                        let _ = init_tx.send(Err(error));
                    }
                }
            })?;
        let (pid, hwnd, birth) = init_rx.recv_timeout(CONNECT_WAIT + Duration::from_secs(8))??;
        Ok(Self {
            pid,
            hwnd,
            birth,
            read: DraftTransport::Dedicated(read),
            preserve_on_release,
            fixture,
        })
    }

    pub(crate) fn adopted(&self) {
        if !self.fixture {
            self.preserve_on_release.store(true, Ordering::Release);
        }
    }

    pub(crate) fn perform(&self, command: DraftCommand, object: &str) -> Result<Value> {
        let (send, receive) = mpsc::sync_channel(1);
        let sent = match &self.read {
            DraftTransport::Dedicated(read) => {
                read.try_send((command, object.to_owned(), send)).is_ok()
            }
            DraftTransport::Shared(read, id) => read
                .try_send(SharedRequest::Draft(*id, command, object.to_owned(), send))
                .is_ok(),
        };
        ensure!(sent, "观察会话未连接或正在忙");
        receive.recv_timeout(IO_WAIT * 5)?
    }
}

struct Session {
    job: Job,
    port: u16,
    pid: u32,
    hwnd: u64,
    birth: String,
    profile: PathBuf,
    cfg: Config,
    socket: Socket,
    context: String,
    requested_target: Option<String>,
    short_upload:Option<(String,String)>,
    metric_root: Option<String>,
    metric_tabs: std::collections::BTreeMap<String, (String, String)>,
    x_video_verified: Option<String>,
    last_relationship_nav: Option<Instant>,
    pending_metric_closes: std::collections::BTreeSet<String>,
    pending_targets: std::collections::BTreeMap<String, String>,
}
impl Session {
    fn start(cfg: Config, profile: PathBuf, keep: Arc<AtomicBool>) -> Result<Self> {
        Self::start_with_host(cfg, profile, keep, false)
    }

    fn start_with_host(
        cfg: Config,
        profile: PathBuf,
        keep: Arc<AtomicBool>,
        close_with_owner: bool,
    ) -> Result<Self> {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        let job = launch(&cfg, &profile, port, keep, close_with_owner)?;
        let start = Instant::now();
        let (pid, hwnd, probe) = loop {
            if let Ok(pid) = loopback_owner(port) {
                owned(&job, pid)?;
                if let Ok(hwnd) = window(pid) {
                    break (pid, hwnd, firefox_identity::inspect(pid, hwnd, &profile)?);
                }
            }
            ensure!(
                start.elapsed() < CONNECT_WAIT,
                "未能连接新开的 Firefox；请核对 profile 是否已在使用"
            );
            thread::sleep(Duration::from_millis(150));
        };
        ensure!(
            Path::new(probe["image"].as_str().context("Firefox 进程已退出")?).canonicalize()?
                == cfg.executable
                && loopback_owner(port)? == pid,
            "Firefox 进程或监听已变化"
        );
        let birth = probe["born"]
            .as_str()
            .context("无法核对 Firefox 启动时间")?
            .to_owned();
        let mut socket = Socket::connect(port)?;
        ensure!(
            loopback_owner(port)? == pid && crate::process::inspect(pid)?["born"] == birth,
            "Firefox 连接建立时进程身份已变化"
        );
        socket.call(
            "session.new",
            json!({"capabilities":{"alwaysMatch":{"browserName":"firefox",
            "unhandledPromptBehavior":{"default":"ignore"}}}}),
        )?;
        let (context, _) = socket.tab()?;
        socket.origin = cfg
            .fixture
            .clone()
            .unwrap_or_else(|| "https://x.com".into());
        socket.context = context.clone();
        socket.call(
            "session.subscribe",
            json!({"events":["network.responseStarted"],"contexts":[context]}),
        )?;
        Ok(Self {
            job,
            port,
            pid,
            hwnd,
            birth,
            profile,
            cfg,
            socket,
            context,
            requested_target: None,
            short_upload:None,
            metric_root: None,
            metric_tabs: std::collections::BTreeMap::new(),
            x_video_verified: None,
            last_relationship_nav: None,
            pending_metric_closes: std::collections::BTreeSet::new(),
            pending_targets: std::collections::BTreeMap::new(),
        })
    }

    fn check_window(&self) -> Result<()> {
        owned(&self.job, self.pid)?;
        ensure!(
            loopback_owner(self.port)? == self.pid
                && window(self.pid)? == self.hwnd
                && firefox_identity::inspect(self.pid, self.hwnd, &self.profile)?["born"]
                    == self.birth,
            "工作台原 Firefox 窗口身份已变化"
        );
        Ok(())
    }

    fn checked_tab(&mut self) -> Result<String> {
        self.check_window()?;
        if let Some(root) = &self.metric_root {
            let tree = self
                .socket
                .call("browsingContext.getTree", json!({"maxDepth":0}))?;
            let tabs = tree["contexts"].as_array().context("缺统计标签清单")?;
            let known: std::collections::BTreeSet<_> = self
                .metric_tabs
                .values()
                .map(|(context, _)| context.as_str())
                .chain(std::iter::once(root.as_str()))
                .collect();
            ensure!(
                tabs.len() == known.len()
                    && tabs
                        .iter()
                        .all(|row| row["context"].as_str().is_some_and(|id| known.contains(id))),
                "统计窗口包含未知或丢失的标签，未读取"
            );
            let found = tabs
                .iter()
                .find(|row| row["context"] == self.context)
                .context("统计标签身份丢失")?;
            return Ok(found["url"]
                .as_str()
                .context("统计标签地址不可核实")?
                .into());
        }
        let (context, url) = self.socket.tab()?;
        ensure!(context == self.context, "原标签已更换");
        Ok(url)
    }

    fn select_owned_tab(
        &mut self,
        lane: &str,
        origin: &str,
        target: &str,
        exact: bool,
    ) -> Result<bool> {
        if let Some((context, expected)) = self.metric_tabs.get(lane).cloned() {
            ensure!(!exact || expected == target, "原统计标签已绑定不同业务对象");
            self.select_context(context, origin);
            let actual = self.checked_tab()?;
            ensure!(
                !exact || actual == target,
                "原统计标签已经换页；不导航或新建重试"
            );
            return Ok(true);
        }
        let root = match &self.metric_root {
            Some(root) => root.clone(),
            None => {
                ensure!(self.checked_tab()? == "about:blank", "新统计窗口并非空白");
                self.context.clone()
            }
        };
        if self.metric_root.is_some() {
            self.checked_tab()?;
        }
        ensure!(
            self.metric_tabs.len() < 12,
            "工作台已有过多受管标签，请先交还已完成业务"
        );
        let context = if self.metric_tabs.is_empty() {
            root.clone()
        } else {
            self.socket.call(
                "browsingContext.create",
                json!({"type":"tab","referenceContext":root,"background":true}),
            )?["context"]
                .as_str()
                .context("缺统计标签身份")?
                .to_owned()
        };
        self.metric_root = Some(root);
        self.metric_tabs
            .insert(lane.into(), (context.clone(), target.into()));
        self.select_context(context, origin);
        ensure!(
            self.checked_tab()? == "about:blank",
            "新统计标签已有内容，未导航"
        );
        Ok(false)
    }

    fn select_context(&mut self, context: String, origin: &str) {
        if let Some(target) = self.requested_target.take() {
            self.pending_targets.insert(self.context.clone(), target);
        }
        self.context = context;
        self.requested_target = self.pending_targets.remove(&self.context);
        self.socket.context = self.context.clone();
        self.socket.origin = origin.into();
        self.socket
            .scoped_origins
            .insert(self.context.clone(), origin.into());
        self.socket.stop = self.socket.scoped_stops.get(&self.context).copied();
    }

    fn release_metric_tab(
        &mut self,
        lane: &str,
        window: &str,
        context: &str,
        origin: &str,
        url: &str,
        keep_window: bool,
    ) -> Result<Value> {
        ensure!(
            window == self.hwnd.to_string()
                && self
                    .metric_tabs
                    .get(lane)
                    .is_some_and(|(id, expected)| id == context && expected == url),
            "该窗口和标签已不属于本次统计"
        );
        self.select_context(context.to_owned(), origin);
        ensure!(self.checked_tab()? == url, "统计标签已换页，未关闭");
        ensure!(
            !self.pending_metric_closes.contains(context),
            "上次交还结果待核，未再次关闭"
        );
        let root = self.metric_root.clone().context("缺受管窗口根标签")?;
        let remaining = match root.as_str() == context {
            false => root,
            true => match self.metric_tabs.values().find(|(id, _)| id != context) {
                Some((id, _)) => id.clone(),
                None => {
                    ensure!(keep_window, "关闭该标签会关闭受管窗口");
                    let blank = self.socket.call(
                        "browsingContext.create",
                        json!({"type":"tab","background":true,"referenceContext":context}),
                    )?["context"]
                        .as_str()
                        .context("无法留下受管空标签")?
                        .to_owned();
                    let lane = "bilibili-release-placeholder";
                    self.metric_tabs
                        .insert(lane.into(), (blank.clone(), "about:blank".into()));
                    self.select_context(blank.clone(), origin);
                    ensure!(self.checked_tab()? == "about:blank", "保留标签不是空白页");
                    self.select_context(context.to_owned(), origin);
                    blank
                }
            },
        };
        self.pending_metric_closes.insert(context.to_owned());
        self.socket
            .call("browsingContext.close", json!({"context":context}))?;
        self.pending_metric_closes.remove(context);
        self.metric_tabs.remove(lane);
        self.metric_tabs.remove("bilibili-release-placeholder");
        self.pending_targets.remove(context);
        self.requested_target = None;
        self.socket.scoped_origins.remove(context);
        self.socket.scoped_stops.remove(context);
        self.socket.scoped_stop_details.remove(context);
        let remaining_origin = self
            .socket
            .scoped_origins
            .get(&remaining)
            .cloned()
            .unwrap_or_default();
        self.metric_root = Some(remaining.clone());
        self.select_context(remaining, &remaining_origin);
        self.checked_tab()?;
        Ok(
            json!({"status":"released","lane":lane,"window":window,"context":context,
            "remaining_managed_tabs":self.metric_tabs.len(),"window_preserved":true}),
        )
    }

    fn verify_metric_group(
        &mut self,
        origin: &str,
        tabs: std::collections::BTreeMap<String, String>,
        mismatch: Option<String>,
    ) -> Result<Value> {
        use std::collections::BTreeMap;
        ensure!(self.checked_tab()? == "about:blank", "共享验证窗口不为空");
        if let Some(ref lane) = mismatch {
            ensure!(tabs.contains_key(lane), "错误页面测试须选择本组平台");
        }
        let root = self.context.clone();
        let mut managed = BTreeMap::new();
        let mut proof = vec![];
        for (lane, url) in &tabs {
            let ctx = if managed.is_empty() {
                root.clone()
            } else {
                self.socket.call(
                    "browsingContext.create",
                    json!({"type":"tab","referenceContext":root,
                    "background":true}),
                )?["context"]
                    .as_str()
                    .context("未返回新标签身份")?
                    .into()
            };
            ensure!(
                !managed.values().any(|prior| prior == &ctx),
                "Firefox 返回重复标签身份"
            );
            self.check_window()?;
            managed.insert(lane.clone(), ctx.clone());
            self.socket.call(
                "browsingContext.navigate",
                json!({"context":ctx,"url":url,"wait":"complete"}),
            )?;
            proof.push(json!({"lane":lane,"context":ctx,"url":url,"initial_navigation":true}));
        }
        if let Some(ref lane) = mismatch {
            self.socket.call(
                "browsingContext.navigate",
                json!({"context":managed[lane],
                "url":format!("{origin}/wrong"),"wait":"complete"}),
            )?;
        }
        for _ in 0..2 {
            for (lane, url) in &tabs {
                self.check_window()?;
                let tree = self
                    .socket
                    .call("browsingContext.getTree", json!({"maxDepth":0}))?;
                let contexts = tree["contexts"]
                    .as_array()
                    .context("未返回共享窗口标签清单")?;
                ensure!(
                    contexts.len() == managed.len()
                        && contexts
                            .iter()
                            .all(|tab| managed.values().any(|id| tab["context"] == *id)),
                    "出现未知标签，未读取或操作"
                );
                let id = &managed[lane];
                let tab = contexts
                    .iter()
                    .find(|node| node["context"] == *id)
                    .context("原平台标签已丢失")?;
                if tab["url"] != *url {
                    proof.push(json!({"lane":lane,"context":id,"status":"wrong_page_blocked","input_actions":0}));
                    continue;
                }
                let expr=format!("JSON.stringify({{url:location.href,identity:document.querySelector('[data-metrics-lane]')?.getAttribute('data-metrics-lane')}})");
                let result = self.socket.call(
                    "script.evaluate",
                    json!({"expression":expr,"target":{"context":id,
                    "sandbox":"yangmao-group-read"},"awaitPromise":false,"resultOwnership":"none"}),
                )?;
                let verified: Value = serde_json::from_str(
                    result["result"]["value"]
                        .as_str()
                        .context("平台标签未返回只读身份")?,
                )?;
                ensure!(
                    verified["url"] == *url && verified["identity"] == *lane,
                    "样页平台标签身份不符"
                );
                proof.push(json!({"lane":lane,"context":id,"status":"reused","url":url,"navigation":false}));
            }
        }
        Ok(
            json!({"scope":"loopback_only","pid":self.pid,"window":self.hwnd.to_string(),
            "tabs":managed,"observations":proof,"platform_writes":0}),
        )
    }

    fn stamp(data: Value) -> Value {
        json!({"connected":true,"observed_at":chrono::Utc::now().to_rfc3339(),
            "scope":"visible_page_only","saved":null,"published":null,"page":data})
    }

    fn network_stop(&self) -> Option<Value> {
        self.socket.stop.map(|(status, stop)| {
            Self::stamp(json!({"type":"verification","stop":stop,
            "http_status":status,"network":self.socket.scoped_stop_details.get(&self.context),
            "missing":["draft_id","title","paragraphs","cover"]}))
        })
    }

    fn relationship_tab(
        &mut self,
        key: &str,
        origin: &str,
        target: &str,
    ) -> Result<(bool, String)> {
        // Only an already owned, exact previous page may be reused. A human
        // change of URL or a missing tab goes to reconciliation, not navigation.
        let old = self.metric_tabs.get(key).map(|(_, url)| url.clone());
        match old {
            Some(url) => {
                ensure!(
                    url == "about:blank"
                        || url.strip_prefix(origin).is_some_and(|s| s.starts_with('/')),
                    "关系标签原网址未核实"
                );
                self.select_owned_tab(key, origin, &url, true)?;
                Ok((true, url))
            }
            None => {
                self.select_owned_tab(key, origin, target, true)?;
                self.metric_tabs.get_mut(key).unwrap().1 = "about:blank".into();
                Ok((false, "about:blank".into()))
            }
        }
    }

    fn shared_growth(
        &mut self,
        db_path: &Path,
        policy: &crate::growth_policy::GrowthPolicy,
        plan: &crate::growth_observation::BatchRead,
    ) -> Result<Value> {
        let db = crate::connection(db_path)?;
        let check = || plan.guard(&db);
        if let Some(stop) = check()? {
            return Ok(stop);
        }
        let org = self
            .cfg
            .fixture
            .as_deref()
            .unwrap_or("https://x.com")
            .to_owned();
        let key = "relationship-x-follow";
        let (reused, current) = self.relationship_tab(key, &org, &format!("{org}/home"))?;
        let mut result = self.growth_observation(policy, &check, &current, plan)?;
        // The existing reader verifies the actual route on every page. A
        // stop or route mismatch does not grant ownership of an unknown page.
        if !matches!(
            result["status"].as_str(),
            Some(
                "wrong_page"
                    | "observer_error"
                    | "login"
                    | "challenge"
                    | "forbidden"
                    | "rate_limit"
                    | "account_mismatch"
            )
        ) {
            let seen = self.checked_tab()?;
            if seen == "about:blank" || seen.strip_prefix(&org).is_some_and(|p| p.starts_with('/'))
            {
                self.metric_tabs.get_mut(key).unwrap().1 = seen;
            }
        }
        result["managed_tab"] = json!({"lane":"x-follow","purpose":"growth_round","context":self.context,
            "window":self.hwnd.to_string(),"reused":reused});
        result["tab_opened"] = (!reused).into();
        Ok(result)
    }

    fn shared_relationship(&mut self, case: &crate::growth_observation::CaseRead) -> Result<Value> {
        let db = crate::connection(&case.db)?;
        let check = || crate::growth_observation::case_guard(&db, case);
        if let Some(stop) = check()? {
            return Ok(stop);
        }
        let origin = self
            .cfg
            .fixture
            .as_deref()
            .unwrap_or("https://x.com")
            .to_owned();
        let path = format!("/{}", case.target);
        let target = format!("{origin}{path}");
        let key = format!("relationship-{}", case.lane);
        let (reused, current) = self.relationship_tab(&key, &origin, &target)?;
        let mut count = 0;
        let mut value = if current == target {
            if let Some(stop) = check()? {
                stop
            } else {
                self.growth_wait(&origin, &path, "relationship", Some(&case.target))?
            }
        } else {
            let mut last = self.last_relationship_nav.take();
            let observed = self.growth_page(
                &origin,
                &path,
                "relationship",
                Some(&case.target),
                &mut last,
                &mut count,
                &check,
            );
            self.last_relationship_nav = last;
            observed?
        };
        if self.checked_tab()? == target {
            self.metric_tabs.get_mut(&key).unwrap().1 = target;
        }
        if value["status"] == "relationship" {
            if case
                .expected_uid
                .as_deref()
                .is_some_and(|u| value["uid"] != u)
            {
                value = json!({"status":"uid_mismatch","expected_uid":case.expected_uid,"observed_uid":value["uid"]});
            } else {
                value["status"] = "observed".into();
                value["uid_binding"] = if case.expected_uid.is_some() {
                    "matches_existing_evidence"
                } else {
                    "visible_identity_only"
                }
                .into();
            }
        }
        value["managed_tab"] = json!({"lane":case.lane,"purpose":"case_observation","context":self.context,
            "window":self.hwnd.to_string(),"reused":reused});
        value["tab_opened"] = (!reused).into();
        value["navigations"] = count.into();
        Ok(value)
    }

    fn growth_observation(
        &mut self,
        policy: &crate::growth_policy::GrowthPolicy,
        guard: &dyn Fn() -> Result<Option<Value>>,
        ready_url: &str,
        plan: &crate::growth_observation::BatchRead,
    ) -> Result<Value> {
        let origin = self
            .cfg
            .fixture
            .as_deref()
            .unwrap_or("https://x.com")
            .to_owned();
        ensure!(
            self.checked_tab()? == ready_url,
            "关注候选标签未匹配上次由程序读取的页面"
        );
        let mut navigations = 0;
        let mut gaps = vec![];
        let mut last_nav = self.last_relationship_nav.take();
        let hard_stop = |v: &Value| {
            matches!(
                v["status"].as_str(),
                Some(
                    "login"
                        | "challenge"
                        | "forbidden"
                        | "rate_limit"
                        | "account_stop"
                        | "profile_reserved"
                        | "account_mismatch"
                        | "wrong_page"
                        | "batch_interrupted"
                )
            )
        };
        let mut attempt=(||->Result<Value>{
            let home=self.growth_page(&origin,"/home","home",None,&mut last_nav,&mut navigations,guard)?;
            if home["status"]!="home" { return Ok(home); }
            let mut candidates=home["cards"].as_array().into_iter().flatten().filter(|r|
                policy.matches_topic(r["text"].as_str().unwrap_or_default())).peekable();
            if candidates.peek().is_none() { return Ok(json!({"status":"topic_unconfirmed"})); }
            let selected=candidates.find(|r|r["path"].as_str().is_some_and(|path|plan.unseen(path)));
            let Some(path)=selected.and_then(|r|r["path"].as_str()) else {
                return Ok(json!({"status":"no_new_visible_thread"}));
            };
            let (handle,id)=path.trim_start_matches('/').split_once("/status/").context("原帖身份不可读")?;
            ensure!(crate::relationship::target(&format!("https://x.com/{handle}")).is_some() &&
                (15..=20).contains(&id.len()) && id.bytes().all(|b|b.is_ascii_digit()),"原帖路径未通过校验");
            if let Some(stop)=guard()? { return Ok(stop); }
            plan.reserve_thread(path)?;
            let mut thread=self.growth_page(&origin,path,"thread",None,&mut last_nav,&mut navigations,guard)?;
            if thread["status"]=="latest_sort_unconfirmed" && thread["can_open"]==true {
                if let Some(stop)=guard()? { return Ok(stop); }
                thread=self.growth_read(&origin,path,"thread",None,Some("sort_menu"))?;
                if thread["status"]=="sort_menu_sent" {
                    thread::sleep(Duration::from_millis(250));
                    thread=self.growth_read(&origin,path,"thread",None,None)?;
                }
            }
            if thread["status"]=="latest_sort_unconfirmed" && thread["can_choose"]==true {
                thread::sleep(Duration::from_secs(1));
                if let Some(stop)=guard()? { return Ok(stop); }
                thread=self.growth_read(&origin,path,"thread",None,Some("sort_latest"))?;
                if thread["status"]=="sort_latest_sent" {
                    thread=self.growth_wait(&origin,path,"thread",None)?;
                }
            }
            if thread["status"]!="thread" { return Ok(thread); }
            if thread["context_unconfirmed"].as_u64().unwrap_or(0)>0 {
                gaps.push(json!({"reason":"reply_context_unconfirmed","count":thread["context_unconfirmed"]}));
            }
            let topic=thread["root"]["text"].as_str().context("原帖正文不可读")?;
            if !policy.matches_topic(topic) { return Ok(json!({"status":"topic_unconfirmed"})); }
            let mut replies=Vec::new();
            let mut profiles=serde_json::Map::new();
            let mut seen=std::collections::BTreeSet::new();
            let mut excludes=std::collections::BTreeSet::new();
            for row in thread["replies"].as_array().into_iter().flatten() {
                let Some(author)=row["handle"].as_str() else { continue; };
                let Some(reply_path)=row["path"].as_str() else { continue; };
                let reply=row["text"].as_str().unwrap_or_default();
                let verified=row["verified"]==true;
                replies.push(json!({"url":format!("https://x.com{reply_path}"),"text":reply,"verified":verified}));
                if !policy.eligible_reply(topic,author,verified,reply) || !seen.insert(author.to_owned()) { continue; }
                if plan.excluded(author) {
                    excludes.insert(author);
                    continue;
                }
                ensure!(crate::relationship::target(&format!("https://x.com/{author}")).as_deref()==Some(author),
                    "候选资料路径未通过校验");
                if profiles.len()>=3 {
                    gaps.push(json!({"target":author,"reason":"profile_observation_budget"}));
                    continue;
                }
                let target=format!("/{author}/with_replies");
                let sample=self.growth_page(&origin,&target,"profile",Some(author),&mut last_nav,&mut navigations,guard)?;
                if hard_stop(&sample) { return Ok(sample); }
                if sample["status"]=="profile" {
                    let rows=sample["rows"].as_array().context("作者活跃样本不可读")?;
                    profiles.insert(author.into(),json!({"state":"verified_follow_control","already_followed":false,
                        "uid":sample["uid"],"rows":rows.iter().take(policy.sample_limit).collect::<Vec<_>>()}));
                } else {
                    gaps.push(json!({"target":author,"reason":sample["status"]}));
                    profiles.insert(author.into(),json!({"state":sample["status"]}));
                }
            }
            Ok(json!({"status":"captured","capture":{"schema":"yangmao.growth.visible.v1","account":crate::relationship::ACCOUNT,
                "observed_at":chrono::Utc::now().to_rfc3339(),"thread":{"url":format!("https://x.com{path}"),"text":topic,"sort":"latest_confirmed"},
                "replies":replies,"profiles":profiles,"batch_skip":{"queue_items":excludes},"coverage":"bounded_visible_batch"}}))
        })().unwrap_or_else(|e:anyhow::Error|json!({"status":"observer_error","reason":e.to_string()}));
        attempt["navigations"] = navigations.into();
        attempt["gaps"] = json!(gaps);
        self.last_relationship_nav = last_nav;
        Ok(attempt)
    }

    fn growth_page(
        &mut self,
        origin: &str,
        path: &str,
        mode: &str,
        handle: Option<&str>,
        last: &mut Option<Instant>,
        navigations: &mut u32,
        guard: &dyn Fn() -> Result<Option<Value>>,
    ) -> Result<Value> {
        if let Some(at) = last {
            thread::sleep(Duration::from_secs(4).saturating_sub(at.elapsed()));
        }
        if let Some(stop) = guard()? {
            return Ok(stop);
        }
        self.checked_tab()?;
        if let Some(stop) = self.growth_network_stop() {
            return Ok(stop);
        }
        *last = Some(Instant::now());
        *navigations += 1;
        let nav = self.socket.call(
            "browsingContext.navigate",
            json!({"context":self.context,"url":format!("{origin}{path}"),"wait":"interactive"}),
        );
        if let Some(stop) = self.growth_network_stop() {
            return Ok(stop);
        }
        nav?;
        self.growth_wait(origin, path, mode, handle)
    }

    fn growth_network_stop(&self) -> Option<Value> {
        self.socket
            .stop
            .map(|(code, why)| json!({"status":why,"http_status":code,
                "network":self.socket.scoped_stop_details.get(&self.context)}))
    }

    fn growth_wait(
        &mut self,
        origin: &str,
        path: &str,
        mode: &str,
        handle: Option<&str>,
    ) -> Result<Value> {
        let began = Instant::now();
        loop {
            let v = self.growth_read(origin, path, mode, handle, None)?;
            let pending = matches!(
                v["status"].as_str(),
                Some(
                    "loading"
                        | "account_unconfirmed"
                        | "page_unconfirmed"
                        | "thread_unconfirmed"
                        | "latest_sort_unconfirmed"
                        | "profile_unconfirmed"
                        | "uid_unconfirmed"
                )
            ) && v["can_open"] != true
                && v["can_choose"] != true;
            if !pending || began.elapsed() >= Duration::from_secs(3) {
                return Ok(v);
            }
            thread::sleep(Duration::from_millis(350));
        }
    }

    fn growth_read(
        &mut self,
        origin: &str,
        path: &str,
        mode: &str,
        handle: Option<&str>,
        action: Option<&str>,
    ) -> Result<Value> {
        let actual = self.checked_tab()?;
        if let Some(stop) = self.growth_network_stop() {
            return Ok(stop);
        }
        if !actual
            .strip_prefix(origin)
            .is_some_and(|rest| rest.starts_with('/'))
        {
            return Ok(json!({"status":"wrong_page"}));
        }
        let options = json!({"origin":origin,"path":path,"mode":mode,"account":crate::relationship::ACCOUNT,"handle":handle,"action":action});
        let expression = format!(
            "({})({options})",
            include_str!("growth_observation_view.js").trim()
        );
        let read = self.socket.call(
            "script.evaluate",
            json!({"expression":expression,"target":{"context":self.context,
            "sandbox":"yangmao-growth-read"},"awaitPromise":false,"resultOwnership":"none"}),
        );
        if let Some(stop) = self.growth_network_stop() {
            return Ok(stop);
        }
        Ok(serde_json::from_str(
            read?["result"]["value"]
                .as_str()
                .context("候选页面缺观察回执")?,
        )?)
    }

    fn bili_analysis(&mut self, uid: &str, bvid: &str, url: &str, origin: &str) -> Result<Value> {
        let path = url.strip_prefix(origin).context("分析链接不属于创作中心")?;
        ensure!(
            path.starts_with("/platform/") && !path.contains(['\\', '\r', '\n']),
            "分析链接不是核准的创作中心路径"
        );
        let list = self.context.clone();
        if self.metric_root.is_none() {
            self.metric_root = Some(list.clone());
            self.metric_tabs.insert(
                BILI_LIST_LANE.into(),
                (
                    list.clone(),
                    format!("{origin}/platform/upload-manager/article"),
                ),
            );
        }
        let outcome = (|| {
            ensure!(
                !self.metric_tabs.contains_key(BILI_ANALYSIS_LANE),
                "上次数据分析标签尚待核对，未重复打开"
            );
            self.select_owned_tab(BILI_ANALYSIS_LANE, origin, url, true)?;
            self.socket.call(
                "session.subscribe",
                json!({"events":["network.responseStarted"],
                "contexts":[self.context]}),
            )?;
            let stop = |this: &Self| {
                this.network_stop().map(|v| {
                    json!({
                "status":v["page"]["stop"],"http_status":v["page"]["http_status"],"network":v["page"]["network"]})
                })
            };
            let navigation = self.socket.call(
                "browsingContext.navigate",
                json!({"context":self.context,"url":url,"wait":"interactive"}),
            );
            if let Some(blocked) = stop(self) {
                return Ok(blocked);
            }
            navigation?;
            let options = json!({"url":url,"fixture":self.cfg.fixture.is_some(),"uid":uid,
                "background":true,"bvid":bvid,"surface":"analysis"});
            let expression = format!(
                "({})({options})",
                include_str!("bilibili_metrics_view.js").trim()
            );
            let start = Instant::now();
            loop {
                let current = self.checked_tab()?;
                if let Some(blocked) = stop(self) {
                    return Ok(blocked);
                }
                if current != url {
                    return Ok(
                        json!({"status":if current.starts_with("https://passport.bilibili.com/") {
                        "login_required"
                    } else { "analysis_route_unconfirmed" }}),
                    );
                }
                let read = self.socket.call(
                    "script.evaluate",
                    json!({"expression":expression,
                    "target":{"context":self.context,"sandbox":"yangmao-bilibili-metrics"},
                    "awaitPromise":false,"resultOwnership":"none"}),
                );
                if let Some(blocked) = stop(self) {
                    return Ok(blocked);
                }
                let mut value: Value = serde_json::from_str(
                    read?["result"]["value"]
                        .as_str()
                        .context("分析页无可核观察")?,
                )?;
                if self.checked_tab()? != url {
                    return Ok(json!({"status":"analysis_route_unconfirmed"}));
                }
                if let Some(blocked) = stop(self) {
                    return Ok(blocked);
                }
                if !matches!(
                    value["status"].as_str(),
                    Some(
                        "account_unconfirmed"
                            | "page_unconfirmed"
                            | "analysis_work_unconfirmed"
                            | "analysis_metrics_unconfirmed"
                    )
                ) || start.elapsed() >= Duration::from_secs(3)
                {
                    value["observed_at"] = chrono::Utc::now().to_rfc3339().into();
                    return Ok(value);
                }
                thread::sleep(Duration::from_millis(400));
            }
        })();
        let mut value = outcome.unwrap_or_else(
            |e: anyhow::Error| json!({"status":"analysis_observer_error","reason":e.to_string()}),
        );
        if !matches!(
            value["status"].as_str(),
            Some(
                "forbidden"
                    | "rate_limit"
                    | "login"
                    | "login_required"
                    | "verification_required"
                    | "analysis_observer_error"
                    | "analysis_route_unconfirmed"
            )
        ) {
            if let Some((context, _)) = self.metric_tabs.get(BILI_ANALYSIS_LANE).cloned() {
                if self
                    .release_metric_tab(
                        BILI_ANALYSIS_LANE,
                        &self.hwnd.to_string(),
                        &context,
                        origin,
                        url,
                        false,
                    )
                    .is_err()
                {
                    value["tab_disposition"] = "close_unconfirmed".into();
                }
            }
        }
        self.select_context(list, origin);
        value["backend_url"] = url.into();
        Ok(value)
    }

    fn x_video_target(&self, post: &str) -> Result<(String, String)> {
        let id = post
            .strip_prefix("https://x.com/example_workbench_account/status/")
            .filter(|id| (15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()))
            .context("无法确认固定作者的原帖 ID")?;
        let origin = self
            .cfg
            .fixture
            .as_deref()
            .unwrap_or("https://x.com")
            .to_owned();
        Ok((
            origin.clone(),
            format!("{origin}/example_workbench_account/status/{id}/analytics"),
        ))
    }

    fn creator_metrics(&mut self, db:&Path, request:&crate::video_creator::Read)->Result<Value> {
        if let Some(hold)=request.stop(db)? {return Ok(hold);}
        let platform=request.platform;
        let origin=self.cfg.fixture.as_deref().unwrap_or(platform.origin()).to_owned();
        let lane=platform.lane();
        let list=platform.list(&origin,&request.account);
        let (reused,current)=self.relationship_tab(lane,&origin,&list)?;
        let start=Instant::now();
        let mut dispatched=0;
        let mut url=list;
        let mut stage="list";
        let mut previous=current;
        let mut result=loop {
            if let Some(value)=self.network_stop() {
                break json!({"status":value["page"]["stop"],"http_status":value["page"]["http_status"]});
            }
            if let Some(hold)=request.stop(db)? {break hold;}
            ensure!(self.checked_tab()?==previous,"统计标签在读取前已被换页，未导航");
            dispatched+=1;
            let navigate=self.socket.call("browsingContext.navigate",
                json!({"context":self.context,"url":url,"wait":"interactive"}));
            if let Some(value)=self.network_stop() {
                break json!({"status":value["page"]["stop"],"http_status":value["page"]["http_status"]});
            }
            navigate?;
            let stage_start=Instant::now();
            let options=json!({"platform":platform.id(),"account":request.account,"workId":request.work_id,
                "origin":origin,"expected":url,"stage":stage,"fixture":self.cfg.fixture.is_some()});
            let expression=format!("({})({options})",include_str!("creator_metrics_view.js").trim());
            let view=loop {
                let actual=self.checked_tab()?;
                if let Some(value)=self.network_stop() {
                    break json!({"status":value["page"]["stop"],"http_status":value["page"]["http_status"]});
                }
                if actual!=url {
                    let login = actual.starts_with("https://accounts.google.com/")
                        || actual.strip_prefix(&origin).is_some_and(|p| p.starts_with("/login")
                            || p.starts_with("/platform/login") || p.starts_with("/platform/scan"));
                    break json!({"status":if login {"login_required"}else{"route_unconfirmed"}});
                }
                let state=self.socket.call("script.evaluate",json!({"expression":expression,
                    "target":{"context":self.context,"sandbox":"yangmao-creator-metrics"},
                    "awaitPromise":false,"resultOwnership":"none"}))?;
                if let Some(value)=self.network_stop() {
                    break json!({"status":value["page"]["stop"],"http_status":value["page"]["http_status"]});
                }
                let view:Value=serde_json::from_str(state["result"]["value"].as_str().context("创作后台没有可见回执")?)?;
                if !matches!(view["status"].as_str(),Some("loading"|"account_identity_unconfirmed"|
                    "backend_unconfirmed"|"work_identity_unconfirmed"|"analytics_entry_unconfirmed"|
                    "metric_period_unconfirmed"|"metrics_unconfirmed"))
                    || stage_start.elapsed()>=Duration::from_secs(5) {
                    break view;
                }
                thread::sleep(Duration::from_millis(300));
            };
            if self.checked_tab()?==url {
                self.metric_tabs.get_mut(lane).context("缺统计标签绑定")?.1=url.clone();
            }
            if platform!=crate::video_creator::Platform::Youtube || start.elapsed()>Duration::from_secs(42) {
                break view;
            }
            let step=match (stage,view["status"].as_str()) {
                ("list",Some("list_verified"))|("editor",Some("editor_verified")) => {
                    if let Some(href)=view["analytics"].as_str() {
                        let prefix=format!("/video/{}/analytics",request.work_id);
                        let tail=href.strip_prefix(&prefix).context("统计入口不是本作品")?;
                        ensure!(matches!(tail,""|"/tab-overview"|"/tab-overview/period-default"|"/tab-reach"|
                            "/tab-reach/period-default"|"/tab-audience"|"/tab-audience/period-default"),
                            "统计入口不在原作品许可路径");
                        Some(("analytics",href.to_owned()))
                    } else if stage=="list" {
                        Some(("editor",format!("/video/{}/edit",request.work_id)))
                    } else {None}
                }
                _ => None,
            };
            let Some((new_stage,href))=step else {break view;};
            previous=url;
            url=format!("{origin}{href}");
            stage=new_stage;
            thread::sleep(Duration::from_secs(2));
        };
        result["navigation_sent"]=(dispatched>0).into();
        result["navigations"]=dispatched.into();
        result["managed_tab"]=json!({"lane":lane,"context":self.context,
            "window":self.hwnd.to_string(),"reused":reused});
        Ok(result)
    }

    fn x_video_metrics(
        &mut self,
        db: &Path,
        post: &str,
        published: &str,
        reused: bool,
    ) -> Result<Value> {
        if let Some(hold) = crate::video_x::hold(db)? {
            return Ok(hold);
        }
        let (origin, url) = self.x_video_target(post)?;
        let id = post.rsplit('/').next().unwrap();
        let options = json!({"url":url,"post":format!("{origin}/example_workbench_account/status/{id}"),
            "account":"@example_workbench_account","work_id":id,"published_at":published});
        let expression = format!(
            "({})({options})",
            include_str!("x_video_metrics_view.js").trim()
        );
        let stop = |value: Value| json!({"status":value["page"]["stop"],"http_status":value["page"]["http_status"],
            "network":value["page"]["network"]});
        let read = |s: &mut Self| -> Result<Value> {
            let trace = s.socket.call(
                "script.evaluate",
                json!({"expression":expression,
                "target":{"context":s.context,"sandbox":"yangmao-x-video-metrics"},
                "awaitPromise":false,"resultOwnership":"none"}),
            )?;
            if let Some(value) = s.network_stop() {
                return Ok(stop(value));
            }
            ensure!(s.checked_tab()? == url, "X 统计标签已改页，未采样");
            if let Some(value) = s.network_stop() {
                return Ok(stop(value));
            }
            Ok(serde_json::from_str(
                trace["result"]["value"]
                    .as_str()
                    .context("X 指标没有可见回执")?,
            )?)
        };
        let old = self.checked_tab()?;
        self.socket.origin = origin.clone();
        if let Some(value) = self.network_stop() {
            return Ok(stop(value));
        }
        ensure!(
            (reused && old == url) || (!reused && old == "about:blank"),
            "X 统计标签归属未确认"
        );
        if reused {
            let before = read(self)?;
            if !matches!(
                before["status"].as_str(),
                Some("observed" | "metrics_unconfirmed")
            ) {
                return Ok(before);
            }
        }
        if let Some(hold) = crate::video_x::hold(db)? {
            return Ok(hold);
        }
        let navigate = self.socket.call(
            "browsingContext.navigate",
            json!({"context":self.context,"url":url,"wait":"interactive"}),
        );
        if let Some(value) = self.network_stop() {
            return Ok(stop(value));
        }
        navigate?;
        let start = Instant::now();
        loop {
            let current = self.checked_tab()?;
            if let Some(value) = self.network_stop() {
                return Ok(stop(value));
            }
            if current != url {
                let auth = current
                    .strip_prefix(&origin)
                    .is_some_and(|p| p.starts_with("/i/flow/login") || p == "/login");
                let challenge = current
                    .strip_prefix(&origin)
                    .is_some_and(|p| p.starts_with("/account/access"));
                return Ok(
                    json!({"status":if auth{"login_required"}else if challenge{"verification_required"}else{"analytics_route_unconfirmed"}}),
                );
            }
            let mut value = read(self)?;
            if matches!(
                value["status"].as_str(),
                Some(
                    "observed"
                        | "account_mismatch"
                        | "login_required"
                        | "verification_required"
                        | "rate_limit"
                        | "forbidden"
                )
            ) || start.elapsed() >= Duration::from_secs(3)
            {
                value["observed_at"] = chrono::Utc::now().to_rfc3339().into();
                return Ok(value);
            }
            thread::sleep(Duration::from_millis(220));
        }
    }

    fn bili_creator(
        &mut self,
        uid: &str,
        bvid: Option<&str>,
        allow_menu: bool,
        fresh: bool,
    ) -> Result<Value> {
        let origin = self.cfg.fixture.as_deref().unwrap_or(BILI_CREATOR_ORIGIN);
        let url = format!("{origin}/platform/upload-manager/article");
        let origin = origin.to_owned();
        let current = self.checked_tab()?;
        ensure!(
            current == "about:blank" || self.metric_root.is_some() && current == url,
            "只允许已绑定的创作中心，或工作台新开的明确空标签"
        );
        self.socket.origin = origin.clone();
        let stop = |value: Value| json!({"status":value["page"]["stop"],"http_status":value["page"]["http_status"]});
        if let Some(observed) = self.network_stop() {
            return Ok(stop(observed));
        }
        if fresh {
            let options =
                json!({"url":url,"fixture":self.cfg.fixture.is_some(),"uid":uid,"background":true});
            let expression = format!(
                "({})({options})",
                include_str!("bilibili_metrics_view.js").trim()
            );
            let read = self.socket.call(
                "script.evaluate",
                json!({"expression":expression,
                "target":{"context":self.context,"sandbox":"yangmao-bilibili-metrics"},
                "awaitPromise":false,"resultOwnership":"none"}),
            )?;
            let still_bound = self.checked_tab()? == url;
            if let Some(observed) = self.network_stop() {
                return Ok(stop(observed));
            }
            ensure!(still_bound, "原统计标签改页，未刷新");
            let state: Value = serde_json::from_str(
                read["result"]["value"]
                    .as_str()
                    .context("不能核实刷新前的账号")?,
            )?;
            if state["status"] != "identity_verified" {
                return Ok(
                    json!({"status":state["status"],"diagnostic":state["diagnostic"],"refresh":"not_sent"}),
                );
            }
            let outcome = self.socket.call(
                "browsingContext.navigate",
                json!({"context":self.context,"url":url,"wait":"interactive"}),
            );
            if let Some(observed) = self.network_stop() {
                return Ok(stop(observed));
            }
            outcome?;
        } else if current == "about:blank" {
            let outcome = self.socket.call(
                "browsingContext.navigate",
                json!({"context":self.context,"url":url,"wait":"interactive"}),
            );
            if let Some(observed) = self.network_stop() {
                return Ok(stop(observed));
            }
            outcome?;
        }
        let options = json!({"url":url,"fixture":self.cfg.fixture.is_some(),"uid":uid,"bvid":bvid,
            "background":self.metric_root.is_some()});
        let expression = format!(
            "({})({options})",
            include_str!("bilibili_metrics_view.js").trim()
        );
        let start = Instant::now();
        let mut menu_action = "not_dispatched";
        loop {
            let current = self.checked_tab()?;
            if let Some(observed) = self.network_stop() {
                return Ok(stop(observed));
            }
            if current != url {
                return Ok(
                    json!({"status":if current.starts_with("https://passport.bilibili.com/") {
                    "login_required"
                } else {"backend_route_unconfirmed"}}),
                );
            }
            let read = self.socket.call(
                "script.evaluate",
                json!({"expression":expression,
                "target":{"context":self.context,"sandbox":"yangmao-bilibili-metrics"},
                "awaitPromise":false,"resultOwnership":"none"}),
            )?;
            let after = self.checked_tab()?;
            if let Some(observed) = self.network_stop() {
                return Ok(stop(observed));
            }
            if after != url {
                return Ok(json!({"status":"backend_route_unconfirmed"}));
            }
            let mut value: Value = serde_json::from_str(
                read["result"]["value"]
                    .as_str()
                    .context("后台页面无可核观察")?,
            )?;
            let hover_avatar = value["may_hover_avatar"] == true;
            if (hover_avatar || allow_menu && value["may_open_menu"] == true)
                && menu_action == "not_dispatched"
                && start.elapsed() >= Duration::from_millis(800)
                && value["status"] == "account_unconfirmed"
            {
                let mut action = options.clone();
                action["action"] = (if hover_avatar {
                    "avatar_hover_once"
                } else {
                    "account_menu_once"
                })
                .into();
                let expr = format!(
                    "({})({action})",
                    include_str!("bilibili_metrics_view.js").trim()
                );
                let click=self.socket.call("script.evaluate",json!({"expression":expr,
                    "target":{"context":self.context},"awaitPromise":false,"resultOwnership":"none"}));
                if let Some(observed) = self.network_stop() {
                    return Ok(stop(observed));
                }
                menu_action = match click.ok().and_then(|reply| {
                    reply["result"]["value"]
                        .as_str()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                }) {
                    Some(answer) if answer["menu_action"] == "dispatched" => {
                        if hover_avatar {
                            "hover_dispatched"
                        } else {
                            "dispatched"
                        }
                    }
                    Some(answer) if answer["menu_action"] == "not_dispatched" => {
                        "control_changed_no_dispatch"
                    }
                    _ => "outcome_unknown",
                };
                if menu_action == "outcome_unknown" {
                    value["menu_attempt"] = menu_action.into();
                    return Ok(value);
                }
                thread::sleep(Duration::from_millis(250));
                continue;
            }
            if !matches!(
                value["status"].as_str(),
                Some(
                    "page_unconfirmed"
                        | "account_unconfirmed"
                        | "work_unconfirmed"
                        | "metric_unconfirmed"
                )
            ) || start.elapsed() >= Duration::from_secs(4)
            {
                if bvid.is_some()
                    && value["uid"] == uid
                    && value["analysis_entry"]["status"] != "identified"
                    && matches!(
                        value["status"].as_str(),
                        Some("work_unconfirmed" | "metric_unconfirmed")
                    )
                {
                    let mut archives = options.clone();
                    archives["action"] = "archives_once".into();
                    let expr = format!(
                        "({})({archives})",
                        include_str!("bilibili_metrics_view.js").trim()
                    );
                    let lookup=self.socket.call("script.evaluate",json!({"expression":expr,"awaitPromise":true,
                        "target":{"context":self.context,"sandbox":"yangmao-bilibili-metrics"},"resultOwnership":"none"}));
                    if let Some(observed) = self.network_stop() {
                        return Ok(stop(observed));
                    }
                    if self.checked_tab()? != url {
                        return Ok(json!({"status":"backend_route_unconfirmed"}));
                    }
                    if let Some(observed) = self.network_stop() {
                        return Ok(stop(observed));
                    }
                    if let Some(archive) = lookup.ok().and_then(|r| {
                        r["result"]["value"]
                            .as_str()
                            .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    }) {
                        if matches!(
                            archive["status"].as_str(),
                            Some("forbidden" | "rate_limit" | "login" | "login_required")
                        ) {
                            return Ok(archive);
                        }
                        value["archive_lookup"] = archive;
                    }
                }
                value["backend_url"] = url.into();
                value["observed_at"] = chrono::Utc::now().to_rfc3339().into();
                if fresh {
                    value["refresh"] = "completed".into();
                }
                if let Some(id) = bvid {
                    let entry = value["analysis_entry"].clone();
                    value["analysis"] = if entry["status"] == "identified" && value["uid"] == uid {
                        self.bili_analysis(
                            uid,
                            id,
                            entry["url"].as_str().context("缺已核分析入口")?,
                            &origin,
                        )
                        .unwrap_or_else(
                            |e| json!({"status":"analysis_observer_error","reason":e.to_string()}),
                        )
                    } else if !entry.is_null() {
                        entry
                    } else {
                        json!({"status":"analysis_not_attempted","reason":value["status"]})
                    };
                }
                value["menu_attempt"] =
                    if menu_action == "not_dispatched" && !allow_menu && !hover_avatar {
                        "not_authorized"
                    } else {
                        menu_action
                    }
                    .into();
                return Ok(value);
            }
            thread::sleep(Duration::from_millis(400));
        }
    }

    fn perform(&mut self, action: DraftCommand, object: &str) -> Result<Value> {
        if matches!(action, DraftCommand::ResumeGuard) {
            self.socket.stop = None;
            self.socket.scoped_stops.remove(&self.context);
            self.socket.scoped_stop_details.remove(&self.context);
            self.requested_target = None;
            return Ok(Value::Null);
        }
        let url = self.checked_tab()?;
        if let Some(stop) = self.network_stop() {
            return Ok(stop);
        }
        match &action {
            DraftCommand::ShortOpen => return self.short_post(object, &url, "open", &Value::Null),
            DraftCommand::ShortObserve { pack } => {
                return self.short_post(object, &url, "verify", pack)
            }
            DraftCommand::ShortFill { pack } => return self.short_post(object, &url, "text", pack),
            DraftCommand::ShortMedia { pack } => {
                return self.short_post(object, &url, "media", pack)
            }
            _ => {}
        }
        if let DraftCommand::Public { pack } = &action {
            return self.snapshot(object, &url, false, Some(("public", pack)));
        }
        if let DraftCommand::FixtureSubmit { pack, dispatch } = &action {
            if self.cfg.fixture.is_none() {
                ensure!(self.socket.origin=="https://x.com" && url==object && object==self.cfg.short_home()
                    && pack["dispatch_channel"]=="x","真实投递必须绑定原短帖编辑器");
                let mut input=pack.clone();
                if let Some((id,src))=&self.short_upload {
                    if input["media"]["id"].as_str()==Some(id) {input["bound_preview_src"]=src.as_str().into();}
                }
                return self.snapshot(object,&url,false,Some((if *dispatch{"live_short_submit"}else{"live_short_check"},&input)));
            }
            ensure!(
                self.cfg.fixture.is_some()
                    && url == object
                    && ((pack["dispatch_channel"] == "x" && object == self.cfg.short_home())
                        || (pack["dispatch_channel"] == "x_article"
                            && object != self.cfg.home()
                            && self.cfg.valid_object(object))),
                "自动提交仅允许指定环回编辑器"
            );
            return self.snapshot(
                object,
                &url,
                false,
                Some((
                    if *dispatch {
                        "fixture_submit"
                    } else {
                        "fixture_check"
                    },
                    pack,
                )),
            );
        }
        if let DraftCommand::FixtureReceipt { pack } = &action {
            if self.cfg.fixture.is_none(){
                ensure!(pack["dispatch_channel"]=="x"&&object==self.cfg.short_home(),"原单不属于短帖");
                return self.live_short_receipt(object,pack);
            }
            return self.fixture_receipt(object, pack);
        }
        let probe = match &action {
            DraftCommand::Open {
                title: Some(title),
                first,
            }
            | DraftCommand::ObserveMatch { title, first } => {
                Some(json!({"title":title,"first":first}))
            }
            DraftCommand::OpenMatch { pack } => Some(json!({"title":pack["title"]})),
            _ => None,
        };
        let inspect = probe.as_ref().map(|input| ("find_match", input));
        let before = self.snapshot(object, &url, false, inspect)?;
        if before["page"]["stop"].is_string() {
            return Ok(before);
        }
        match action {
            DraftCommand::Observe | DraftCommand::ObserveMatch { .. } => Ok(before),
            DraftCommand::PlanCreate { request } => {
                if object != self.cfg.home() || url != object {
                    return Ok(before);
                }
                self.snapshot(object, &url, false, Some(("plan_create", &request)))
            }
            DraftCommand::Open { .. } => {
                ensure!(
                    self.cfg.valid_object(object),
                    "本单没有受支持的 Articles 地址"
                );
                if url == object {
                    return Ok(before);
                }
                if url != "about:blank"
                    && !(before["page"]["type"] == "home"
                        && before["page"]["safe_to_leave"] == true)
                    && !(url == self.cfg.home()
                        && object != url
                        && before["page"]["type"] == "drafts_home")
                    && !(url.strip_suffix("/preview") == Some(object)
                        && self.requested_target.as_deref() == Some(&url))
                {
                    let mut result = before;
                    result["navigation"] = "current_page_preserved".into();
                    return Ok(result);
                }
                ensure!(
                    self.requested_target.as_deref() != Some(object),
                    "原导航结果待核，不重复发请求"
                );
                self.requested_target = Some(object.into());
                let navigated = self.socket.call(
                    "browsingContext.navigate",
                    json!({"context":self.context,"url":object,"wait":"interactive"}),
                );
                if let Some(stop) = self.network_stop() {
                    return Ok(stop);
                }
                navigated?;
                let mut current = self.checked_tab()?;
                let mut result = self.snapshot(object, &current, false, inspect)?;
                let wait = Instant::now();
                while (matches!(
                    result["page"]["type"].as_str(),
                    Some("unknown" | "articles_home_unconfirmed")
                ) || result["page"]["draft_match"]["state"] == "loading")
                    && current == object
                    && wait.elapsed() < Duration::from_secs(3)
                {
                    thread::sleep(Duration::from_millis(250));
                    current = self.checked_tab()?;
                    result = self.snapshot(object, &current, false, inspect)?;
                }
                result["navigation"] = if current == object {
                    "arrived"
                } else {
                    "redirect_or_blocked"
                }
                .into();
                Ok(result)
            }
            DraftCommand::Create { request } => self.create(object, &url, before, &request),
            DraftCommand::ReconcileCreate { prior_ids } => {
                self.reconcile_create(object, &prior_ids, before, Duration::from_secs(3))
            }
            DraftCommand::OpenMatch { pack } => self.open_match(object, &url, before, &pack),
            DraftCommand::Layout { pack } => self.layout(object, &url, &pack, "initial"),
            DraftCommand::ResumeLayout { pack } => self.layout(object, &url, &pack, "resume"),
            DraftCommand::ApplyCover { pack } => self.layout(object, &url, &pack, "cover"),
            DraftCommand::ApplyInline { pack } => self.inline_article(object, &url, &pack),
            DraftCommand::CheckLayout { pack } => self.layout(object, &url, &pack, "verify"),
            DraftCommand::PreviewLayout { pack } => self.preview_article(object, &url, &pack),
            DraftCommand::Public { .. }
            | DraftCommand::FixtureSubmit { .. }
            | DraftCommand::FixtureReceipt { .. }
            | DraftCommand::ResumeGuard
            | DraftCommand::ShortOpen
            | DraftCommand::ShortObserve { .. }
            | DraftCommand::ShortFill { .. }
            | DraftCommand::ShortMedia { .. } => unreachable!(),
        }
    }

    fn open_match(
        &mut self,
        object: &str,
        url: &str,
        mut observed: Value,
        pack: &Value,
    ) -> Result<Value> {
        let Some(target) = observed["page"]["draft_match"]["object"]
            .as_str()
            .filter(|target| {
                object == self.cfg.home()
                    && url == object
                    && *target != object
                    && self.cfg.valid_object(target)
                    && observed["page"]["platform_account"] == "@example_workbench_account"
            })
            .map(str::to_owned)
        else {
            observed["matching_draft"] = "not_opened".into();
            return Ok(observed);
        };
        ensure!(
            self.requested_target.as_deref() != Some(&target),
            "匹配草稿原导航已发出，需要先核对"
        );
        self.requested_target = Some(target.clone());
        let reply = self.socket.call(
            "browsingContext.navigate",
            json!({"context":self.context,"url":target,"wait":"interactive"}),
        );
        if let Some(stop) = self.network_stop() {
            return Ok(stop);
        }
        reply?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) {
            let actual = self.checked_tab()?;
            let mut candidate =
                self.snapshot(&target, &actual, false, Some(("verify_match", pack)))?;
            if candidate["page"]["stop"].is_string() {
                return Ok(candidate);
            }
            if actual == target
                && candidate["page"]["matched_package"] == true
                && candidate["page"]["author_matched"] == true
            {
                candidate["matching_draft"] = "verified_existing".into();
                candidate["verified_object"] = target.into();
                return Ok(candidate);
            }
            thread::sleep(Duration::from_millis(250));
        }
        observed["matching_draft"] = "opened_unconfirmed".into();
        Ok(observed)
    }

    fn native_keys(&mut self, input: &Value) -> Result<()> {
        const ENTER: char = '\u{e007}';
        const SHIFT: char = '\u{e008}';
        let text = input["text"].as_str().context("本单缺少已核准的输入片段")?;
        let literal = input["literal"].as_str().unwrap_or_default();
        ensure!(
            text.chars().count() <= 96
                && literal.chars().count() <= 32
                && text
                    .chars()
                    .chain(literal.chars())
                    .all(|c| (!c.is_control() || c == '\n')
                        && !('\u{e000}'..='\u{f8ff}').contains(&c)),
            "本段含未知按键，不写入"
        );
        let down = |c: char| json!({"type":"keyDown","value":c.to_string()});
        let up = |c: char| json!({"type":"keyUp","value":c.to_string()});
        let mut actions = Vec::new();
        let press = |actions: &mut Vec<Value>, c| {
            actions.push(down(c));
            actions.push(up(c));
        };
        if input["separator"] == true {
            press(&mut actions, ENTER);
            actions.push(json!({"type":"pause","duration":100}));
        }
        if !literal.is_empty() {
            press(&mut actions, ' ');
            press(&mut actions, '\u{e012}');
            for c in literal.chars() {
                press(&mut actions, c);
            }
            press(&mut actions, '\u{e014}');
        }
        for c in text.chars() {
            if c == '\n' {
                actions.push(down(SHIFT));
                press(&mut actions, ENTER);
                actions.push(up(SHIFT));
            } else {
                press(&mut actions, c);
            }
            actions.push(json!({"type":"pause","duration":22}));
        }
        ensure!(!actions.is_empty(), "没有需要续填的文字");
        self.socket.call(
            "input.performActions",
            json!({"context":self.context,
            "actions":[{"type":"key","id":"article-keyboard","actions":actions}]}),
        )?;
        Ok(())
    }

    fn short_post(&mut self, object: &str, url: &str, mode: &str, pack: &Value) -> Result<Value> {
        ensure!(
            object == self.cfg.short_home(),
            "短帖只允许本单专窗的发帖编辑器"
        );
        let mut summary = pack.clone();
        if let Some(media) = summary.get_mut("media").and_then(Value::as_object_mut) {
            media.remove("data");
        }
        if url != object {
            let before = self.snapshot(object, url, false, None)?;
            if before["page"]["stop"].is_string()
                || mode != "open"
                || !(url == "about:blank"
                    || (before["page"]["type"] == "home"
                        && before["page"]["safe_to_leave"] == true))
            {
                return Ok(before);
            }
            ensure!(
                self.requested_target.as_deref() != Some(object),
                "本单编辑器原导航待核，不重复打开"
            );
            self.requested_target = Some(object.to_owned());
            let reply = self.socket.call(
                "browsingContext.navigate",
                json!({"context":self.context,"url":object,"wait":"interactive"}),
            );
            if let Some(stop) = self.network_stop() {
                return Ok(stop);
            }
            reply?;
        }
        let observe = |session: &mut Self, action: &str| -> Result<Value> {
            let current = session.checked_tab()?;
            session.snapshot(object, &current, false, Some((action, &summary)))
        };
        let mut state = observe(self, "short_observe")?;
        if state["page"]["stop"].is_string() || state["page"]["type"] != "short_composer" {
            return Ok(state);
        }
        if mode == "text" && state["page"]["short_status"] == "matching_prefix" {
            let planned = observe(self, "short_text")?;
            if planned["page"]["stop"].is_string() {
                return Ok(planned);
            }
            if planned["page"]["short_status"] != "ready" {
                return Ok(state);
            }
            if self.checked_tab()? != object
                || planned["page"]["body_length"] != state["page"]["body_length"]
            {
                state["short_prefill"] = "continuity_unconfirmed".into();
                return Ok(state);
            }
            if let Some(stop) = self.network_stop() {
                return Ok(stop);
            }
            if self.native_keys(&planned["page"]["native_input"]).is_err() {
                if let Some(stop) = self.network_stop() {
                    return Ok(stop);
                }
                state["short_prefill"] = "outcome_unknown".into();
                return Ok(state);
            }
            let after = observe(self, "short_observe")?;
            if after["page"]["stop"].is_string() {
                return Ok(after);
            }
            if after["page"]["short_status"] == "matching_prefix"
                && after["page"]["body_length"].as_u64() > state["page"]["body_length"].as_u64()
            {
                state = after;
                state["short_prefill"] = "continue_text".into();
                return Ok(state);
            }
            state = after;
        } else if mode == "media" {
            state["short_media"] = "not_dispatched".into();
            if state["page"]["short_status"] != "body_matches"
                || state["page"]["media_present"] == true
            {
                return Ok(state);
            }
            let options = json!({"url":object,"short_editor":true,"fixture":self.cfg.fixture.is_some(),
                "edit_action":"short_media_field","pack":summary});
            let field=self.socket.call("script.evaluate",json!({
                "expression":format!("({})({options})",include_str!("firefox_draft_view.js").trim()),
                "target":{"context":self.context},"awaitPromise":false,"resultOwnership":"none"}))?;
            if let Some(stop) = self.network_stop() {
                return Ok(stop);
            }
            let Some(shared) = field["result"]["sharedId"]
                .as_str()
                .filter(|_| field["result"]["type"] == "node")
            else {
                return Ok(state);
            };
            let path = self.stage_browser_media(&pack["media"])?;
            let reply = self.socket.call(
                "input.setFiles",
                json!({"context":self.context,
                "element":{"sharedId":shared},"files":[path]}),
            );
            let after = (|| -> Result<Value> {
                if let Some(stop) = self.network_stop() {
                    return Ok(stop);
                }
                reply?;
                for _ in 0..8 {
                    thread::sleep(Duration::from_millis(265));
                    state = observe(self, "short_observe")?;
                    if state["page"]["stop"].is_string() || state["page"]["media_visible"] == true {
                        break;
                    }
                }
                state["short_media"] = "dispatched".into();
                if let (Some(id),Some(src))=(pack["media"]["id"].as_str(),state["page"]["media_src"].as_str()){
                    if state["page"]["media_visible"]==true{self.short_upload=Some((id.to_owned(),src.to_owned()));}
                }
                Ok(state)
            })();
            let _ = std::fs::remove_file(path);
            state = after?;
        }
        if state["page"]["short_status"] == "body_matches" {
            state["short_prefill"] =
                if summary["media"].is_null() && state["page"]["media_present"] != true {
                    "body_verified"
                } else if state["page"]["media_visible"] == true {
                    "body_and_one_image_visible"
                } else if mode == "media" && state["short_media"] == "dispatched" {
                    "image_result_unknown"
                } else {
                    "body_verified_image_pending"
                }
                .into();
        }
        Ok(state)
    }

    fn layout(&mut self, object: &str, url: &str, pack: &Value, mode: &str) -> Result<Value> {
        let write = mode != "verify";
        if object != url || object == self.cfg.home() || !self.cfg.valid_object(object) {
            let mut result = self.snapshot(object, url, false, None)?;
            result["layout"] = "wrong_page".into();
            return Ok(result);
        }
        let run = |session: &mut Self, action: &str, fields: &Value| -> Result<Value> {
            let current = session.checked_tab()?;
            ensure!(current == object, "装版期间已离开本单原稿");
            session.snapshot(object, &current, false, Some((action, fields)))
        };
        let mut summary = pack.clone();
        if let Some(cover) = summary["cover"].as_object_mut() {
            cover.remove("data");
        }
        let mut evidence = json!({"text":"not_started","cover":"not_started","crop":"not_started","saved_confirmed":false});
        let with_evidence = |mut state: Value, evidence: &Value| {
            state["layout_steps"] = evidence.clone();
            state
        };
        let mut state = run(self, "verify", &summary)?;
        if state["page"]["stop"].is_string() {
            return Ok(with_evidence(state, &evidence));
        }
        if state["page"]["platform_account"]
            .as_str()
            .is_some_and(|account| account != "@example_workbench_account")
            || (write
                && state["page"]["platform_account"].is_null()
                && pack["account_confirmed"] != true)
        {
            state["layout"] = "account_unconfirmed".into();
            return Ok(with_evidence(state, &evidence));
        }
        if state["page"]["text_matches"].is_null() {
            state["layout"] = "editor_unconfirmed".into();
            return Ok(with_evidence(state, &evidence));
        }
        let mut sent = false;
        let native = state["page"]["native_input_route"] == true || mode == "resume";
        let rich = summary["blocks"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|b| b["marks"].is_array() || b["kind"] == "hr");
        if !rich
            && native
            && matches!(mode, "initial" | "resume")
            && state["page"]["text_matches"] != true
        {
            let before = state["page"]["text_checkpoint"].clone();
            let format = before["title_complete"] == true
                && before["matched_blocks"].is_u64()
                && before["matched_blocks"] == before["total_blocks"];
            let command = if format {
                "format_native"
            } else {
                "prepare_native_text"
            };
            let mut planned = run(self, command, &summary)?;
            if planned["page"]["stop"].is_string() {
                return Ok(with_evidence(planned, &evidence));
            }
            if planned["page"]["format_disposition"] == "style_opened" {
                let mut option = summary.clone();
                option["format_index"] = planned["page"]["format_index"].clone();
                planned = match run(self, command, &option) {
                    Ok(data) => data,
                    Err(_) => {
                        evidence["text"] = "format_result_unknown".into();
                        state["layout"] = "partial".into();
                        return Ok(with_evidence(state, &evidence));
                    }
                };
                if planned["page"]["stop"].is_string() {
                    return Ok(with_evidence(planned, &evidence));
                }
            }
            let disposition = if format {
                &planned["page"]["format_disposition"]
            } else {
                &planned["page"]["native_input"]["disposition"]
            };
            evidence["text"] = disposition.clone();
            if disposition == "ready" {
                let input = &planned["page"]["native_input"];
                if planned["page"]["text_checkpoint"] != before || self.checked_tab()? != object {
                    state["layout"] = "editor_unconfirmed".into();
                    return Ok(with_evidence(state, &evidence));
                }
                if let Some(stop) = self.network_stop() {
                    return Ok(with_evidence(stop, &evidence));
                }
                if self.native_keys(input).is_err() {
                    if let Some(stop) = self.network_stop() {
                        return Ok(with_evidence(stop, &evidence));
                    }
                    evidence["text"] = "native_input_result_unknown".into();
                    state["layout"] = "partial".into();
                    return Ok(with_evidence(state, &evidence));
                }
                evidence["text"] = "native_keys_dispatched".into();
                sent = true;
            } else if disposition == "format_dispatched" {
                sent = true;
            }
            if sent {
                state = match run(self, "verify", &summary) {
                    Ok(data) => data,
                    Err(_) => {
                        evidence["readback"] = "observation_failed_after_text".into();
                        state["layout"] = "partial".into();
                        return Ok(with_evidence(state, &evidence));
                    }
                };
                if state["page"]["stop"].is_string() {
                    return Ok(with_evidence(state, &evidence));
                }
                let after = &state["page"]["text_checkpoint"];
                let text_position = |value: &Value| {
                    Some((
                        value["title_length"].as_u64()?,
                        value["matched_blocks"].as_u64()?,
                        value["tail_length"].as_u64()?,
                        value["empty_tail"].as_bool()?,
                    ))
                };
                if (!format
                    && text_position(after).is_some_and(|position| {
                        text_position(&before).is_some_and(|previous| position > previous)
                    }))
                    || (format
                        && after == &before
                        && state["page"]["first_format_mismatch"].as_u64()
                            > planned["page"]["format_index"].as_u64())
                {
                    evidence["readback"] = "verified_progress".into();
                }
            }
        } else if (!native || rich) && mode == "initial" && state["page"]["text_matches"] != true {
            state = match run(self, "text", &summary) {
                Ok(data) => data,
                Err(_) => {
                    evidence["text"] = "result_unknown".into();
                    state["layout"] = "partial".into();
                    return Ok(with_evidence(state, &evidence));
                }
            };
            evidence["text"] = state["page"]["operation"].clone();
            evidence["text_event_details"] = state["page"]["operation_detail"].clone();
            if state["page"]["stop"].is_string() {
                evidence["text"] = "result_unknown".into();
                return Ok(with_evidence(state, &evidence));
            }
            sent = state["page"]["operation"] == "dispatched";
            if sent {
                for _ in 0..4 {
                    state = match run(self, "verify", &summary) {
                        Ok(data) => data,
                        Err(_) => {
                            evidence["readback"] = "observation_failed_after_text".into();
                            state["layout"] = "partial".into();
                            return Ok(with_evidence(state, &evidence));
                        }
                    };
                    if state["page"]["stop"].is_string() {
                        return Ok(with_evidence(state, &evidence));
                    }
                    if state["page"]["text_matches"] == true {
                        break;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
            }
        }
        let wants_cover = summary["cover"].is_object();
        if (mode == "cover" || (!native && mode == "initial"))
            && wants_cover
            && state["page"]["text_matches"] == true
            && state["page"]["inline_matches"] == true
            && state["page"]["cover"] == "not_visible"
        {
            let upload = if mode == "cover" {
                self.native_cover(object, pack, &summary)
                    .map(|(mut data, sent)| {
                        if !data["page"]["stop"].is_string() {
                            data["page"]["operation"] =
                                if sent { "dispatched" } else { "not_dispatched" }.into();
                        }
                        data
                    })
            } else {
                run(self, "cover", pack)
            };
            state = match upload {
                Ok(data) => data,
                Err(_) => {
                    evidence["cover"] = "result_unknown".into();
                    state["layout"] = "partial".into();
                    return Ok(with_evidence(state, &evidence));
                }
            };
            evidence["cover"] = state["page"]["operation"].clone();
            if state["page"]["stop"].is_string() {
                evidence["cover"] = "result_unknown".into();
                return Ok(with_evidence(state, &evidence));
            }
            if state["page"]["operation"] == "dispatched" {
                sent = true;
                let mut applied = false;
                for _ in 0..8 {
                    state = match run(self, "verify", &summary) {
                        Ok(data) => data,
                        Err(_) => {
                            evidence["readback"] = "observation_failed_after_cover".into();
                            state["layout"] = "partial".into();
                            return Ok(with_evidence(state, &evidence));
                        }
                    };
                    if state["page"]["stop"].is_string() {
                        return Ok(with_evidence(state, &evidence));
                    }
                    if state["page"]["cover"] == "visible"
                        && (!native
                            || self.cfg.fixture.is_some()
                            || state["page"]["cover_persisted"] == true)
                    {
                        break;
                    }
                    if !applied {
                        let crop = match run(self, "crop", &summary) {
                            Ok(data) => data,
                            Err(_) => {
                                evidence["crop"] = "result_unknown".into();
                                state["layout"] = "partial".into();
                                return Ok(with_evidence(state, &evidence));
                            }
                        };
                        evidence["crop"] = crop["page"]["operation"].clone();
                        if crop["page"]["stop"].is_string() {
                            evidence["crop"] = "result_unknown".into();
                            return Ok(with_evidence(crop, &evidence));
                        }
                        applied = crop["page"]["operation"] == "dispatched";
                    }
                    thread::sleep(Duration::from_millis(250));
                }
            }
        }
        if mode == "cover" && evidence["cover"] == "not_started" {
            evidence["cover"] = "not_dispatched".into();
        }
        let verified = state["page"]["text_matches"] == true
            && state["page"]["inline_matches"] == true
            && if wants_cover {
                state["page"]["cover"] == "visible"
                    && (!native
                        || state["page"]["cover_persisted"] == true
                        || self.cfg.fixture.is_some())
            } else {
                state["page"]["cover"] == "not_visible"
            };
        state["layout"] = if verified {
            "page_matches"
        } else if state["page"]["text_matches"] == true
            && state["page"]["inline_prefix_matches"] == true
            && state["page"]["inline_matches"] != true
        {
            "resume_available"
        } else if native
            && state["page"]["text_matches"] == true
            && wants_cover
            && state["page"]["cover"] == "not_visible"
            && mode != "cover"
        {
            "body_matches_cover_pending"
        } else if native && evidence["readback"] == "verified_progress" {
            "resume_available"
        } else if sent {
            "partial"
        } else if state["page"]["text_matches"].is_null() || state["page"]["cover"].is_null() {
            "editor_unconfirmed"
        } else {
            "not_matched"
        }
        .into();
        state["cover_requires_operator_confirmation"] = (wants_cover && verified).into();
        Ok(with_evidence(state, &evidence))
    }

    fn inline_article(&mut self, object: &str, url: &str, pack: &Value) -> Result<Value> {
        ensure!(
            url == object && self.cfg.valid_object(object) && object != self.cfg.home(),
            "正文图只能写入本单原草稿"
        );
        let mut fields = pack.clone();
        let media = fields
            .as_object_mut()
            .and_then(|v| v.remove("upload"))
            .context("缺本次正文图")?;
        let run = |s: &mut Self, mode: &str| -> Result<Value> {
            ensure!(s.checked_tab()? == object, "添加正文图期间原稿已变化");
            s.snapshot(object, object, false, Some((mode, &fields)))
        };
        let pending = |mut state: Value, reason: &str| {
            state["layout"] = "partial".into();
            state["inline_upload"] = json!({"status":reason,"after":media["after"]});
            state
        };
        let focus = run(self, "inline_focus")?;
        if focus["page"]["stop"].is_string() {
            return Ok(focus);
        }
        match focus["page"]["inline_control"].as_str() {
            Some("enter_needed") => self.native_keys(&json!({"text":"","separator":true}))?,
            Some("slot_focused") => {}
            _ => return Ok(pending(focus, "not_dispatched")),
        }
        let menu = run(self, "inline_open")?;
        if menu["page"]["stop"].is_string() {
            return Ok(menu);
        }
        if menu["page"]["inline_control"] != "menu_opened" {
            return Ok(pending(menu, "not_dispatched"));
        }
        let picker = run(self, "inline_picker")?;
        if picker["page"]["stop"].is_string() {
            return Ok(picker);
        }
        if picker["page"]["inline_control"] != "picker_opened" {
            return Ok(pending(picker, "not_dispatched"));
        }
        let home = self.cfg.home();
        let options = json!({"url":object,"draft":object.strip_prefix(&home).and_then(article_id),
            "editor":true,"fixture":self.cfg.fixture.is_some(),"edit_action":"inline_field","pack":fields});
        ensure!(self.checked_tab()? == object, "正文图文件框已换稿");
        let field=self.socket.call("script.evaluate",json!({"expression":format!("({})({options})",include_str!("firefox_draft_view.js").trim()),
            "target":{"context":self.context},"awaitPromise":false,"resultOwnership":"none"}))?;
        if let Some(stop) = self.network_stop() {
            return Ok(stop);
        }
        let Some(shared) = field["result"]["sharedId"]
            .as_str()
            .filter(|_| field["result"]["type"] == "node")
        else {
            return Ok(pending(picker, "not_dispatched"));
        };
        let path = self.stage_browser_media(&media)?;
        let sent = self.socket.call(
            "input.setFiles",
            json!({"context":self.context,"element":{"sharedId":shared},"files":[path]}),
        );
        let result = (|| {
            if let Some(stop) = self.network_stop() {
                return Ok(stop);
            }
            sent?;
            let expected = fields["expected_inline"]
                .as_array()
                .context("未核证既有正文图")?;
            let start = Instant::now();
            loop {
                let mut state = run(self, "verify")?;
                if state["page"]["stop"].is_string() {
                    return Ok(state);
                }
                if let Some(actual) = state["page"]["inline_images"].as_array() {
                    if actual.len() == expected.len() + 1
                        && actual[..expected.len()] == expected[..]
                        && state["page"]["text_matches"] == true
                    {
                        let row = actual.last().unwrap();
                        if row["after"] == media["after"]
                            && row["id"].is_string()
                            && !expected.iter().any(|v| v["id"] == row["id"])
                        {
                            let complete =
                                actual.len() == fields["images"].as_array().unwrap().len();
                            state["inline_upload"] = json!({"status":"verified","after":row["after"],"platform_id":row["id"]});
                            state["layout"] = if complete {
                                if fields["cover"].is_object() {
                                    "body_matches_cover_pending"
                                } else {
                                    "page_matches"
                                }
                            } else {
                                "resume_available"
                            }
                            .into();
                            return Ok(state);
                        }
                    }
                }
                if start.elapsed() >= Duration::from_secs(4) {
                    return Ok(pending(state, "outcome_unknown"));
                }
                thread::sleep(Duration::from_millis(220));
            }
        })();
        let _ = std::fs::remove_file(path);
        result
    }

    fn native_cover(
        &mut self,
        object: &str,
        pack: &Value,
        summary: &Value,
    ) -> Result<(Value, bool)> {
        let url = self.checked_tab()?;
        ensure!(url == object, "封面操作期间已离开本单原稿");
        let before = self.snapshot(object, &url, false, Some(("verify", summary)))?;
        if before["page"]["stop"].is_string() {
            return Ok((before, false));
        }
        let home = self.cfg.home();
        let options = json!({"url":object,"draft":object.strip_prefix(&home).and_then(article_id),
            "editor":true,"fixture":self.cfg.fixture.is_some(),"edit_action":"cover_field","pack":summary});
        let field = self.socket.call(
            "script.evaluate",
            json!({
            "expression":format!("({})({options})",include_str!("firefox_draft_view.js").trim()),
            "target":{"context":self.context},"awaitPromise":false,"resultOwnership":"none"}),
        )?;
        if let Some(stop) = self.network_stop() {
            return Ok((stop, false));
        }
        let Some(shared) = field["result"]["sharedId"]
            .as_str()
            .filter(|_| field["result"]["type"] == "node")
        else {
            return Ok((before, false));
        };
        let path = self.stage_browser_media(&pack["cover"])?;
        let reply = self.socket.call(
            "input.setFiles",
            json!({"context":self.context,
            "element":{"sharedId":shared},"files":[path]}),
        );
        let after = (|| {
            if let Some(stop) = self.network_stop() {
                return Ok((stop, true));
            }
            reply?;
            let mut state = before;
            for _ in 0..5 {
                thread::sleep(Duration::from_millis(200));
                let url = self.checked_tab()?;
                ensure!(url == object, "封面操作后原稿已变化");
                state = self.snapshot(object, &url, false, Some(("verify", summary)))?;
                if state["page"]["stop"].is_string()
                    || state["page"]["cover"] == "visible"
                    || state["page"]["cover_crop_loaded"] == true
                {
                    break;
                }
            }
            Ok((state, true))
        })();
        let _ = std::fs::remove_file(path);
        after
    }

    fn stage_browser_media(&self, media: &Value) -> Result<PathBuf> {
        let bytes = STANDARD.decode(media["data"].as_str().context("本地审定图没有数据")?)?;
        let ext = match media["mime"].as_str() {
            Some("image/png") => "png",
            Some("image/webp") => "webp",
            Some("image/jpeg") => "jpg",
            _ => bail!("审定图片类型不可用"),
        };
        let path = self.profile.join(format!(
            "ym-approved-media-{}-{}.{}",
            self.pid,
            chrono::Utc::now()
                .timestamp_nanos_opt()
                .context("当前时钟无法记录")?,
            ext
        ));
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)?;
            if let Err(err) = file.write_all(&bytes) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(err.into());
            }
        }
        Ok(path)
    }

    fn preview_article(&mut self, object: &str, url: &str, pack: &Value) -> Result<Value> {
        if !self.cfg.valid_object(object) || self.cfg.home() == object {
            bail!("预览只允许本单已绑定的原稿");
        }
        let preview = format!("{object}/preview");
        let mut evidence =
            json!({"preview":"not_started","reopened":"not_started","saved_confirmed":false});
        let mut fields = pack.clone();
        if url == object {
            let mut before = self.layout(object, url, pack, "verify")?;
            if before["page"]["stop"].is_string() {
                return Ok(before);
            }
            if before["layout"] != "page_matches"
                || before["page"]["platform_account"] != "@example_workbench_account"
            {
                before["layout"] = "editor_unconfirmed".into();
                return Ok(before);
            }
            fields["expected_cover_media_id"] = before["page"]["cover_media_id"].clone();
            if pack["cover"].is_object() && !fields["expected_cover_media_id"].is_string() {
                before["layout"] = "editor_unconfirmed".into();
                return Ok(before);
            }
            if self.requested_target.as_deref() == Some(&preview) {
                before["layout"] = "preview_pending".into();
                return Ok(before);
            }
            self.requested_target = Some(preview.clone());
            let request = self.socket.call(
                "browsingContext.navigate",
                json!({"context":self.context,"url":preview,"wait":"interactive"}),
            );
            if let Some(stop) = self.network_stop() {
                return Ok(stop);
            }
            request?;
        } else {
            let mut before = self.snapshot(object, url, false, None)?;
            before["layout"] = "wrong_page".into();
            return Ok(before);
        }
        let mut state;
        let start = Instant::now();
        loop {
            let current = self.checked_tab()?;
            state = self.snapshot(object, &current, false, Some(("private_preview", &fields)))?;
            if state["page"]["stop"].is_string() {
                return Ok(state);
            }
            if current != preview
                || (state["page"]["text_matches"] == true
                    && state["page"]["cover_matches"] == true
                    && state["page"]["inline_matches"] == true)
                || start.elapsed() >= Duration::from_secs(3)
            {
                break;
            }
            thread::sleep(Duration::from_millis(220));
        }
        if state["page"]["text_matches"] != true
            || state["page"]["cover_matches"] != true
            || state["page"]["inline_matches"] != true
        {
            state["layout"] = "preview_unconfirmed".into();
            evidence["preview"] = "unconfirmed".into();
            state["layout_steps"] = evidence;
            return Ok(state);
        }
        evidence["preview"] = "matches".into();
        evidence["preview_readback"] = json!({"blocks":state["page"]["matched_blocks"],
            "inline_images":state["page"]["inline_images"],"cover_media_id":state["page"]["cover_media_id"]});
        self.requested_target = Some(object.to_owned());
        let reopen = self.socket.call(
            "browsingContext.navigate",
            json!({"context":self.context,"url":object,"wait":"interactive"}),
        );
        if let Some(stop) = self.network_stop() {
            return Ok(stop);
        }
        reopen?;
        let start = Instant::now();
        loop {
            let current = self.checked_tab()?;
            state = self.layout(object, &current, pack, "verify")?;
            if state["page"]["stop"].is_string() {
                return Ok(state);
            }
            if current != object
                || state["layout"] == "page_matches"
                || start.elapsed() >= Duration::from_secs(3)
            {
                break;
            }
            thread::sleep(Duration::from_millis(220));
        }
        let same = state["layout"] == "page_matches"
            && state["page"]["platform_account"] == "@example_workbench_account"
            && (!pack["cover"].is_object()
                || state["page"]["cover_media_id"] == fields["expected_cover_media_id"]);
        evidence["reopened"] = if same { "matches" } else { "unconfirmed" }.into();
        evidence["saved_confirmed"] = same.into();
        state["layout"] = if same {
            "page_matches"
        } else {
            "preview_unconfirmed"
        }
        .into();
        state["layout_steps"] = evidence;
        Ok(state)
    }

    fn create(
        &mut self,
        object: &str,
        url: &str,
        mut before: Value,
        evidence: &Value,
    ) -> Result<Value> {
        if object != self.cfg.home() || url != object || before["page"]["type"] != "drafts_home" {
            before["creation"] = "not_dispatched".into();
            return Ok(before);
        }
        let click = self.snapshot(object, url, true, Some(("create", evidence)))?;
        if click["page"]["stop"].is_string() {
            let mut result = click;
            result["creation"] = "outcome_unknown".into();
            return Ok(result);
        }
        if click["page"]["new_draft_dispatched"] != true {
            let mut result = click;
            result["creation"] = "not_dispatched".into();
            return Ok(result);
        }
        self.reconcile_create(
            object,
            &evidence["prior_draft_ids"],
            before,
            Duration::from_secs(5),
        )
    }

    fn reconcile_create(
        &mut self,
        object: &str,
        prior: &Value,
        mut before: Value,
        wait: Duration,
    ) -> Result<Value> {
        ensure!(
            object == self.cfg.home(),
            "只可对账本单原 Articles 首页发出的建稿"
        );
        let previously_visible = prior.as_array().context("未记录草稿入口状态")?;
        let start = Instant::now();
        let mut observation_reason = "editor_not_confirmed";
        while start.elapsed() < wait {
            if let Some(mut stop) = self.network_stop() {
                stop["creation"] = "outcome_unknown".into();
                return Ok(stop);
            }
            let current = self.checked_tab()?;
            let new_id = current.strip_prefix(object).and_then(article_id);
            let candidate = new_id.filter(|id| !previously_visible.iter().any(|seen| seen == id));
            let read = self.snapshot(
                candidate.map_or(object, |_| current.as_str()),
                &current,
                false,
                None,
            );
            let mut state = match read {
                Ok(state) => state,
                Err(error) if error.to_string() == "观察期间页面已变化，请先核对原对象" =>
                {
                    observation_reason = "editor_navigation_in_progress";
                    thread::sleep(Duration::from_millis(250));
                    continue;
                }
                Err(error) => return Err(error),
            };
            if state["page"]["stop"].is_string() {
                state["creation"] = "outcome_unknown".into();
                return Ok(state);
            }
            if candidate.is_some()
                && state["page"]["type"] == "empty_draft"
                && state["page"]["platform_account"] == "@example_workbench_account"
            {
                state["creation"] = "empty_draft_ready".into();
                state["new_object"] = current.into();
                return Ok(state);
            }
            if state["page"]["type"] == "existing_draft" {
                observation_reason = "destination_not_empty";
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
        before["creation"] = "outcome_unknown".into();
        before["creation_reason"] = observation_reason.into();
        Ok(before)
    }

    fn live_short_receipt(&mut self,object:&str,pack:&Value)->Result<Value>{
        let prefix="https://x.com/example_workbench_account/status/";
        let valid=|id:&str|(15..=20).contains(&id.len())&&id.bytes().all(|c|c.is_ascii_digit())&&!id.starts_with('0');
        let mut post=pack["receipt_post"].as_str().filter(|s|valid(s)).map(str::to_owned);
        for _ in 0..8{
            if let Some(stop)=self.network_stop(){return Ok(stop);}
            let url=self.checked_tab()?;
            if url.strip_prefix(prefix).is_some_and(valid){return self.snapshot(object,&url,false,Some(("public",pack)));}
            if post.is_some(){break;}
            if url!=object&&url!="https://x.com/home"{return Ok(Self::stamp(json!({"type":"public_unconfirmed"})));}
            let toast=self.snapshot(object,&url,false,Some(("live_short_toast",pack)))?;
            if toast["page"]["stop"].is_string(){return Ok(toast);}
            post=toast["page"]["submitted_id"].as_str().filter(|s|valid(s)).map(str::to_owned);
            if post.is_some(){break;}
            thread::sleep(Duration::from_millis(300));
        }
        let Some(post)=post else{return Ok(Self::stamp(json!({"type":"public_unconfirmed","reason":"no_submission_link"})));};
        let url=format!("{prefix}{post}");
        self.socket.call("browsingContext.navigate",json!({"context":self.context,"url":url,"wait":"interactive"}))?;
        if let Some(stop)=self.network_stop(){return Ok(stop);}
        ensure!(self.checked_tab()?==url,"原帖读回发生跳转");
        let mut data=Value::Null;
        for _ in 0..8{
            data=self.snapshot(object,&url,false,Some(("public",pack)))?;
            if data["page"]["stop"].is_string()||data["page"]["type"]=="public_short"{break;}
            thread::sleep(Duration::from_millis(300));
        }
        Ok(data)
    }
    fn fixture_receipt(&mut self, object: &str, pack: &Value) -> Result<Value> {
        let origin = self
            .cfg
            .fixture
            .as_ref()
            .context("自动对账仅限隔离样站")?
            .clone();
        let home = self.cfg.home();
        let draft = if pack["dispatch_channel"] == "x" && object == self.cfg.short_home() {
            pack["fixture_receipt_key"].as_str().filter(|s| {
                s.strip_prefix("short:")
                    .is_some_and(|id| id.parse::<i64>().is_ok_and(|n| n > 0))
            })
        } else {
            object.strip_prefix(&home).and_then(article_id)
        }
        .context("原草稿编号无效")?;
        let mut filter = pack.clone();
        filter["fixture_draft"] = draft.into();
        let feed = format!("{origin}/example_workbench_account");
        let prefix = format!("{feed}/status/");
        let mut post = pack["receipt_post"].as_str().map(str::to_owned);
        if post.is_none() {
            self.socket.call(
                "browsingContext.navigate",
                json!({"context":self.context,"url":feed,"wait":"complete"}),
            )?;
            if let Some(stop) = self.network_stop() {
                return Ok(stop);
            }
            let url = self.checked_tab()?;
            ensure!(url == feed, "对账页不在核准的本机账号");
            let read =
                self.snapshot(object, &url, false, Some(("fixture_receipt_list", &filter)))?;
            if read["page"]["stop"].is_string() || read["page"]["received_post"].is_null() {
                return Ok(read);
            }
            post = read["page"]["received_post"].as_str().map(str::to_owned);
        }
        let post = post
            .filter(|s| {
                (15..=20).contains(&s.len())
                    && !s.starts_with('0')
                    && s.bytes().all(|b| b.is_ascii_digit())
            })
            .context("对账未得到唯一合法原帖编号")?;
        let url = format!("{prefix}{post}");
        self.socket.call(
            "browsingContext.navigate",
            json!({"context":self.context,"url":url,"wait":"complete"}),
        )?;
        if let Some(stop) = self.network_stop() {
            return Ok(stop);
        }
        ensure!(self.checked_tab()? == url, "对账未到同一原帖");
        self.snapshot(object, &url, false, Some(("public", pack)))
    }

    fn snapshot(
        &mut self,
        object: &str,
        url: &str,
        click: bool,
        edit: Option<(&str, &Value)>,
    ) -> Result<Value> {
        if let Some(stop) = self.network_stop() {
            return Ok(stop);
        }
        if url == "about:blank" {
            return Ok(Self::stamp(
                json!({"type":"blank","missing":["draft_id","title","paragraphs","cover"]}),
            ));
        }
        let home = self.cfg.home();
        // An unbound article may be recognized as an editor, but cannot disclose its fields.
        let editor = url.strip_prefix(&home).and_then(article_id);
        let private_preview = edit.is_some_and(|(mode, _)| mode == "private_preview")
            && url.strip_suffix("/preview") == Some(object)
            && self.cfg.valid_object(object)
            && object != home;
        let draft_id = if private_preview {
            object.strip_prefix(&home).and_then(article_id)
        } else {
            editor.filter(|_| url == object)
        };
        let auth = self.cfg.fixture.is_none()
            && [
                "https://x.com/i/flow/login",
                "https://x.com/login",
                "https://x.com/account/access",
            ]
            .iter()
            .any(|p| url == *p || url.strip_prefix(p).is_some_and(|s| s.starts_with('?')));
        let short_editor = object == self.cfg.short_home() && url == object;
        let fixture_receipts = edit.is_some_and(|(mode, _)| mode == "fixture_receipt_list")
            && self
                .cfg
                .fixture
                .as_ref()
                .is_some_and(|origin| url == format!("{origin}/example_workbench_account"));
        let recognized = url == home
            || fixture_receipts
            || short_editor
            || editor.is_some()
            || auth
            || (self.cfg.fixture.is_none()
                && matches!(url, "https://x.com/" | "https://x.com/home"));
        let public_only = edit.is_some_and(|(mode, _)| mode == "public");
        let public_page = public_only
            && url.strip_prefix(&self.socket.origin).is_some_and(|path| {
                [
                    "/example_workbench_account/status/",
                    "/example_workbench_account/articles/",
                    "/i/article/",
                    "/i/articles/",
                ]
                .iter()
                .find_map(|prefix| path.strip_prefix(prefix))
                .is_some_and(|id| {
                    (15..=24).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
                })
            });
        if !recognized && !public_page && !private_preview {
            return Ok(Self::stamp(json!({"type":"unknown","missing":["page","draft_id","title","paragraphs","cover"]})));
        }
        let options = json!({"url":url,"draft":draft_id,"editor":editor.is_some(),"home":url == home,
            "login":auth && !url.starts_with("https://x.com/account/access"),"challenge":auth && url.starts_with("https://x.com/account/access"),
            "fixture":self.cfg.fixture.is_some(),"click_new_draft":click,
            "edit_action":edit.map(|(action,_)| action),"pack":edit.map(|(_,pack)|pack),
            "public_page":public_page,"public_only":public_only,"private_preview":private_preview,
            "fixture_receipts":fixture_receipts,
            "short_editor":short_editor,"page_origin":self.socket.origin,
            "account_confirmed":edit.is_some_and(|(_,pack)|pack["account_confirmed"]==true)});
        let expression = format!(
            "({})({options})",
            include_str!("firefox_draft_view.js").trim()
        );
        let target = if click
            || edit.is_some_and(|(mode, _)| {
                matches!(
                    mode,
                    "text"
                        | "cover"
                        | "crop"
                        | "prepare_native_text"
                        | "format_native"
                        | "short_text"
                        | "fixture_submit"
                        | "live_short_submit"
                )
            }) {
            json!({"context":self.context})
        } else {
            json!({"context":self.context,"sandbox":"yangmao-visible-draft"})
        };
        let result = self.socket.call(
            "script.evaluate",
            json!({"expression":expression,
            "target":target,
            "awaitPromise":false,"resultOwnership":"none"}),
        )?;
        ensure!(
            result["type"] == "success" && result["result"]["type"] == "string",
            "Firefox 未返回可确认的可见页快照"
        );
        let data: Value = serde_json::from_str(
            result["result"]["value"]
                .as_str()
                .context("可见页快照为空")?,
        )?;
        let (after_context, after_url) = if self.metric_root.is_some() {
            (self.context.clone(), self.checked_tab()?)
        } else {
            self.socket.tab()?
        };
        if let Some(stop) = self.network_stop() {
            return Ok(stop);
        }
        let submitted = edit.is_some_and(|(mode, _)| matches!(mode,"fixture_submit"|"live_short_submit"))
            && data["fixture_submit"] == "dispatched";
        if data["type"] == "changed"
            || after_context != self.context
            || !click && !submitted && after_url != url
        {
            bail!("观察期间页面已变化，请先核对原对象");
        }
        Ok(Self::stamp(data))
    }
}

pub(crate) struct RepairTab {
    session: Session,
    post: String,
    draft: String,
}
impl RepairTab {
    pub(crate) fn fixture(
        cfg: Config,
        profile: PathBuf,
        db: &Path,
        post: &str,
        draft: &str,
    ) -> Result<Self> {
        ensure!(
            cfg.fixture.is_some() && !crate::daily_database(db),
            "修图演练只支持隔离 Firefox"
        );
        cfg.check_profile(&profile, db)?;
        let valid =
            |id: &str| (15..=24).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
        ensure!(valid(post) && valid(draft), "缺原稿和原帖的精确 ID");
        Ok(Self {
            session: Session::start(cfg, profile, Arc::new(AtomicBool::new(false)))?,
            post: post.into(),
            draft: draft.into(),
        })
    }
    fn route(&self, surface: &str) -> Result<String> {
        let origin = self
            .session
            .cfg
            .fixture_origin()
            .context("修图缺隔离站点")?;
        match surface {
            "public" => Ok(format!("{origin}/example_workbench_account/status/{}", self.post)),
            "draft" => Ok(format!("{origin}/compose/articles/edit/{}", self.draft)),
            "preview" => Ok(format!("{origin}/compose/articles/preview/{}", self.draft)),
            _ => bail!("无此修图界面"),
        }
    }
    fn evaluate(
        &mut self,
        surface: &str,
        action: Option<&str>,
        expected: &Value,
        slot: Option<usize>,
    ) -> Result<Value> {
        let url = self.route(surface)?;
        ensure!(
            self.session.checked_tab()? == url && self.session.network_stop().is_none(),
            "修图标签已换页或存在访问停点"
        );
        let options = json!({"url":url,"surface":surface,"post":self.post,"draft":self.draft,
            "action":action,"expected":expected,"slot":slot});
        let response=self.session.socket.call("script.evaluate",json!({
            "expression":format!("({})({options})",include_str!("article_repair_view.js").trim()),
            "target":{"context":self.session.context},"awaitPromise":false,"resultOwnership":"none"}))?;
        ensure!(
            response["type"] == "success" && self.session.network_stop().is_none(),
            "未取得修图页面观察"
        );
        Ok(response["result"].clone())
    }
    fn decoded(value: Value) -> Result<Value> {
        Ok(serde_json::from_str(
            value["value"].as_str().context("缺修图页面快照")?,
        )?)
    }
    pub(crate) fn read(&mut self, surface: &str) -> Result<Value> {
        let url = self.route(surface)?;
        ensure!(
            self.session.network_stop().is_none(),
            "修图专窗已观察到访问停点"
        );
        if self.session.checked_tab()? != url {
            self.session.socket.call(
                "browsingContext.navigate",
                json!({"context":self.session.context,
                "url":url,"wait":"interactive"}),
            )?;
        }
        let start = Instant::now();
        loop {
            let page = Self::decoded(self.evaluate(surface, None, &Value::Null, None)?)?;
            if !page.is_null() || start.elapsed() > Duration::from_secs(2) {
                return Ok(page);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    pub(crate) fn action(
        &mut self,
        surface: &str,
        op: &str,
        expected: &Value,
        replacement: Option<(usize, &Value)>,
    ) -> Result<()> {
        let result = self.evaluate(
            surface,
            Some(op),
            expected,
            replacement.map(|(position, _)| position),
        )?;
        let ack = |this: &mut Self| -> Result<()> {
            let url = this.route(surface)?;
            let started = Instant::now();
            loop {
                ensure!(
                    this.session.checked_tab()? == url && this.session.network_stop().is_none(),
                    "修图动作回执未知"
                );
                let state=this.session.socket.call("script.evaluate",json!({
                    "expression":"document.querySelector('main[data-repair-surface]')?.dataset.repairWriteAck || ''",
                    "target":{"context":this.session.context},"awaitPromise":false,"resultOwnership":"none"}))?;
                if state["result"]["value"] == op {
                    return Ok(());
                }
                ensure!(
                    started.elapsed() < Duration::from_secs(2),
                    "修图动作没有可见回执"
                );
                thread::sleep(Duration::from_millis(90));
            }
        };
        if let Some((_, media)) = replacement {
            let node = result["sharedId"]
                .as_str()
                .filter(|_| result["type"] == "node")
                .context("本次指定图位无唯一文件框")?;
            let path = self.session.stage_browser_media(media)?;
            let sent = self
                .session
                .socket
                .call(
                    "input.setFiles",
                    json!({"context":self.session.context,
                "element":{"sharedId":node},"files":[path]}),
                )
                .and_then(|_| ack(self));
            // This is our exact temporary staging file; keep it until Firefox has opened it.
            let _ = std::fs::remove_file(&path);
            sent?;
        } else {
            ensure!(
                Self::decoded(result)?["dispatched"] == op,
                "没有已核实的单一修图动作"
            );
            ack(self)?;
        }
        // The step's result is determined by subsequent page readback, not by the click or setFiles result.
        Ok(())
    }
}

pub(crate) struct IntakeTab(Session);
impl IntakeTab {
    pub(crate) fn fixture(cfg: Config, profile: PathBuf, db: &Path) -> Result<Self> {
        ensure!(cfg.fixture.is_some(), "整班线上浏览器尚未获得接班许可");
        cfg.check_profile(&profile, db)?;
        Ok(Self(Session::start(
            cfg,
            profile,
            Arc::new(AtomicBool::new(false)),
        )?))
    }

    pub(crate) fn status(&self) -> Option<Value> {
        self.0.network_stop().map(|r| r["page"].clone())
    }

    pub(crate) fn native(cfg:Config,profile:PathBuf,origin:&str)->Result<Self> {
        ensure!(cfg.fixture.is_none() && matches!(origin,
            "https://linux.do"|"https://www.v2ex.com"|"https://www.reddit.com"|"https://news.ycombinator.com"),
            "本机晨班浏览器只接已登记论坛与社区");
        let mut session=Session::start_with_host(cfg,profile,Arc::new(AtomicBool::new(false)),true)?;
        ensure!(session.checked_tab()?=="about:blank","新接入的晨班专窗并非可核空白页");
        session.socket.origin=origin.to_owned();
        Ok(Self(session))
    }

    pub(crate) fn open_native(&mut self,url:&str)->Result<()> {
        let before=self.0.checked_tab()?;
        ensure!(self.status().is_none(),"晨班专窗存在访问停点");
        let origin=&self.0.socket.origin;
        ensure!(!url.contains(['\\','#','@']) && !url.bytes().any(|b|b<=32 || b>=127)
            && url.strip_prefix(origin).is_some_and(|p|p.starts_with('/')&&!p.starts_with("//")) &&
            (before=="about:blank"||before.starts_with(&format!("{origin}/"))),
            "晨班专窗来源或标签不匹配");
        let r=self.0.socket.call("browsingContext.navigate",
            json!({"context":self.0.context,"url":url,"wait":"complete"}));
        if self.status().is_some(){return Ok(());}
        r?;
        let after=self.0.checked_tab()?;
        if self.status().is_some(){return Ok(());}
        ensure!(after==url,"晨班浏览器实际落点变化；未以其他地址继续");
        Ok(())
    }

    pub(crate) fn open(&mut self, url: &str) -> Result<()> {
        let start = self.0.checked_tab()?;
        ensure!(self.status().is_none(), "专窗存在已观察的访问停点");
        let origin = &self.0.socket.origin;
        ensure!(
            url.strip_prefix(origin)
                .is_some_and(|s| s.starts_with("/round/") && !s.starts_with("//"))
                && !url.contains(['\\', '#', '@'])
                && !url.bytes().any(|b| b <= 32 || b >= 127),
            "非本机验证地址"
        );
        if start == url {
            return Ok(());
        }
        let r = self.0.socket.call(
            "browsingContext.navigate",
            json!({"context":self.0.context,"url":url,"wait":"interactive"}),
        );
        if self.status().is_some() {
            return Ok(());
        }
        r?;
        ensure!(
            self.0.checked_tab()? == url,
            "浏览器实际落点与已批准地址不符"
        );
        Ok(())
    }

    pub(crate) fn snapshot(&mut self, url: &str, expr: &str) -> Result<Value> {
        ensure!(self.0.checked_tab()? == url, "专窗标签或当前对象已变化");
        let r=self.0.socket.call("script.evaluate",json!({"expression":format!("JSON.stringify({expr})"),
            "target":{"context":self.0.context,"sandbox":"yangmao-intake-observation"},"awaitPromise":false,"resultOwnership":"none"}))?;
        ensure!(
            r["type"] == "success" && self.0.checked_tab()? == url,
            "采集期间浏览器页面变更或读取失败"
        );
        Ok(serde_json::from_str(
            r["result"]["value"]
                .as_str()
                .context("Firefox 未返回可见原件")?,
        )?)
    }
}
