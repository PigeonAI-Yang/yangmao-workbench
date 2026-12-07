use crate::{connection, firefox_identity, invalid, same_host, valid_day, ApiResult, App};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Path as Route, State},
    http::{header, HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};

const LANES: &[(&str, &str)] = &[
    ("x-short", "X 短帖发布"),
    ("x-article", "X Articles 装版与二审"),
    ("x-readback", "X 原帖回读"),
    ("x-validation", "X 程序验证"),
    ("x-intake", "X 采集"),
    ("forum", "论坛采集"),
    ("reddit", "Reddit 采集"),
    ("x-metrics", "X 统计"),
    ("bilibili-metrics", "B 站统计"),
    ("youtube-metrics", "YouTube 统计"),
    ("wechat-video-metrics", "微信视频号统计"),
    ("gsc", "Google 搜索统计"),
    ("bing", "Bing 搜索统计"),
    ("web-review", "网站审批"),
    ("x-follow", "关注候选"),
    ("x-unfollow", "取关复核"),
    ("x-nightly", "夜审页面观察"),
];

pub(crate) fn lanes() -> &'static [(&'static str, &'static str)] {
    LANES
}

// This historical receipt recorded an article-editor response, without
// evidence that other account requests were affected.
pub(crate) const LEGACY_ARTICLE_STOP:&str="number=1 AND account='@example_workbench_account' AND task=8
    AND reason='rate_limit' AND at='2026-11-28T18:37:03.296952200+00:00'
    AND evidence='工作台观察到 Firefox 停点：rate_limit（HTTP 429）'";

#[path = "article_workbench.rs"]
pub(crate) mod article_workbench;

pub fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS firefox_profiles(
      lane TEXT PRIMARY KEY, profile TEXT NOT NULL UNIQUE COLLATE NOCASE, account TEXT NOT NULL, configured_at TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS firefox_slots(
      task INTEGER PRIMARY KEY,lane TEXT NOT NULL,actor TEXT NOT NULL,object TEXT NOT NULL,
      state TEXT NOT NULL,created_at TEXT NOT NULL,updated_at TEXT NOT NULL,pid INTEGER,birth TEXT,hwnd TEXT,
      last_action TEXT,receipt TEXT,FOREIGN KEY(task) REFERENCES role_work(id),FOREIGN KEY(lane) REFERENCES firefox_profiles(lane));
    CREATE UNIQUE INDEX IF NOT EXISTS one_firefox_profile_owner ON firefox_slots(lane)
      WHERE state IN ('reserved','attached','human','reconcile');
    CREATE TABLE IF NOT EXISTS firefox_slot_events(
      number INTEGER PRIMARY KEY,task INTEGER NOT NULL,action TEXT NOT NULL,at TEXT NOT NULL,evidence TEXT NOT NULL,
      FOREIGN KEY(task) REFERENCES role_work(id));
    CREATE TABLE IF NOT EXISTS firefox_account_stops(
      number INTEGER PRIMARY KEY,account TEXT NOT NULL,task INTEGER NOT NULL,reason TEXT NOT NULL,
      evidence TEXT NOT NULL,at TEXT NOT NULL,not_before TEXT,cleared_at TEXT,review TEXT);
    CREATE TABLE IF NOT EXISTS firefox_account_stop_network(
      number INTEGER PRIMARY KEY, body TEXT NOT NULL, FOREIGN KEY(number) REFERENCES firefox_account_stops(number));
    CREATE TABLE IF NOT EXISTS firefox_account_stop_scopes(
      number INTEGER PRIMARY KEY,scope TEXT NOT NULL,FOREIGN KEY(number) REFERENCES firefox_account_stops(number));
    CREATE TABLE IF NOT EXISTS firefox_draft_creations(
      task INTEGER PRIMARY KEY,state TEXT NOT NULL,at TEXT NOT NULL,object TEXT,
      FOREIGN KEY(task) REFERENCES role_work(id));
    CREATE TABLE IF NOT EXISTS firefox_draft_create_journal(
      task INTEGER PRIMARY KEY,baseline TEXT NOT NULL,stage TEXT NOT NULL,detail TEXT,
      FOREIGN KEY(task) REFERENCES role_work(id));
    CREATE TABLE IF NOT EXISTS firefox_article_work(
      task INTEGER PRIMARY KEY,day TEXT NOT NULL,fact TEXT NOT NULL,rev INTEGER NOT NULL,
      digest TEXT NOT NULL,object TEXT NOT NULL,attempted_at TEXT,release_at TEXT,release_actor TEXT,
      public_url TEXT,UNIQUE(day,fact),FOREIGN KEY(task) REFERENCES role_work(id));
    CREATE TABLE IF NOT EXISTS firefox_article_cover_attempt(
      task INTEGER PRIMARY KEY,at TEXT NOT NULL,FOREIGN KEY(task) REFERENCES firefox_article_work(task));
    CREATE TABLE IF NOT EXISTS firefox_article_inline_attempt(
      task INTEGER NOT NULL, ordinal INTEGER NOT NULL, media TEXT NOT NULL, after_block INTEGER NOT NULL,
      at TEXT NOT NULL, platform_id TEXT, PRIMARY KEY(task,ordinal),
      FOREIGN KEY(task) REFERENCES firefox_article_work(task));
    CREATE TABLE IF NOT EXISTS firefox_short_prefill(
      task INTEGER PRIMARY KEY,digest TEXT NOT NULL,revision INTEGER NOT NULL,
      object TEXT NOT NULL,media_attempted_at TEXT, FOREIGN KEY(task) REFERENCES role_work(id));")?;
    c.execute_batch(&format!("CREATE VIEW IF NOT EXISTS firefox_effective_stops AS
        SELECT s.*,coalesce(sc.scope,CASE WHEN ({LEGACY_ARTICLE_STOP}) THEN 'x-article'
          ELSE 'account' END) AS scope
        FROM firefox_account_stops s LEFT JOIN
          (SELECT number,scope FROM firefox_account_stop_scopes) sc USING(number);"))?;
    article_workbench::schema(c)?;
    Ok(())
}

fn sql(e: rusqlite::Error) -> crate::ApiError {
    anyhow::Error::from(e).into()
}
fn no(s: &str) -> crate::ApiError {
    invalid(StatusCode::CONFLICT, s)
}
fn short(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max
}
fn now() -> String {
    Utc::now().to_rfc3339()
}
pub(crate) fn event(c: &Connection, task: i64, action: &str, receipt: &str) -> ApiResult<()> {
    c.execute(
        "INSERT INTO firefox_slot_events(task,action,at,evidence) VALUES (?1,?2,?3,?4)",
        params![task, action, now(), receipt],
    )
    .map_err(sql)?;
    Ok(())
}

pub fn configure(c: &Connection, lane: &str, profile: &Path, account: &str) -> Result<Value> {
    ensure!(LANES.iter().any(|(id, _)| *id == lane), "未知浏览器业务");
    ensure!(
        !lane.starts_with("x-") || account.eq_ignore_ascii_case("@example_workbench_account"),
        "X 独立岗位必须使用约定账号"
    );
    ensure!(
        short(account, 80)
            && profile.is_absolute()
            && profile.is_dir()
            && profile.join("prefs.js").is_file(),
        "先选已经存在且有真实 Firefox 首选项的持久目录"
    );
    let real = profile.canonicalize()?;
    let raw = real.to_str().context("Firefox 配置路径不可读")?;
    let old = c
        .query_row(
            "SELECT profile,account FROM firefox_profiles WHERE lane=?1",
            [lane],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let account = if matches!(lane,"youtube-metrics"|"wechat-video-metrics") {
        account.to_owned()
    } else {
        account.to_ascii_lowercase()
    };
    if let Some((previous, user)) = old {
        ensure!(
            previous.eq_ignore_ascii_case(raw) && user == account,
            "业务已有配置，请单独核对变更"
        );
    } else {
        let used: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM firefox_profiles WHERE profile=?1 COLLATE NOCASE)",
            [raw],
            |r| r.get(0),
        )?;
        ensure!(!used, "这份 Firefox 配置已登记给另一条业务");
        c.execute(
            "INSERT INTO firefox_profiles VALUES (?1,?2,?3,?4)",
            params![lane, raw, account, now()],
        )?;
    }
    Ok(
        json!({"lane":lane,"profile":raw,"account":account,"configured":true,"login_verified":false}),
    )
}

pub(crate) fn slot(c: &Connection, task: i64) -> ApiResult<Value> {
    Ok(c.query_row("SELECT f.lane,f.actor,f.object,f.state,f.requested,f.updated,
          f.pid,f.birth,f.hwnd,f.last_action,f.receipt,coalesce(shared.profile,p.profile),p.account FROM
          (SELECT task,lane,actor,object,state,created_at AS requested,updated_at AS updated,pid,birth,hwnd,last_action,receipt FROM firefox_slots) f
          JOIN firefox_profiles p ON p.lane=f.lane
          LEFT JOIN browser_route_policy route ON route.lane=f.lane AND route.strategy='shared'
          LEFT JOIN firefox_profiles shared ON shared.lane=route.profile_lane
          WHERE f.task=?1",[task],|r|Ok(json!({
        "task":task,"lane":r.get::<_,String>(0)?,"actor":r.get::<_,String>(1)?,"object":r.get::<_,String>(2)?,
        "state":r.get::<_,String>(3)?,"requested_at":r.get::<_,String>(4)?,"updated_at":r.get::<_,String>(5)?,
        "pid":r.get::<_,Option<u32>>(6)?,"birth":r.get::<_,Option<String>>(7)?,"window":r.get::<_,Option<String>>(8)?,
        "last_action":r.get::<_,Option<String>>(9)?,"receipt":r.get::<_,Option<String>>(10)?,
        "profile":r.get::<_,String>(11)?,"account":r.get::<_,String>(12)?
    }))).optional().map_err(sql)?.unwrap_or(Value::Null))
}

pub(crate) fn held_for(c: &Connection, account: &str, scope: &str) -> ApiResult<Option<Value>> {
    let mut row=c.query_row("SELECT s.number,s.reason,s.at,s.not_before,s.evidence,s.task,w.day,s.scope FROM firefox_effective_stops s
        LEFT JOIN role_work w ON w.id=s.task WHERE s.account=?1 AND s.cleared_at IS NULL
        AND s.scope IN ('account',?2) ORDER BY (s.scope='account') DESC,s.number DESC LIMIT 1",params![account,scope],|r|Ok(json!({
            "id":r.get::<_,i64>(0)?,"reason":r.get::<_,String>(1)?,"observed_at":r.get::<_,String>(2)?,
            "not_before":r.get::<_,Option<String>>(3)?,"evidence":r.get::<_,String>(4)?,
            "source_task":r.get::<_,i64>(5)?,"source_day":r.get::<_,Option<String>>(6)?,
            "scope":r.get::<_,String>(7)?
        }))).optional().map_err(sql)?;
    if let Some(row)=row.as_mut() {
        let body=c.query_row("SELECT body FROM firefox_account_stop_network WHERE number=?1",
            [row["id"].as_i64()],|r|r.get::<_,String>(0)).optional().map_err(sql)?;
        if let Some(body)=body { row["network"]=serde_json::from_str(&body).map_err(anyhow::Error::from)?; }
    }
    Ok(row)
}

fn slot_hold(c:&Connection,slot:&Value)->ApiResult<Option<Value>> {
    held_for(c,slot["account"].as_str().unwrap_or_default(),slot["lane"].as_str().unwrap_or("account"))
}

pub(crate) fn record_observed_stop(c:&Connection, account:&str, task:i64, reason:&str,
    scope:&str, category:&str, label:&str, result:&Value) -> Result<()> {
    if c.is_autocommit() {
        let tx=c.unchecked_transaction()?;
        record_observed_stop(&tx,account,task,reason,scope,category,label,result)?;
        tx.commit()?;
        return Ok(());
    }
    let net=&result["network"];
    let at=net["observed_at"].as_str().map(str::to_owned).unwrap_or_else(now);
    let status=result["http_status"].as_u64().filter(|n|matches!(n,401|403|429));
    let missing=json!({"state":"not_collected"});
    let retry=net.get("retry_after").unwrap_or(&missing);
    let reset=net.get("reset").unwrap_or(&missing);
    let not_before=[retry,reset].into_iter().filter_map(|v|
        v["time"].as_str().and_then(|s|DateTime::parse_from_rfc3339(s).ok()))
        .max().map(|v|v.to_rfc3339());
    let evidence=format!("{label}：{reason}{}",status.map(|n|format!("（HTTP {n}）")).unwrap_or_default());
    c.execute("INSERT INTO firefox_account_stops(account,task,reason,evidence,at,not_before) VALUES(?1,?2,?3,?4,?5,?6)",
        params![account,task,reason,evidence,at,not_before])?;
    let number=c.last_insert_rowid();
    c.execute("INSERT INTO firefox_account_stop_scopes VALUES(?1,?2)",params![number,scope])?;
    let safe=json!({"request_category":category,"observed_at":at,"http_status":status,"request_type":net["request_type"],
        "retry_after":retry,"reset":reset,"not_before":not_before});
    c.execute("INSERT INTO firefox_account_stop_network VALUES(?1,?2)",params![number,safe.to_string()])?;
    Ok(())
}

pub(crate) fn window_identity(v: &Value) -> Result<()> {
    let (Some(pid), Some(hwnd), Some(path)) = (
        v["pid"].as_u64().and_then(|p| u32::try_from(p).ok()),
        v["window"].as_str().and_then(|s| s.parse::<u64>().ok()),
        v["profile"].as_str(),
    ) else {
        anyhow::bail!("未绑定可核实的本机窗口");
    };
    ensure!(
        firefox_identity::inspect(pid, hwnd, Path::new(path))?["born"] == v["birth"],
        "Firefox 进程出生时间已变化"
    );
    Ok(())
}

fn view(c: &Connection, task: i64) -> ApiResult<Value> {
    let mut v = slot(c, task)?;
    if !v.is_null() {
        v["account_stop"] = json!(slot_hold(c,&v)?);
        let identity = window_identity(&v);
        v["window_observation"] = json!(if v["pid"].is_null() {
            "not_bound"
        } else if identity.is_ok() {
            "same_local_window"
        } else {
            "reconciliation_required"
        });
        if identity.is_err_and(|error| error.is::<firefox_identity::ImageUnconfirmed>()) {
            v["window_observation_reason"] = "firefox_image_unconfirmed".into();
        }
        v["page_identity"] = "requires_operator_readback".into();
    }
    let mut lanes = Vec::new();
    for &(id, label) in LANES {
        let present = c
            .query_row(
                "SELECT profile FROM firefox_profiles WHERE lane=?1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(sql)?;
        lanes.push(
            json!({"lane":id,"label":label,"configured":present.is_some(),
            "directory_exists":present.as_deref().map(|p|Path::new(p).is_dir())}),
        );
    }
    Ok(json!({"reservation":v,"lanes":lanes,"scope":"local_firefox_reservation_only"}))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Reserve {
        actor: String,
        lane: String,
        object: String,
    },
    Attach {
        actor: String,
        pid: u32,
        window: String,
        object: String,
        evidence: String,
    },
    Takeover {
        actor: String,
        evidence: String,
    },
    ReturnControl {
        actor: String,
        object: String,
        evidence: String,
    },
    Release {
        actor: String,
        result: String,
        evidence: String,
    },
    Stop {
        actor: String,
        reason: String,
        evidence: String,
        not_before: Option<String>,
        #[serde(default)]
        account_wide: bool,
    },
}
impl Action {
    fn actor(&self) -> &str {
        match self {
            Self::Reserve { actor, .. }
            | Self::Attach { actor, .. }
            | Self::Takeover { actor, .. }
            | Self::ReturnControl { actor, .. }
            | Self::Release { actor, .. }
            | Self::Stop { actor, .. } => actor,
        }
    }
}

fn task(c: &Connection, day: &str, id: i64) -> ApiResult<(String, String, String, String)> {
    c.query_row(
        "SELECT assignee,recipient,state,kind FROM role_work WHERE day=?1 AND id=?2",
        params![day, id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()
    .map_err(sql)?
    .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "没有该业务任务"))
}

fn signed_x_route(c:&Connection,day:&str,id:i64,assignee:&str)->ApiResult<Option<(&'static str,String,i64)>>{
    let article=crate::article_delivery::assignment(c,day,id,assignee).map_err(sql)?;
    let short=crate::article_delivery::signed_assignment(c,day,id,assignee,"x","short").map_err(sql)?;
    Ok(match (short,article){
        (Some((_,_,fact,rev)),None)=>Some(("x-short",fact,rev)),
        (None,Some((_,_,fact,rev)))=>Some(("x-article",fact,rev)),
        _=>None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NormalFirefoxOpen { actor:String,engine:Option<String> }

pub(crate) async fn open_normal(
    State(app):State<Arc<App>>,Route((day,id)):Route<(String,i64)>,h:HeaderMap,
    Json(input):Json<NormalFirefoxOpen>,
)->ApiResult<([(header::HeaderName,&'static str);1],Json<Value>)>{
    same_host(&app,&h)?;
    valid_day(&day)?;
    let c=connection(&app.db)?;
    let (assignee,_,state,kind)=task(&c,&day,id)?;
    if input.actor!=assignee||kind!="publish"||state!="claimed"{
        return Err(invalid(StatusCode::FORBIDDEN,"请由这张已领取的发布任务的办理人打开编辑器"));
    }
    let (lane,fact,rev)=signed_x_route(&c,&day,id,&assignee)?
        .ok_or_else(||no("请先签收本单唯一一份当前版 X 稿图包"))?;
    if !crate::daily_database(&app.db)||!crate::browser_routing::normal_x(&app,lane){
        return Err(no("隔离工作台不能打开真实平台"));
    }
    let account=crate::relationship::ACCOUNT;
    if held_for(&c,account,lane)?.is_some(){
        return Err(no("本渠道仍有访问停点，请先按原记录核实恢复"));
    }
    let channel=if lane=="x-short"{"x"}else{"x_article"};
    let key=(day.clone(),fact,channel.to_owned());
    crate::review::approved_fingerprint(&c,&key,rev)?;
    let pending:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM firefox_draft_creations WHERE task=?1 AND state='pending')
        OR EXISTS(SELECT 1 FROM short_schedule_authorizations WHERE role_task=?1 AND state IN ('submitting','outcome_unknown'))
        OR EXISTS(SELECT 1 FROM article_workbench_receipts WHERE task=?1 AND intent_at IS NOT NULL)
        OR EXISTS(SELECT 1 FROM x_local_dispatch WHERE task=?1 AND carrier='article_workbench' AND intent IS NOT NULL)
        OR EXISTS(SELECT 1 FROM manual_x_handoffs WHERE day=?2 AND fact=?3 AND channel=?4 AND (post_id IS NOT NULL OR planned_at IS NOT NULL))",
        params![id,day,key.1,channel],|row|row.get(0)).map_err(sql)?;
    if pending{return Err(no("已有排期、原帖或未决动作，请先对账，不另开新稿"));}
    let url=if lane=="x-short"{
        "https://x.com/compose/post".to_owned()
    }else{
        article_workbench::bound_editor(&c,id)?.unwrap_or_else(||"https://x.com/compose/articles".into())
    };
    let mut receipt=crate::browser_routing::open_normal_x(&c,id,lane,&url,input.engine.as_deref())?;
    receipt["revision"]=rev.into();
    receipt["account"]=account.into();
    Ok(([(header::CACHE_CONTROL,"no-store")],Json(receipt)))
}

pub(crate) async fn open_normal_relationship(
    State(app):State<Arc<App>>,Route((day,id)):Route<(String,i64)>,h:HeaderMap,
    Json(input):Json<NormalFirefoxOpen>,
)->ApiResult<Json<Value>>{
    same_host(&app,&h)?;
    valid_day(&day)?;
    if !crate::browser_routing::normal_mode(&app)||!crate::daily_database(&app.db){
        return Err(invalid(StatusCode::FORBIDDEN,"仅正式工作台可以打开业务网站"));
    }
    let c=connection(&app.db)?;
    let (assignee,_,state,kind)=task(&c,&day,id)?;
    if input.actor!=assignee||kind!="interaction"||state!="claimed"{
        return Err(invalid(StatusCode::FORBIDDEN,"请由已领取关系复核单的办理人打开对象"));
    }
    let case=crate::relationship::read(&c,id)?.ok_or_else(||no("未登记本单对象"))?;
    let lane=match case["intent"].as_str(){
        Some("follow_candidate")=>"x-follow",Some("unfollow_review")=>"x-unfollow",
        _=>return Err(no("该复核单不需要打开关系对象")),
    };
    if case["account"]!=crate::relationship::ACCOUNT||held_for(&c,crate::relationship::ACCOUNT,lane)?.is_some(){
        return Err(no("本业务账号不符或仍有访问停点"));
    }
    let target=case["url"].as_str().and_then(crate::relationship::target)
        .ok_or_else(||no("无法核对本单对象"))?;
    Ok(Json(crate::browser_routing::request_desktop_tab(&c,Some(id),lane,
        &format!("https://x.com/{target}"),input.engine.as_deref())?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DesktopObservation { actor:String,observer:String,observation:Value }

fn desktop_observations(c:&Connection,day:&str,id:i64)->ApiResult<Value>{
    let mut q=c.prepare("SELECT digest,reported_by,observer,recorded_at,body
        FROM desktop_browser_observations WHERE day=?1 AND task=?2 ORDER BY observed_at DESC,digest LIMIT 20").map_err(sql)?;
    let rows=q.query_map(params![day,id],|r|{
        let raw:String=r.get(4)?;
        Ok(json!({"sha256":r.get::<_,String>(0)?,"reported_by":r.get::<_,String>(1)?,"observer":r.get::<_,String>(2)?,
            "recorded_at":r.get::<_,String>(3)?,"provenance":"operator_supplied_browser_observation",
            "open_request_id":null,"observation":serde_json::from_str::<Value>(&raw).unwrap_or_default()}))
    }).map_err(sql)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?;
    Ok(json!(rows))
}

pub(crate) async fn read_desktop_observations(
    State(app):State<Arc<App>>,Route((day,id)):Route<(String,i64)>,h:HeaderMap,
)->ApiResult<Json<Value>>{
    same_host(&app,&h)?;valid_day(&day)?;
    let c=connection(&app.db)?;
    task(&c,&day,id)?;
    Ok(Json(desktop_observations(&c,&day,id)?))
}

pub(crate) async fn record_desktop_observation(
    State(app):State<Arc<App>>,Route((day,id)):Route<(String,i64)>,h:HeaderMap,
    Json(input):Json<DesktopObservation>,
)->ApiResult<Json<Value>>{
    use sha2::{Digest,Sha256};
    same_host(&app,&h)?;valid_day(&day)?;
    let c=connection(&app.db)?;
    let (assignee,recipient,state,kind)=task(&c,&day,id)?;
    if (input.actor!=assignee&&input.actor!=recipient)||kind!="publish"||state=="assigned"||
        !short(input.observer.trim(),80){
        return Err(invalid(StatusCode::FORBIDDEN,"请由本单办理或接收岗具名记录观察"));
    }
    let raw=input.observation;
    let Some((source,_,_,rev))=crate::article_delivery::signed_assignment(&c,&day,id,&assignee,"x","short").map_err(sql)? else{
        return Err(no("缺这张发布单的已签短帖稿图绑定"));
    };
    let when=raw["observed_at"].as_str().and_then(|s|DateTime::parse_from_rfc3339(s).ok())
        .filter(|v|*v<=Utc::now()).ok_or_else(||no("缺有效的观察时间"))?;
    if raw["day"]!=day||raw["role_task"]!=id||raw["source_task"]!=source||raw["revision"]!=rev
        ||!matches!(raw["browser"].as_str(),Some("chrome"|"edge"|"firefox"))||raw["url"]!="https://x.com/compose/post"
        ||raw["account_menu"]["handle"]!=crate::relationship::ACCOUNT
        ||raw["account_menu"]["profile_link"]!="https://x.com/example_workbench_account"
        ||raw["account_verified"]!=true||raw["editor_verified"]!=true||raw["editor"]["editable"]!=true
        ||raw["filled"]!=false||raw["scheduled"]!=false||raw["submitted"]!=false{
        return Err(no("观察未对上本单、本版、账号及可见编辑器，或包含发布动作"));
    }
    let method=raw["method"].as_str().filter(|s|short(s,180)).ok_or_else(||no("请写明观察方式"))?;
    let body=json!({"browser":raw["browser"],"url":raw["url"],"observed_at":when.to_rfc3339(),
        "method":method,"source_task":source,"revision":rev,"account":raw["account_menu"]["handle"],
        "account_verified":true,"page_verified":true,"editor_empty":raw["editor"]["was_empty"].as_bool(),
        "filled":false,"scheduled":false,"submitted":false}).to_string();
    let digest=format!("{:x}",Sha256::digest(body.as_bytes()));
    c.execute("INSERT OR IGNORE INTO desktop_browser_observations VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id,day,digest,input.actor,input.observer.trim(),when.to_rfc3339(),Utc::now().to_rfc3339(),body]).map_err(sql)?;
    Ok(Json(desktop_observations(&c,&day,id)?))
}

pub async fn read(
    State(app): State<Arc<App>>,
    Route((day, id)): Route<(String, i64)>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let c = connection(&app.db)?;
    let (assignee,_,work_state,kind)=task(&c, &day, id)?;
    let mut result = view(&c, id)?;
    let route=signed_x_route(&c,&day,id,&assignee)?;
    let lane=route.as_ref().map(|v|v.0);
    let normal=crate::browser_routing::normal_x(&app,lane.unwrap_or("x-short"))
        &&matches!(kind.as_str(),"article"|"publish");
    result["draft_observer_enabled"] = (app.firefox_observer.is_some()&&!normal).into();
    if normal {
        let stop=lane.map(|l|held_for(&c,crate::relationship::ACCOUNT,l)).transpose()?.flatten();
        let (engine,available)=crate::browser_routing::effective_desktop(&c,lane.unwrap_or("x-short"))?;
        let desktop=json!({"available":crate::daily_database(&app.db)&&available,"engine":engine,
            "assigned_actor":assignee,"lane":lane,"active":work_state=="claimed","account_stop":stop});
        result["desktop_open"]=desktop.clone();
        result["normal_firefox"]=desktop;
        result["desktop_observations"]=desktop_observations(&c,&day,id)?;
    }
    if let Some(cfg) = &app.firefox_observer {
        result["default_article_entry"] = cfg.home().into();
        result["default_short_entry"] = cfg.short_home().into();
        let assignee: String = c
            .query_row("SELECT assignee FROM role_work WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .map_err(sql)?;
        let article = crate::article_delivery::assignment(&c, &day, id, &assignee)
            .map_err(sql)?
            .is_some();
        let short =
            crate::article_delivery::signed_assignment(&c, &day, id, &assignee, "x", "short")
                .map_err(sql)?
                .is_some();
        result["draft_lane"] = if short && !article {
            Some("x-short")
        } else if article && !short {
            Some("x-article")
        } else {
            None
        }
        .into();
        result["short_media_attempted"] = c
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM firefox_short_prefill
            WHERE task=?1 AND media_attempted_at IS NOT NULL)",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql)?
            .into();
        result["draft_target"] = result["reservation"]["object"]
            .as_str()
            .filter(|u| cfg.valid_object(u))
            .map(|u| {
                if u == cfg.home() {
                    "articles_home"
                } else {
                    "bound_draft"
                }
            })
            .into();
    }
    result["article_delivery"] = c.query_row(
        "SELECT attempted_at,release_at,public_url,
          EXISTS(SELECT 1 FROM firefox_article_cover_attempt a WHERE a.task=w.task)
          FROM firefox_article_work w WHERE task=?1",[id],|r| {
            Ok(json!({"attempted_at":r.get::<_,Option<String>>(0)?,"release_at":r.get::<_,Option<String>>(1)?,
                "public_url":r.get::<_,Option<String>>(2)?,"cover_attempted":r.get::<_,bool>(3)?}))
        }).optional().map_err(sql)?.unwrap_or(Value::Null);
    result["draft_creation_pending"]=c.query_row(
        "SELECT EXISTS(SELECT 1 FROM firefox_draft_creations WHERE task=?1 AND state='pending')",
        [id], |r|r.get::<_,bool>(0)).map_err(sql)?.into();
    result["draft_creation_recoverable"]=c.query_row(
        "SELECT EXISTS(SELECT 1 FROM firefox_draft_create_journal j JOIN firefox_draft_creations c USING(task)
          WHERE j.task=?1 AND c.state='pending')",[id],|r|r.get::<_,bool>(0)).map_err(sql)?.into();
    if kind=="publish" && (lane==Some("x-article") || article_workbench::owns_layout(&c,id)? ||
        article_workbench::owns_creation(&c,id)?) {
        result["article_workbench"]=article_workbench::view(&c,&day,id,&assignee,
            crate::browser_routing::normal_x(&app,"x-article"),app.task_clock)?;
    }
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DraftAction {
    Start {
        actor: String,
    },
    Reopen {
        actor: String,
        saved_confirmed: bool,
    },
    Observe {
        actor: String,
    },
    Open {
        actor: String,
    },
    OpenMatch {
        actor: String,
    },
    Create {
        actor: String,
        #[serde(default)]
        account_confirmed: bool,
    },
    ReconcileCreate {
        actor: String,
    },
    Layout {
        actor: String,
        #[serde(default)]
        account_confirmed: bool,
    },
    ResumeLayout {
        actor: String,
    },
    ApplyCover {
        actor: String,
    },
    CheckLayout {
        actor: String,
    },
    PreviewLayout {
        actor: String,
    },
    FillShort {
        actor: String,
    },
    ApplyShortMedia {
        actor: String,
    },
    AllowSubmit {
        actor: String,
        account_confirmed: bool,
        cover_confirmed: bool,
    },
    Reconcile {
        actor: String,
    },
    Bind {
        actor: String,
        object: String,
    },
    ArticleWorkbench {
        actor: String,
        command: article_workbench::Command,
    },
}

fn draft_action(app: &App, day: &str, id: i64, action: DraftAction) -> ApiResult<Value> {
    let actor = match &action {
        DraftAction::ArticleWorkbench { actor, .. } => actor,
        DraftAction::Start { actor }
        | DraftAction::Reopen { actor, .. }
        | DraftAction::Observe { actor }
        | DraftAction::Open { actor }
        | DraftAction::OpenMatch { actor }
        | DraftAction::Create { actor, .. }
        | DraftAction::ReconcileCreate { actor }
        | DraftAction::Layout { actor, .. }
        | DraftAction::ResumeLayout { actor }
        | DraftAction::ApplyCover { actor }
        | DraftAction::CheckLayout { actor }
        | DraftAction::PreviewLayout { actor }
        | DraftAction::FillShort { actor }
        | DraftAction::ApplyShortMedia { actor }
        | DraftAction::AllowSubmit { actor, .. }
        | DraftAction::Reconcile { actor }
        | DraftAction::Bind { actor, .. } => actor,
    };
    let mut observers = app
        .observed_firefox
        .lock()
        .map_err(|_| no("无法取得本机观察会话"))?;
    let mut c = connection(&app.db)?;
    let (assignee, recipient, state, kind) = task(&c, day, id)?;
    if matches!(&action, DraftAction::Create{..}|DraftAction::ReconcileCreate{..}|
        DraftAction::OpenMatch{..}|DraftAction::Bind{..}|DraftAction::Layout{..}|DraftAction::ResumeLayout{..}|
        DraftAction::ApplyCover{..}|DraftAction::AllowSubmit{..}|DraftAction::Reconcile{..}) &&
        (article_workbench::owns_layout(&c,id)? || article_workbench::owns_creation(&c,id)?) {
        return Err(no("本单已有长文交接记录，请沿原单的装版回执继续"));
    }
    if (actor != &assignee && actor != &recipient) || state == "assigned" {
        return Err(invalid(StatusCode::FORBIDDEN, "请由已领取任务的原角色操作"));
    }
    let existing = slot(&c, id)?;
    if !matches!(kind.as_str(), "article" | "publish") {
        return Err(no("只允许读取本单对应的 X 长文草稿"));
    }
    let disconnected = |reason: &str| {
        json!({
            "connected":false,"reason":reason,"page":null,"saved":null,"published":null,
            "account_confirmation":{"expected":existing["account"],"source":"operator_only","verified_by_browser":false}
        })
    };
    if existing.is_null() {
        return Ok(disconnected("no_reservation"));
    }
    let short_lane = existing["lane"] == "x-short";
    if existing["actor"] != **actor || !(short_lane || existing["lane"] == "x-article") {
        return Err(no("当前角色没有本单的 X 发布专窗预留"));
    }
    if crate::browser_routing::normal_x(app,existing["lane"].as_str().unwrap_or_default()){
        return Ok(disconnected("regular_firefox"));
    }
    if slot_hold(&c,&existing)?.is_some() {
        return Ok(disconnected("account_stop"));
    }
    let Some(cfg) = &app.firefox_observer else {
        return Ok(disconnected("not_enabled"));
    };
    if matches!(
        action,
        DraftAction::Start { .. } | DraftAction::Reopen { .. }
    ) {
        let reopen = if let DraftAction::Reopen {
            saved_confirmed, ..
        } = action
        {
            if !saved_confirmed || !matches!(existing["state"].as_str(), Some("attached" | "human"))
            {
                return Err(no(
                    "只允许原占用人确认草稿已保存或无未保存内容后重开本单专窗",
                ));
            }
            let (Some(pid), Some(birth)) = (
                existing["pid"].as_u64().and_then(|n| u32::try_from(n).ok()),
                existing["birth"].as_str(),
            ) else {
                return Err(no("缺原 Firefox 进程身份，不能安全重开"));
            };
            if crate::process::inspect(pid).map_err(|_| no("无法核实原 Firefox 是否已退出"))?
                ["born"]
                == birth
            {
                return Err(no("原 Firefox 仍在运行。请正常关闭本单专窗，再重开"));
            }
            observers.remove(&id);
            true
        } else {
            if existing["state"] != "reserved"
                || !existing["pid"].is_null()
                || observers.contains_key(&id)
            {
                return Err(no("只允许启动尚未绑定的新专窗；现有 Firefox 不接入"));
            }
            false
        };
        let object = existing["object"].as_str().unwrap();
        if if short_lane {
            object != cfg.short_home()
        } else {
            !cfg.valid_object(object)
        } {
            return Err(no("请使用本单专窗支持的固定编辑器地址"));
        }
        if short_lane {
            crate::article_delivery::short_package(&c, day, id, actor)?;
        }
        let profile = Path::new(existing["profile"].as_str().unwrap());
        cfg.check_profile(profile, &app.db)
            .map_err(|e| no(&e.to_string()))?;
        let lane = existing["lane"].as_str().unwrap();
        let shared =
            crate::browser_routing::shared_profile(&c, lane).map_err(|e| no(&e.to_string()))?;
        let observer = if let Some((key, shared_profile, exe)) = shared {
            if shared_profile != profile {
                return Err(no("共享窗口 profile 已变；不要认领旧窗"));
            }
            let mut windows = app
                .shared_metrics
                .try_lock()
                .map_err(|_| no("共享窗口有原动作未结束"))?;
            if windows
                .get(&key)
                .map(|w| w.ended())
                .transpose()
                .map_err(|e| no(&e.to_string()))?
                .unwrap_or(false)
            {
                windows.remove(&key);
            }
            if !windows.contains_key(&key) {
                let launch_cfg = cfg
                    .with_executable(&exe, &app.db)
                    .map_err(|e| no(&e.to_string()))?;
                let opened = crate::firefox_observer::SharedMetricsObserver::start(
                    launch_cfg,
                    profile.into(),
                )
                .map_err(|e| no(&e.to_string()))?;
                windows.insert(key.clone(), opened);
            }
            let open = &windows[&key];
            if open.profile != profile {
                return Err(no("原共享窗口使用另一个 profile"));
            }
            open.draft(id)
        } else {
            let selected = crate::browser_routing::exclusive_executable(&c, lane)
                .map_err(|e| no(&e.to_string()))?;
            let launch_cfg = match selected {
                Some(exe) => cfg
                    .with_executable(&exe, &app.db)
                    .map_err(|e| no(&e.to_string()))?,
                None => cfg.clone(),
            };
            crate::firefox_observer::Observer::start(launch_cfg, profile.into())
                .map_err(|e| no(&e.to_string()))?
        };
        let tx = c
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        if slot(&tx, id)? != existing || slot_hold(&tx,&existing)?.is_some()
        {
            return Err(no("启动期间原预留或账号停点已变化，未接入"));
        }
        tx.execute("UPDATE firefox_slots SET state='attached',pid=?2,birth=?3,hwnd=?4,updated_at=?5,
            last_action='observer_start',receipt='工作台启动专窗；登录及账号需人工确认' WHERE task=?1",
            params![id,observer.pid,observer.birth,observer.hwnd.to_string(),now()]).map_err(sql)?;
        if reopen {
            event(&tx, id, "observer-reopen", &json!({
                "previous_pid":existing["pid"],"previous_birth":existing["birth"],"previous_window":existing["window"],
                "previous_action":existing["last_action"],"previous_receipt":existing["receipt"],
                "actor":actor,"saved_or_no_unsaved_confirmed_by_operator":true
            }).to_string())?;
        } else {
            event(
                &tx,
                id,
                "observer-start",
                "工作台启动并核实 Firefox 进程、实际窗口及唯一页面",
            )?;
        }
        tx.commit().map_err(sql)?;
        observer.adopted();
        observers.insert(id, observer);
        return Ok(
            json!({"connected":true,"page":null,"saved":null,"published":null,
            "account_confirmation":{"expected":existing["account"],"source":"operator_only","verified_by_browser":false}}),
        );
    }
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    if slot(&tx, id)? != existing {
        return Ok(disconnected("reservation_changed"));
    }
    if slot_hold(&tx,&existing)?.is_some() {
        return Ok(disconnected("account_stop"));
    }
    if existing["state"] != "attached" {
        return Ok(disconnected("not_attached"));
    }
    let Some(observer) = observers.get(&id).filter(|o| {
        existing["pid"] == o.pid
            && existing["birth"] == o.birth
            && existing["window"] == o.hwnd.to_string()
    }) else {
        return Ok(disconnected("not_product_window"));
    };
    let bound_object = existing["object"].as_str().unwrap();
    let short_pack = if short_lane {
        if bound_object != cfg.short_home()
            || !matches!(
                action,
                DraftAction::Open { .. }
                    | DraftAction::Observe { .. }
                    | DraftAction::FillShort { .. }
                    | DraftAction::ApplyShortMedia { .. }
            )
        {
            return Err(no("短帖准备专窗只允许观察、打开、预填和上传审定图"));
        }
        let pack = crate::article_delivery::short_package(&tx, day, id, actor)?;
        let digest = pack["fingerprint"].as_str().unwrap();
        if matches!(
            action,
            DraftAction::FillShort { .. } | DraftAction::ApplyShortMedia { .. }
        ) {
            if tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM x_local_dispatch WHERE task=?1
                AND (state='queued' OR intent IS NOT NULL))",
                    [id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(sql)?
            {
                return Err(no("原短帖已有到点放行或提交意图，只能沿原记录对账"));
            }
            let prior: Option<(String, String)> = tx
                .query_row(
                    "SELECT digest,object FROM firefox_short_prefill WHERE task=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sql)?;
            if prior
                .as_ref()
                .is_some_and(|(d, o)| d != digest || o != bound_object)
            {
                return Err(no("已有不同稿版或专窗的预填记录，请先对账"));
            }
            if matches!(action, DraftAction::ApplyShortMedia { .. }) {
                if prior.is_none() || pack["media"].is_null() {
                    return Err(no("请先核对正文与本单审定图"));
                }
                if tx
                    .execute(
                        "UPDATE firefox_short_prefill SET media_attempted_at=?2
                    WHERE task=?1 AND media_attempted_at IS NULL",
                        params![id, now()],
                    )
                    .map_err(sql)?
                    != 1
                {
                    return Err(no("本单已发起图片上传，请核对原短帖，不能再次上传"));
                }
            } else {
                tx.execute("INSERT OR IGNORE INTO firefox_short_prefill(task,digest,revision,object) VALUES(?1,?2,?3,?4)",
                    params![id,digest,pack["revision"].as_i64().unwrap(),bound_object]).map_err(sql)?;
            }
        }
        Some(pack)
    } else {
        if matches!(
            action,
            DraftAction::FillShort { .. } | DraftAction::ApplyShortMedia { .. }
        ) {
            return Err(no("请使用本单短帖专窗"));
        }
        None
    };
    let bind = match &action {
        DraftAction::Bind { object, .. } => {
            if bound_object != cfg.home() || object == bound_object || !cfg.valid_object(object) {
                return Err(no(
                    "只允许把本单长文首页确认到一个具体草稿，已有草稿绑定不能更换",
                ));
            }
            Some(object.as_str())
        }
        _ => None,
    };
    let create = matches!(action, DraftAction::Create { .. });
    let reconcile_create = matches!(action, DraftAction::ReconcileCreate { .. });
    let open_match = matches!(action, DraftAction::OpenMatch { .. });
    let matching_pack = if kind == "publish"
        && bound_object == cfg.home()
        && matches!(
            action,
            DraftAction::Open { .. }
                | DraftAction::Observe { .. }
                | DraftAction::Create { .. }
                | DraftAction::OpenMatch { .. }
        ) {
        let available = crate::article_delivery::package(&tx, day, id, actor);
        if create || open_match {
            Some(available?)
        } else {
            available.ok()
        }
    } else {
        None
    };
    let first = matching_pack.is_some()
        && !tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM firefox_draft_creations WHERE task=?1
         UNION SELECT 1 FROM firefox_article_work WHERE task=?1
         UNION SELECT 1 FROM firefox_slot_events WHERE task=?1
           AND action IN ('bind-draft','create-draft','verified-existing-draft'))",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql)?;
    if create && kind == "publish" && !first {
        return Err(no("本单已有平台处理记录或结果待核；请继续原稿，不能新建"));
    }
    if create
        && tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM firefox_draft_creations WHERE task=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql)?
    {
        return Err(no("本单已有建稿记录，结果未知时请先对账"));
    }
    if open_match && (matching_pack.is_none() || tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM firefox_draft_creations WHERE task=?1 AND state='pending')",
        [id],|r|r.get::<_,bool>(0)).map_err(sql)?) {
        return Err(no("只允许从本单长文列表核对当前稿包；原草稿结果待核时不可另选"));
    }
    let publishing = matches!(
        action,
        DraftAction::Layout { .. }
            | DraftAction::ResumeLayout { .. }
            | DraftAction::ApplyCover { .. }
            | DraftAction::CheckLayout { .. }
            | DraftAction::PreviewLayout { .. }
            | DraftAction::AllowSubmit { .. }
            | DraftAction::Reconcile { .. }
    );
    let write_layout = matches!(
        action,
        DraftAction::Layout { .. }
            | DraftAction::ResumeLayout { .. }
            | DraftAction::ApplyCover { .. }
    );
    let pack = publishing
        .then(|| crate::article_delivery::package(&tx, day, id, actor))
        .transpose()?;
    let stage = if let Some(pack) = &pack {
        if bound_object == cfg.home() || !cfg.valid_object(bound_object) {
            return Err(no("请先打开本单已绑定的草稿，或准备空白新稿"));
        }
        Some(crate::article_delivery::stage(
            &tx,
            day,
            id,
            bound_object,
            pack,
            write_layout,
            &action,
        )?)
    } else {
        None
    };
    use crate::firefox_observer::DraftCommand;
    let mut inline_prefix = vec![];
    let mut pending_inline = false;
    if let Some(pack) = &pack {
        let mut q = tx
            .prepare(
                "SELECT ordinal,media,after_block,platform_id FROM firefox_article_inline_attempt
            WHERE task=?1 ORDER BY ordinal",
            )
            .map_err(sql)?;
        for row in q
            .query_map([id], |r| {
                Ok((
                    r.get::<_, usize>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, usize>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(sql)?
        {
            let (ordinal, media, after, platform_id) = row.map_err(sql)?;
            if pending_inline
                || ordinal != inline_prefix.len()
                || !pack
                    .images
                    .get(ordinal)
                    .is_some_and(|p| p.id == media && p.after == after)
            {
                return Err(no("正文图登记与本单已签收版本不符，先对账"));
            }
            if let Some(platform_id) = platform_id {
                inline_prefix.push(json!({"id":platform_id,"after":after}));
            } else {
                pending_inline = true;
            }
        }
    }
    let article_input = |with_cover| {
        let mut input = pack.as_ref().unwrap().input(with_cover);
        input["expected_inline"] = json!(inline_prefix);
        input
    };
    let public_pack = if matches!(action, DraftAction::Reconcile { .. }) {
        let mut input = article_input(false);
        input["expected_cover_media_id"] = json!(crate::x_dispatch::saved_cover(
            &tx,
            id,
            &pack.as_ref().unwrap().fingerprint,
            bound_object
        )?);
        Some(input)
    } else {
        None
    };
    let mut inline_attempt = None;
    let mut inline_command = None;
    if matches!(action, DraftAction::ResumeLayout { .. }) {
        let pack = pack.as_ref().unwrap();
        let index = inline_prefix.len();
        if let Some(image) = pack.images.get(index) {
            let body = observer
                .perform(
                    DraftCommand::CheckLayout {
                        pack: article_input(false),
                    },
                    bound_object,
                )
                .map_err(|_| no("无法核对本单正文和已上传的图"))?;
            if body["page"]["stop"].is_null() && pending_inline {
                return Err(no("上次正文图操作结果未确认，请核对原图位，不能重复上传"));
            }
            if body["page"]["text_matches"] == true
                && body["page"]["inline_prefix_matches"] == true
                && body["page"]["platform_account"] == "@example_workbench_account"
                && body["page"]["stop"].is_null()
            {
                tx.execute(
                    "INSERT INTO firefox_article_inline_attempt(task,ordinal,media,after_block,at)
                    VALUES(?1,?2,?3,?4,?5)",
                    params![id, index, image.id, image.after, now()],
                )
                .map_err(sql)?;
                let mut input = article_input(false);
                input["upload"] = pack.image_input(index);
                input["upload_after"] = image.after.into();
                inline_attempt = Some(index);
                inline_command = Some(DraftCommand::ApplyInline { pack: input });
            }
        }
    }
    let mut preflight = None;
    let mut create_request = Value::Null;
    let mut prior_ids = Value::Null;
    if reconcile_create {
        if bound_object != cfg.home() {
            return Err(no("已绑定原稿，不能重新对账建稿"));
        }
        let journal:Option<String>=tx.query_row(
            "SELECT baseline FROM firefox_draft_create_journal j JOIN firefox_draft_creations c USING(task)
            WHERE j.task=?1 AND c.state='pending'",[id],|r|r.get(0)).optional().map_err(sql)?;
        let original: Value = serde_json::from_str(
            journal
                .as_deref()
                .ok_or_else(|| no("该次建稿没有持久基线，保留待核，不能猜绑定"))?,
        )
        .map_err(anyhow::Error::from)?;
        if original["pid"] != existing["pid"]
            || original["birth"] != existing["birth"]
            || original["window"] != existing["window"]
            || original["object"] != bound_object
        {
            return Err(no("与原建稿窗口身份不符，保留待核"));
        }
        prior_ids = original["prior_draft_ids"].clone();
    }
    if create {
        if bound_object != cfg.home() {
            return Err(no("本单已有草稿，请打开原稿"));
        }
        let account_confirmed = matches!(
            &action,
            DraftAction::Create {
                account_confirmed: true,
                ..
            }
        );
        create_request = json!({"account_confirmed":account_confirmed,"title":matching_pack.as_ref().map(|p|&p.title),"first":first});
        let mut plan = observer
            .perform(
                DraftCommand::PlanCreate {
                    request: create_request.clone(),
                },
                bound_object,
            )
            .map_err(|_| no("未确认建稿前的列表基线；未点创建"))?;
        let ids = plan["page"]
            .as_object_mut()
            .and_then(|p| p.remove("private_prior_draft_ids"));
        if let Some(ids) =
            ids.filter(|ids| ids.is_array() && plan["page"]["can_click_once"] == true)
        {
            let inserted=tx.execute("INSERT OR IGNORE INTO firefox_draft_creations(task,state,at) VALUES(?1,'pending',?2)",
                params![id,now()]).map_err(sql)?;
            if inserted != 1 {
                return Err(no("本单已有建稿记录，结果未知时请先对账"));
            }
            let baseline = json!({"pid":existing["pid"],"birth":existing["birth"],"window":existing["window"],
                "object":bound_object,"account":existing["account"],"source_revision":matching_pack.as_ref().map(|p|p.revision),
                "observed_at":plan["observed_at"],"prior_draft_ids":ids});
            tx.execute(
                "INSERT INTO firefox_draft_create_journal VALUES(?1,?2,'before_click',NULL)",
                params![id, baseline.to_string()],
            )
            .map_err(sql)?;
            create_request["prior_draft_ids"] = ids;
        } else {
            plan["creation"] = "not_dispatched".into();
            preflight = Some(plan);
        }
    }
    tx.commit().map_err(sql)?;
    let command = match action {
        DraftAction::Open { .. } if short_lane => DraftCommand::ShortOpen,
        DraftAction::Observe { .. } if short_lane => DraftCommand::ShortObserve {
            pack: short_pack.as_ref().unwrap().clone(),
        },
        DraftAction::FillShort { .. } => DraftCommand::ShortFill {
            pack: short_pack.as_ref().unwrap().clone(),
        },
        DraftAction::ApplyShortMedia { .. } => DraftCommand::ShortMedia {
            pack: short_pack.as_ref().unwrap().clone(),
        },
        DraftAction::Open { .. } => DraftCommand::Open {
            title: matching_pack.as_ref().map(|p| p.title.clone()),
            first,
        },
        DraftAction::OpenMatch { .. } => DraftCommand::OpenMatch {
            pack: matching_pack.as_ref().unwrap().input(false),
        },
        DraftAction::Create { .. } => DraftCommand::Create {
            request: create_request,
        },
        DraftAction::ReconcileCreate { .. } => DraftCommand::ReconcileCreate { prior_ids },
        DraftAction::Observe { .. } if matching_pack.is_some() => DraftCommand::ObserveMatch {
            title: matching_pack.as_ref().unwrap().title.clone(),
            first,
        },
        DraftAction::Layout {
            account_confirmed, ..
        } => {
            let mut input = article_input(true);
            input["account_confirmed"] = account_confirmed.into();
            DraftCommand::Layout { pack: input }
        }
        DraftAction::ResumeLayout { .. } => {
            inline_command.unwrap_or_else(|| DraftCommand::ResumeLayout {
                pack: article_input(false),
            })
        }
        DraftAction::ApplyCover { .. } => DraftCommand::ApplyCover {
            pack: article_input(true),
        },
        DraftAction::CheckLayout { .. } | DraftAction::AllowSubmit { .. } => {
            DraftCommand::CheckLayout {
                pack: article_input(false),
            }
        }
        DraftAction::PreviewLayout { .. } => DraftCommand::PreviewLayout {
            pack: article_input(false),
        },
        DraftAction::Reconcile { .. } => DraftCommand::Public {
            pack: public_pack.as_ref().unwrap().clone(),
        },
        _ => DraftCommand::Observe,
    };
    let response = match preflight {
        Some(plan) => Ok(plan),
        None => observer.perform(command, bind.unwrap_or(bound_object)),
    };
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    if slot(&tx, id)? != existing {
        return Ok(disconnected("reservation_changed"));
    }
    let Ok(mut result) = response else {
        if create || reconcile_create {
            tx.execute("UPDATE firefox_draft_create_journal SET stage='needs_reconcile',detail='observer_failed' WHERE task=?1",[id]).map_err(sql)?;
            tx.commit().map_err(sql)?;
        } else if write_layout {
            event(&tx, id, "article-layout-result", "observer_result_unknown")?;
            tx.commit().map_err(sql)?;
        } else if short_lane {
            event(&tx, id, "short-prefill-result", "observer_result_unknown")?;
            tx.commit().map_err(sql)?;
        }
        return Ok(disconnected(if create || reconcile_create {
            "creation_unknown"
        } else {
            "window_or_page_unconfirmed"
        }));
    };
    if let Some(index) = inline_attempt {
        let upload = &result["inline_upload"];
        if upload["status"] == "verified" {
            let media = upload["platform_id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .ok_or_else(|| no("正文图平台身份缺失，保留待对账"))?;
            tx.execute("UPDATE firefox_article_inline_attempt SET platform_id=?3 WHERE task=?1 AND ordinal=?2 AND platform_id IS NULL",
                params![id,index,media]).map_err(sql)?;
        } else if upload["status"] == "not_dispatched" {
            tx.execute("DELETE FROM firefox_article_inline_attempt WHERE task=?1 AND ordinal=?2 AND platform_id IS NULL",
                params![id,index]).map_err(sql)?;
        }
    }
    if pending_inline && result["layout"] == "resume_available" && result["page"]["stop"].is_null()
    {
        result["layout"] = "partial".into();
        result["inline_upload"] = json!({"status":"outcome_unknown"});
    }
    if let Some(pack) = &short_pack {
        if result["short_media"] == "not_dispatched"
            && matches!(action, DraftAction::ApplyShortMedia { .. })
        {
            tx.execute(
                "UPDATE firefox_short_prefill SET media_attempted_at=NULL WHERE task=?1",
                [id],
            )
            .map_err(sql)?;
        }
        let check = crate::article_delivery::short_package(&tx, day, id, actor)?;
        if check["fingerprint"] != pack["fingerprint"] {
            return Err(no("短帖稿版在操作期间已变化，请先对账"));
        }
        result["short_package"] = json!({"source_task":pack["source_task"],"revision":pack["revision"],
            "media":pack["media"]["id"],"fingerprint":pack["fingerprint"]});
        event(
            &tx,
            id,
            "short-prefill-result",
            &json!({"object":bound_object,"package":result["short_package"],
            "status":result["short_prefill"],"observed":result["page"]["short_status"],
            "media":result["short_media"]})
            .to_string(),
        )?;
    }
    if let Some(pack) = &pack {
        if write_layout
            || matches!(
                action,
                DraftAction::CheckLayout { .. } | DraftAction::PreviewLayout { .. }
            )
        {
            event(&tx,id,"article-layout-result",&json!({
                "object":bound_object,"revision":pack.revision,"fingerprint":pack.fingerprint,
                "layout":result["layout"],"steps":result["layout_steps"],"inline_upload":result["inline_upload"],
                "checkpoint":result["page"]["text_checkpoint"],"readback":result["page"]["editor_readback"]["status"]
            }).to_string())?;
        }
    }
    if create || reconcile_create {
        match result["creation"].as_str() {
            Some("empty_draft_ready") => {
                let object = result["new_object"]
                    .as_str()
                    .filter(|s| *s != bound_object && cfg.valid_object(s))
                    .ok_or_else(|| no("新草稿地址不能核实，保留待对账"))?;
                tx.execute(
                    "UPDATE firefox_draft_creations SET state='bound',object=?2 WHERE task=?1",
                    params![id, object],
                )
                .map_err(sql)?;
                tx.execute(
                    "UPDATE firefox_slots SET object=?2,updated_at=?3 WHERE task=?1",
                    params![id, object, now()],
                )
                .map_err(sql)?;
                tx.execute("UPDATE firefox_draft_create_journal SET stage='bound',detail=NULL WHERE task=?1",[id]).map_err(sql)?;
                event(&tx, id, "create-draft", object)?;
            }
            Some("not_dispatched") if create => {
                tx.execute(
                    "DELETE FROM firefox_draft_creations WHERE task=?1 AND state='pending'",
                    [id],
                )
                .map_err(sql)?;
                tx.execute(
                    "DELETE FROM firefox_draft_create_journal WHERE task=?1",
                    [id],
                )
                .map_err(sql)?;
            }
            _ => {
                tx.execute("UPDATE firefox_draft_create_journal SET stage='needs_reconcile',detail=?2 WHERE task=?1",
                    params![id,result["creation_reason"].as_str().unwrap_or("no_verified_editor")]).map_err(sql)?;
            }
        }
    }
    if let Some(reason) = result["page"]["stop"].as_str() {
        record_observed_stop(&tx,existing["account"].as_str().unwrap_or_default(),id,reason,
            existing["lane"].as_str().unwrap_or("account"),
            if existing["lane"]=="x-short" {"x_short_editor"} else {"x_article_editor"},
            "工作台观察到 Firefox 停点",&result["page"])?;
        tx.execute(
            "UPDATE firefox_slots SET state='reconcile',updated_at=?2,last_action='platform_stop',
            receipt='工作台观察到 Firefox 的可见平台停点' WHERE task=?1",
            params![id, now()],
        )
        .map_err(sql)?;
        event(&tx, id, "platform-stop", reason)?;
    } else if let Some(pack) = &pack {
        let still = crate::article_delivery::package(&tx, day, id, actor)?;
        if still.fingerprint != pack.fingerprint
            || still.source_task != pack.source_task
            || still.sequence != pack.sequence
        {
            return Err(no("平台操作期间原稿包已变化，请先对账"));
        }
        crate::article_delivery::finish(
            &tx,
            day,
            id,
            actor,
            pack,
            &action,
            stage.as_ref().unwrap(),
            public_pack.as_ref(),
            &mut result,
        )?;
        result["package"] = pack.metadata();
    } else if open_match && result["matching_draft"] == "verified_existing" {
        let current = crate::article_delivery::package(&tx, day, id, actor)?;
        let expected = matching_pack.as_ref().unwrap();
        if current.fingerprint != expected.fingerprint
            || current.source_task != expected.source_task
            || current.sequence != expected.sequence
        {
            return Err(no("原稿包在核对期间变化，未绑定平台草稿"));
        }
        let object = result["verified_object"]
            .as_str()
            .filter(|s| *s != bound_object && cfg.valid_object(s))
            .ok_or_else(|| no("匹配的草稿地址不能核实"))?;
        let in_use: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM firefox_slots
          WHERE task<>?1 AND lane='x-article' AND object=?2)",
                params![id, object],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if in_use {
            return Err(no("平台草稿已归属另一单，未绑定"));
        }
        tx.execute(
            "UPDATE firefox_slots SET object=?2,updated_at=?3 WHERE task=?1",
            params![id, object, now()],
        )
        .map_err(sql)?;
        event(&tx,id,"verified-existing-draft",&json!({"object":object,"source_task":current.source_task,
            "sequence":current.sequence,"revision":current.revision,"fingerprint":current.fingerprint}).to_string())?;
        result["package"] = current.metadata();
    } else if let Some(object) = bind {
        if result["page"]["object_matched"] != true {
            return Err(no("当前专窗未显示这个草稿，未绑定"));
        }
        tx.execute(
            "UPDATE firefox_slots SET object=?2,updated_at=?3 WHERE task=?1",
            params![id, object, now()],
        )
        .map_err(sql)?;
        event(&tx, id, "bind-draft", object)?;
    }
    event(
        &tx,
        id,
        "observe-draft",
        result["page"]["type"].as_str().unwrap_or("unknown"),
    )?;
    tx.commit().map_err(sql)?;
    result["account_confirmation"] = json!({"expected":existing["account"],"source":"operator_only","verified_by_browser":false,
        "visible_handle":result["page"]["platform_account"]});
    Ok(result)
}

pub async fn draft(
    State(app): State<Arc<App>>,
    Route((day, id)): Route<(String, i64)>,
    h: HeaderMap,
    Json(action): Json<DraftAction>,
) -> ApiResult<([(header::HeaderName, &'static str); 1], Json<Value>)> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let result = tokio::task::spawn_blocking(move || match action {
        DraftAction::ArticleWorkbench { actor, command } => article_workbench::apply(&app,&day,id,&actor,command),
        action => draft_action(&app, &day, id, action),
    })
        .await
        .map_err(anyhow::Error::from)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

pub async fn apply(
    State(app): State<Arc<App>>,
    Route((day, id)): Route<(String, i64)>,
    h: HeaderMap,
    Json(action): Json<Action>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let mut observers = app
        .observed_firefox
        .try_lock()
        .map_err(|_| no("本机 Firefox 正在办理本单动作，请等回执再切换操作人"))?;
    let mut c = connection(&app.db)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let (assignee, recipient, work_state, kind) = task(&tx, &day, id)?;
    let owner = action.actor();
    let existing = slot(&tx, id)?;
    if (owner != assignee && owner != recipient) || work_state == "assigned" {
        return Err(invalid(StatusCode::FORBIDDEN, "请由原任务的已领取角色办理"));
    }
    if !matches!(&action, Action::Reserve { .. }) && existing["actor"] != owner {
        return Err(no("当前角色没有这项业务的浏览器占用"));
    }
    match action {
        Action::Reserve {
            actor,
            lane,
            object,
        } => {
            if crate::browser_routing::normal_x(&app,&lane){
                return Err(no("本单发布使用日常浏览器；不另开一个配置"));
            }
            if !short(&object, 500) {
                return Err(no("请填写本次在 Firefox 处理的具体页面或对象"));
            }
            let allowed = match kind.as_str() {
                "short" => matches!(lane.as_str(), "x-short" | "x-validation"),
                "article" => matches!(lane.as_str(), "x-article" | "x-validation"),
                "publish" => matches!(
                    lane.as_str(),
                    "x-short" | "x-article" | "x-readback" | "web-review"
                ),
                "material" => matches!(
                    lane.as_str(),
                    "x-intake"
                        | "forum"
                        | "reddit"
                        | "x-readback"
                        | "x-validation"
                        | "x-metrics"
                        | "bilibili-metrics"
                        | "youtube-metrics"
                        | "wechat-video-metrics"
                        | "gsc"
                        | "bing"
                ),
                "interaction" => matches!(
                    lane.as_str(),
                    "x-follow" | "x-unfollow" | "x-nightly" | "x-readback" | "x-metrics"
                ),
                _ => false,
            };
            if !allowed || existing.is_null() && work_state == "received" {
                return Err(no("这个原任务不能为该业务占用浏览器"));
            }
            let account = tx
                .query_row(
                    "SELECT account FROM firefox_profiles WHERE lane=?1",
                    [&lane],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(sql)?
                .ok_or_else(|| no("该业务尚未登记实际 Firefox profile"))?;
            if held_for(&tx,&account,&lane)?.is_some() {
                return Err(no("此业务有尚未解除的访问停点"));
            }
            let object = if matches!(lane.as_str(), "x-follow" | "x-unfollow") {
                let who = crate::relationship::target(&object)
                    .ok_or_else(|| no("关注候选或取关复核要填写唯一的 X 用户主页"))?;
                let expected = if lane == "x-follow" {
                    "follow_candidate"
                } else {
                    "unfollow_review"
                };
                let case = crate::relationship::read(&tx, id)?
                    .ok_or_else(|| no("请在原关系任务记录目标、用途、理由与来源"))?;
                if case["target"] != who || case["intent"] != expected {
                    return Err(no("窗口对象或用途与原互动任务不符"));
                }
                let object = format!("https://x.com/{who}");
                let opposite:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM firefox_slots f JOIN firefox_profiles p USING(lane)
                    WHERE p.account=?1 AND f.object=?2 AND f.lane IN ('x-follow','x-unfollow') AND f.task<>?3
                    AND f.state<>'released')",params![account,object,id],|r|r.get(0)).map_err(sql)?;
                if opposite {
                    return Err(no("同账号对这个人已有关系复核或人工动作，先收清原单"));
                }
                object
            } else {
                object
            };
            if existing.is_null() {
                tx.execute(
                    "INSERT INTO firefox_slots(task,lane,actor,object,state,created_at,updated_at)
                    VALUES (?1,?2,?3,?4,'waiting',?5,?5)",
                    params![id, lane, actor, object, now()],
                )
                .map_err(sql)?;
                event(&tx, id, "requested", &object)?;
            } else if existing["lane"] != lane
                || existing["actor"] != actor
                || existing["object"] != object
            {
                return Err(no("该业务单已有不同的占用，请先核对原单"));
            }
            let earlier=tx.query_row("SELECT task FROM firefox_slots WHERE lane=?1 AND state='waiting' ORDER BY created_at,task LIMIT 1",
                [&lane],|r|r.get::<_,i64>(0)).optional().map_err(sql)?;
            let active: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM firefox_slots WHERE lane=?1
                AND state IN ('reserved','attached','human','reconcile'))",
                    [&lane],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            if !active && earlier == Some(id) {
                tx.execute(
                    "UPDATE firefox_slots SET state='reserved',updated_at=?2 WHERE task=?1",
                    params![id, now()],
                )
                .map_err(sql)?;
                event(&tx, id, "reserved", &object)?;
            }
        }
        Action::Attach {
            pid,
            window,
            object,
            evidence,
            ..
        } => {
            if existing["state"] != "reserved"
                || existing["object"] != object
                || !short(&evidence, 1000)
            {
                return Err(no("请先取得原任务预留，并核对同一页面对象"));
            }
            if slot_hold(&tx,&existing)?.is_some() {
                return Err(no("此业务仍存在访问停点"));
            }
            let hwnd = window.parse::<u64>().map_err(|_| no("窗口编号无效"))?;
            let probe = firefox_identity::inspect(
                pid,
                hwnd,
                Path::new(existing["profile"].as_str().unwrap()),
            )
            .map_err(|e| invalid(StatusCode::CONFLICT, &e.to_string()))?;
            tx.execute(
                "UPDATE firefox_slots SET state='attached',pid=?2,birth=?3,hwnd=?4,updated_at=?5,
                last_action='attach',receipt=?6 WHERE task=?1",
                params![id, pid, probe["born"].as_str(), window, now(), evidence],
            )
            .map_err(sql)?;
            event(&tx, id, "attached", &evidence)?;
        }
        Action::Takeover { evidence, .. } => {
            if !matches!(existing["state"].as_str(), Some("reserved" | "attached"))
                || !short(&evidence, 1000)
            {
                return Err(no("本任务没有可接管的独占窗口"));
            }
            tx.execute("UPDATE firefox_slots SET state='human',updated_at=?2,last_action='human',receipt=?3 WHERE task=?1",
                params![id,now(),evidence]).map_err(sql)?;
            event(&tx, id, "human-takeover", &evidence)?;
        }
        Action::ReturnControl {
            object, evidence, ..
        } => {
            if !matches!(
                existing["state"].as_str(),
                Some("human" | "attached" | "reconcile")
            ) || existing["object"] != object
                || !short(&evidence, 1000)
            {
                return Err(no("请核对原页面、最后动作及回执"));
            }
            let same = window_identity(&existing).is_ok()
                && slot_hold(&tx,&existing)?.is_none();
            if same && existing["last_action"] == "platform_stop" {
                if let Some(observer) = observers.get(&id) {
                    observer
                        .perform(crate::firefox_observer::DraftCommand::ResumeGuard, &object)?;
                }
            }
            tx.execute("UPDATE firefox_slots SET state=?2,updated_at=?3,last_action='return',receipt=?4 WHERE task=?1",
                params![id,if same{"attached"}else{"reconcile"},now(),evidence]).map_err(sql)?;
            event(
                &tx,
                id,
                if same { "returned" } else { "reconcile" },
                &evidence,
            )?;
        }
        Action::Release {
            result, evidence, ..
        } => {
            if matches!(existing["lane"].as_str(),Some("x-follow"|"x-unfollow"))
                && crate::relationship::manual_status(&tx,id)?
                    .is_some_and(|a|a["status"]=="pending_reconciliation") {
                return Err(no("本单人工关系动作未对账，保留原预留；不能交还有结果未知的对象"));
            }
            if !matches!(
                existing["state"].as_str(),
                Some("reserved" | "attached" | "human" | "reconcile" | "waiting")
            ) || !matches!(result.as_str(), "no_action" | "confirmed" | "unknown")
                || !short(&evidence, 1000)
            {
                return Err(no("请保存可核对的动作结果再交还窗口"));
            }
            if result == "unknown" && existing["state"] == "waiting" {
                return Err(no("未接触页面，不能登记未知动作"));
            }
            tx.execute("UPDATE firefox_slots SET state=?2,updated_at=?3,last_action=?4,receipt=?5 WHERE task=?1",
                params![id,if result=="unknown"{"reconcile"}else{"released"},now(),result,evidence]).map_err(sql)?;
            event(
                &tx,
                id,
                if result == "unknown" {
                    "reconcile"
                } else {
                    "released"
                },
                &evidence,
            )?;
        }
        Action::Stop {
            reason,
            evidence,
            not_before,
            account_wide,
            ..
        } => {
            if !matches!(
                existing["state"].as_str(),
                Some("reserved" | "attached" | "human" | "reconcile")
            ) || !matches!(
                reason.as_str(),
                "login" | "challenge" | "forbidden" | "rate_limit"
            ) || !short(&evidence, 1000)
            {
                return Err(no("请选择现场真实停点并保留原件"));
            }
            if not_before
                    .as_deref()
                    .is_some_and(|s| DateTime::parse_from_rfc3339(s).is_err())
            {
                return Err(no("复核时刻必须带时区；平台未提供时请留空"));
            }
            tx.execute("INSERT INTO firefox_account_stops(account,task,reason,evidence,at,not_before) VALUES (?1,?2,?3,?4,?5,?6)",
                params![existing["account"].as_str(),id,reason,evidence,now(),not_before]).map_err(sql)?;
            tx.execute("INSERT INTO firefox_account_stop_scopes VALUES(?1,?2)",params![tx.last_insert_rowid(),
                if account_wide {"account"}else{existing["lane"].as_str().unwrap_or("account")}]).map_err(sql)?;
            tx.execute("UPDATE firefox_slots SET state='reconcile',updated_at=?2,last_action='platform_stop',receipt=?3 WHERE task=?1",
                params![id,now(),evidence]).map_err(sql)?;
            event(&tx, id, "platform-stop", &evidence)?;
        }
    }
    tx.commit().map_err(sql)?;
    if slot(&c, id)?["state"] == "released" {
        observers.remove(&id);
    }
    Ok(Json(view(&c, id)?))
}

pub fn acknowledge(c: &Connection, number: i64, reason: &str) -> Result<Value> {
    ensure!(short(reason, 1000), "恢复须填写真人在原账号核查后的回执");
    let n=c.execute("UPDATE firefox_account_stops SET cleared_at=?2,review=?3 WHERE number=?1 AND cleared_at IS NULL
        AND (not_before IS NULL OR julianday(not_before)<=julianday(?2))",params![number,now(),reason])?;
    ensure!(n == 1, "停点不存在、已归档或尚未到最早核查时刻");
    Ok(json!({"id":number,"record":"manual_recovery_acknowledged","browser_action":false}))
}
