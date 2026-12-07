mod article_delivery;
mod article_repair;
mod article_transport;
mod x_post_metrics;
mod daily_script;
mod writing_source;
mod writer_assets;
mod x_dispatch;
mod browser_work;
mod browser_routing;
mod extension_jobs;
mod calendar;
mod checks;
mod external_task_results;
mod x_thread;
mod firefox_identity;
mod firefox_observer;
mod growth_policy;
mod task_parameters;
mod growth_observation;
mod handoff;
mod import;
mod insights;
mod jobs;
mod layout;
mod manual_x;
mod morning_public;
mod morning_round;
mod morning_schedule;
mod morning_x;
mod morning_w1;
mod w1_opening;
mod w1_control;
mod workbench_host;
mod plugin_host;
mod installed;
mod installed_version;
mod rollback;
mod update;
mod video_x;
mod video_creator;
mod prefill;
mod process;
mod public_read;
mod relationship;
mod relationship_parity;
mod relationship_schedule;
mod review;
mod social_overview;
mod task_admin;
mod timeline;
mod topics;
mod video_metrics;
mod window;
mod work_handoffs;
mod x_edge;
mod x_source;

use anyhow::{bail, Context, Result};
use axum::{
    body::Bytes,
    extract::{Path as Route, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{Read, Write},
    net::{SocketAddrV4, TcpStream},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
struct App {
    db: PathBuf,
    assets: PathBuf,
    docs: PathBuf,
    reader: PathBuf,
    port: u16,
    daily: bool,
    host_control: Option<PathBuf>,
    task_clock: bool,
    video_clock: bool,
    video_bili_chrome: bool,
    video_x_live: bool,
    video_creator_live: bool,
    growth_observer: bool,
    relationship_legacy_baseline: bool,
    x_dispatch_fixture: bool,
    x_short_live: bool,
    w1: morning_w1::Execution,
    w1_busy: Arc<std::sync::atomic::AtomicBool>,
    forum_w2_native: bool,
    round_source_busy: Arc<std::sync::atomic::AtomicBool>,
    firefox_observer: Option<firefox_observer::Config>,
    observed_firefox: Arc<std::sync::Mutex<std::collections::HashMap<i64, firefox_observer::Observer>>>,
    shared_metrics: Arc<std::sync::Mutex<std::collections::HashMap<String, firefox_observer::SharedMetricsObserver>>>,
    plugin_root: PathBuf,
    plugin_runtime: plugin_host::Runtime,
    isolated_api: bool,
    installed: Option<installed::Bundle>,
    reader_bundle: Option<installed::Bundle>,
    updater: Option<Arc<update::Updater>>,
}

fn daily_database(db: &Path) -> bool {
    fn identity(path: &Path) -> Option<PathBuf> {
        path.canonicalize().ok().or_else(|| Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?)))
    }
    let daily = Path::new(".").join("state/ops.sqlite3");
    identity(db).zip(identity(&daily)).is_some_and(|(active, expected)| active == expected)
}

fn connection(db: &Path) -> Result<Connection> {
    if let Some(dir) = db.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let c = Connection::open(db)?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    c.execute_batch("PRAGMA journal_mode=WAL;
        PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS snapshots(day TEXT PRIMARY KEY, body TEXT NOT NULL, rev INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS drafts(day TEXT NOT NULL, fact TEXT NOT NULL, channel TEXT NOT NULL,
          owner TEXT NOT NULL, fact_snapshot TEXT NOT NULL, PRIMARY KEY(day,fact,channel));
        CREATE TABLE IF NOT EXISTS draft_versions(day TEXT NOT NULL, fact TEXT NOT NULL, channel TEXT NOT NULL,
          rev INTEGER NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, saved_at TEXT NOT NULL,
          PRIMARY KEY(day,fact,channel,rev), FOREIGN KEY(day,fact,channel) REFERENCES drafts(day,fact,channel));")?;
    // 独立稿号：同一来源可铸多张稿，键不透明，来源关联是独立的两列。
    // SQLite 没有 ADD COLUMN IF NOT EXISTS，先查 pragma 再迁；存量旧稿
    // 这两列为 NULL，语义等价于 source_day=day、source_key=fact，不需要回填。
    {
        let mut existing = std::collections::BTreeSet::new();
        let mut pragma = c.prepare("PRAGMA table_info(drafts)")?;
        let columns = pragma.query_map([], |r| r.get::<_, String>(1))?;
        for name in columns {
            existing.insert(name?);
        }
        drop(pragma);
        for (column, ddl) in [
            ("source_day", "ALTER TABLE drafts ADD COLUMN source_day TEXT"),
            ("source_key", "ALTER TABLE drafts ADD COLUMN source_key TEXT"),
        ] {
            if !existing.contains(column) {
                c.execute_batch(ddl)?;
            }
        }
    }
    jobs::schema(&c)?;
    browser_work::schema(&c)?;
    x_dispatch::schema(&c)?;
    extension_jobs::schema(&c)?;
    morning_round::x_lists::intake_schema(&c)?;
    x_thread::schema(&c)?;
    article_repair::schema(&c)?;
    article_transport::schema(&c)?;
    x_post_metrics::schema(&c)?;
    browser_routing::schema(&c)?;
    review::schema(&c)?;
    layout::schema(&c)?;
    manual_x::schema(&c)?;
    calendar::schema(&c)?;
    topics::schema(&c)?;
    handoff::schema(&c)?;
    morning_public::schema(&c)?;
    morning_round::schema(&c)?;
    task_parameters::schema(&c)?;
    morning_w1::schema(&c)?;
    morning_schedule::schema(&c)?;
    morning_x::schema(&c)?;
    work_handoffs::schema(&c)?;
    relationship::schema(&c)?;
    relationship_schedule::schema(&c)?;
    growth_policy::schema(&c)?;
    growth_observation::schema(&c)?;
    video_metrics::schema(&c)?;
    plugin_host::schema(&c)?;
    video_x::schema(&c)?;
    task_admin::schema(&c)?;
    Ok(c)
}

fn put_snapshot(c: &Connection, date: &str, source: Value) -> Result<Value> {
    let tx = c.unchecked_transaction()?;
    let counts = source["counts"].clone();
    let n = tx.execute(
        "INSERT INTO snapshots VALUES (?1,?2,1)
      ON CONFLICT(day) DO UPDATE SET body=excluded.body,rev=snapshots.rev+1
      WHERE excluded.body<>snapshots.body",
        params![date, serde_json::to_string(&source)?],
    )?;
    let rev: i64 = tx.query_row("SELECT rev FROM snapshots WHERE day=?1", [date], |r| {
        r.get(0)
    })?;
    handoff::observe(&tx, date, rev, &source)?;
    tx.commit()?;
    Ok(json!({"date":date, "changed":n==1,"revision":rev,"counts":counts}))
}

fn day(c: &Connection, date: &str) -> Result<Option<Value>> {
    let result = c
        .query_row("SELECT body,rev FROM snapshots WHERE day=?1", [date], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .optional()?;
    let job = jobs::view(c, date)?;
    let (mut v, rev) = match result {
        Some((raw, rev)) => (serde_json::from_str::<Value>(&raw)?, rev),
        None if morning_x::is_x(&job["mode"]) => (
            json!({"date":date,"planned":job["planned"],"started":job["started"],
            "complete":false,"selection_allowed":false,"collection_owner":if job["mode"]=="x_fixture"{"Rust X 名单回环演练"}else{"Rust X 名单独立实读"},
            "counts":{"x_unique_observed":job["x_receipt"]["window_unique"].as_u64().unwrap_or(0),
                "x_complete_lists":if job["x_receipt"]["list_complete"]==true{1}else{0},"x_expected_lists":6,
                "x_count_complete":false,"candidates":0,"facts":0,"pools_complete":false},
            "pools":[{"id":"主池","status":"missing"},{"id":"社区工具池","status":"missing"}],
            "stages":[{"id":"2082851520417255750","name":"X · AI 前沿","status":if job["x_receipt"]["list_complete"]==true{"complete"}else{"partial"},
                "window_unique":job["x_receipt"]["window_unique"],"reason":job["x_receipt"]["status"]["reason"]}],
            "candidates":[],"facts":[],"inbox":[],"work":[],"schedule":{"status":"missing","source":"","items":[]},
            "interaction":{"status":"missing","source":"","items":[]}}),0
        ),
        None if morning_public::is_public(&job["mode"]) => (
            json!({"date":date,"planned":job["planned"],"started":job["started"],
            "complete":false,"selection_allowed":false,"collection_owner":if job["mode"]=="public_fixture"{"Rust 静态来源回环演练"}
                else if job["mode"]=="public_observation" {"Rust 静态来源独立实读"}else{"Rust 静态来源切片"},
            "counts":{"x_unique_observed":0,"x_complete_lists":0,"x_expected_lists":6,"x_count_complete":false,
                "candidates":0,"facts":0,"pools_complete":false},
            "pools":[{"id":"主池","status":"missing"},{"id":"社区工具池","status":"missing"}],
            "stages":[{"id":"w1-static","name":"W1 静态来源","status":"partial","reason":"只收已登记范围；X、论坛、其余 W1 与 W2 未迁移"}],
            "candidates":[],"facts":[],"inbox":[],"work":[],"schedule":{"status":"missing","source":"","items":[]},
            "interaction":{"status":"missing","source":"","items":[]}}),
            0,
        ),
        None if morning_round::is_round(&job["mode"]) => (
            json!({"date":date,"planned":job["planned"],"started":job["started"],
                "collection_owner":"整班本机验收（非线上采集）","complete":false,"selection_allowed":false,
                "counts":{"x_unique_observed":0,"x_complete_lists":0,"x_expected_lists":6,"x_count_complete":false,
                    "candidates":0,"facts":0,"pools_complete":false},
                "pools":[{"id":"主池","status":"missing"},{"id":"社区工具池","status":"missing"}],
                "stages":[],"candidates":[],"facts":[],"inbox":[],"work":[],
                "schedule":{"status":"missing","source":"","items":[]},"interaction":{"status":"missing","source":"","items":[]}}),0),
        None if relationship_schedule::has_review_day(c,date)? || video_metrics::available(c,date)? || morning_w1::available(c,date)?
            || morning_round::native::available(c,date)? => (
            json!({"date":date,"planned":format!("{date}T07:30:00+08:00"),
                "collection_owner":"当日采集材料未入台",
                "complete":false,"selection_allowed":false,
                "counts":{"x_unique_observed":0,"x_complete_lists":0,"x_expected_lists":6,"x_count_complete":false,
                    "candidates":0,"facts":0,"pools_complete":false},
                "pools":[{"id":"主池","status":"missing"},{"id":"社区工具池","status":"missing"}],
                "stages":[],"candidates":[],"facts":[],"inbox":[],"work":[],
                "schedule":{"status":"missing","source":"","items":[]},"interaction":{"status":"missing","source":"","items":[]}}),0),
        None => return Ok(None),
    };
    v["revision"] = json!(rev);
    v["drafts"] = json!(drafts(c, date)?);
    writing_source::inbox(&mut v,date);
    v["material_handoff"] = json!(handoff::read(c, date)?);
    v["relationship_inbox"] = json!(relationship_schedule::inbox(c, date)?);
    v["video_metrics"] = video_metrics::view(c,date)?;
    for j in v["video_metrics"]["jobs"].as_array().cloned().unwrap_or_default() {
        let gaps:Vec<_>=j["result"]["gaps"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !gaps.is_empty() {
            if let Some(items)=v["inbox"].as_array_mut() {
                items.push(json!({"id":format!("video-{}",j["slot"].as_str().unwrap_or("")),
                    "role":"采集","title":"视频归集待核","summary":gaps.join("；"),
                    "status":"仅归档试跑，现场未确认","fact_ids":[],"evidence":null}));
            }
        }
    }
    v["followups"] = json!(topics::followups(c, date)?);
    v["morning_job"] = job;
    let mut material = morning_public::materials(c, date)?;
    material.extend(morning_x::materials(c,date)?);
    material.extend(morning_round::materials(c,date)?);
    material.extend(morning_w1::materials(c,date)?);
    v["native_material"] = json!(material);
    morning_w1::inbox(c,date,&mut v)?;
    morning_round::native::inbox(c,date,&mut v)?;
    Ok(Some(v))
}

fn fact_source(c: &Connection, date: &str, fact: &str) -> Result<Option<Value>> {
    let raw = c
        .query_row("SELECT body FROM snapshots WHERE day=?1", [date], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    let Some(raw) = raw else { return Ok(None) };
    let doc: Value = serde_json::from_str(&raw)?;
    Ok(doc["facts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|v| v["id"] == fact))
        .cloned())
}

fn drafts(c: &Connection, date: &str) -> Result<Vec<Value>> {
    let mut q = c.prepare(
        // 左连接：铸造出来还没写入首版的空槽（零版本）也必须出现在列表里，
        // 写手才能打开它写第一篇。空槽 revision=0、标题正文为空串。
        "SELECT d.fact,d.channel,d.owner,d.fact_snapshot,d.source_day,d.source_key,
        v.rev,v.title,v.body,v.saved_at
        FROM drafts d LEFT JOIN draft_versions v
          ON v.day=d.day AND v.fact=d.fact AND v.channel=d.channel
          AND v.rev=(SELECT max(q.rev) FROM draft_versions q
            WHERE q.day=d.day AND q.fact=d.fact AND q.channel=d.channel)
        WHERE d.day=?1 ORDER BY d.rowid",
    )?;
    let rows = q.query_map([date], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<i64>>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, Option<String>>(8)?,
            r.get::<_, Option<String>>(9)?,
        ))
    })?;
    // slot_index：同一来源（source_day+source_key+channel）下按铸造顺序的第几篇。
    // 存量旧稿两列为 NULL，等价于 source_day=day、source_key=fact，与铸造的
    // 后续篇落在同一分组里——旧第一稿是 1 号槽，新铸的依 rowid 顺序排 2、3……
    let collected = rows.collect::<std::result::Result<Vec<_>, _>>().map_err(anyhow::Error::from)?;
    let mut slots: std::collections::HashMap<(String, String, String), i64> =
        std::collections::HashMap::new();
    collected.into_iter().map(|row| {
        let (fact,channel,owner,source,source_day,source_key,rev,title,body,at)=row;
        let rev=rev.unwrap_or(0);
        let title=title.unwrap_or_default();
        let body=body.unwrap_or_default();
        let at=at.unwrap_or_default();
        let effective_day=source_day.clone().unwrap_or_else(||date.to_string());
        let effective_key=source_key.clone().unwrap_or_else(||fact.clone());
        let group=(channel.clone(),effective_day.clone(),effective_key.clone());
        let index={
            let next=slots.get(&group).copied().unwrap_or(0)+1;
            slots.insert(group,next);
            next
        };
        let layout=layout::Layout::read(c,date,&fact,&channel,rev)?;
        let mut row=json!({"fact":fact,"channel":channel,"owner":owner,"source":serde_json::from_str::<Value>(&source)?,
            "revision":rev,"title":title,"body":body,"layout":layout,"saved_at":at,"status":"本地草稿",
            "slot_index":index,"slot_source":{"source_day":effective_day,"source_key":effective_key}});
        if channel==x_thread::CHANNEL {
            row["segments"]=if rev==0 {json!([])} else {x_thread::draft_segments(&body)?};
        }
        if channel=="x"{row["attachment_ids"]=json!(layout.media_ids().collect::<Vec<_>>());}
        Ok(row)
    }).collect()
}

type ApiResult<T> = std::result::Result<T, ApiError>;
struct ApiError(StatusCode, String);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}
impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        eprintln!("{e:#}");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "本地记录读取或写入失败".to_owned(),
        )
    }
}
impl From<rusqlite::Error> for ApiError { fn from(e: rusqlite::Error) -> Self { ApiError::from(anyhow::anyhow!(e)) } }
impl From<std::io::Error> for ApiError { fn from(e: std::io::Error) -> Self { ApiError::from(anyhow::anyhow!(e)) } }
impl From<serde_json::Error> for ApiError { fn from(e: serde_json::Error) -> Self { ApiError::from(anyhow::anyhow!(e)) } }
impl From<ApiError> for anyhow::Error {
    fn from(e: ApiError) -> Self {
        anyhow::anyhow!("api: {}", e.1)
    }
}
fn invalid(status: StatusCode, msg: &str) -> ApiError {
    ApiError(status, msg.to_owned())
}

fn same_host(app: &App, h: &HeaderMap) -> ApiResult<()> {
    let authority = format!("127.0.0.1:{}", app.port);
    if h.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(authority.as_str()) {
        return Err(invalid(StatusCode::FORBIDDEN, "仅允许从本机地址访问"));
    }
    if let Some(origin) = h.get(header::ORIGIN) {
        if origin.to_str().ok().and_then(|s| s.strip_prefix("http://")) != Some(authority.as_str())
        {
            return Err(invalid(StatusCode::FORBIDDEN, "仅允许本机工作台提交"));
        }
    }
    Ok(())
}
fn valid_day(date: &str) -> ApiResult<()> {
    if date.len() != 10 || chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err() {
        return Err(invalid(
            StatusCode::BAD_REQUEST,
            "请输入 YYYY-MM-DD 形式的业务日",
        ));
    }
    Ok(())
}
fn get_day(app: &App, date: &str) -> ApiResult<Value> {
    valid_day(date)?;
    let mut view=day(&connection(&app.db)?, date)?
        .ok_or_else(||invalid(StatusCode::NOT_FOUND,"该业务日尚未导入"))?;
    daily_script::inbox(&app.docs,date,&mut view);
    Ok(view)
}

async fn api_day(
    State(app): State<Arc<App>>,
    Route(date): Route<String>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let mut result = get_day(&app, &date)?;
    if result["insights"].is_object() {
        let db=connection(&app.db)?;
        match insights::week(&app.docs,&db,&date) {
            Ok(week)=>result["insights"]["current_week"]=week,
            Err(e)=>{
                eprintln!("本周复盘读入失败：{e:#}");
                result["insights"]["current_week_unavailable"]=json!(true);
            }
        }
        if let Ok(week)=insights::last_completed_week(&app.docs,&db,&date) {
            result["insights"]["last_completed_week"]=week;
        }
    }
    result["daily"] = json!(app.daily);
    result["prefill_preview"] = json!(true);
    if app.daily {
        result["execution"] = json!({"sources":"只读原采集档案，工作台未接管完整晨采",
            "publishing":"自动发帖未接管","interactions":"互动只读","schedule":"旧排期只读"});
        match import::legacy_schedule(&app.reader) {
            Ok(mut schedule) if schedule["status"] == "loaded" => {
                schedule["read_at"] = json!(chrono::Utc::now().to_rfc3339());
                result["schedule"] = schedule;
            }
            _ => {
                result["schedule"]["status"] = json!("archived");
            }
        }
    }
    Ok(Json(result))
}
async fn dates(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let c = connection(&app.db)?;
    let read = || -> Result<Vec<String>> {
        let mut q = c.prepare("SELECT day FROM snapshots UNION SELECT day FROM morning_jobs WHERE mode IN ('public','public_fixture','public_observation','x_observation','x_fixture','first_pass_round') UNION SELECT day FROM relationship_rounds WHERE kind='unfollow_review' UNION SELECT day FROM video_collection_jobs UNION SELECT day FROM w1_rounds UNION SELECT day FROM native_round_source_grants ORDER BY day DESC")?;
        let days = q
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(days)
    };
    Ok(Json(json!(read()?)))
}
async fn evidence(
    State(app): State<Arc<App>>,
    Route((date, id)): Route<(String, String)>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    valid_day(&date)?;
    let missing = || invalid(StatusCode::NOT_FOUND, "原件未保存或已移走");
    let path = day(&connection(&app.db)?,&date)?
        .and_then(|value|value["evidence"][&id].as_str().map(PathBuf::from))
        .or_else(||import::archived_pool_evidence(&app.docs,&date,&id))
        .ok_or_else(missing)?;
    let canon = path.canonicalize().map_err(|_| missing())?;
    let root = app.docs.canonicalize().map_err(|_| missing())?;
    if !canon.starts_with(root)
        || canon != path
        || !matches!(
            canon.extension().and_then(|x| x.to_str()),
            Some("md" | "json" | "txt" | "log")
        )
    {
        return Err(missing());
    }
    let len = canon.metadata().map_err(|_| missing())?.len();
    if len > 32 * 1024 * 1024 {
        return Err(invalid(
            StatusCode::PAYLOAD_TOO_LARGE,
            "原件较大，请在本机文件中查看",
        ));
    }
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        fs::read_to_string(canon).map_err(|_| missing())?,
    )
        .into_response())
}
async fn save_draft(
    State(app): State<Arc<App>>,
    Route((date, fact, channel)): Route<(String, String, String)>,
    h: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&date)?;
    if h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) != Some("application/json") {
        return Err(invalid(StatusCode::UNSUPPORTED_MEDIA_TYPE, "只接受 JSON"));
    }
    let owner = match channel.as_str() {
        "web" => "网站编辑",
        "x" => "X 写手",
        "x_article" => "X 长文编辑",
        x_thread::CHANNEL => "X 写手",
        _ => return Err(invalid(StatusCode::BAD_REQUEST, "未知渠道")),
    };
    let req: Value = serde_json::from_slice(&body)
        .map_err(|_| invalid(StatusCode::BAD_REQUEST, "稿件格式错误"))?;
    let thread_body=(channel==x_thread::CHANNEL).then(||x_thread::draft_body(&req)).transpose()?;
    let short_layout=if let Some(ids)=req.get("attachment_ids") {
        if channel!="x"||req.get("layout").is_some(){
            return Err(invalid(StatusCode::BAD_REQUEST,"只有 X 短帖可用附件序列，且不可同时交装版布局"));
        }
        Some(layout::Layout::from_short_attachments(ids)?)
    }else{None};
    let fields = || -> Option<(&str, &str, i64)> {
        Some((
            req.get("title")?.as_str()?,
            thread_body.as_deref().or_else(||req.get("body")?.as_str())?,
            req.get("expected_revision")?.as_i64()?,
        ))
    };
    let (title, body, expected) = fields()
        .filter(|(t, b, v)| {
            !t.trim().is_empty() && t.chars().count() <= 300 && b.len() <= 128 * 1024 && *v >= 0
        })
        .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "请填写标题、正文和当前版本"))?;
    let mut c = connection(&app.db)?;
    let write = || -> ApiResult<()> {
        let tx = c
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(anyhow::Error::from)?;
        // 直接查行而不是扫列表：铸造出来的空槽是零版本行，左连接的列表
        // 查询能拿到，但保存路径不该依赖列表的形状。has_row 区分「没有这张稿」
        // 与「铸造了还没写首版」——后者跳过新建时的来源校验与 INSERT。
        let existing_row: Option<(i64, String, Option<String>, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT v.rev,v.title,v.body,d.fact_snapshot,d.source_key FROM drafts d
                LEFT JOIN draft_versions v ON v.day=d.day AND v.fact=d.fact AND v.channel=d.channel
                  AND v.rev=(SELECT max(q.rev) FROM draft_versions q
                    WHERE q.day=d.day AND q.fact=d.fact AND q.channel=d.channel)
                WHERE d.day=?1 AND d.fact=?2 AND d.channel=?3",
                params![date, fact, channel],
                |r| Ok((r.get::<_,Option<i64>>(0)?.unwrap_or(0),r.get::<_,Option<String>>(1)?.unwrap_or_default(),
                    r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?)),
            )
            .optional()
            .map_err(anyhow::Error::from)?;
        let (rev, old_title, old_body, fact_snapshot) = existing_row
            .map(|(rev, title, body, snap, _key)| (rev, title, body.unwrap_or_default(), snap.unwrap_or_default()))
            .unwrap_or_default();
        let has_row = !fact_snapshot.is_empty();
        if !has_row && fact.starts_with("D-") {
            return Err(invalid(StatusCode::NOT_FOUND,"该渠道没有这个独立稿号，请先从原素材新建稿件"));
        }
        let previous_layout = layout::Layout::read(&tx, &date, &fact, &channel, rev)?;
        if channel==x_thread::CHANNEL {x_thread::check_draft_media(&tx,&date,&fact,body)?;}
        let next_layout = layout::Layout::resolve(
            &tx,
            &date,
            &fact,
            short_layout.as_ref().or_else(||req.get("layout")),
            previous_layout.clone(),
            body,
        )?;
        if channel=="x"{next_layout.short_ids()?;}
        if has_row && rev>0 && old_title == title && old_body == body && previous_layout == next_layout {
            return Ok(());
        }
        if rev != expected {
            return Err(invalid(
                StatusCode::CONFLICT,
                "草稿已更新，请重新载入后再保存",
            ));
        }
        if rev == 0 && !has_row {
            let source = writing_source::resolve(&tx,&app.docs,&date,&fact)?
                .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "该业务日没有这张事实卡或候选"))?;
            if source["writable"] == false {
                return Err(invalid(StatusCode::CONFLICT,"该候选当前未就绪，不能新建稿件"));
            }
            tx.execute(
                // 列名必须显式写出：drafts 表在独立稿号迁移后有 source_day/
                // source_key 两列，位置参数 INSERT 会因列数不符失败。存量路径
                // 这两列留 NULL，语义等价于 source_day=day、source_key=fact。
                "INSERT INTO drafts(day,fact,channel,owner,fact_snapshot) VALUES (?1,?2,?3,?4,?5)",
                params![date, fact, channel, owner, source.to_string()],
            )
            .map_err(anyhow::Error::from)?;
        }
        tx.execute(
            "INSERT INTO draft_versions(day,fact,channel,rev,title,body,saved_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                date,
                fact,
                channel,
                rev + 1,
                title,
                body,
                chrono::Utc::now().to_rfc3339()
            ],
        )
        .map_err(anyhow::Error::from)?;
        next_layout.save(&tx, &date, &fact, &channel, rev + 1)?;
        tx.commit().map_err(anyhow::Error::from)?;
        Ok(())
    };
    let mut write = write;
    write()?;
    let draft = drafts(&c, &date)?
        .into_iter()
        .find(|d| d["fact"] == fact && d["channel"] == channel)
        .expect("saved draft");
    Ok(Json(draft))
}
fn channel_owner(channel: &str) -> Option<&'static str> {
    match channel {
        "web" => Some("网站编辑"),
        "x" => Some("X 写手"),
        "x_article" => Some("X 长文编辑"),
        x_thread::CHANNEL => Some("X 写手"),
        _ => None,
    }
}
// 独立稿号的铸造入口：同一来源（同一素材/候选、同一渠道）可以有多张
// 各自独立修订、审核、放行的稿。铸造只建空槽——drafts 行、冻结的来源
// 快照和 source_day/source_key 关联——不写任何正文；写手随后在编辑器里
// 用原保存接口写首版。幂等规则：同一来源下同渠道已有一个零版本空槽时，
// 重复请求返回同一个槽而不是再铸一个；空槽一旦写入首版，下一次请求才
// 铸新槽。来源必须真实存在且可领：当日走快照，跨日走归档只读查询；
// 重复来源行绝不择一，直接拒绝。不允许伪造素材卡，也不回填历史。
async fn mint_draft_slot(
    State(app): State<Arc<App>>,
    Route(date): Route<String>,
    h: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&date)?;
    if h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) != Some("application/json") {
        return Err(invalid(StatusCode::UNSUPPORTED_MEDIA_TYPE, "只接受 JSON"));
    }
    let req: Value = serde_json::from_slice(&body)
        .map_err(|_| invalid(StatusCode::BAD_REQUEST, "请求格式错误"))?;
    let channel = req["channel"].as_str().unwrap_or("");
    let owner = channel_owner(channel)
        .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "未知渠道"))?;
    let source_day = req["source_day"].as_str().unwrap_or("");
    let source_key = req["source_key"].as_str().unwrap_or("");
    if source_key.is_empty() || source_key.len() > 64 || !source_key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(invalid(StatusCode::BAD_REQUEST, "来源编号无效"));
    }
    if source_key.starts_with("D-") {
        return Err(invalid(StatusCode::BAD_REQUEST, "独立稿号不能作为素材，请选择它关联的原素材"));
    }
    valid_day(source_day).map_err(|_| invalid(StatusCode::BAD_REQUEST, "来源业务日无效"))?;
    let mut c = connection(&app.db)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(anyhow::Error::from)?;
    // 幂等：同来源同渠道已有零版本空槽时复用它。用 COALESCE 让存量旧稿
    // （两列 NULL）也按 day/fact 参与同一分组，语义一致；不过旧稿必有版本，
    // 所以实际上只命中铸造的槽。
    let reuse: Option<String> = tx
        .query_row(
            "SELECT d.fact FROM drafts d WHERE d.day=?1 AND d.channel=?2
            AND COALESCE(d.source_day,?1)=?3 AND COALESCE(d.source_key,d.fact)=?4
            AND NOT EXISTS(SELECT 1 FROM draft_versions v WHERE v.day=d.day AND v.fact=d.fact AND v.channel=d.channel)
            ORDER BY d.rowid LIMIT 1",
            params![date, channel, source_day, source_key],
            |r| r.get(0),
        )
        .optional()
        .map_err(anyhow::Error::from)?;
    let slot_index_of = |tx: &rusqlite::Transaction, key: &str| -> ApiResult<i64> {
        Ok(tx.query_row(
            "SELECT COUNT(*) FROM drafts d WHERE d.day=?1 AND d.channel=?2
            AND COALESCE(d.source_day,?1)=?3 AND COALESCE(d.source_key,d.fact)=?4
            AND d.rowid<=(SELECT rowid FROM drafts WHERE day=?1 AND fact=?5 AND channel=?2)",
            params![date, channel, source_day, source_key, key],
            |r| r.get(0),
        ).map_err(anyhow::Error::from)?)
    };
    if let Some(key) = reuse {
        let snap: String = tx.query_row(
            "SELECT fact_snapshot FROM drafts WHERE day=?1 AND fact=?2 AND channel=?3",
            params![date, key, channel], |r| r.get(0)).map_err(anyhow::Error::from)?;
        let index = slot_index_of(&tx, &key)?;
        tx.commit().map_err(anyhow::Error::from)?;
        return Ok(Json(json!({"key":key,"revision":0,"slot_index":index,"reused":true,
            "slot_source":{"source_day":source_day,"source_key":source_key},
            "source":serde_json::from_str::<Value>(&snap).map_err(anyhow::Error::from)?})));
    }
    // 解析来源：正式快照优先、归档兜底。来源日已整体导入时（含当日）走
    // 实时解析——已登记的原素材不能因为只查归档被判不存在；只有来源日
    // 没有快照时才走归档只读查询。两者都必须可领；归档状态不是 found
    // 时原样映射成 409，重复绝不择一。
    let mut source = if source_day == date {
        writing_source::resolve(&tx, &app.docs, &date, source_key)?
            .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "该业务日没有这张事实卡或候选"))?
    } else if tx
        .query_row("SELECT EXISTS(SELECT 1 FROM snapshots WHERE day=?1)", [source_day], |r| {
            r.get::<_, bool>(0)
        })
        .map_err(anyhow::Error::from)?
    {
        writing_source::resolve(&tx, &app.docs, source_day, source_key)?
            .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "来源日的快照里没有这张卡或候选"))?
    } else {
        let record = crate::import::archived_writing_source(&app.docs, source_day, source_key)
            .map_err(anyhow::Error::from)?;
        if record["status"] != "found" {
            return Err(invalid(
                StatusCode::CONFLICT,
                &format!("来源不可领：{}（{}）",
                    record["reason"].as_str().unwrap_or("未知原因"),
                    record["status"].as_str().unwrap_or("unknown")),
            ));
        }
        record["source"].clone()
    };
    // 快照解析明说不可写时（无论当日还是跨日快照，比如昨日已入台的 watch
    // 候选）一律拒绝——跨日不是绕开可写性判断的通道。归档路径本身已有
    // not_ready 分支，不受影响。
    if source["writable"] == false {
        return Err(invalid(StatusCode::CONFLICT, "该候选当前未就绪，不能新建稿件"));
    }
    // 铸造时的可写性在铸造时刻判定，之后不掀桌：冻结快照统一标可写，
    // 写手的稿子不因来源后来移出池或状态变化而作废。asset_links 按来源日/键取。
    source["writable"] = true.into();
    let key = {
        // 键形状 D-<yyyymmdd>-<seq>，四位序号在日内递增；事务内取最大序号
        // 加一，IMMEDIATE 事务保证并发铸造不撞号。序号只要求唯一，不要求连续。
        let digits = date.replace('-', "");
        let like = format!("D-{digits}-%");
        let max_seq: Option<i64> = tx.query_row(
            "SELECT MAX(CAST(SUBSTR(fact,LENGTH(?1)+1) AS INTEGER)) FROM drafts
            WHERE day=?2 AND fact LIKE ?3",
            params![format!("D-{digits}-"), date, like],
            |r| r.get(0),
        ).optional().map_err(anyhow::Error::from)?.flatten();
        let next = max_seq.unwrap_or(0) + 1;
        format!("D-{digits}-{next:04}")
    };
    tx.execute(
        "INSERT INTO drafts(day,fact,channel,owner,fact_snapshot,source_day,source_key)
        VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![date, key, channel, owner, source.to_string(), source_day, source_key],
    )
    .map_err(anyhow::Error::from)?;
    let index = slot_index_of(&tx, &key)?;
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(Json(json!({"key":key,"revision":0,"slot_index":index,"reused":false,
        "slot_source":{"source_day":source_day,"source_key":source_key},"source":source})))
}
async fn index(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Response> {
    same_host(&app, &h)?;
    let html = fs::read(app.assets.join("index.html")).map_err(|_| {
        invalid(
            StatusCode::SERVICE_UNAVAILABLE,
            "先在工程目录运行 npm run build",
        )
    })?;
    // Only the new desktop document is embedded, by the local Tauri shell.
    let next_ui = html.windows(b"content=\"Yangmao Workbench Next\"".len())
        .any(|s| s == b"content=\"Yangmao Workbench Next\"");
    let csp = if next_ui {
        "default-src 'self'; object-src 'none'; frame-ancestors http://tauri.localhost https://tauri.localhost http://devtauri.localhost https://devtauri.localhost; base-uri 'none'"
    } else {
        "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'"
    };
    Ok((
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (
                header::CONTENT_SECURITY_POLICY,
                csp,
            ),
        ],
        html,
    )
        .into_response())
}
async fn asset(
    State(app): State<Arc<App>>,
    Route(file): Route<String>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    if !file
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(invalid(StatusCode::NOT_FOUND, "文件不存在"));
    }
    let ty = if file.ends_with(".js") {
        "text/javascript; charset=utf-8"
    } else if file.ends_with(".svg") {
        "image/svg+xml"
    } else if file.ends_with(".css") {
        "text/css; charset=utf-8"
    } else {
        return Err(invalid(StatusCode::NOT_FOUND, "文件不存在"));
    };
    let data = fs::read(app.assets.join("assets").join(file))
        .map_err(|_| invalid(StatusCode::NOT_FOUND, "文件不存在"))?;
    Ok((
        [
            (header::CONTENT_TYPE, ty),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        data,
    )
        .into_response())
}

pub(crate) fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}
pub(crate) fn settings(args: &[String]) -> (PathBuf, PathBuf, PathBuf) {
    (
        opt(args, "--db").unwrap_or("state/ops.sqlite3").into(),
        opt(args, "--site").unwrap_or("../yangmao-web").into(),
        opt(args, "--reader").unwrap_or("../pyaireader").into(),
    )
}

fn serve_paths(args:&[String])->Result<(PathBuf,PathBuf,PathBuf,PathBuf)> {
    let (db,site,reader)=settings(args);
    let defaults=Path::new(".");
    let root=opt(args,"--app-root").map(Path::new);
    if root.is_none() && args.iter().any(|arg|arg=="--app-root") {
        bail!("--app-root 需要已存在的绝对目录");
    }
    let daily=args.iter().any(|arg|arg=="--daily") || daily_database(&db);
    if root.is_some() && !daily {
        bail!("--app-root 仅用于日常服务恢复，请同时提供 --daily");
    }
    if !daily {
        return Ok((db,site,reader,opt(args,"--assets").unwrap_or("dist").into()));
    }
    let root=root.unwrap_or(defaults);
    if !root.is_absolute() || !root.is_dir() {
        bail!("工作台应用根必须为已存在的绝对目录：{}",root.display());
    }
    let bind=|path:&Path| if path.is_absolute() {path.to_owned()} else {root.join(path)};
    let db=bind(&db);
    let site=bind(&site);
    let reader=bind(&reader);
    let strict=opt(args,"--app-root").is_some() || opt(args,"--db").is_none() || daily_database(&db);
    let assets=bind(Path::new(opt(args,"--assets").unwrap_or(if strict {"state/runtime/workbench/assets"} else {"dist"})));
    if strict {
        let existing_db=rusqlite::Connection::open_with_flags(&db,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(||format!("日常库不存在或无法读取，已停止且不会创建空库：{}",db.display()))?;
        let initialized:bool=existing_db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='snapshots')",[],|r|r.get(0))?;
        if !initialized {
            bail!("日常库缺少工作台数据表，已停止：{}",db.display());
        }
        if !site.join("docs/operations").is_dir() || !assets.join("index.html").is_file() {
            bail!("日常服务找不到站点档案或前端入口；请核对 --site、--assets");
        }
        return Ok((db.canonicalize()?,site.canonicalize()?,reader,assets.canonicalize()?));
    }
    Ok((db,site,reader,assets))
}
fn cli_api(port: u16, verb: &str, path: &str, body: &str) -> Result<Value> {
    let mut socket = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))?;
    let timeout = if path.ends_with("/browser/draft") { 36 } else { 15 };
    socket.set_read_timeout(Some(std::time::Duration::from_secs(timeout)))?;
    write!(socket,"{verb} {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len())?;
    let mut response = String::new();
    socket.read_to_string(&mut response)?;
    let (head, raw) = response.split_once("\r\n\r\n").context("API 响应不完整")?;
    let v: Value = serde_json::from_str(raw)?;
    if !head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .is_some_and(|n| n.starts_with('2'))
    {
        bail!("{v}");
    }
    Ok(v)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.first().is_some_and(|arg|arg=="apply-installed-update") {
        return update::apply(&args);
    }
    let (db, site, reader) = settings(&args);
    let port = opt(&args, "--port").unwrap_or("8877").parse::<u16>()?;
    let date = opt(&args, "--date").unwrap_or("");
    let result=match args.first().map(String::as_str) {
        Some("w1-maintenance-freeze") => morning_w1::maintenance_freeze(&args,&db,&site,date)?,
        Some("import") => put_snapshot(&connection(&db)?,date,import::snapshot(&site,&reader,date)?)?,
        Some("today"|"inbox"|"drafts"|"candidate") => {
            chrono::NaiveDate::parse_from_str(date,"%Y-%m-%d")?;
            let v=cli_api(port,"GET",&format!("/api/days/{date}"),"")?;
            match args[0].as_str() {
                "today"=>json!({"date":v["date"],"revision":v["revision"],"planned":v["planned"],"started":v["started"],
                    "counts":v["counts"],"pools":v["pools"],"complete":v["complete"],"stages":v["stages"],"morning_job":v["morning_job"]}),
                "inbox"=>v["inbox"].clone(),"drafts"=>v["drafts"].clone(),
                _=>{
                    let key=opt(&args,"--id").context("需要 --id")?;
                    v["candidates"].as_array().unwrap().iter().find(|c|c["id"]==key).cloned().context("候选不存在")?
                }
            }
        }
        Some("handoff") => {
            chrono::NaiveDate::parse_from_str(date,"%Y-%m-%d")?;
            let path=format!("/api/days/{date}/role-work");
            if let Some(input)=opt(&args,"--input") {
                let raw=fs::read_to_string(input)?;
                cli_api(port,"POST",&path,raw.trim_start_matches('\u{feff}'))?
            } else {cli_api(port,"GET",&path,"")?}
        }
        Some("relationships") if args.get(1).is_some_and(|x|x=="local-inputs") => {
            let day=chrono::NaiveDate::parse_from_str(date,"%Y-%m-%d")?;
            let c=Connection::open_with_flags(&db,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            relationship_parity::local_inputs(&reader,day,&c)?
        }
        Some("browser-work") => {
            match args.get(1).map(String::as_str) {
                Some("discover")=>browser_routing::discover(),
                Some("routing")=>browser_routing::read(&connection(&db)?)?,
                Some("set-route")=>browser_routing::set(&mut connection(&db)?,&args)?,
                Some("verify-tabs")=>browser_routing::plan_fixture(&connection(&db)?,&db,&args)?,
                Some("configure")=>browser_work::configure(&connection(&db)?,
                    opt(&args,"--lane").context("需要业务名称")?,
                    Path::new(opt(&args,"--profile").context("需要持久 Firefox 配置路径")?),
                    opt(&args,"--account").context("需要预期账号")?)?,
                Some("acknowledge-stop")=>browser_work::acknowledge(&connection(&db)?,
                    opt(&args,"--stop").context("需要原停点编号")?.parse()?,
                    opt(&args,"--receipt").context("需要人工恢复回执")?)?,
                _=>{
                    chrono::NaiveDate::parse_from_str(date,"%Y-%m-%d")?;
                    let id=opt(&args,"--task").context("需要原业务单 --task")?.parse::<i64>()?;
                    let suffix=if args.iter().any(|a|a=="--draft") {"/draft"} else {""};
                    let path=format!("/api/days/{date}/role-work/{id}/browser{suffix}");
                    if let Some(input)=opt(&args,"--input") {
                        let raw=fs::read_to_string(input)?;
                        cli_api(port,"POST",&path,raw.trim_start_matches('\u{feff}'))?
                    } else {
                        if !suffix.is_empty() { bail!("读取本单草稿需要 --input，内容为 action=observe 与原任务角色"); }
                        cli_api(port,"GET",&path,"")?
                    }
                }
            }
        },
        Some("morning"|"worker") => {
            if daily_database(&db) && !(args[0]=="morning" && args.get(1).is_none_or(|arg|arg=="status" || arg.starts_with("--"))) {
                bail!("日常库未接管晨班执行，只允许读取状态");
            }
            jobs::run(&args,&db,&site,&reader,date)?
        },
        Some("fixture") => jobs::fixture(&args,date)?,
        Some("check") if args.get(1).is_some_and(|x|x=="restart") => checks::restart()?,
        Some("tick-sim") => {
            if daily_database(&db) {bail!("日常库禁止运行模拟排期");}
            calendar::tick(&db)?
        },
        Some("public-read") => public_read::run(&args)?,
        Some("public-worker") => {
            if daily_database(&db) {bail!("日常库未接管晨班执行");}
            morning_public::execute(&db,&args,date)?
        },
        Some("round-worker") => morning_round::execute(&db,&args,date)?,
        Some("x-access-preflight") => morning_x::workbench_access_status(),
        Some("video-collection") => match args.get(1).map(String::as_str) {
            Some("probe-bili")=>video_metrics::bili_probe(&db,&args)?,
            Some("capture-bili")=>video_metrics::capture_bili(&db,&args,date)?,
            Some("schedule")=>video_metrics::register(&db,&site,&args,date)?,
            Some("status")=>{chrono::NaiveDate::parse_from_str(date,"%Y-%m-%d")?;video_metrics::view(&connection(&db)?,date)?},
            _=>bail!("需要 video-collection schedule、status、probe-bili 或 capture-bili"),
        },
        Some("x-worker") => {
            if daily_database(&db) {bail!("日常库未接管晨班执行");}
            morning_x::execute(&db,&args,date)?
        },
        Some("serve") => {
            let installed=args.iter().any(|a|a=="--installed")
                .then(||installed::Bundle::from_args(&args)).transpose()?;
            let (db,site,reader,assets,_installed_lease)=if let Some(bundle)=&installed {
                let (db,lease)=bundle.prepare_database()?;
                (db,bundle.root.join("site"),bundle.root.join("plugins").join(plugin_host::READER)
                    .join(&bundle.release.reader_version),bundle.root.join("assets"),Some(lease))
            }else{
                let (db,site,reader,assets)=serve_paths(&args)?;
                (db,site,reader,assets,None)
            };
            let isolated=args.iter().any(|a|a=="--isolated-api");
            if isolated && (daily_database(&db) || !db.is_file() || opt(&args,"--db").is_none()
                || args.iter().filter(|v|v.starts_with("--")).any(|v|!matches!(v.as_str(),"--isolated-api"|"--db"|"--port"|"--daily"|"--site"|"--reader"|"--assets"))) {
                bail!("隔离验收只接受现有的非正式库副本和本地路径参数");
            }
            let daily=args.iter().any(|arg|arg=="--daily") || daily_database(&db);
            let host_control=workbench_host::control(opt(&args,"--host-control"),&db)?;
            let _daily_lease=daily_database(&db).then(||workbench_host::hold_daily(&db)).transpose()
                .context("同一正式库已有工作台，拒绝启动第二份")?;
            if daily && args.iter().any(|arg|arg=="--morning-clock" || arg=="--simulation-clock") {
                bail!("日常实例只读排期，不能启动晨班时钟或模拟时钟");
            }
            connection(&db)?;
            let db=db.canonicalize()?;
            let data_root=db.parent().context("工作台数据库缺少数据目录")?;
            let plugin_root=if installed.is_some(){
                plugin_host::contained(data_root,&data_root.join("plugin-programs"),true)?
            }else if let Some(path)=env::var_os("YANGMAO_PLUGIN_ROOT"){
                let path=PathBuf::from(path);
                if !path.is_absolute() { bail!("YANGMAO_PLUGIN_ROOT 必须是绝对发行目录"); }
                path.canonicalize().context("YANGMAO_PLUGIN_ROOT 不是现有目录")?
            }else if let Some(root)=opt(&args,"--app-root"){
                Path::new(root).canonicalize()?.join("plugins")
            }else{
                data_root.join("plugin-programs")
            };
            let plugin_root=plugin_root.canonicalize().unwrap_or(plugin_root);
            let plugin_data=data_root.join("plugins");
            let actual_data=plugin_data.canonicalize().unwrap_or_else(|_|plugin_data.clone());
            if plugin_root.starts_with(&actual_data)||actual_data.starts_with(&plugin_root)||
                plugin_root.starts_with(&plugin_data)||plugin_data.starts_with(&plugin_root) {
                bail!("插件发行目录与插件数据目录必须分开");
            }
            if args.iter().any(|arg|arg=="--simulation-clock") {
                let clock_db=db.clone();
                std::thread::Builder::new().name("simulation-clock".into()).spawn(move || loop {
                    if let Err(e)=calendar::tick(&clock_db) {eprintln!("本地模拟排期扫描失败：{e:#}");}
                    std::thread::sleep(std::time::Duration::from_secs(3));
                })?;
            }
            let firefox_observer=opt(&args,"--firefox-observer")
                .map(|exe|firefox_observer::Config::new(exe,opt(&args,"--firefox-fixture-origin"),daily_database(&db)))
                .transpose()?;
            let relation_clock=relationship_schedule::Clock::from_args(&args,daily_database(&db))?;
            let inherit=relation_clock.as_ref().and_then(relationship_schedule::Clock::managed_from);
            let legacy_test=relation_clock.filter(|_|inherit.is_none());
            let task_clock=!isolated && installed.is_none() && legacy_test.is_none();
            let video_clock=args.iter().any(|arg|arg=="--video-live-clock");
            let video_bili_chrome=args.iter().any(|arg|arg=="--video-bili-chrome");
            if video_bili_chrome && (!daily_database(&db) || !video_clock || !task_clock) {
                bail!("B 站 Chrome 后台读取仅可接入正式视频班时钟");
            }
            let video_x_live=args.iter().any(|arg|arg=="--video-x-live");
            if video_x_live && firefox_observer.is_none(){ bail!("X 后台读数需要受管 Firefox"); }
            let video_creator_live=args.iter().any(|arg|arg=="--video-creator-live");
            if video_creator_live && firefox_observer.is_none(){ bail!("YouTube/视频号后台读数需要受管 Firefox"); }
            let growth_observer=args.iter().any(|arg|arg=="--growth-live-observer");
            let relationship_legacy_baseline=args.iter().any(|arg|arg=="--relationship-legacy-baseline");
            let w1=morning_w1::configuration(&args,&db,&site,task_clock)?;
            let forum_w2_native=args.iter().any(|arg|arg=="--forum-w2-native");
            if forum_w2_native && (!daily_database(&db)||!task_clock||
                !firefox_observer.as_ref().is_some_and(|cfg|cfg.fixture_origin().is_none())) {
                bail!("论坛/W2 接班需要正式库、原任务时钟和正式受管 Firefox");
            }
            let x_dispatch_fixture=args.iter().any(|arg|arg=="--x-dispatch-fixture");
            let x_short_live=args.iter().any(|arg|arg=="--x-short-live");
            if x_short_live && (!daily_database(&db)||!task_clock||x_dispatch_fixture||
                !firefox_observer.as_ref().is_some_and(|cfg|cfg.fixture_origin().is_none())) {
                bail!("真实短帖需要正式库、受管 Firefox 和原任务时钟");
            }
            if x_dispatch_fixture && (daily_database(&db) || !task_clock ||
                firefox_observer.as_ref().and_then(|cfg|cfg.fixture_origin()).is_none()) {
                bail!("到点自动提交只能使用独立库、原任务时钟和指定的本机 Firefox 样站");
            }
            if growth_observer && (!task_clock || firefox_observer.as_ref().and_then(|c|c.fixture_origin()).is_none()) {
                bail!("正式增长班只消费获准的本地材料；已退役的网页脚本仅限原有环回环境");
            }
            if video_clock && (!task_clock || firefox_observer.is_none() || args.iter().any(|arg|arg=="--video-replay-clock")) {
                bail!("后台归集需要同一工作台任务时钟和受管 Firefox，不能与归档试跑同时启用");
            }
            let installed_listener=if installed.is_some(){
                Some(tokio::net::TcpListener::bind(SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST,port)).await?)
            }else{None};
            let port=installed_listener.as_ref().map(|l|l.local_addr().map(|a|a.port())).transpose()?.unwrap_or(port);
            let reader_bundle=installed.as_ref().map(rollback::reader_bundle).transpose()?.flatten();
            let updater=installed.as_ref().map(|bundle|Arc::new(update::Updater::new(
                bundle.clone(), env::var_os("YANGMAO_INSTALLED_SHELL").is_some_and(|v|v=="1")
            )));
            let app=Arc::new(App { db, assets,docs:site.join("docs/operations"),reader,port,daily,host_control:host_control.clone(),
                task_clock, video_clock, video_bili_chrome, video_x_live, video_creator_live, growth_observer, relationship_legacy_baseline,
                x_dispatch_fixture,x_short_live, w1,w1_busy:Arc::default(),forum_w2_native,round_source_busy:Arc::default(),
                firefox_observer, observed_firefox:Arc::default(),shared_metrics:Arc::default(),plugin_root,
                plugin_runtime:Default::default(),isolated_api:isolated,installed,reader_bundle,updater });
            plugin_host::register_bundled(&app)?;
            let router=Router::new().route("/",get(index)).route("/assets/:file",get(asset))
                .route("/api/workbench-host",get(workbench_host::read))
                .route("/api/plugins",get(plugin_host::list).post(plugin_host::install))
                .route("/api/plugins/health",get(plugin_host::health))
                .route("/api/plugins/audit",get(plugin_host::audit_log))
                .route("/api/plugins/yangmao.report.snapshot-coverage/report",get(plugin_host::snapshot_report::read).post(plugin_host::snapshot_report::save))
                .route("/api/install/config",get(plugin_host::config).put(plugin_host::set_config))
                .route("/api/install/local-plugin",axum::routing::post(plugin_host::install_local)
                    .layer(axum::extract::DefaultBodyLimit::max(16*1024)))
                .route("/api/install/preflight",get(plugin_host::preflight))
                .merge(update::routes())
                .route("/api/plugins/:id/:action",axum::routing::post(plugin_host::action))
                .route("/api/days",get(dates)).route("/api/days/:date",get(api_day))
                .route("/api/timeline",get(timeline::read))
                .route("/api/social-overview",get(social_overview::read))
                .route("/api/task-admin",get(task_admin::read))
                .route("/api/browser-routing",get(browser_routing::view).post(browser_routing::update))
                .route("/api/browser-routing/open",axum::routing::post(browser_routing::open_business))
                .route("/api/browser-routing/desktop",get(browser_routing::desktop).put(browser_routing::set_desktop))
                .route("/api/task-admin/relationship-growth-policy",get(growth_policy::read).post(growth_policy::edit))
                .route("/api/task-admin/:task",axum::routing::post(task_admin::apply))
                .route("/api/task-admin/:task/runs",get(task_admin::runs))
                .route("/api/task-admin/:task/config-history",get(task_admin::config_history))
                .route("/api/task-admin/:task/parameters",get(task_parameters::get).put(task_parameters::put))
                .route("/api/task-admin/:task/external-result",get(task_admin::external_result))
                .route("/api/task-admin/daily-review/:date",get(task_admin::daily_review))
                .route("/api/task-admin/weekly-review/:date/:kind",get(task_admin::weekly_review))
                .route("/api/task-admin/patrol-original/:date/:task",get(task_admin::patrol_original))
                .route("/api/task-admin/morning-original/:date/:kind",get(task_admin::morning_original))
                .route("/api/task-admin/runs/:run_id",get(task_admin::detail))
                .route("/api/video-originals/:id",get(video_metrics::original))
                .route("/api/video-metrics/bilibili/release",axum::routing::post(video_metrics::release_bili_api))
                .route("/api/video-metrics/bilibili/chrome",axum::routing::post(video_metrics::bili_chrome::api))
                .route("/api/days/:date/video-metrics/bilibili",axum::routing::post(video_metrics::capture_bili_api))
                .route("/api/days/:date/video-metrics/x",axum::routing::post(video_x::capture_api))
                .route("/api/days/:date/video-metrics/:platform",axum::routing::post(video_creator::capture_api))
                .route("/api/days/:date/video-metrics/:platform/target",get(video_creator::get_target).put(video_creator::bind))
                .route("/api/days/:date/video-metrics/bilibili/targets/:slot",get(video_metrics::read_bili_target).put(video_metrics::bind_bili_target))
                .route("/api/days/:date/evidence/:id",get(evidence))
                .route("/api/days/:date/daily-script/:edition/:key/:sha",get(daily_script::original))
                .route("/api/days/:date/writer-assets/:item/:id",get(writer_assets::read))
                .route("/api/days/:date/native-material/:id",get(morning_public::raw))
                .route("/api/days/:date/media/:fact",axum::routing::post(layout::upload).layer(axum::extract::DefaultBodyLimit::max(layout::MAX_BYTES)))
                .route("/api/days/:date/media/:fact/:id",get(layout::read_media))
                .route("/api/days/:date/calendar",get(calendar::read).post(calendar::apply))
                .route("/api/role-work/open",get(work_handoffs::read_open))
                .route("/api/days/:date/growth-observation",axum::routing::post(growth_observation::run))
                .route("/api/days/:date/growth-observation/next",axum::routing::post(growth_observation::run_next))
                .route("/api/relationship-follow-dispatch",axum::routing::post(relationship::follow_queue::serve))
                .route("/api/days/:date/role-work",get(work_handoffs::read).post(work_handoffs::apply))
                .route("/api/days/:date/morning-w1",get(morning_w1::read).post(morning_w1::apply))
                .route("/api/days/:date/morning-x-lists",get(morning_round::x_lists::read).post(morning_round::x_lists::receive))
    .route("/api/x-list-intake",axum::routing::post(morning_round::x_lists::intake_apply)
        .layer(axum::extract::DefaultBodyLimit::max(18*1024*1024)))
                .route("/api/days/:date/x-list-intake",get(morning_round::x_lists::intake_read))
                .route("/api/x-post-metrics",axum::routing::post(x_post_metrics::apply))
                .route("/api/days/:date/x-post-metrics",get(x_post_metrics::read))
                .route("/api/days/:date/morning-round",get(morning_round::native::route))
                .route("/api/days/:date/role-work/:id",get(work_handoffs::read_one))
                .route("/api/days/:date/relationship-parity",get(relationship_parity::read))
                .route("/api/days/:date/role-work/:id/browser",get(browser_work::read).post(browser_work::apply))
                .route("/api/days/:date/role-work/:id/browser/draft",axum::routing::post(browser_work::draft))
                .route("/api/days/:date/role-work/:id/browser/normal",axum::routing::post(browser_work::open_normal))
                .route("/api/days/:date/role-work/:id/browser/normal-relationship",axum::routing::post(browser_work::open_normal_relationship))
                .route("/api/days/:date/role-work/:id/browser/desktop-observations",get(browser_work::read_desktop_observations).post(browser_work::record_desktop_observation))
                .route("/api/days/:date/role-work/:id/browser/relationship",axum::routing::post(growth_observation::run_case))
                .route("/api/days/:date/role-work/:id/x-dispatch",get(x_dispatch::read).post(x_dispatch::apply))
                .route("/api/days/:date/role-work/:id/x-thread",get(x_thread::read).post(x_thread::apply))
                .route("/api/browser-extension/jobs",get(extension_jobs::list).post(extension_jobs::apply))
                .route("/browser-extension",get(extension_jobs::page))
                .route("/browser-extension/workbench.js",get(extension_jobs::page_script))
                .route("/api/days/:date/role-work/:id/article-repair",get(article_repair::read).post(article_repair::apply))
                .route("/api/article-transport",axum::routing::post(article_transport::apply)
                    .layer(axum::extract::DefaultBodyLimit::max(18*1024*1024)))
                .route("/api/article-transport/media/:date/:fact/:id",get(article_transport::media))
                .route("/api/days/:date/topics/:fact",get(topics::read).put(topics::save))
                .route("/api/days/:date/topics/:fact/feedback",axum::routing::post(topics::feedback))
                .route("/api/days/:date/drafts/:fact/:channel",axum::routing::put(save_draft))
                .route("/api/days/:date/draft-slots",axum::routing::put(mint_draft_slot))
                .route("/api/days/:date/drafts/:fact/:channel/workflow",get(review::read).post(review::apply))
                .route("/api/days/:date/drafts/:fact/:channel/prefill/:rev",get(prefill::read))
                .route("/api/days/:date/drafts/:fact/:channel/x-handoff/:rev",get(manual_x::read).post(manual_x::apply))
                .route("/api/days/:date/drafts/:fact/:channel/receipts/:rev",get(review::receipt))
                .with_state(app.clone());
            if let Some(listener)=installed_listener {
                let router=router.layer(axum::middleware::from_fn_with_state(app.clone(),update::guard));
                let updater=app.updater.as_ref().context("缺少安装版更新上下文")?;
                println!("YANGMAO_HOST_READY {port}");
                std::io::stdout().flush()?;
                axum::serve(listener,router).with_graceful_shutdown({
                    let updater=updater.clone();
                    async move {updater.exit_requested().await}
                }).await?;
                if let Some(version)=updater.confirmed_rollback() {
                    plugin_host::stop_for_update(&app);
                    if let Err(e)=rollback::apply(app.installed.as_ref().unwrap(), &version) {
                        eprintln!("本机回退未生效：{e:#}");
                    }
                    drop(_installed_lease);
                    println!("YANGMAO_REOPEN");
                    std::io::stdout().flush()?;
                } else if let Some(version)=updater.confirmed() {
                    plugin_host::stop_for_update(&app);
                    drop(_installed_lease);
                    println!("YANGMAO_UPDATE_READY {version}");
                    std::io::stdout().flush()?;
                }
                return Ok(());
            }
            let listener=tokio::net::TcpListener::bind(SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST,port)).await?;
            if isolated {
                axum::serve(listener,router).await?;
                return Ok(());
            }
            let morning=args.iter().any(|arg|arg=="--morning-clock");
            let clock_db=app.db.clone();
            let closing=args.iter().any(|arg|arg=="--video-replay-clock");
            if closing && daily_database(&clock_db) {bail!("视频归档试跑不能启动在正式工作台");}
            let lock=task_clock.then(||task_admin::start(&clock_db,inherit)).transpose()?;
            let stop=Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (clock_lifetime,clock_done)=tokio::sync::oneshot::channel();
            let clock=morning_schedule::spawn(app,clock_db,morning,legacy_test,closing,lock,stop.clone(),clock_lifetime)?;
            println!("http://127.0.0.1:{port}");
            let shutdown=stop.clone();
            let result=axum::serve(listener,router).with_graceful_shutdown(async move {
                workbench_host::stopping(host_control,clock_done).await;
                shutdown.store(true,std::sync::atomic::Ordering::Release);
            }).await;
            stop.store(true,std::sync::atomic::Ordering::Release);
            tokio::task::spawn_blocking(move||clock.join().map_err(|_|anyhow::anyhow!("工作台任务时钟异常退出"))).await??;
            result?;
            return Ok(());
        }
        _ => bail!("用法：yangmao-ops import|serve|today|candidate|inbox|drafts|morning [--date YYYY-MM-DD]"),
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
