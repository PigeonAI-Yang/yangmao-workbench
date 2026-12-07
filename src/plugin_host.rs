use crate::{connection, invalid, same_host, ApiResult, App};
use anyhow::{bail, ensure, Context, Result};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path as FsPath, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod local_install;
mod reader;
pub(crate) mod snapshot_report;
pub(crate) use local_install::install_local;
use reader::{launch, precheck, Sidecar};

pub(crate) const READER: &str = "yangmao.reader.pyaireader";
const PROTOCOL: &str = "yangmao.reader.sidecar.v1";
const PROVIDER: &str = "reader.browser_provider";
const DIRS: [(&str, &str); 3] = [
    ("reader.profile_root", "profiles"),
    ("reader.cache_dir", "cache"),
    ("reader.receipt_dir", "receipts"),
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    id: String,
    display_name: String,
    version: String,
    kind: String,
    entry: Entry,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    dependencies: Value,
    #[serde(default)]
    routes: Vec<String>,
    #[serde(default)]
    data_dir: Option<String>,
    #[serde(default)]
    uninstall: Uninstall,
    #[serde(default)]
    protocol: Option<Protocol>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Entry {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    working_dir: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Protocol {
    schema_version: String,
    health_path: String,
    read_path: String,
    stop_path: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Uninstall {
    #[serde(default = "remove")]
    mode: String,
    #[serde(default = "yes")]
    preserve_data: bool,
}
fn remove() -> String {
    "remove".into()
}
fn yes() -> bool {
    true
}
impl Default for Uninstall {
    fn default() -> Self {
        Self {
            mode: remove(),
            preserve_data: true,
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Runtime(Arc<Mutex<Option<Sidecar>>>);

pub(crate) fn managed_browser_running(app: &App) -> bool {
    app.plugin_runtime
        .0
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(Sidecar::has_live_browser)
}

pub(crate) fn stop_for_update(app: &App) {
    if let Some(reader) = app.plugin_runtime.0.lock().unwrap().take() {
        reader.stop();
    }
}

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS plugins (id TEXT PRIMARY KEY, manifest TEXT NOT NULL, state TEXT NOT NULL, root TEXT NOT NULL, installed_at TEXT NOT NULL, updated_at TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS plugin_versions (id TEXT NOT NULL, version TEXT NOT NULL, manifest TEXT NOT NULL, saved_at TEXT NOT NULL, PRIMARY KEY(id, version));
    CREATE TABLE IF NOT EXISTS plugin_audit (id INTEGER PRIMARY KEY AUTOINCREMENT, plugin_id TEXT NOT NULL, action TEXT NOT NULL, old_version TEXT, new_version TEXT, result TEXT NOT NULL, error TEXT, actor TEXT NOT NULL, at TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS host_config (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL);")?;
    Ok(())
}
fn id_ok(s: &str) -> bool {
    let first = s.split('.').next().unwrap_or("");
    !s.is_empty()
        && s.len() <= 128
        && s.split('.').all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
        })
        && !matches!(first, "con" | "prn" | "aux" | "nul")
        && !(first.len() == 4
            && (first.starts_with("com") || first.starts_with("lpt"))
            && first.as_bytes()[3].is_ascii_digit())
}
fn validate(m: &Manifest) -> Result<()> {
    ensure!(
        m.schema_version == 1
            && id_ok(&m.id)
            && !m.display_name.trim().is_empty()
            && m.version.split('.').count() == 3
            && m.version.split('.').all(|p| p.parse::<u32>().is_ok()
                && p.bytes().all(|b| b.is_ascii_digit())
                && (p.len() == 1 || !p.starts_with('0'))),
        "manifest 标识、版本或名称无效"
    );
    ensure!(
        matches!(
            m.kind.as_str(),
            "required-reader" | "optional" | "platform-adapter"
        ) && (m.id == READER) == (m.kind == "required-reader"),
        "插件类型与 ID 不匹配"
    );
    ensure!(
        m.data_dir
            .as_deref()
            .is_none_or(|p| p == format!("{{data_root}}/plugins/{}", m.id)),
        "data_dir 必须指向插件专属目录"
    );
    ensure!(
        m.entry
            .working_dir
            .as_deref()
            .is_none_or(|p| p == "{plugin_root}"),
        "不支持此工作目录"
    );
    if m.id == READER {
        ensure!(
            m.protocol
                .as_ref()
                .is_some_and(|p| p.schema_version == PROTOCOL
                    && p.health_path == "/reader.health"
                    && p.read_path == "/reader.read"
                    && p.stop_path == "/reader.stop")
                && m.entry.command == "uv"
                && m.entry.args
                    == [
                        "run",
                        "--project",
                        "{plugin_root}",
                        "python",
                        "-m",
                        "pyaireader.sidecar",
                        "--config",
                        "{plugin_data}/reader.json"
                    ]
                && m.uninstall.mode == "disable-only",
            "Reader 入口或协议不受支持"
        );
    } else {
        let relative = |s: &str| {
            !s.is_empty()
                && s.split(['/', '\\']).all(|p| {
                    !p.is_empty()
                        && p != "."
                        && p != ".."
                        && !p.contains(':')
                        && !p.ends_with(['.', ' '])
                })
        };
        ensure!(
            m.protocol.is_none()
                && relative(&m.entry.command)
                && m.entry.args.iter().all(|p| relative(p)),
            "入口越界或协议不受支持"
        );
    }
    Ok(())
}
pub(crate) fn contained(root: &FsPath, path: &FsPath, create: bool) -> Result<PathBuf> {
    let relative = path.strip_prefix(root).context("路径超出插件目录")?;
    let mut p = root.to_owned();
    for part in relative.components() {
        let std::path::Component::Normal(name) = part else {
            bail!("路径含父目录");
        };
        ensure!(
            !name.to_string_lossy().contains(':') && !name.to_string_lossy().ends_with(['.', ' ']),
            "路径组件无效"
        );
        p.push(name);
        match fs::symlink_metadata(&p) {
            Ok(m) => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    ensure!(m.file_attributes() & 0x400 == 0, "路径含重解析点");
                }
                ensure!(
                    !m.file_type().is_symlink() && (!create || m.is_dir()),
                    "路径含链接或不是目录"
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    fs::create_dir(&p)?;
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(p)
}
fn release(app: &App, m: &Manifest) -> Result<PathBuf> {
    validate(m)?;
    let base = programs(app, &m.id);
    let p = base.join(&m.id).join(&m.version);
    let disk: Manifest = serde_json::from_slice(
        &fs::read(contained(&base, &p.join("plugin.json"), false)?)
            .context("缺少本机预置发行目录的 plugin.json")?,
    )?;
    ensure!(&disk == m, "请求的 manifest 与本机预置发行文件不一致");
    if m.id == snapshot_report::ID {
        snapshot_report::check(app, m, &p)?;
        return Ok(p);
    }
    let path = if m.id == READER {
        p.join("src/pyaireader/sidecar.py")
    } else {
        p.join(&m.entry.command)
    };
    ensure!(
        contained(&base, &path, false)?.is_file(),
        "缺少预置入口文件"
    );
    Ok(p)
}
fn programs(app: &App, id: &str) -> PathBuf {
    if id == READER {
        if let Some(bundle) = app.reader_bundle.as_ref().or(app.installed.as_ref()) {
            return bundle.root.join("plugins");
        }
    }
    app.plugin_root.clone()
}
fn bundled_reader(bundle: &crate::installed::Bundle) -> Result<(Manifest, PathBuf)> {
    let release = bundle
        .root
        .join("plugins")
        .join(READER)
        .join(&bundle.release.reader_version);
    let path = contained(&bundle.root, &release.join("plugin.json"), false)?;
    let m: Manifest =
        serde_json::from_slice(&fs::read(path)?).context("随版 Reader manifest 无效")?;
    validate(&m)?;
    ensure!(
        m.id == READER && m.version == bundle.release.reader_version,
        "必装 Reader 与发行清单不一致"
    );
    Ok((m, release))
}

fn compatible_reader_upgrade(old: &Manifest, next: &Manifest) -> Result<()> {
    use crate::installed_version::version;
    validate(old)?;
    validate(next)?;
    ensure!(
        old.id == READER && next.id == READER && old.protocol == next.protocol,
        "随版 Reader 标识或协议与当前登记不兼容"
    );
    let old_version = version(&old.version).context("已登记 Reader 版本号无效")?;
    let next_version = version(&next.version).context("随版 Reader 版本号无效")?;
    ensure!(
        next_version > old_version || next == old,
        "随版 Reader 禁止降级或修改已登记的同版本 manifest"
    );
    Ok(())
}

fn registered_reader(c: &Connection) -> Result<Option<(Manifest, String)>> {
    let row: Option<(String, String)> = c
        .query_row(
            "SELECT manifest,state FROM plugins WHERE id=?1",
            [READER],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(raw, state)| {
        ensure!(
            matches!(state.as_str(), "enabled" | "disabled"),
            "已登记 Reader 的启停状态无效"
        );
        Ok((serde_json::from_str(&raw)?, state))
    })
    .transpose()
}

#[cfg(windows)]
pub(crate) fn verify_bundled_reader_update(
    current: &crate::installed::Bundle,
    next: &crate::installed::Bundle,
) -> Result<()> {
    let retained = crate::rollback::reader_bundle(current)?;
    let (old, _) = bundled_reader(retained.as_ref().unwrap_or(current))?;
    let (target, _) = bundled_reader(next)?;
    let c = Connection::open_with_flags(
        current.database_path()?,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (registered, _) = registered_reader(&c)?.context("当前安装版缺少必装 Reader 的登记")?;
    ensure!(registered == old, "当前登记与旧版 Reader 发行文件不符");
    compatible_reader_upgrade(&registered, &target)
}

pub(crate) fn register_bundled(app: &App) -> Result<()> {
    let Some(bundle) = app.reader_bundle.as_ref().or(app.installed.as_ref()) else {
        return Ok(());
    };
    let (target, path) = bundled_reader(bundle)?;
    let mut c = connection(&app.db)?;
    let tx = c.transaction()?;
    let resume = match registered_reader(&tx)? {
        None => {
            insert(&tx, &target, &path)?;
            false
        }
        Some((old, state)) => {
            compatible_reader_upgrade(&old, &target)?;
            if target.version != old.version {
                save_plugin(&tx, &old, &target, &state, &path)?;
                audit(
                    &tx,
                    READER,
                    "upgrade",
                    Some(&old.version),
                    Some(&target.version),
                    "success",
                    None,
                )?;
            } else {
                tx.execute(
                    "UPDATE plugins SET root=?1 WHERE id=?2 AND root<>?1",
                    params![path.to_string_lossy(), READER],
                )?;
            }
            state == "enabled"
        }
    };
    tx.commit()?;
    if resume {
        // Resume the sidecar only. Opening a managed browser still requires the user's enable operation.
        match launch(app, &c, &target) {
            Ok(reader) => *app.plugin_runtime.0.lock().unwrap() = Some(reader),
            Err(e) => eprintln!("恢复已启用的 Reader 失败：{e:#}"),
        }
    }
    Ok(())
}
fn save_plugin(
    c: &Connection,
    old: &Manifest,
    target: &Manifest,
    state: &str,
    root: &FsPath,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    if target.version != old.version {
        c.execute(
            "INSERT OR REPLACE INTO plugin_versions(id,version,manifest,saved_at) VALUES(?,?,?,?)",
            params![old.id, old.version, serde_json::to_string(old)?, now],
        )?;
    }
    c.execute(
        "UPDATE plugins SET manifest=?,state=?,root=?,updated_at=? WHERE id=?",
        params![
            serde_json::to_string(target)?,
            state,
            root.to_string_lossy(),
            now,
            target.id
        ],
    )?;
    Ok(())
}
fn insert(c: &Connection, m: &Manifest, root: &FsPath) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    c.execute("INSERT INTO plugins(id,manifest,state,root,installed_at,updated_at) VALUES(?,?,'disabled',?,?,?)",
        params![m.id,serde_json::to_string(m)?,root.to_string_lossy(),now,now])?;
    audit(c, &m.id, "install", None, Some(&m.version), "success", None)
}
fn data(app: &App) -> &FsPath {
    app.db.parent().expect("absolute database path")
}
fn plugin_data(app: &App) -> PathBuf {
    data(app).join("plugins").join(READER)
}
fn reader_directory(app: &App, raw: &str, create: bool) -> Result<PathBuf> {
    let input = FsPath::new(raw);
    ensure!(input.is_absolute(), "Reader 路径须为绝对目录");
    #[cfg(windows)]
    let normalized = match (input.components().next(), data(app).components().next()) {
        (
            Some(std::path::Component::Prefix(input_prefix)),
            Some(std::path::Component::Prefix(root_prefix)),
        ) => match (input_prefix.kind(), root_prefix.kind()) {
            (std::path::Prefix::Disk(a), std::path::Prefix::VerbatimDisk(b))
                if a.eq_ignore_ascii_case(&b) =>
            {
                PathBuf::from(format!(r"\\?\{}:{}", b as char, &raw[2..]))
            }
            _ => input.to_owned(),
        },
        _ => input.to_owned(),
    };
    #[cfg(not(windows))]
    let normalized = input.to_owned();
    let root = plugin_data(app);
    ensure!(
        normalized.starts_with(&root) && normalized != root,
        "Reader 路径须位于插件专属数据目录内"
    );
    ensure!(
        !normalized.exists() || normalized.is_dir(),
        "Reader 路径不是目录"
    );
    contained(data(app), &normalized, create)
}
fn configured(c: &Connection, app: &App) -> Result<Value> {
    let mut v = json!({"plugin_root":app.plugin_root,"data_root":data(app)});
    for (key, name) in DIRS {
        v[key] = json!(plugin_data(app).join(name));
    }
    let mut s = c.prepare("SELECT key,value FROM host_config WHERE key LIKE 'reader.%'")?;
    for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (k, val) = r?;
        if k == PROVIDER || DIRS.iter().any(|(key, _)| *key == k) {
            v[k] = json!(val);
        }
    }
    Ok(v)
}
fn records(c: &Connection) -> Result<Vec<(Manifest, String)>> {
    let mut s = c.prepare("SELECT manifest,state FROM plugins ORDER BY id")?;
    let rows = s
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .map(|row| {
            let (raw, state) = row?;
            Ok((serde_json::from_str(&raw)?, state))
        })
        .collect();
    rows
}
fn audit(
    c: &Connection,
    id: &str,
    action: &str,
    old: Option<&str>,
    new: Option<&str>,
    result: &str,
    error: Option<&str>,
) -> Result<()> {
    c.execute("INSERT INTO plugin_audit(plugin_id,action,old_version,new_version,result,error,actor,at) VALUES(?,?,?,?,?,?,?,?)",
        params![id,action,old,new,result,error,"local-user",Utc::now().to_rfc3339()])?;
    Ok(())
}
fn fail(status: StatusCode, e: impl std::fmt::Display) -> crate::ApiError {
    invalid(status, &e.to_string())
}
async fn block<T: Send + 'static>(
    f: impl FnOnce() -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(anyhow::Error::from)?
}
fn parse(raw: Value) -> ApiResult<Manifest> {
    let m = serde_json::from_value(raw).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    validate(&m).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(m)
}

pub(crate) async fn config(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    Ok(Json(configured(&connection(&app.db)?, &app)?))
}
pub(crate) async fn set_config(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    block(move || {
        let input = body
            .as_object()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "需要非空配置对象"))?;
        let processes = app
            .plugin_runtime
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("插件监护不可用"))?;
        if processes.is_some() {
            return Err(invalid(StatusCode::CONFLICT, "请先停用 Reader 再修改配置"));
        }
        for (k, v) in input {
            let v = v
                .as_str()
                .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "配置值须为字符串"))?;
            if k == PROVIDER {
                if !matches!(v, "edge" | "chrome") {
                    return Err(invalid(
                        StatusCode::BAD_REQUEST,
                        "此 Reader 版本只支持 Edge 或 Chrome 专用 profile；Firefox 暂不支持",
                    ));
                }
            } else if DIRS.iter().any(|(key, _)| key == k) {
                reader_directory(&app, v, false).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
            } else {
                return Err(fail(
                    StatusCode::BAD_REQUEST,
                    format!("不支持的配置项：{k}"),
                ));
            }
        }
        let mut c = connection(&app.db)?;
        let tx = c.transaction()?;
        for (k, v) in input {
            tx.execute(
                "INSERT OR REPLACE INTO host_config(key,value,updated_at) VALUES(?,?,?)",
                params![k, v.as_str(), Utc::now().to_rfc3339()],
            )?;
        }
        let applied = configured(&tx, &app)?;
        tx.commit()?;
        Ok(Json(applied))
    })
    .await
}
pub(crate) async fn list(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let rows:Vec<_>=records(&connection(&app.db)?)?.into_iter().map(|(mut m,state)|{
        m.uninstall.preserve_data=true;
        json!({"id":m.id,"root":programs(&app,&m.id).join(&m.id).join(&m.version),"manifest":m,"state":state})
    }).collect();
    Ok(Json(json!({"plugins":rows})))
}
pub(crate) async fn install(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    same_host(&app, &h)?;
    let m = parse(body.get("manifest").cloned().unwrap_or(body))?;
    block(move || {
        let _guard = app
            .plugin_runtime
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("插件监护不可用"))?;
        let mut c = connection(&app.db)?;
        let result = if records(&c)?.iter().any(|(old, _)| old.id == m.id) {
            Err(anyhow::anyhow!("插件已登记"))
        } else {
            release(&app, &m)
        };
        let path = match result {
            Ok(path) => path,
            Err(e) => {
                audit(
                    &c,
                    &m.id,
                    "install",
                    None,
                    Some(&m.version),
                    "blocked",
                    Some(&e.to_string()),
                )?;
                return Err(fail(StatusCode::CONFLICT, e));
            }
        };
        let tx = c.transaction()?;
        insert(&tx, &m, &path)?;
        tx.commit()?;
        Ok((
            StatusCode::CREATED,
            Json(json!({"id":m.id,"state":"disabled","plugin":m})),
        ))
    })
    .await
}

pub(crate) async fn action(
    Path((id, action)): Path<(String, String)>,
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    if action == "edge-probe" && !app.isolated_api {
        return Err(invalid(
            StatusCode::NOT_FOUND,
            "仅隔离实例提供 Edge 联验入口",
        ));
    }
    block(move||{
        let mut runtime=app.plugin_runtime.0.lock().map_err(|_|anyhow::anyhow!("插件监护不可用"))?;
        let mut c=connection(&app.db)?;
        let (m,state)=records(&c)?.into_iter().find(|(m,_)|m.id==id).ok_or_else(||invalid(StatusCode::NOT_FOUND,"插件未登记"))?;
        if matches!(action.as_str(),"probe"|"edge-probe")&&id==READER{
            return runtime.as_mut().filter(|_|state=="enabled").ok_or_else(||invalid(StatusCode::CONFLICT,"Reader 未运行"))?
                .probe(&app,&c,&m,action=="edge-probe").map(Json).map_err(|e|fail(StatusCode::BAD_GATEWAY,e));
        }
        let mut target=m.clone();
        let mut dest=state.as_str();
        let mut retired=None;
        let mut next=None;
        let plan:Result<()>= (||{
            match action.as_str(){
                "enable"=>{
                    if id==READER {
                        if !runtime.as_mut().is_some_and(|p|p.health(&m).is_ok_and(|v|v["success"]==true)){
                            if let Some(p)=runtime.take(){p.stop();}
                            let mut p=launch(&app,&c,&m)?;
                            p.ensure_browser(&app,&c)?;
                            next=Some(p);
                        }else if let Some(p)=runtime.as_mut(){
                            p.ensure_browser(&app,&c)?;
                        }
                    }else if id==snapshot_report::ID{
                        release(&app,&m)?;
                    }else{bail!("此插件没有宿主支持的运行协议");}
                    dest="enabled";
                }
                "disable"=>{dest="disabled";}
                "upgrade"|"rollback"=>{
                    target=if action=="upgrade"{
                        serde_json::from_value(body.get("manifest").cloned().context("缺少新版 manifest")?)?
                    }else{
                        let raw:String=c.query_row("SELECT manifest FROM plugin_versions WHERE id=?1 AND version<>?2 AND (?3 IS NULL OR version=?3) ORDER BY saved_at DESC LIMIT 1",
                            params![id,m.version,body["version"].as_str()],|r|r.get(0)).optional()?.context("找不到旧版本")?;
                        serde_json::from_str(&raw)?
                    };
                    ensure!(target.id==id&&target.kind==m.kind&&target.version!=m.version,"插件标识、类型或版本不匹配");
                    release(&app,&target)?;
                    if state=="enabled" && id==READER {next=Some(launch(&app,&c,&target)?);}
                }
                "uninstall"=>{
                    ensure!(m.kind!="required-reader"&&id!=READER&&m.uninstall.mode!="disable-only","该插件只能停用");
                    ensure!(id_ok(&id),"插件 ID 无效");
                    let from=contained(&app.plugin_root,&app.plugin_root.join(&id),false)?;
                    if from.exists(){
                        let to=app.plugin_root.join(format!(".retired-{id}-{}",Utc::now().timestamp_nanos_opt().unwrap_or_default()));
                        fs::rename(&from,&to)?;
                        retired=Some((from,to));
                    }
                    dest="uninstalled";
                }
                "migrate"=>bail!("此发行未提供受支持的数据迁移"),
                _=>bail!("未知插件操作"),
            }
            Ok(())
        })();
        if let Err(e)=plan{
            let reason=format!("{e:#}");
            audit(&c,&id,&action,Some(&m.version),Some(&target.version),"blocked",Some(&reason))?;
            return Err(fail(StatusCode::CONFLICT,reason));
        }
        let saved:Result<()>= (||{
            let tx=c.transaction()?;
            if dest=="uninstalled"{
                tx.execute("DELETE FROM plugins WHERE id=?",[&id])?;
                tx.execute("DELETE FROM plugin_versions WHERE id=?",[&id])?;
            }else{
                save_plugin(&tx,&m,&target,dest,&programs(&app,&id).join(&id).join(&target.version))?;
            }
            audit(&tx,&id,&action,Some(&m.version),(dest!="uninstalled").then_some(target.version.as_str()),"success",None)?;
            tx.commit()?;
            Ok(())
        })();
        if let Err(e)=saved{
            if let Some((from,to))=retired{fs::rename(to,from).context("数据库写入失败且程序目录无法复位")?;}
            return Err(e.into());
        }
        if let (Some(p),Some(previous))=(next.as_mut(),runtime.as_mut()){
            p.inherit_browser(previous);
        }
        if id==READER&&(action=="disable"||next.is_some()){
            if let Some(p)=std::mem::replace(&mut *runtime,next){p.stop();}
        }
        let managed_browser=(id==READER).then(||runtime.as_ref().and_then(Sidecar::managed_browser)).flatten();
        Ok(Json(json!({"id":id,"state":dest,"version":target.version,"data_preserved":true,"managed_browser":managed_browser})))
    }).await
}

pub(crate) async fn audit_log(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let c = connection(&app.db)?;
    let mut s=c.prepare("SELECT plugin_id,action,old_version,new_version,result,error,actor,at FROM plugin_audit ORDER BY id DESC LIMIT 200")?;
    let rows=s.query_map([],|r|Ok(json!({"plugin_id":r.get::<_,String>(0)?,"action":r.get::<_,String>(1)?,"old_version":r.get::<_,Option<String>>(2)?,"new_version":r.get::<_,Option<String>>(3)?,"result":r.get::<_,String>(4)?,"error":r.get::<_,Option<String>>(5)?,"actor":r.get::<_,String>(6)?,"at":r.get::<_,String>(7)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(json!({"audit":rows})))
}
pub(crate) async fn health(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    block(move||{
        let mut runtime=app.plugin_runtime.0.lock().map_err(|_|anyhow::anyhow!("插件监护不可用"))?;
        let c=connection(&app.db)?;
        let cfg=configured(&c,&app)?;
        let mut items=Vec::new();
        for (m,state) in records(&c)?{
            let verified=release(&app,&m);
            let mut missing=Vec::new();
            let mut running=false;
            let mut status=if state=="disabled"{"disabled"}else{"sidecar_unavailable"};
            let mut ext=Value::Null;
            let report_available=m.id==snapshot_report::ID&&state=="enabled"&&verified.is_ok();
            if report_available{status="healthy";}
            if m.id==READER{
                let mut reason=verified.as_ref().err().map(ToString::to_string).unwrap_or_else(||if state=="disabled"{"Reader 已停用".into()}else{"Reader 未运行，请重新启用".into()});
                let mut last=None;
                let mut last_browser=None;
                let mut managed_browser=None;
                let mut reported=None;
                let mut readable=None;
                if let Some(p)=runtime.as_mut().filter(|_|state=="enabled"){
                    managed_browser=p.managed_browser();
                    match p.health(&m){
                        Ok(v)=>{
                            running=true;
                            for d in v["dependencies"].as_array().into_iter().flatten().filter(|d|d["available"]==false){
                                missing.push(json!({"dependency":d["name"],"reason":d["detail"]}));
                            }
                            status=if v["success"]==true{"healthy"}else{"missing_dependency"};
                            if status=="healthy"{
                                if managed_browser.as_ref().is_some_and(|v|v["running"]==true){
                                    last_browser=p.last_browser_read.clone();
                                }
                                last=p.last_read.clone().max(last_browser.clone());
                                readable=if last.is_some(){Some(true)}else{p.last_error.as_ref().or(p.last_browser_error.as_ref()).map(|_|false)};
                                reason=if last_browser.is_some(){"专用 Edge 已读取隔离样页；未验证账号登录".into()}
                                    else if last.is_some(){"仅验证匿名 HTTP；浏览器读取和登录态未验证".into()}
                                    else if cfg[PROVIDER]=="edge" && !managed_browser.as_ref().is_some_and(|v|v["running"]==true){
                                        "专用 Edge 未运行，请停用后重新启用 Reader".into()
                                    }else{p.last_browser_error.clone().or_else(||p.last_error.clone()).unwrap_or("进程健康，尚无网页读取回执".into())};
                            }else{
                                p.last_read=None;
                                p.last_browser_read=None;
                                readable=Some(false);
                                reason=v["error"]["message"].as_str().unwrap_or("Reader 运行依赖缺失").into();
                            }
                            reported=Some(v);
                        }
                        Err(e)=>{p.last_read=None;p.last_browser_read=None;reason=e.to_string();}
                    }
                }else if let Ok(path)=&verified{
                    match precheck(&app,path){
                        Ok(v)=>for d in v["checks"].as_array().into_iter().flatten().filter(|d|d["ok"]==false&&d["required"]==true){
                            missing.push(json!({"dependency":d["name"],"reason":d["detail"]}));
                        },
                        Err(e)=>missing.push(json!({"dependency":"reader_preflight","reason":e.to_string()})),
                    }
                    if !missing.is_empty(){status="missing_dependency";}
                }
                ext=json!({"reported":reported.is_some(),"version":reported.as_ref().and_then(|v|v["plugin"]["version"].as_str()),
                    "can_read":readable,"last_successful_read_at":last,"reason":reason,"configured_browser_provider":cfg[PROVIDER],
                    "browser_provider":reported.as_ref().and_then(|v|v["config"]["reader"]["browser_provider"].as_str()),
                    "browser_verified":last_browser.is_some(),"last_successful_browser_read_at":last_browser,"managed_browser":managed_browser});
            }
            items.push(json!({"id":m.id,"state":state,"status":status,"installed":verified.is_ok(),"running":running,
                "entry_exists":verified.is_ok(),"missing":missing,"capabilities":m.capabilities,"reader":ext,
                "capability_href":report_available.then_some("/api/plugins/yangmao.report.snapshot-coverage/report")}));
        }
        Ok(Json(json!({"plugins":items})))
    }).await
}
pub(crate) async fn preflight(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    block(move||{
        let c=Connection::open_with_flags(&app.db,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let integrity:String=c.query_row("PRAGMA quick_check(1)",[],|r|r.get(0))?;
        let has_data:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM snapshots)",[],|r|r.get(0))?;
        let mut items=Vec::new();
        let read=["web.read","evidence.receipt"];
        let mut add=|key:&str,group:&str,label:&str,status:&str,detail:Value,affects:&[&str]|{
            items.push(json!({"key":key,"group":group,"label":label,"status":status,"detail":detail,"affects":affects}));
        };
        add("host","core","工作台进程","pass",json!(std::env::consts::OS),&[]);
        add("assets","core","前端入口",if app.assets.join("index.html").is_file(){"pass"}else{"missing"},json!(app.assets),&[]);
        add("db","database","工作台数据",if integrity=="ok"&&has_data{"pass"}else{"degraded"},
            json!(if has_data{integrity.as_str()}else{"库中没有业务快照"}),&[]);
        let mut browsers=crate::browser_routing::discover();
        if let Some(list)=browsers.as_array_mut(){
            for browser in list{
                let name=browser["engine"].as_str().unwrap_or_default();
                add(name,"browser",name,if browser["installed"]==true{"pass"}else{"missing"},browser["executable"].clone(),&["browser.read"]);
                browser["path"]=browser["executable"].clone();
            }
        }
        let cfg=configured(&c,&app)?;
        let sel=cfg[PROVIDER].as_str();
        let found=sel.is_some_and(|sel|browsers.as_array().into_iter().flatten().any(|v|v["engine"]==sel&&v["installed"]==true));
        add("reader.browser_provider","browser","Reader 浏览器选择",if found{"degraded"}else{"missing"},
            json!(match (sel,found){(Some(_),true)=>"已保存选择；实际绑定和登录态未验证",(Some(_),false)=>"所选浏览器未发现",(None,_)=>"未配置"}),&["browser.read"]);
        let registered=records(&c)?.into_iter().find(|(m,_)|m.id==READER);
        let checked=registered.ok_or_else(||anyhow::anyhow!("Reader 未登记")).and_then(|(m,_)|release(&app,&m));
        match checked{
            Ok(root)=>{
                add("reader_release","plugins","Reader 发行文件","pass",json!(root),&read);
                match precheck(&app,&root){
                    Ok(report)=>for check in report["checks"].as_array().into_iter().flatten(){
                        let name=check["name"].as_str().unwrap_or("reader");
                        let ok=check["ok"]==true;
                        add(name,"reader",name,if ok{"pass"}else if check["required"]==true{"missing"}else{"degraded"},
                            if ok{check.get("version").or_else(||check.get("path")).cloned().unwrap_or(Value::Null)}else{check["detail"].clone()},&read);
                    },
                    Err(e)=>add("reader_preflight","reader","Reader 运行预检","missing",json!(e.to_string()),&read),
                }
            }
            Err(e)=>add("reader_release","plugins","Reader 发行文件","missing",json!(e.to_string()),&read),
        }
        let count=|status:&str|items.iter().filter(|v|v["status"]==status).count();
        Ok(Json(json!({"generated_at":Utc::now().to_rfc3339(),"summary":{"pass":count("pass"),"missing":count("missing"),"degraded":count("degraded")},"items":items,"browsers":browsers})))
    }).await
}
