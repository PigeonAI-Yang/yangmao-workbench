use super::*;
mod edge;

const URL: &str = "https://example.com/";
const EDGE_FIXTURE_URL: &str = "https://example.com/yangmao-reader-edge-fixture";
const EDGE_FIXTURE_TEXT: &str = "The blue lantern marks the north reading room.";

fn command(app: &App, root: &FsPath, data: &FsPath) -> Result<Command> {
    let bundled = root.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let installed = app.reader_bundle.as_ref().or(app.installed.as_ref());
    let py = if let Some(bundle) = installed {
        bundle.root.join("runtime/python.exe")
    } else if let Some(v) = std::env::var_os("YANGMAO_READER_PYTHON") {
        let p = PathBuf::from(v);
        ensure!(
            p.is_absolute() && p.is_file(),
            "YANGMAO_READER_PYTHON 须指向绝对解释器路径"
        );
        p
    } else if bundled.is_file() {
        bundled
    } else {
        let dirs = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&dirs)
            .filter(|p| p.is_absolute())
            .map(|p| {
                p.join(if cfg!(windows) {
                    "python.exe"
                } else {
                    "python3"
                })
            })
            .find(|p| p.is_file())
            .context("未找到受控 Python 解释器")?
    };
    let mut cmd = Command::new(py);
    if let Some(bundle) = installed {
        let outer = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(bundle.root.join("runtime")).chain(std::env::split_paths(&outer)),
        )?;
        cmd.env("PATH", path).env_remove("PYTHONHOME");
    }
    cmd.current_dir(root)
        .env("PYTHONPATH", root.join("src"))
        .env("PYTHONNOUSERSITE", "1")
        .env("PYTHONUTF8", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env_remove("PYAIREADER_BROWSER_CDP")
        .env_remove("PYAIREADER_EDGE_CDP_PROFILE_ENDPOINT")
        .env("PYAIREADER_ENABLE_BROWSER", "0")
        .env("PYAIREADER_ENABLE_SCRAPLING", "0")
        .env("PYAIREADER_BLOCK_PRIVATE_NETWORK", "1")
        .env("TEMP", data)
        .env("TMP", data);
    Ok(cmd)
}

struct Process {
    child: Child,
    #[cfg(windows)]
    job: Job,
}
impl Process {
    fn start(cmd: &mut Command) -> Result<Self> {
        #[cfg(windows)]
        let job = Job::new()?;
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd.stdin(Stdio::null()).spawn()?;
        #[cfg(windows)]
        if let Err(e) = job.attach(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok(Self {
            child,
            #[cfg(windows)]
            job,
        })
    }
    fn wait_for(&mut self, limit: Duration) -> Result<bool> {
        let until = Instant::now() + limit;
        loop {
            if self.child.try_wait()?.is_some() {
                return Ok(true);
            }
            if Instant::now() >= until {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(windows)]
        self.job.terminate();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
#[cfg(windows)]
struct Job(isize);
#[cfg(windows)]
impl Job {
    fn new() -> Result<Self> {
        use windows_sys::Win32::System::JobObjects as j;
        let h = unsafe { j::CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        ensure!(!h.is_null(), "无法创建 Reader 进程监护");
        let job = Self(h as isize);
        let mut info: j::JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = j::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            j::SetInformationJobObject(
                h,
                j::JobObjectExtendedLimitInformation,
                (&info as *const j::JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(job)
    }
    fn attach(&self, child: &Child) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        if unsafe {
            windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(
                self.0 as _,
                child.as_raw_handle().cast(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error()).context("无法监护 Reader 子进程");
        }
        Ok(())
    }
    fn terminate(&self) {
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0 as _, 1);
        }
    }
}
#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0 as _);
        }
    }
}

pub(super) fn precheck(app: &App, root: &FsPath) -> Result<Value> {
    let script = contained(
        &programs(app, READER),
        &root.join("scripts/reader_preflight.py"),
        false,
    )?;
    ensure!(script.is_file(), "发行目录缺少 Reader 预检脚本");
    let dir = contained(data(app), &plugin_data(app), true)?;
    let mut p = Process::start(
        command(app, root, &dir)?
            .arg(script)
            .arg("--data-root")
            .arg(data(app))
            .arg("--plugin-root")
            .arg(root)
            .arg("--json")
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )?;
    let mut output = p.child.stdout.take().context("Reader 预检没有输出管道")?;
    let capture = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        output.by_ref().take(128 * 1024).read_to_end(&mut bytes)?;
        std::io::Result::Ok(bytes)
    });
    let exited = p.wait_for(Duration::from_secs(8))?;
    drop(p);
    let bytes = capture
        .join()
        .map_err(|_| anyhow::anyhow!("Reader 预检输出异常"))??;
    ensure!(exited, "Reader 预检超时");
    let v: Value = serde_json::from_slice(&bytes).context("Reader 未返回有效预检 JSON")?;
    ensure!(
        v["schema_version"] == "yangmao.reader.preflight.v1" && v["checks"].is_array(),
        "Reader 预检协议不匹配"
    );
    Ok(v)
}

fn rpc(port: u16, path: &str, body: Option<Value>, timeout: Duration) -> Result<Value> {
    let mut s = TcpStream::connect_timeout(
        &(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_millis(500),
    )?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    let verb = if body.is_some() { "POST" } else { "GET" };
    let body = body.map(|v| v.to_string()).unwrap_or_default();
    write!(s,"{verb} {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len())?;
    let mut bytes = Vec::new();
    s.take(512 * 1024).read_to_end(&mut bytes)?;
    let i = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("Reader 返回无效 HTTP 响应")?;
    let v: Value = serde_json::from_slice(&bytes[i + 4..])?;
    ensure!(v["schema_version"] == PROTOCOL, "Reader 协议版本不匹配");
    Ok(v)
}

pub(super) struct Sidecar {
    p: Process,
    port: u16,
    edge: Option<edge::Edge>,
    pub(super) last_read: Option<String>,
    pub(super) last_error: Option<String>,
    pub(super) last_browser_read: Option<String>,
    pub(super) last_browser_error: Option<String>,
}
struct ConfigFile(PathBuf);
impl Drop for ConfigFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
impl Sidecar {
    pub(super) fn ensure_browser(&mut self, app: &App, c: &Connection) -> Result<()> {
        let cfg = configured(c, app)?;
        if cfg[PROVIDER] != "edge" || self.edge.as_ref().is_some_and(edge::Edge::running) {
            return Ok(());
        }
        self.edge = None;
        self.last_browser_read = None;
        let profile = reader_directory(
            app,
            cfg["reader.profile_root"]
                .as_str()
                .context("Reader profile 未配置")?,
            true,
        )?;
        self.edge = Some(edge::Edge::start(data(app), &profile, app.isolated_api)?);
        Ok(())
    }
    pub(super) fn inherit_browser(&mut self, previous: &mut Self) {
        if self.edge.is_none() {
            self.edge = previous.edge.take();
        }
    }
    pub(super) fn managed_browser(&self) -> Option<Value> {
        self.edge.as_ref().map(edge::Edge::view)
    }
    pub(super) fn has_live_browser(&self) -> bool {
        self.edge.as_ref().is_some_and(edge::Edge::process_running)
    }
    pub(super) fn health(&mut self, m: &Manifest) -> Result<Value> {
        ensure!(self.p.child.try_wait()?.is_none(), "Reader 进程已退出");
        let v = rpc(self.port, "/reader.health", None, Duration::from_secs(12))?;
        ensure!(
            v["plugin"]["id"] == READER && v["plugin"]["version"] == m.version,
            "Reader 实际版本与登记不符"
        );
        Ok(v)
    }
    pub(super) fn stop(mut self) {
        if self.p.child.try_wait().ok().flatten().is_none() {
            let _ = rpc(
                self.port,
                "/reader.stop",
                Some(json!({})),
                Duration::from_secs(2),
            );
            let _ = self.p.wait_for(Duration::from_secs(3));
        }
    }
    pub(super) fn probe(
        &mut self,
        app: &App,
        c: &Connection,
        m: &Manifest,
        edge: bool,
    ) -> Result<Value> {
        let request_id = format!(
            "host-probe-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        let result: Result<Value> = (|| {
            let health = self.health(m)?;
            ensure!(health["success"] == true, "Reader 未就绪");
            let (url, fetch, auth) = if edge {
                ensure!(
                    self.edge.as_ref().is_some_and(edge::Edge::running),
                    "工作台未启动专用 Edge，请先启用 Reader"
                );
                ensure!(
                    configured(c, app)?[PROVIDER] == "edge"
                        && health["config"]["reader"]["browser_provider"] == "edge_cdp_profile",
                    "Reader 当前未使用配置的专用 Edge"
                );
                (EDGE_FIXTURE_URL, "browser_only", "user_session_only")
            } else {
                (URL, "http_only", "anonymous")
            };
            let receipt = rpc(
                self.port,
                "/reader.read",
                Some(
                    json!({"request_id":request_id,"url":url,"fetch_strategy":fetch,
                "auth_strategy":auth,"bypass_cache":true,"save":false}),
                ),
                Duration::from_secs(if edge { 45 } else { 30 }),
            )?;
            ensure!(
                receipt["request_id"] == request_id
                    && receipt["status"] == "completed"
                    && receipt["success"] == true,
                "Reader 读取失败：{}",
                receipt
                    .get("error")
                    .filter(|e| !e.is_null())
                    .unwrap_or(&receipt["result"]["error"])
            );
            let r = &receipt["result"];
            if edge {
                let t = &r["trace"];
                ensure!(
                    t["fetch_strategy"] == fetch
                        && t["auth_strategy"] == auth
                        && t["cache_hit"] == false
                        && t["browser_provider"] == "edge_cdp_profile"
                        && t["fetch_engine"] == "authenticated_browser"
                        && t["user_session_used"] == true
                        && t["attempts"].as_array().is_some_and(|a|matches!(a.as_slice(), [navigation, extraction]
                            if navigation["engine"]=="authenticated_browser"
                                && navigation["url"]==url && navigation["status_code"]==200 && navigation["success"]==true
                                && t["extractor"].is_string() && extraction["engine"]==t["extractor"]
                                && extraction["status_code"].is_null() && extraction["raw_bytes_length"]==0
                                && extraction["success"]==true)),
                    "回执无法证明专用 Edge 读取；拒绝回退和缓存结果"
                );
            }
            let (title, text) = if edge {
                ("Yangmao Edge fixture", EDGE_FIXTURE_TEXT)
            } else {
                (
                    "Example Domain",
                    "This domain is for use in documentation examples without needing permission",
                )
            };
            ensure!(
                r["schema_version"] == "pyaireader.read_result.v1"
                    && r["final_url"] == url
                    && r["title"] == title
                    && r["clean_text"].as_str().is_some_and(|s| s.contains(text)),
                "读取回执未包含预期页面内容"
            );
            let cfg = configured(c, app)?;
            let dir = reader_directory(
                app,
                cfg["reader.receipt_dir"]
                    .as_str()
                    .context("回执目录未配置")?,
                true,
            )?;
            let path = PathBuf::from(
                receipt["receipt_path"]
                    .as_str()
                    .context("Reader 未返回落盘回执")?,
            );
            let path = contained(&dir, &path, false)?;
            let on_disk: Value = serde_json::from_slice(&fs::read(&path)?)?;
            ensure!(on_disk == receipt, "落盘回执与响应不一致");
            Ok(json!({"receipt":receipt,"receipt_path":path}))
        })();
        let (last, error) = if edge {
            (&mut self.last_browser_read, &mut self.last_browser_error)
        } else {
            (&mut self.last_read, &mut self.last_error)
        };
        if let Err(e) = &result {
            *last = None;
            *error = Some(e.to_string());
        } else {
            *error = None;
            *last = Some(Utc::now().to_rfc3339());
        }
        result
    }
}

pub(super) fn launch(app: &App, c: &Connection, m: &Manifest) -> Result<Sidecar> {
    ensure!(m.id == READER, "此插件没有宿主支持的运行协议");
    let root = release(app, m)?;
    ensure!(
        precheck(app, &root)?["success"] == true,
        "Reader 预检失败，请查看安装预检明细"
    );
    let dir = contained(data(app), &plugin_data(app), true)?;
    let cfg = configured(c, app)?;
    let paths: Vec<_> = DIRS
        .iter()
        .map(|(key, _)| {
            reader_directory(app, cfg[key].as_str().context("Reader 路径未配置")?, true)
        })
        .collect::<Result<_>>()?;
    let provider = match cfg[PROVIDER].as_str() {
        Some("edge") => "edge_cdp_profile",
        Some("chrome") => "cdp",
        None => "persistent_profile",
        _ => bail!("已保存的浏览器不受此 Reader 版本支持"),
    };
    let config = contained(data(app), &dir.join("reader.json"), false)?;
    let rendered = json!({"managed_by":"yangmao-ops","reader":{"browser_provider":provider,
        "profile_root":paths[0].strip_prefix(&dir)?,"cache_dir":paths[1].strip_prefix(&dir)?,
        "receipt_dir":paths[2].strip_prefix(&dir)?}});
    let unchanged = if config.is_file() {
        let previous: Value = serde_json::from_slice(&fs::read(&config)?)?;
        ensure!(
            previous["managed_by"] == "yangmao-ops",
            "存在用户管理的 reader.json；宿主不会覆盖"
        );
        previous == rendered
    } else {
        false
    };
    if !unchanged {
        let name = format!(
            "reader-host-{}.tmp",
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        let temp = ConfigFile(dir.join(name));
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp.0)?;
        serde_json::to_writer(&mut out, &rendered)?;
        out.sync_all()?;
        drop(out);
        fs::rename(&temp.0, &config)?;
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(contained(data(app), &dir.join("sidecar.log"), false)?)?;
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = socket.local_addr()?.port();
    let mut cmd = command(app, &root, &dir)?;
    cmd.args(["-m", "pyaireader.sidecar", "--host", "127.0.0.1", "--port"])
        .arg(port.to_string())
        .arg("--config")
        .arg(&config)
        .stdout(log.try_clone()?)
        .stderr(log);
    drop(socket);
    let mut p = Sidecar {
        p: Process::start(&mut cmd)?,
        port,
        edge: None,
        last_read: None,
        last_error: None,
        last_browser_read: None,
        last_browser_error: None,
    };
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match p.health(m) {
            Ok(v) => {
                ensure!(
                    v["success"] == true && v["status"] == "ready",
                    "Reader 启动后依赖不足：{}",
                    v["error"]["message"]
                );
                ensure!(
                    v["config"]["reader"]["browser_provider"] == provider,
                    "Reader 未应用浏览器设置"
                );
                for (key, path) in ["profile_root", "cache_dir", "receipt_dir"]
                    .into_iter()
                    .zip(&paths)
                {
                    let actual = v["config"]["reader"][key]
                        .as_str()
                        .context("Reader 未回读目录配置")?;
                    ensure!(
                        FsPath::new(actual).canonicalize()? == path.canonicalize()?,
                        "Reader 目录配置回读不一致：{key}"
                    );
                }
                return Ok(p);
            }
            Err(e) => {
                if p.p.child.try_wait()?.is_some() || Instant::now() >= until {
                    return Err(e).context("Reader 未就绪，请查看 sidecar.log");
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
