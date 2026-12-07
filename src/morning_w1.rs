use crate::{connection, invalid, public_read, same_host, valid_day, ApiError, ApiResult, App};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Path as Route, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, FixedOffset, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    thread,
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Execution {
    Disabled,
    Fixture,
    Native,
}

pub(crate) fn configuration(
    args: &[String],
    db: &Path,
    site: &Path,
    task_clock: bool,
) -> Result<Execution> {
    let fixture = args.iter().any(|s| s == "--w1-fixture");
    let native = args.iter().any(|s| s == "--w1-native");
    if !fixture && !native {
        return Ok(Execution::Disabled);
    }
    ensure!(
        task_clock && fixture != native,
        "W1 要使用现有单实例时钟；回环与正式不能同启"
    );
    let root = Path::new(".");
    if fixture {
        let state = root.join("state").canonicalize()?;
        let folder = db
            .canonicalize()?
            .parent()
            .context("缺隔离库目录")?
            .to_owned();
        ensure!(
            !crate::daily_database(db)
                && folder.starts_with(&state)
                && folder != state
                && site.canonicalize()?.starts_with(&folder),
            "W1 回环须用同一独立目录下的库与假站源档"
        );
        Ok(Execution::Fixture)
    } else {
        ensure!(
            crate::daily_database(db)
                && site.canonicalize()? == root.join("../yangmao-web").canonicalize()?,
            "W1 正式模式仅接受原状态库和采集目录"
        );
        Ok(Execution::Native)
    }
}

pub(crate) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS w1_rounds(
      day TEXT PRIMARY KEY,queue_sha TEXT NOT NULL,index_sha TEXT,meta TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS w1_opening_documents(day TEXT PRIMARY KEY,body BLOB NOT NULL);
      CREATE TABLE IF NOT EXISTS w1_groups(
        day TEXT NOT NULL, id TEXT NOT NULL, url TEXT NOT NULL, origin TEXT,
        queued_ids TEXT NOT NULL, archive_ids TEXT NOT NULL, eligible INTEGER NOT NULL,
        state TEXT NOT NULL, release TEXT, claimed_at TEXT, started_at TEXT, result TEXT,
        PRIMARY KEY(day,id),UNIQUE(day,url));
      CREATE TABLE IF NOT EXISTS w1_sources(
        day TEXT NOT NULL,source TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(day,source));
      CREATE TABLE IF NOT EXISTS w1_materials(
        day TEXT NOT NULL,id TEXT NOT NULL,group_id TEXT NOT NULL,url TEXT NOT NULL,source TEXT NOT NULL,
        at TEXT NOT NULL,body BLOB NOT NULL,sha TEXT NOT NULL,mode TEXT NOT NULL,disposition TEXT NOT NULL,
        PRIMARY KEY(day,id));
      CREATE TABLE IF NOT EXISTS w1_origin_holds(
        day TEXT NOT NULL,origin TEXT NOT NULL,at TEXT NOT NULL,evidence TEXT NOT NULL, PRIMARY KEY(day,origin));
      CREATE TABLE IF NOT EXISTS w1_archive_gates(
        day TEXT NOT NULL,url TEXT NOT NULL,body TEXT NOT NULL, PRIMARY KEY(day,url));
      CREATE TABLE IF NOT EXISTS w1_release_documents(
        day TEXT NOT NULL,sha TEXT NOT NULL,body BLOB NOT NULL,accepted_at TEXT NOT NULL,
        PRIMARY KEY(day,sha));
      CREATE TABLE IF NOT EXISTS w1_automatic_runs(
        day TEXT PRIMARY KEY,reservation_sha TEXT NOT NULL,state TEXT NOT NULL,body TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS w1_release_head(day TEXT PRIMARY KEY,sha TEXT NOT NULL);")?;
    Ok(())
}

pub(crate) fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn now() -> String {
    Utc::now().to_rfc3339()
}
fn conflict(s: &str) -> ApiError {
    invalid(StatusCode::CONFLICT, s)
}
fn sql(e: rusqlite::Error) -> ApiError {
    anyhow::Error::from(e).into()
}
fn parsed(raw: &[u8]) -> Result<Value> {
    Ok(serde_json::from_str(
        std::str::from_utf8(raw)?.trim_start_matches('\u{feff}'),
    )?)
}
fn file_under(root: &Path, path: &Path, cap: u64) -> Result<Vec<u8>> {
    let file = path.canonicalize()?;
    ensure!(
        file.starts_with(root) && file.extension().is_some_and(|x| x == "json"),
        "W1 原件超出登记目录"
    );
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= cap,
        "W1 原件过大或不是文件"
    );
    Ok(fs::read(file)?)
}
fn beijing_day(raw: &str) -> Option<String> {
    Some(
        DateTime::parse_from_rfc3339(raw)
            .ok()?
            .with_timezone(&FixedOffset::east_opt(28800)?)
            .format("%Y-%m-%d")
            .to_string(),
    )
}
fn same_day(value: &Value, day: &str) -> bool {
    value.as_str().and_then(beijing_day).as_deref() == Some(day)
}
fn observed_in_past(value: &Value) -> bool {
    value.as_str().and_then(|s|DateTime::parse_from_rfc3339(s).ok())
        .is_some_and(|at|at<=Utc::now())
}
fn round_path(root: &Path, day: &str, name: &str) -> PathBuf {
    root.join("runs")
        .join(day)
        .join("first-pass/morning")
        .join(name)
}
fn queue_file(root: &Path, day: &str, fixture: bool) -> Result<(Vec<u8>, Value, &'static str)> {
    let frozen = round_path(root, day, "w1-opening-queue.json");
    let named = frozen.try_exists()?;
    let path = if named { frozen } else { round_path(root, day, "w1-queue.json") };
    let raw = file_under(root, &path, 3 * 1024 * 1024)?;
    let doc = parsed(&raw)?;
    ensure!(same_day(&doc["as_of_beijing"], day), "旧队列不属于此晨班");
    let tick = DateTime::parse_from_rfc3339(doc["as_of_beijing"].as_str().context("缺选源时间")?)?
        .with_timezone(&FixedOffset::east_opt(28800).unwrap()).time();
    let opening = tick >= chrono::NaiveTime::from_hms_opt(7,30,0).unwrap()
        && tick < chrono::NaiveTime::from_hms_opt(7,31,0).unwrap();
    ensure!(!named || opening || fixture, "冻结开班文件与 07:30 选源时刻不符");
    let kind = if fixture {"fixture"} else if named {"opening_frozen"} else if opening {"opening_legacy"} else {"refresh_only"};
    Ok((raw, doc, kind))
}

fn frozen_queue(db:&Connection,root:&Path,day:&str,fixture:bool)->Result<(Vec<u8>,Value,&'static str)> {
    let data=db.query_row("SELECT body FROM w1_opening_documents WHERE day=?1",[day],
        |row|row.get::<_,Vec<u8>>(0)).optional()?;
    if let Some(raw)=data{
        let doc=parsed(&raw)?;
        ensure!(doc["kind"]=="native_opening"&&same_day(&doc["as_of_beijing"],day),"Rust 开班记录与业务日不符");
        Ok((raw,doc,"native_frozen"))
    }else{queue_file(root,day,fixture)}
}

fn opening_window(at: DateTime<FixedOffset>) -> bool {
    at.time()>=chrono::NaiveTime::from_hms_opt(7,30,0).unwrap()
        && at.time()<chrono::NaiveTime::from_hms_opt(7,45,0).unwrap()
}

fn scheduled(day:&str)->Result<DateTime<FixedOffset>> {
    Ok(DateTime::parse_from_rfc3339(&format!("{day}T07:30:00+08:00"))?)
}

fn authority_path(root:&Path,day:&str)->PathBuf {
    round_path(root,day,"w1-native-release.json")
}

fn automatic_authority(db:&Connection,root:&Path,day:&str)->Result<Option<(String,Value)>> {
    let path=authority_path(root,day);
    ensure!(!path.is_symlink(),"W1 交接原件不得为符号链接");
    if !path.try_exists()?{
        let plan=crate::w1_control::decision(db,day)?.filter(|v|v["owner"]=="workbench" && v["enabled"]==true);
        return Ok(plan.map(|v|(v["sha256"].as_str().unwrap_or_default().to_owned(),
            json!({"released_by":v["actor"],"released_at":v["saved_at"],
                "authority_kind":"continuous","config_version":v["version"],"effective_day":v["effective_day"]}))));
    }
    let raw=file_under(root,&path,512*1024)?;
    let v=parsed(&raw)?;
    if v["dispatch"]!="automatic"{return Ok(None);}
    let signed=v["released_at"].as_str().and_then(|s|DateTime::parse_from_rfc3339(s).ok());
    let due=scheduled(day)?;
    ensure!(v["scope"]=="whole_round"&&v["phase"]=="reserved"&&v["date"]==day&&
        v["workflow"]=="information-morning"&&v["lane"]=="W1"&&v["role"]=="采集"&&
        v["previous_owner"]=="legacy-w1"&&v["next_owner"]=="yangmao-ops"&&
        v["legacy_stopped_for_groups"]==true&&v["legacy_remaining_urls"]==json!([])&&
        v["released_by"].as_str().is_some_and(|s|!s.trim().is_empty())&&
        signed.is_some_and(|s|s<due&&s<=Utc::now())&&
        ["queue_sha256","groups","parked_groups"].iter().all(|k|v.get(k).is_none()),
        "缺指定业务日、班前签署的独占整班 W1 授权");
    let mut v=v;
    v["authority_kind"]="single_day".into();
    Ok(Some((sha(&raw),v)))
}

fn auto_row(db:&Connection,day:&str)->Result<Option<Value>> {
    db.query_row("SELECT body FROM w1_automatic_runs WHERE day=?1",[day],|r|r.get::<_,String>(0))
        .optional()?.map(|s|parsed(s.as_bytes())).transpose()
}

pub(crate) fn automatic_status(db:&Connection,docs:&Path,day:&str)->Result<Value> {
    let root=docs.canonicalize()?;
    let recorded=auto_row(db,day)?;
    let source=match automatic_authority(db,&root,day) {
        Ok(v)=>v,
        Err(e)=>return Ok(json!({"state":"authority_error","day":day,"recorded":recorded,"reason":format!("{e:#}")})),
    };
    if let Some(row)=recorded {
        let still_matches=if row["state"]=="disabled" && !authority_path(&root,day).try_exists()?{
            crate::w1_control::decision(db,day)?.is_some_and(|v|v["sha256"]==row["reservation_sha256"])
        }else{source.as_ref().is_some_and(|(sha,_)|row["reservation_sha256"]==sha.as_str())};
        if !still_matches{
            return Ok(json!({"state":"authority_changed","day":day,"recorded":row}));
        }
        return Ok(row);
    }
    Ok(match source {
        Some((sha,v))=>json!({"state":if Utc::now() >= scheduled(day)?+chrono::Duration::minutes(15){"missed_opening"}else{"scheduled"},
            "day":day,"planned_at":scheduled(day)?.to_rfc3339(),
            "reservation_sha256":sha,"signed_at":v["released_at"],"owner":v["released_by"],
            "authority_kind":v["authority_kind"],"config_version":v["config_version"],
            "receipt":format!("/api/days/{day}/morning-w1")}),
        None=>{
            let plan=crate::w1_control::decision(db,day)?;
            if !authority_path(&root,day).try_exists()? && plan.as_ref().is_some_and(|v|v["owner"]=="workbench"){
                json!({"state":"disabled","day":day,"planned_at":scheduled(day)?.to_rfc3339(),
                    "control":plan,"request_sent":false,"legacy_may_dispatch":false})
            }else{json!({"state":"not_authorized","day":day})}
        },
    })
}

pub(crate) fn record_missed(app:&App,startup:bool)->Result<()> {
    let root=app.docs.canonicalize()?;
    let mut db=connection(&app.db)?;
    let clock=Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap());
    let today=clock.date_naive();
    if !app.w1_busy.load(Ordering::Acquire) {
        let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pending={
            let mut stmt=tx.prepare("SELECT day,id,origin,state FROM w1_groups
                WHERE (state='claimed' AND day<?1) OR (state='in_flight' AND (?2 OR day<?1))")?;
            let rows=stmt.query_map(params![today.to_string(),startup],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,
                r.get::<_,Option<String>>(2)?,r.get::<_,String>(3)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (day,id,origin,state) in pending {
            let receipt=if state=="in_flight"{
                let receipt=json!({"outcome":"interrupted","reason":"原请求结果未知；跨班或重启后只对账",
                    "request_sent":null,"observed_at":now(),"recipient":"采集"});
                if let Some(origin)=origin{
                    tx.execute("INSERT OR IGNORE INTO w1_origin_holds VALUES (?1,?2,?3,?4)",
                        params![day,origin,now(),receipt.to_string()])?;
                }
                receipt
            }else{json!({"outcome":"not_read","reason":"已跨过原业务日；未发送的组也不补跑",
                "request_sent":false,"observed_at":now(),"recipient":"采集"})};
            finish(&tx,&day,&id,&receipt)?;
        }
        tx.commit()?;
    }
    let first:Option<String>=db.query_row("SELECT min(json_extract(body,'$.w1.effective_day'))
        FROM task_config_events WHERE task=?1",[crate::w1_control::TASK],|r|r.get(0))?;
    let first=first.as_deref().and_then(|d|chrono::NaiveDate::parse_from_str(d,"%Y-%m-%d").ok())
        .unwrap_or(today).min(today-chrono::Duration::days(30));
    let mut cursor=first;
    while cursor<today {
        let day=cursor.to_string();
        if let Err(e)=record_missed_day(&db,&root,&day){
            eprintln!("W1 {day} 离线班次未对账：{e:#}");
        }
        cursor=cursor.succ_opt().context("W1 业务日期上限")?;
    }
    if clock>=scheduled(&today.to_string())?+chrono::Duration::minutes(15){
        record_missed_day(&db,&root,&today.to_string())?;
    }
    Ok(())
}

fn record_missed_day(db:&Connection,root:&Path,day:&str)->Result<()> {
    if let Some(receipt)=auto_row(db,day)?{
        let synced:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM task_runs WHERE task=?1 AND slot_day=?2)",
            params![crate::w1_control::TASK,day],|r|r.get(0))?;
        if !synced {crate::task_admin::sync_w1_run(db,day,&receipt)?;}
        return Ok(());
    }
    let (state,digest,v)=if let Some((digest,v))=automatic_authority(db,root,day)?{
        ("missed_opening",digest,v)
    }else if !authority_path(root,day).try_exists()? {
        let Some(plan)=crate::w1_control::decision(db,day)?.filter(|v|v["owner"]=="workbench") else{return Ok(());};
        ("disabled",plan["sha256"].as_str().unwrap_or_default().to_owned(),
            json!({"released_at":plan["saved_at"],"authority_kind":"continuous","config_version":plan["version"]}))
    }else{return Ok(());};
    let body=json!({"state":state,"day":day,"reservation_sha256":digest,
        "planned_at":scheduled(day)?.to_rfc3339(),"signed_at":v["released_at"],"recorded_at":now(),
        "authority_kind":v["authority_kind"],"config_version":v["config_version"],"request_sent":false,
        "reason":if state=="disabled"{"班次已关闭；执行权仍在工作台"}else{"工作台未在开班窗口接收队列；不补跑"},
        "receipt":format!("/api/days/{day}/morning-w1")});
    db.execute("INSERT OR IGNORE INTO w1_automatic_runs VALUES(?1,?2,?3,?4)",
        params![day,digest,state,body.to_string()])?;
    crate::task_admin::sync_w1_run(db,day,&body)?;
    Ok(())
}

fn recent_selection(root: &Path, day: &str) -> Result<Value> {
    let p = round_path(root, day, "w1-queue.json");
    if !p.try_exists()? {
        return Ok(Value::Null);
    }
    let doc = parsed(&file_under(root, &p, 3 * 1024 * 1024)?)?;
    ensure!(same_day(&doc["as_of_beijing"], day),"刷新选源不属于此晨班");
    Ok(doc)
}

fn raw_index(root: &Path, day: &str) -> Result<Option<Vec<u8>>> {
    let p = root.join("sources/official/raw").join(format!("{day}-morning")).join("index.json");
    p.try_exists()?.then(|| file_under(root, &p, 5 * 1024 * 1024)).transpose()
}
fn hold_observation(row: &Value) -> bool {
    matches!(row["http_status"].as_u64(), Some(401 | 403 | 407 | 429))
        || row["acquisition"] == "access_stop_reused"
        || row["acquisition"] == "owner_blocked"
        || matches!(
            row["outcome"].as_str(),
            Some("access_denied" | "denied" | "challenge" | "protected_stop" | "rate_limit")
        )
}
fn disposition(row: &Value, queued: bool) -> &'static str {
    let observation = &row["observation"];
    if hold_observation(observation) {
        if matches!(
            observation["acquisition"].as_str(),
            Some("access_stop_reused" | "owner_blocked")
        ) {
            "protected_stop"
        } else {
            "denied"
        }
    } else {
        match observation["outcome"].as_str() {
            Some("read") => "read",
            Some("partial") => "partial",
            Some("request_failed" | "transport_failed") => "transport_failed",
            Some("not_run" | "not_read") => "not_read",
            _ if queued || row["public_read"] == true => "not_read",
            _ => "not_selected",
        }
    }
}

fn original(root: &Path, day: &str, url: &str, observation: &Value) -> Result<Option<Vec<u8>>> {
    let Some(locator) = observation["file"].as_str() else {
        return Ok(None);
    };
    let site = root
        .parent()
        .and_then(Path::parent)
        .context("W1 原项目目录不可确认")?;
    let path = site.join(locator);
    let Ok(raw) = file_under(root, &path, 2 * 1024 * 1024) else {
        return Ok(None);
    };
    let Ok(value) = parsed(&raw) else {
        return Ok(None);
    };
    if (value["url"] == url || value["requested_url"] == url)
        && same_day(&value["observed_at"], day)
        && observed_in_past(&value["observed_at"])
    {
        Ok(Some(raw))
    } else {
        Ok(None)
    }
}

fn reported_attempt(row: &Value) -> bool {
    hold_observation(row) || row["http_status"].is_number()
        || row["acquisition"]=="fresh_request"
        || matches!(row["outcome"].as_str(), Some("read"|"partial"|"request_failed"|"transport_failed"|"http_error"))
}

struct Archive<'a> {
    root: &'a Path, day: &'a str, prior: Vec<String>,
    index: BTreeMap<String,Value>, reused: BTreeMap<String,Value>,
    aliases:BTreeMap<String,Vec<String>>,
    directory:BTreeMap<String,Value>,
    prior_stops:BTreeMap<String,Vec<(String,Value)>>,
}

impl<'a> Archive<'a> {
    fn load(root: &'a Path, day: &'a str, index: &Value, recent: &Value) -> Result<Self> {
        let mut prior = Vec::new();
        let base = root.join("sources/official/raw");
        if base.try_exists()? {
            for entry in fs::read_dir(base)? {
                let name = entry?.file_name();
                if let Some(date) = name.to_str().and_then(|s|s.strip_suffix("-morning")) {
                    if date < day && date.len()==10 && chrono::NaiveDate::parse_from_str(date,"%Y-%m-%d").is_ok() {
                        prior.push(date.to_owned());
                    }
                }
            }
        }
        prior.sort_unstable_by(|a,b|b.cmp(a));
        let index=index["by_source"].as_array().into_iter().flatten().filter_map(|r| {
            let obs=&r["observation"];
            Some((obs["url"].as_str()?.to_owned(),obs.clone()))
        }).collect();
        let reused=recent["results"].as_array().into_iter().flatten().filter(|row|
            matches!(row["selection"].as_str(),Some("reuse_snapshot"|"source_blocked")))
            .filter_map(|row|Some((row["snapshot"]["url"].as_str()?.to_owned(),row["snapshot"].clone()))).collect();
        Ok(Self {root,day,prior,index,reused,aliases:BTreeMap::new(),directory:BTreeMap::new(),prior_stops:BTreeMap::new()})
    }

    fn with_queue(mut self,queue:&Value)->Result<Self> {
        if let Some(aliases)=queue.get("url_aliases") {self.aliases=serde_json::from_value(aliases.clone())?;}
        if queue["kind"]=="native_opening" {
            for day in &self.prior {
                let Some(bytes)=raw_index(self.root,day)? else{continue;};
                let index=parsed(&bytes)?;
                if !same_day(&index["as_of_beijing"],day){continue;}
                for row in index["by_source"].as_array().into_iter().flatten() {
                    let v=&row["observation"];
                    let (Some(url),Some(_))=(v["url"].as_str(),v["file"].as_str()) else{continue;};
                    if hold_observation(v) {
                        let stops=self.prior_stops.entry(url.into()).or_default();
                        if !stops.iter().any(|(_,prior)|prior["file"]==v["file"]){stops.push((day.clone(),v.clone()));}
                    }
                }
            }
            for snapshot in crate::w1_opening::observed_snapshots(self.root,self.day)?{
                let url=snapshot["url"].as_str().context("目录快照缺网址")?;
                let key=crate::w1_opening::key(url)?;
                if self.directory.get(&key).is_none_or(|p|p["status"]!="owner_blocked" &&
                    (snapshot["status"]=="owner_blocked" || snapshot["observed_at"].as_str()>p["observed_at"].as_str())) {
                    self.directory.insert(key,snapshot);
                }
            }
        }
        Ok(self)
    }

    fn current(db:&Connection,root: &'a Path,day: &'a str) -> Result<Self> {
        let raw=raw_index(root,day)?;
        let index=raw.as_deref().map(parsed).transpose()?.unwrap_or_default();
        ensure!(index.is_null() || same_day(&index["as_of_beijing"],day),"本班回执日期不符");
        let live=Self::load(root,day,&index,&recent_selection(root,day)?)?;
        let native=db.query_row("SELECT body FROM w1_opening_documents WHERE day=?1",[day],
            |row|row.get::<_,Vec<u8>>(0)).optional()?;
        if let Some(raw)=native{live.with_queue(&parsed(&raw)?)}else{Ok(live)}
    }

    fn direct(&self, day: &str, url: &str) -> Result<Option<(Vec<u8>, String)>> {
        let locator=format!("docs/operations/sources/official/raw/{day}-morning/morning-{}.json",&sha(url.as_bytes())[..16]);
        Ok(original(self.root,day,url,&json!({"file":locator}))?.map(|raw|(raw,locator)))
    }

    fn original_today(&self, url: &str, obs: &Value) -> Result<Option<(Vec<u8>,String)>> {
        for observation in [Some(obs),self.index.get(url)].into_iter().flatten() {
            if let Some(raw)=original(self.root,self.day,url,observation)? {
                return Ok(Some((raw,observation["file"].as_str().unwrap().into())));
            }
        }
        if let Some(path)=self.reused.get(url).and_then(|v|v["path"].as_str()) {
            if let Some(raw)=original(self.root,self.day,url,&json!({"file":path}))? {
                return Ok(Some((raw,path.into())));
            }
        }
        self.direct(self.day,url)
    }

    fn gate(&self, url: &str, today: Option<&(Vec<u8>,String)>) -> Result<Option<Value>> {
        let held = |data:&[u8], path:&str| -> Result<Option<Value>> {
            let proof=parsed(data)?;
            let timestamp=proof["observed_at"].as_str().and_then(beijing_day);
            if timestamp.as_deref().is_none_or(|d| d>self.day) ||
                !observed_in_past(&proof["observed_at"]) ||
                (proof["url"]!=url && proof["requested_url"]!=url) ||
                !matches!(proof["http_status"].as_u64(),Some(401|403|407|429)) &&
                !matches!(proof["outcome"].as_str(),Some("access_denied"|"denied"|"challenge"|"rate_limit")) {
                return Ok(None);
            }
            Ok(Some(json!({"reason":"protected_stop","receipt":path,"sha256":sha(data),
                "observed_at":proof["observed_at"],"http_status":proof["http_status"],"source_day":timestamp})))
        };
        if let Some((bytes,path))=today {
            if let Some(stop)=held(bytes,path)? {
                return Ok(Some(stop));
            }
            let proof=parsed(bytes)?;
            if let Some(path)=proof["previous_evidence"].as_str()
                .filter(|p|p.starts_with("docs/operations/sources/official/raw/") && proof["acquisition"]=="access_stop_reused") {
                let site=self.root.parent().and_then(Path::parent).context("缺原项目目录")?;
                if let Ok(prior)=file_under(&self.root.join("sources/official/raw"),&site.join(path),2*1024*1024) {
                    if let Some(stop)=held(&prior,path)? {
                        return Ok(Some(stop));
                    }
                }
            }
        }
        for day in &self.prior {
            if let Some((raw,path))=self.direct(day,url)? {
                if let Some(stop)=held(&raw,&path)? {
                    return Ok(Some(stop));
                }
            }
        }
        for (day,proof) in self.prior_stops.get(url).into_iter().flatten(){
            if let Some(bytes)=original(self.root,day,url,proof)?{
                if let Some(stop)=held(&bytes,proof["file"].as_str().unwrap())?{return Ok(Some(stop));}
            }
        }
        if let Some((raw,path))=today {
            let proof=parsed(raw)?;
            if reported_attempt(&proof) {
                let reason=if hold_observation(&proof) {"unverified_archive"} else {"already_observed"};
                return Ok(Some(json!({"reason":reason,"receipt":path,"sha256":sha(raw),"observed_at":proof["observed_at"],
                    "original_outcome":proof["outcome"],
                    "usable_body":proof["body"].as_str().is_some_and(|s|!s.trim().is_empty())
                        || proof["snippets"].as_array().is_some_and(|v|!v.is_empty())})));
            }
        }
        if self.index.get(url).is_some_and(reported_attempt) || self.reused.contains_key(url) {
            return Ok(Some(json!({"reason":"unverified_archive","detail":"索引或复用指向的原件未能核对"})));
        }
        Ok(None)
    }

    fn group_gate(&self,url:&str,raw:Option<&(Vec<u8>,String)>)->Result<Option<Value>> {
        if let Some(snapshot)=self.directory_proof(url).filter(|s|s["status"]=="owner_blocked"){
            return Ok(Some(json!({"reason":"protected_stop","receipt":snapshot["path"],
                "sha256":snapshot["sha256"],"observed_at":snapshot["observed_at"],"http_status":snapshot["http_status"],
                "source_day":self.day,"directory_snapshot":snapshot})));
        }
        let mut gate=self.gate(url,raw)?;
        if gate.as_ref().is_some_and(|v|v["reason"]=="protected_stop"){return Ok(gate);}
        for alias in self.aliases.get(url).into_iter().flatten().filter(|u|u.as_str()!=url){
            if let Some(proof)=self.gate(alias,self.original_today(alias,&Value::Null)?.as_ref())?{
                if proof["reason"]=="protected_stop" {return Ok(Some(proof));}
                if gate.is_none() {gate=Some(proof);}
            }
        }
        if gate.as_ref().is_none_or(|v|v["reason"]=="unverified_archive"){
            if let Some(s)=self.directory_proof(url){
                return Ok(Some(json!({"reason":"already_observed","receipt":s["path"],"sha256":s["sha256"],
                    "observed_at":s["observed_at"],"directory_snapshot":s})));
            }
        }
        Ok(gate)
    }

    fn directory_proof(&self,url:&str)->Option<&Value> {
        let get=|u:&str|crate::w1_opening::key(u).ok().and_then(|k|self.directory.get(&k));
        let mut found=get(url);
        for snapshot in self.aliases.get(url).into_iter().flatten().filter_map(|u|get(u)){
            if found.is_none_or(|p|p["status"]!="owner_blocked" && snapshot["status"]=="owner_blocked"){
                found=Some(snapshot);
            }
        }
        found
    }
}

fn transfer_gate(db: &Connection, archive: &Archive<'_>, url: &str, origin: Option<&str>) -> Result<Option<Value>> {
    let day=archive.day;
    let held:Option<String>=db.query_row("SELECT evidence FROM w1_origin_holds WHERE origin=?2 AND (day=?1 OR
        (day<?1 AND (json_extract(evidence,'$.reason')='protected_stop'
          OR json_extract(evidence,'$.http_status') IN (401,403,407,429)))) ORDER BY day DESC LIMIT 1",
        params![day,origin],|r|r.get(0)).optional()?;
    if let Some(held)=held {
        let evidence=parsed(held.as_bytes())?;
        // An old importer could create this row from an index label alone.
        if evidence["archive_group"].is_null() {
            let reason=if evidence["outcome"]=="interrupted" {"request_outcome_unknown"} else {"protected_stop"};
            return Ok(Some(json!({"reason":reason,"observed_hold":evidence})));
        }
    }
    let saved:Option<String>=db.query_row("SELECT body FROM w1_archive_gates WHERE day=?1 AND url=?2",
        params![day,url],|r|r.get(0)).optional()?;
    if let Some(saved)=saved {
        let proof=parsed(saved.as_bytes())?;
        if proof["reason"]=="protected_stop" {
            return Ok(Some(proof));
        }
        return Ok(archive.group_gate(url,archive.original_today(url,&Value::Null)?.as_ref())?.or(Some(proof)));
    }
    archive.group_gate(url,archive.original_today(url,&Value::Null)?.as_ref())
}

#[derive(Default)]
struct Group {
    queued: BTreeSet<String>,
    archived: BTreeSet<String>,
}
fn save(
    db: &Connection,
    day: &str,
    group: &str,
    url: &str,
    source: &str,
    at: &str,
    mode: &str,
    state: &str,
    bytes: &[u8],
) -> Result<String> {
    let fingerprint = sha(bytes);
    let id = sha(format!("w1\0{day}\0{group}\0{mode}\0{fingerprint}").as_bytes());
    db.execute(
        "INSERT OR IGNORE INTO w1_materials VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            day,
            id,
            group,
            url,
            source,
            at,
            bytes,
            fingerprint,
            mode,
            state
        ],
    )?;
    Ok(id)
}

struct FreezeRepair {
    pause: PathBuf,
    authority: String,
}

impl FreezeRepair {
    fn verify(&self,db:&Connection,root:&Path,day:&str)->Result<()> {
        let at=Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap());
        ensure!(at.date_naive().to_string()==day && opening_window(at),
            "只允许当天北京时间 07:30–07:45 冻结 W1；超窗不补跑");
        ensure!(self.pause.symlink_metadata()?.file_type().is_file(),"正式宿主未处于 Pause");
        ensure!(automatic_authority(db,root,day)?.is_some_and(|(sha,_)|sha==self.authority),
            "本班 W1 独占归属不成立或授权原件已变化");
        Ok(())
    }
}

pub(crate) fn maintenance_freeze(args:&[String],db:&Path,site:&Path,day:&str)->Result<Value> {
    ensure!(crate::opt(args,"--db").is_some()&&crate::opt(args,"--site").is_some()&&
        db.is_absolute()&&site.is_absolute()&&db.is_file()&&
        configuration(args,db,site,true)?==Execution::Native,
        "仅接受明确指定的既有正式库、原站点和 --w1-native");
    let at=Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap());
    ensure!(at.date_naive().to_string()==day&&opening_window(at),"不在当天 07:30–07:45 开班窗；不补跑");
    let host=crate::workbench_host::control(crate::opt(args,"--host-control"),db)?
        .context("需要正式宿主控制目录 --host-control")?;
    let pause=host.join("paused");
    ensure!(pause.symlink_metadata()?.file_type().is_file(),"正式宿主未处于 Pause");
    let _lease=crate::workbench_host::hold_daily(db).context("原服务仍持有正式库单实例锁，未修改任何数据")?;
    let root=site.join("docs/operations").canonicalize()?;
    let mut c=Connection::open_with_flags(db,rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    c.busy_timeout(std::time::Duration::from_secs(3))?;
    c.execute_batch("PRAGMA foreign_keys=ON;")?;
    let (authority,_)=automatic_authority(&c,&root,day)?.context("缺本班原独占 W1 班前授权")?;
    let guard=FreezeRepair{pause,authority};
    guard.verify(&c,&root,day)?;
    ensure!(!round_path(&root,day,"w1-opening-queue.json").try_exists()? &&
        !round_path(&root,day,"w1-queue.json").try_exists()?,"已存在 W1 队列原件，请沿原记录办理");
    let exists:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM w1_rounds WHERE day=?1
        UNION ALL SELECT 1 FROM w1_opening_documents WHERE day=?1
        UNION ALL SELECT 1 FROM w1_release_head WHERE day=?1
        UNION ALL SELECT 1 FROM w1_release_documents WHERE day=?1
        UNION ALL SELECT 1 FROM w1_automatic_runs WHERE day=?1
        UNION ALL SELECT 1 FROM w1_groups WHERE day=?1)",[day],|r|r.get(0))?;
    ensure!(!exists,"本班已有冻结、领取或执行记录，维修入口拒绝覆盖");
    import(&mut c,&root,day,Execution::Native,true,Some(&guard))?;
    let (raw,q,kind)=frozen_queue(&c,&root,day,false)?;
    Ok(json!({"state":"native_frozen","day":day,"kind":kind,"selected_at":q["as_of_beijing"],
        "authority_sha256":guard.authority,"queue_sha256":sha(&raw),
        "input_sha256":q["input_sha256"],"url_groups":q["public_reads"].as_array().map(Vec::len),
        "claimed":false,"external_requests":0}))
}

fn import(db: &mut Connection, docs: &Path, day: &str, execution: Execution, open:bool, repair:Option<&FreezeRepair>) -> Result<()> {
    let root = docs.canonicalize()?;
    let fixture = execution == Execution::Fixture;
    let mut create_native=false;
    let current=frozen_queue(db,&root,day,fixture);
    let (qraw,q,kind)=if open && current.as_ref().is_err_and(|e|e.downcast_ref::<std::io::Error>()
        .is_some_and(|e|e.kind()==std::io::ErrorKind::NotFound)) {
        let at=Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap());
        ensure!(execution==Execution::Native&&at.date_naive().to_string()==day&&opening_window(at),
            "只在获准的当天 07:30 开班窗口生成 Rust 队列，不能事后重构");
        ensure!(!available(db,day)?,"本班已有登记，不能以新队列覆盖");
        let q=crate::w1_opening::select(&root,at)?;
        create_native=true;
        (serde_json::to_vec(&q)?,q,"native_frozen")
    }else{current?};
    ensure!(!open || kind!="refresh_only","本班已有旧端刷新清单；不得事后冒充 Rust 开班");
    ensure!(repair.is_none()||create_native,"维修只冻结原生选择器当时读到的队列");
    let recent=recent_selection(&root,day)?;
    let iraw = raw_index(&root,day)?;
    let index = iraw.as_deref().map(parsed).transpose()?.unwrap_or_default();
    if !index.is_null() {
        ensure!(
            same_day(&index["as_of_beijing"], day)
                && index["phase"]
                    .as_str()
                    .is_some_and(|s| s.contains("morning")),
            "官网回执不属于此晨班"
        );
    }
    let archive=Archive::load(&root,day,&index,&recent)?.with_queue(&q)?;
    let queue_sha = sha(&qraw);
    let index_sha = iraw.as_deref().map(sha);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let prior_round = tx
        .query_row(
            "SELECT queue_sha,index_sha FROM w1_rounds WHERE day=?1",
            [day],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    if let Some((digest, i))=&prior_round {
        ensure!(digest==&queue_sha,"本班已冻结另一份开班选源");
        if kind!="native_frozen" {
            ensure!(i==&index_sha,"本日归档已登记，不覆盖历史原件");
            return Ok(());
        }
    }
    if create_native {
        ensure!(prior_round.is_none(),"原开班已被登记，保留先写入的队列");
        tx.execute("INSERT INTO w1_opening_documents VALUES(?1,?2)",params![day,&qraw])?;
    }
    let mut groups = BTreeMap::<String, Group>::new();
    let mut queued_by_source = BTreeMap::<String, String>::new();
    let mut rows = BTreeMap::<String, (Value, Value)>::new();
    for row in q["results"].as_array().context("队列缺逐来源选取")? {
        let id = row["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 160)
            .context("无效来源编号")?;
        ensure!(
            rows.insert(id.into(), (row.clone(), Value::Null)).is_none(),
            "队列来源编号重复"
        );
    }
    for entry in q["public_reads"].as_array().context("队列缺实际网址分组")? {
        let url = entry["url"].as_str().context("队列缺实际网址")?;
        ensure!(!groups.contains_key(url), "队列网址重复");
        let mut group = Group::default();
        for id in entry["source_ids"].as_array().context("网址未关联来源")? {
            let id = id.as_str().context("无效来源编号")?;
            ensure!(
                rows.get(id).is_some_and(|(q, _)| q["public_read"] == true)
                    && queued_by_source.insert(id.into(), url.into()).is_none(),
                "来源未选取或跨组重复"
            );
            group.queued.insert(id.into());
        }
        ensure!(!group.queued.is_empty(), "缺实际来源成员");
        groups.insert(url.into(), group);
    }
    let queue_groups = groups.len();
    let mut archive_groups = BTreeSet::new();
    let mut archive_ids = BTreeSet::new();
    let mut outcome_counts = BTreeMap::<String, usize>::new();
    if !index.is_null() {
        for row in index["by_source"]
            .as_array()
            .context("索引缺逐条来源回执")?
        {
            let id = row["id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 160)
                .context("缺索引来源编号")?;
            ensure!(archive_ids.insert(id.to_owned()), "索引来源重复");
            rows.entry(id.into()).or_default().1 = row.clone();
            if row["public_read"] == true {
                let obs = &row["observation"];
                let url = obs["url"]
                    .as_str()
                    .or_else(|| row["url"].as_str())
                    .context("索引来源无网址")?;
                archive_groups.insert(url.to_owned());
                let g = groups.entry(url.into()).or_default();
                g.archived.insert(id.into());
            }
        }
    }
    let legacy_urls: BTreeSet<_> = groups
        .iter()
        .filter(|(_, g)| !g.queued.is_empty())
        .map(|(u, _)| u)
        .collect();
    let mut archive_raw = 0;
    let mut refresh_reuse = BTreeMap::<String,usize>::new();
    let refresh_members = recent["results"].as_array().into_iter().flatten()
        .filter(|r|r["selection"]=="reuse_snapshot")
        .filter_map(|r|r["id"].as_str()).collect::<BTreeSet<_>>();
    for (id, (qrow, arow)) in &rows {
        let obs = &arow["observation"];
        let archive_url = obs["url"].as_str().or_else(|| arow["url"].as_str());
        let active = queued_by_source.get(id);
        let url = archive_url.or_else(||active.map(String::as_str));
        let raw = url.map(|url|archive.original_today(url,obs)).transpose()?.flatten();
        let gate = url.map(|url| {
            let origin=public_read::official_origin(url,fixture).ok();
            // Use the row's actual file when it differs from the current index locator.
            let stop=transfer_gate(&tx,&archive,url,origin.as_deref())?;
            if stop.as_ref().is_some_and(|p|p["reason"]=="protected_stop"){return Ok::<_,anyhow::Error>(stop);}
            Ok(archive.group_gate(url,raw.as_ref())?.or(stop))
        }).transpose()?.flatten();
        let original = raw.as_ref().map(|(bytes,_)|parsed(bytes)).transpose()?;
        let proof = original.as_ref().filter(|r|r["source_ids"].as_array().is_none_or(|ids| ids.iter().any(|v|v==id)));
        let observed = proof.map_or(Value::Null, |r|json!({"observation":r}));
        let state = if let Some(proof)=proof {
            if proof["outcome"]=="read" && proof["body"].as_str().is_none_or(str::is_empty)
                && proof["snippets"].as_array().is_none_or(Vec::is_empty) {
                "unverified_archive"
            } else if hold_observation(proof) && gate.as_ref().is_none_or(|v| v["reason"]!="protected_stop") {
                "unverified_archive"
            } else {
                disposition(&observed,active.is_some())
            }
        } else if gate.as_ref().is_some_and(|v|v["reason"]=="protected_stop") {
            "protected_stop"
        } else if let Some(snapshot)=gate.as_ref().and_then(|v|v.get("directory_snapshot")) {
            if snapshot["status"]=="partial" {"partial"}else{"reused_snapshot"}
        } else if gate.is_some() || reported_attempt(obs) {
            "unverified_archive"
        } else if kind=="native_frozen" && qrow["selection"]=="source_blocked" {
            "protected_stop"
        } else if kind=="native_frozen" && qrow["selection"]=="reuse_snapshot" {
            if qrow["snapshot"]["status"]=="partial" {"partial"}else{"reused_snapshot"}
        } else {
            disposition(&Value::Null,active.is_some())
        };
        if arow["public_read"]==true {
            *outcome_counts.entry(state.into()).or_default() += 1;
        }
        if active.is_some() && refresh_members.contains(id.as_str()) {
            *refresh_reuse.entry(state.into()).or_default() += 1;
        }
        let mut evidence = Value::Null;
        if let Some((url, proof)) = url.zip(proof) {
            if let Some((raw,_))=raw.as_ref() {
                let group = sha(url.as_bytes());
                let stored = save(
                    &tx,
                    day,
                    &group,
                    url,
                    id,
                    proof["observed_at"].as_str().unwrap_or(""),
                    "archive",
                    state,
                    raw,
                )?;
                archive_raw += 1;
                evidence = stored.into();
            }
        }
        let mut item = json!({"id":id,"queue":qrow,"archive":arow,"archive_url":archive_url,"queue_url":active,
            "disposition":state,"original_outcome":proof.map(|r|&r["outcome"]),"reported_outcome":obs["outcome"],"evidence":evidence,
            "archive_gate":gate,
            "mode":if arow.is_null(){"queue_only"}else{"original_archive"}});
        if prior_round.is_some() && item["evidence"].is_null() {
            let previous=tx.query_row("SELECT body FROM w1_sources WHERE day=?1 AND source=?2",params![day,id],
                |r|r.get::<_,String>(0)).optional()?.map(|s|parsed(s.as_bytes())).transpose()?;
            if let Some(mut previous)=previous.filter(|p|!p["evidence"].is_null()){
                if !item["archive_gate"].is_null(){previous["archive_gate"]=item["archive_gate"].clone();}
                item=previous;
            }
        }
        tx.execute(
            "INSERT INTO w1_sources VALUES (?1,?2,?3) ON CONFLICT(day,source) DO UPDATE SET body=excluded.body",
            params![day, id, item.to_string()],
        )?;
    }
    for (url, group) in &groups {
        let id = sha(url.as_bytes());
        let origin = public_read::official_origin(url, fixture).ok();
        let gate=transfer_gate(&tx,&archive,url,origin.as_deref())?;
        let conflicting = group.queued.iter().any(|i| {
            let ar = &rows[i].1;
            ar["public_read"] == true
                && ar["observation"]["url"]
                    .as_str()
                    .is_some_and(|old| old != url)
        });
        // Archived attempts and protection are not grants to repeat access.
        let eligible = kind!="refresh_only"
            && origin.is_some()
            && !group.queued.is_empty()
            && gate.is_none()
            && !conflicting
            && group.archived.iter().all(|i| group.queued.contains(i));
        let archived = if prior_round.is_some() {
            let old:Option<String>=tx.query_row("SELECT archive_ids FROM w1_groups WHERE day=?1 AND id=?2",
                params![day,id],|r|r.get(0)).optional()?;
            let mut ids:BTreeSet<String>=old.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
            ids.extend(group.archived.iter().cloned());
            ids
        }else{group.archived.clone()};
        tx.execute(
            "INSERT INTO w1_groups(day,id,url,origin,queued_ids,archive_ids,eligible,state)
            VALUES(?1,?2,?3,?4,?5,?6,?7,'legacy_owned') ON CONFLICT(day,id) DO UPDATE SET
                archive_ids=excluded.archive_ids,eligible=w1_groups.eligible AND excluded.eligible",
            params![
                day,
                id,
                url,
                origin,
                json!(group.queued).to_string(),
                json!(archived).to_string(),
                eligible
            ],
        )?;
        if let Some(gate)=gate {
            tx.execute(
                "INSERT INTO w1_archive_gates VALUES (?1,?2,?3) ON CONFLICT(day,url) DO UPDATE SET body=excluded.body
                 WHERE json_extract(w1_archive_gates.body,'$.reason')<>'protected_stop'",
                params![day,url,gate.to_string()],
            )?;
            if let Some(origin)=origin.filter(|_|gate["reason"]=="protected_stop" && gate["source_day"]==day) {
                tx.execute("INSERT OR IGNORE INTO w1_origin_holds VALUES (?1,?2,?3,?4)",
                    params![day,origin,gate["observed_at"].as_str().unwrap_or(""),gate.to_string()])?;
            }
        }
    }
    let refresh_groups=recent["public_reads"].as_array();
    let meta = json!({"queue_as_of":q["as_of_beijing"],"queue_kind":kind,"opening_confirmed":kind!="refresh_only",
        "opening_input_sha256":q["input_sha256"],"directory_owner_discovery":q["directory_owner_discovery"],
        "refresh_as_of":recent["as_of_beijing"],"refresh_url_groups":refresh_groups.map(Vec::len),
        "refresh_source_ids":refresh_groups.map(|g|g.iter().map(|x|x["source_ids"].as_array().map_or(0,Vec::len)).sum::<usize>()),
        "opening_members_reclassified_reuse":refresh_reuse,"archive_as_of":index["as_of_beijing"],
        "queue_source_ids":queued_by_source.len(),"queue_url_groups":queue_groups,
        "archive_registered_rows":archive_ids.len(),"archive_dispositions":outcome_counts,
        "archive_url_groups":archive_groups.len(),"archive_reported_urls":index["public_urls"],
        "archive_rows_with_confirmed_original":archive_raw,"union_url_groups":groups.len(),
        "queue_groups_not_in_archive":legacy_urls.iter().filter(|u|!archive_groups.contains(**u)).count()});
    tx.execute(
        "INSERT INTO w1_rounds VALUES (?1,?2,?3,?4) ON CONFLICT(day) DO UPDATE SET
           index_sha=excluded.index_sha,meta=excluded.meta",
        params![day, queue_sha, index_sha, meta.to_string()],
    )?;
    if let Some(guard)=repair {
        guard.verify(&tx,&root,day)?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn available(db: &Connection, day: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM w1_rounds WHERE day=?1)",
        [day],
        |r| r.get(0),
    )?)
}

fn view(db: &Connection, docs: &Path, day: &str) -> Result<Value> {
    let automatic=automatic_status(db,docs,day)?;
    let head = db
        .query_row(
            "SELECT queue_sha,index_sha,meta FROM w1_rounds WHERE day=?1",
            [day],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((q, i, m)) = head else {
        return Ok(json!({"date":day,"state":"not_imported",
            "execution_owner":if automatic["state"]=="not_authorized"{"legacy"}else{"pending_handoff"},
            "automatic":automatic}));
    };
    let root=docs.canonicalize()?;
    let live=Archive::current(db,&root,day)?;
    let meta=parsed(m.as_bytes())?;
    let opening_current=meta["opening_confirmed"]==true
        && frozen_queue(db,&root,day,meta["queue_kind"]=="fixture").ok()
            .is_some_and(|(raw,_,kind)|kind!="refresh_only" && sha(&raw)==q);
    let groups = {
        let mut st=db.prepare("SELECT id,url,queued_ids,archive_ids,eligible,state,release,claimed_at,started_at,result,origin
              FROM w1_groups WHERE day=?1 ORDER BY url")?;
        let raw = st.query_map([day], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, bool>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
            ))
        })?;
        raw.map(|r|->Result<Value>{
            let (id,url,queued,archive,ok,state,release,claim,start,body,origin)=r?;
            let gate=transfer_gate(db,&live,&url,origin.as_deref())?;
            Ok(json!({"id":id,"url":url,"source_ids":parsed(queued.as_bytes())?,"archived_source_ids":parsed(archive.as_bytes())?,
                "eligible_for_release":ok && state=="legacy_owned" && opening_current && gate.is_none(),
                "archive_gate":gate,"state":state,"owner":if state=="legacy_owned"{"legacy"}else{"yangmao-ops"},
                "release":release.as_deref().map(|v|parsed(v.as_bytes())).transpose()?,"claimed_at":claim,
                "started_at":start,"result":body.as_deref().map(|v|parsed(v.as_bytes())).transpose()?}))
        }).collect::<Result<Vec<_>>>()?
    };
    let mut st = db.prepare("SELECT body FROM w1_sources WHERE day=?1 ORDER BY source")?;
    let rows = st.query_map([day], |r| r.get::<_, String>(0))?;
    let sources = rows
        .map(|r| -> Result<Value> { Ok(parsed(r?.as_bytes())?) })
        .collect::<Result<Vec<_>>>()?;
    let legacy_remaining = groups
        .iter()
        .filter_map(|g| {
            (g["state"] == "legacy_owned"
                && g["source_ids"].as_array().is_some_and(|v| !v.is_empty()))
            .then(|| g["url"].as_str())
            .flatten()
        })
        .collect::<Vec<_>>();
    let release_head: Option<String> = db
        .query_row("SELECT sha FROM w1_release_head WHERE day=?1", [day], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(
        json!({"date":day,"scope":"morning_official","queue_sha256":q,"archive_sha256":i,
        "summary":meta,"opening_reference_current":opening_current,"groups":groups,"sources":sources,"handoff_owner":"采集",
        "legacy_remaining_urls":legacy_remaining,"accepted_release_sha256":release_head,
        "automatic":automatic,"publication_ready":false}),
    )
}

fn release(db: &mut Connection, docs: &Path, day: &str, fixture: bool) -> Result<()> {
    let root = docs.canonicalize()?;
    let raw = file_under(
        &root,
        &round_path(&root, day, "w1-native-release.json"),
        512 * 1024,
    )?;
    let doc = parsed(&raw)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let checkpoint = sha(&raw);
    let accepted:Option<String>=tx.query_row("SELECT sha FROM w1_release_head WHERE day=?1",
        [day],|r|r.get(0)).optional()?;
    if accepted.as_deref()==Some(&checkpoint) { return Ok(()); }
    let whole=doc["scope"]=="whole_round";
    ensure!(!whole || doc["phase"]=="release","整班预留仅停旧端，不能代替冻结队列交接");
    ensure!(whole || doc["phase"].is_null(),"归属凭证阶段不明");
    let (queue,meta):(String,String) =
        tx.query_row("SELECT queue_sha,meta FROM w1_rounds WHERE day=?1", [day], |r| {
            Ok((r.get(0)?,r.get(1)?))
        })?;
    let (current,_,kind)=frozen_queue(&tx,&root,day,fixture)?;
    ensure!(parsed(meta.as_bytes())?["opening_confirmed"]==true && kind!="refresh_only",
        "缺可核的开班选源，刷新续作清单不能作为让出凭证");
    let current=sha(&current);
    let live=Archive::current(&tx,&root,day)?;
    let recorded = doc["released_at"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok());
    ensure!(
        doc["date"] == day
            && doc["workflow"] == "information-morning"
            && doc["lane"] == "W1"
            && doc["previous_owner"] == "legacy-w1"
            && doc["next_owner"] == "yangmao-ops"
            && doc["queue_sha256"] == queue
            && queue == current
            && doc["legacy_stopped_for_groups"] == true
            && doc["released_by"]
                .as_str()
                .is_some_and(|x| !x.trim().is_empty())
            && doc["role"] == "采集"
            && same_day(&doc["released_at"], day)
            && recorded.is_some_and(|at| at <= Utc::now()),
        "缺原采集本日让出、原队列或单一执行方凭证"
    );
    let wanted = doc["groups"].as_array().context("缺固定来源组")?;
    let parked=if whole {
        doc["parked_groups"].as_array().context("整班交接缺已有回执或受保护的留置组")?.as_slice()
    }else{
        ensure!(doc["parked_groups"].is_null(),"部分让出不能按整班处置来源");
        &[]
    };
    ensure!(!wanted.is_empty() || !parked.is_empty(),"缺本班来源组");
    let mut moved = BTreeSet::new();
    let remain = doc["legacy_remaining_urls"]
        .as_array()
        .context("缺原采集继续持有的网址集")?;
    let remaining = remain
        .iter()
        .map(|v| v.as_str().context("旧端网址无效"))
        .collect::<Result<BTreeSet<_>>>()?;
    ensure!(remaining.len() == remain.len(), "旧端网址重复");
    ensure!(!whole || remaining.is_empty(),"整班交接不能留旧端执行组");
    let stored = {
        let mut st = tx.prepare("SELECT url FROM w1_groups WHERE day=?1 AND queued_ids<>'[]'")?;
        let rows = st
            .query_map([day], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        rows
    };
    let already_released = {
        let mut st =
            tx.prepare("SELECT url FROM w1_groups WHERE day=?1 AND state<>'legacy_owned'")?;
        let rows = st
            .query_map([day], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        rows
    };
    ensure!(
        !already_released
            .iter()
            .any(|url| remaining.contains(url.as_str())),
        "原班保留清单不能拿回已让出的同日来源"
    );
    for group in wanted {
        let url = group["url"].as_str().context("缺组网址")?;
        ensure!(
            moved.insert(url) && !remaining.contains(url),
            "同网址不能由原班和新台同时持有"
        );
        let (state,allowed,members,orig,previous):(String,bool,String,Option<String>,Option<String>)=tx.query_row(
            "SELECT state,eligible,queued_ids,origin,release FROM w1_groups WHERE day=?1 AND url=?2",
            params![day,url],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
        let ids = group["source_ids"]
            .as_array()
            .context("缺整组来源 ID")?
            .iter()
            .map(|v| v.as_str().context("来源编号无效"))
            .collect::<Result<BTreeSet<_>>>()?;
        if let Some(gate)=transfer_gate(&tx,&live,url,orig.as_deref())? {
            anyhow::bail!("此来源不能让出：{}",gate["reason"].as_str().unwrap_or("原件待核"));
        }
        ensure!(
            allowed
                && json!(ids) == parsed(members.as_bytes())?
                && Some(ids.len()) == group["source_ids"].as_array().map(Vec::len),
            "交接必须是未请求、可让出的整组原登记来源"
        );
        let markers = group["markers"].as_array().context("缺官方页面辨认标记")?;
        ensure!(
            !markers.is_empty()
                && markers.len() <= 10
                && markers.iter().all(|v| v
                    .as_str()
                    .is_some_and(|m| !m.trim().is_empty() && m.len() <= 500)),
            "来源标记无效"
        );
        let proof = json!({"release_sha256":checkpoint,"previous_owner":doc["previous_owner"],"owner":doc["next_owner"],
            "released_by":doc["released_by"],"released_at":doc["released_at"],"legacy_excluded":true,"markers":markers});
        if state != "legacy_owned" {
            let prior = parsed(previous.as_deref().context("原来源缺冻结交接")?.as_bytes())?;
            ensure!(
                prior["markers"] == json!(markers),
                "原接手标记不同，不能换计划"
            );
            continue;
        }
        tx.execute("UPDATE w1_groups SET state='released',release=?3 WHERE day=?1 AND url=?2 AND state='legacy_owned'",
            params![day,url,proof.to_string()])?;
    }
    for group in parked {
        let url=group["url"].as_str().context("留置组缺网址")?;
        ensure!(moved.insert(url),"网址组重复登记或同时被释放和留置");
        let (id,members,origin,state,result):(String,String,Option<String>,String,Option<String>)=tx.query_row(
            "SELECT id,queued_ids,origin,state,result FROM w1_groups WHERE day=?1 AND url=?2",
            params![day,url],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
        let ids=group["source_ids"].as_array().context("留置组缺完整来源成员")?;
        let supplied=ids.iter().map(|v|v.as_str().context("来源编号无效")).collect::<Result<BTreeSet<_>>>()?;
        ensure!(supplied.len()==ids.len() && !ids.is_empty() && json!(supplied)==parsed(members.as_bytes())?,
            "留置必须对应冻结队列的整组来源");
        if state=="settled" && result.is_some() {continue;}
        ensure!(state=="legacy_owned","已领取或在途的来源不能作为未请求组留置");
        let reason=transfer_gate(&tx,&live,url,origin.as_deref())?
            .or_else(||origin.is_none().then(||json!({"reason":"unsupported_reader"})))
            .context("留置组没有可核停点、已有回执或读取器限制")?;
        finish_without_request(&tx,day,&id,&reason)?;
    }
    ensure!(
        stored.iter().map(String::as_str).collect::<BTreeSet<_>>()
            == if whole {moved.clone()}else{remaining
                .union(&moved)
                .copied()
                .chain(already_released.iter().map(String::as_str))
                .collect()},
        "旧班持有与让出必须完整分割本日原队列"
    );
    tx.execute(
        "INSERT OR IGNORE INTO w1_release_documents VALUES(?1,?2,?3,?4)",
        params![day, checkpoint, raw, now()],
    )?;
    tx.execute(
        "INSERT INTO w1_release_head VALUES(?1,?2) ON CONFLICT(day) DO UPDATE SET sha=excluded.sha",
        params![day, checkpoint],
    )?;
    tx.commit()?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    ImportArchive,
    OpenRound,
    AcceptRelease,
    Claim { group: String, actor: String },
}
pub async fn read(
    State(app): State<Arc<App>>,
    Route(day): Route<String>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    Ok(Json(view(&connection(&app.db)?, &app.docs, &day)?))
}
pub async fn apply(
    State(app): State<Arc<App>>,
    Route(day): Route<String>,
    h: HeaderMap,
    Json(action): Json<Action>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let mut db = connection(&app.db)?;
    if matches!(action, Action::ImportArchive|Action::OpenRound) {
        if crate::daily_database(&app.db) && app.w1 != Execution::Native {
            return Err(conflict("先在独立库归档验证；正式库未交接 W1"));
        }
        let open=matches!(action,Action::OpenRound);
        if open && (app.w1!=Execution::Native || beijing_day(&now()).as_deref()!=Some(&day)) {
            return Err(conflict("开班只由获准的当天 W1 正式入口办理"));
        }
        import(&mut db, &app.docs, &day, app.w1,open,None).map_err(|e| conflict(&format!("{e:#}")))?;
    } else {
        if app.w1 == Execution::Disabled
            || app.w1 == Execution::Native && beijing_day(&now()).as_deref() != Some(&day)
        {
            return Err(conflict("W1 来源执行未获本日接班许可"));
        }
        match action {
            Action::AcceptRelease => {
                release(&mut db, &app.docs, &day, app.w1 == Execution::Fixture).map_err(|e| conflict(&format!("{e:#}")))?
            }
            Action::Claim { group, actor } => {
                if actor != "采集" {
                    return Err(conflict("由原采集岗领取 W1 来源组"));
                }
                let tx = db
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(sql)?;
                let group_row = tx
                    .query_row(
                        "SELECT state,url,origin,eligible FROM w1_groups WHERE day=?1 AND id=?2",
                        params![day, group],
                        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,bool>(3)?)),
                    )
                    .optional()
                    .map_err(sql)?;
                if let Some((state,url,origin,eligible))=&group_row {
                    if matches!(state.as_str(),"legacy_owned"|"released"|"claimed") {
                        let root=app.docs.canonicalize().map_err(anyhow::Error::from)?;
                        let live=Archive::current(&tx,&root,&day)?;
                        if let Some(gate)=transfer_gate(&tx,&live,url,origin.as_deref())? {
                            return Err(conflict(&format!("此来源不能领取：{}",gate["reason"].as_str().unwrap_or("原件待核"))));
                        }
                        let (opening,digest):(bool,String)=tx.query_row(
                            "SELECT json_extract(meta,'$.opening_confirmed') IS 1,queue_sha FROM w1_rounds WHERE day=?1",
                            [&day],|r|Ok((r.get(0)?,r.get(1)?))).map_err(sql)?;
                        if !eligible || !opening || !frozen_queue(&tx,&root,&day,app.w1==Execution::Fixture).ok()
                            .is_some_and(|(raw,_,kind)|kind!="refresh_only" && sha(&raw)==digest) {
                            return Err(conflict("来源没有可让出的已核开班选源"));
                        }
                    }
                }
                match group_row.as_ref().map(|r|r.0.as_str()) {
                    Some("released") => {
                        tx.execute("UPDATE w1_groups SET state='claimed',claimed_at=?3 WHERE day=?1 AND id=?2 AND state='released'",
                            params![day,group,now()]).map_err(sql)?;
                    }
                    Some("claimed" | "in_flight" | "settled") => {}
                    _ => return Err(conflict("原班尚未让出这个来源组")),
                }
                tx.commit().map_err(sql)?;
            }
            Action::ImportArchive|Action::OpenRound => unreachable!(),
        }
    }
    Ok(Json(view(&db, &app.docs, &day)?))
}

fn finish(db: &Connection, day: &str, id: &str, result: &Value) -> Result<()> {
    db.execute(
        "UPDATE w1_groups SET state='settled',result=?3 WHERE day=?1 AND id=?2",
        params![day, id, result.to_string()],
    )?;
    if let Some(receipt)=auto_row(db,day)? {crate::task_admin::sync_w1_run(db,day,&receipt)?;}
    Ok(())
}

fn finish_without_request(db: &Connection, day: &str, id: &str, hold: &Value) -> Result<()> {
    let outcome=if hold["reason"]=="protected_stop" {"protected_stop"}
        else if hold["directory_snapshot"]["status"]=="partial"||hold["original_outcome"]=="partial" {"partial"}
        else if hold["directory_snapshot"]["status"]=="body_available" {"reused_snapshot"}
        else if hold["original_outcome"]=="read" && hold["usable_body"]==true {"already_read"}
        else {"not_read"};
    finish(db,day,id,&json!({"outcome":outcome,"request_sent":false,
        "prior_hold":hold,"recipient":"采集","observed_at":now()}))
}

fn prior_read_index(archive:&Archive<'_>)->Result<BTreeMap<String,Vec<(String,Value)>>> {
    let mut result=BTreeMap::<String,Vec<(String,Value)>>::new();
    for day in &archive.prior {
        let Some(raw)=raw_index(archive.root,day)? else{continue;};
        let index=parsed(&raw)?;
        if !same_day(&index["as_of_beijing"],day){continue;}
        for row in index["by_source"].as_array().into_iter().flatten() {
            let obs=&row["observation"];
            let Some(url)=obs["url"].as_str() else{continue;};
            if obs["outcome"]=="read" && obs["file"].is_string() {
                let items=result.entry(url.into()).or_default();
                if !items.iter().any(|(_,prior)|prior["file"]==obs["file"]){
                    items.push((day.clone(),obs.clone()));
                }
            }
        }
    }
    Ok(result)
}

fn archived_marker(archive:&Archive<'_>,prior:&BTreeMap<String,Vec<(String,Value)>>,url:&str)->Result<Option<Value>> {
    fn marker(raw:&[u8],receipt:&str)->Result<Option<Value>> {
        let v=parsed(raw)?;
        let title=v["title"].as_str().unwrap_or_default().trim();
        let body=v["body"].as_str().unwrap_or_default();
        let title_chars=title.chars().count();
        Ok((v["outcome"]=="read" && v["http_status"]==200 && v["truncated"]!=true &&
            (12..=180).contains(&title_chars) && body.len()>=80 && body.contains(title))
            .then(||json!({"markers":[title],"receipt":receipt,"sha256":sha(raw),"observed_at":v["observed_at"]})))
    }
    for (day,obs) in prior.get(url).into_iter().flatten() {
        if let Some(raw)=original(archive.root,day,url,obs)?{
            if let Some(v)=marker(&raw,obs["file"].as_str().unwrap_or_default())?{return Ok(Some(v));}
        }
    }
    for day in &archive.prior {
        if let Some((raw,receipt))=archive.direct(day,url)? {
            if let Some(v)=marker(&raw,&receipt)?{return Ok(Some(v));}
        }
    }
    Ok(None)
}

fn accept_automatic(db:&mut Connection,docs:&Path,day:&str)->Result<()> {
    let root=docs.canonicalize()?;
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if auto_row(&tx,day)?.is_some(){return Ok(());}
    let Some((grant_sha,grant))=automatic_authority(&tx,&root,day)? else{return Ok(());};
    let accepted:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM w1_release_head WHERE day=?1)",[day],|r|r.get(0))?;
    ensure!(!accepted,"本日已有另一份 W1 交接，不能自动替换");
    let (raw,_,kind)=frozen_queue(&tx,&root,day,false)?;
    let queue=sha(&raw);
    let (saved,opening):(String,bool)=tx.query_row(
        "SELECT queue_sha,json_extract(meta,'$.opening_confirmed') IS 1 FROM w1_rounds WHERE day=?1",
        [day],|r|Ok((r.get(0)?,r.get(1)?)))?;
    ensure!(opening&&kind!="refresh_only"&&saved==queue,"W1 自动接收必须绑定本班实际冻结队列");
    let live=Archive::current(&tx,&root,day)?;
    let prior=prior_read_index(&live)?;
    let groups={
        let mut q=tx.prepare("SELECT id,url,queued_ids,origin,eligible,state FROM w1_groups
            WHERE day=?1 AND queued_ids<>'[]' ORDER BY url")?;
        let rows=q.query_map([day],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
            r.get::<_,Option<String>>(3)?,r.get::<_,bool>(4)?,r.get::<_,String>(5)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    ensure!(!groups.is_empty(),"冻结队列没有可核来源组");
    let mut ready=vec![];
    let mut parked=vec![];
    for (id,url,members,origin,eligible,state) in groups {
        ensure!(state=="legacy_owned","已有来源组运行记录，不能再自动领取");
        let ids=parsed(members.as_bytes())?;
        let displaced=transfer_gate(&tx,&live,&url,origin.as_deref())?.or_else(||
            (!eligible||origin.is_none()).then(||json!({"reason":"not_eligible_for_this_reader"})));
        let proof=if displaced.is_none(){archived_marker(&live,&prior,&url)?}else{None};
        if let Some(evidence)=proof {
            ready.push((id,json!({"url":url,"source_ids":ids,"markers":evidence["markers"],"marker_evidence":evidence})));
        } else {
            let why=displaced.unwrap_or_else(||json!({"reason":"missing_verified_page_markers"}));
            parked.push((id,json!({"url":url,"source_ids":ids,"disposition":why})));
        }
    }
    // The operator's original reservation stays immutable; the digest of that
    // document binds this observed queue and all per-group decisions to it.
    ensure!(automatic_authority(&tx,&root,day)?.is_some_and(|(sha,_)|sha==grant_sha),
        "W1 班前授权在接收期间变化，未领取");
    let at=now();
    let doc=json!({"date":day,"scope":"whole_round","phase":"automatic_receipt","dispatch":"automatic",
        "reservation_sha256":grant_sha,"queue_sha256":queue,"legacy_remaining_urls":[],
        "authority_kind":grant["authority_kind"],"config_version":grant["config_version"],
        "accepted_at":at,"groups":ready.iter().map(|(_,v)|v).collect::<Vec<_>>(),
        "parked_groups":parked.iter().map(|(_,v)|v).collect::<Vec<_>>()});
    let raw=serde_json::to_vec(&doc)?;
    let digest=sha(&raw);
    tx.execute("INSERT INTO w1_release_documents VALUES (?1,?2,?3,?4)",params![day,digest,raw,at])?;
    tx.execute("INSERT INTO w1_release_head VALUES (?1,?2)",params![day,digest])?;
    for (id,row) in &ready {
        let proof=json!({"release_sha256":digest,"previous_owner":"legacy-w1","owner":"yangmao-ops",
            "released_by":grant["released_by"],"released_at":grant["released_at"],"legacy_excluded":true,
            "markers":row["markers"],"marker_evidence":row["marker_evidence"]});
        tx.execute("UPDATE w1_groups SET state='claimed',release=?3,claimed_at=?4 WHERE day=?1 AND id=?2",
            params![day,id,proof.to_string(),at])?;
    }
    for (id,row) in &parked {finish_without_request(&tx,day,id,&row["disposition"])?;}
    let receipt=json!({"state":"accepted","day":day,"planned_at":scheduled(day)?.to_rfc3339(),
        "signed_at":grant["released_at"],"owner":grant["released_by"],"accepted_at":at,
        "reservation_sha256":grant_sha,"release_sha256":digest,"queue_sha256":queue,"claimed_groups":ready.len(),
        "authority_kind":grant["authority_kind"],"config_version":grant["config_version"],
        "parked_groups":parked.len(),"coverage_confirmed":false,"receipt":format!("/api/days/{day}/morning-w1")});
    tx.execute("INSERT INTO w1_automatic_runs VALUES (?1,?2,'accepted',?3)",params![day,grant_sha,receipt.to_string()])?;
    crate::task_admin::sync_w1_run(&tx,day,&receipt)?;
    tx.commit()?;
    Ok(())
}

fn authority_matches(db:&Connection,root:&Path,day:&str,raw:&[u8])->Result<bool> {
    let doc=parsed(raw)?;
    if doc["phase"]=="automatic_receipt"{
        Ok(automatic_authority(db,root,day)?.is_some_and(|(sha,_)|doc["reservation_sha256"]==sha))
    }else{
        Ok(file_under(root,&round_path(root,day,"w1-native-release.json"),512*1024)
            .is_ok_and(|current|current==raw))
    }
}

pub(crate) fn tick(app: &Arc<App>) -> Result<()> {
    if app.w1 == Execution::Disabled || app.w1_busy.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut db = connection(&app.db)?;
    let cn = Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap());
    let day = cn.format("%Y-%m-%d").to_string();
    let due = cn.time() >= chrono::NaiveTime::from_hms_opt(7, 30, 0).unwrap();
    if app.w1==Execution::Native {
        let root=app.docs.canonicalize()?;
        if opening_window(cn) {
            // Planning/claiming is separate from the request worker below.
            let handoff=authority_path(&root,&day);
            if handoff.try_exists()? || automatic_authority(&db,&root,&day)?.is_some() {
                let planned=(||{
                    if !available(&db,&day)?{import(&mut db,&app.docs,&day,app.w1,true,None)?;}
                    accept_automatic(&mut db,&app.docs,&day)
                })();
                if let Err(e)=planned {eprintln!("W1 交接待核：{e:#}");}
            }
        }
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let interrupted = {
        let mut stmt = tx.prepare("SELECT day,id,origin FROM w1_groups WHERE state='in_flight'")?;
        let pending = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        pending
    };
    for (stopped_day, id, origin) in interrupted {
        let result = json!({"outcome":"interrupted","reason":"原进程未确认结果，只留待核，不重发",
            "request_sent":null,"observed_at":now(),"recipient":"采集"});
        tx.execute(
            "INSERT OR IGNORE INTO w1_origin_holds VALUES (?1,?2,?3,?4)",
            params![stopped_day, origin, now(), result.to_string()],
        )?;
        finish(&tx, &stopped_day, &id, &result)?;
    }
    if app.w1 == Execution::Native && !due {
        tx.commit()?;
        return Ok(());
    }
    let delay = if app.w1 == Execution::Fixture {
        200
    } else {
        8000
    };
    let last: Option<String> = tx.query_row(
        "SELECT max(started_at) FROM w1_groups WHERE started_at IS NOT NULL",
        [],
        |r| r.get(0),
    )?;
    if last
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .is_some_and(|s| Utc::now().signed_duration_since(s).num_milliseconds() < delay)
    {
        tx.commit()?;
        return Ok(());
    }
    let selected = tx
        .query_row(
            "SELECT day,id,url,origin,queued_ids,release FROM w1_groups
        WHERE state='claimed' AND (?1=1 OR day=?2) ORDER BY claimed_at,id LIMIT 1",
            params![app.w1 == Execution::Fixture, day],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((day, id, url, origin, members, release)) = selected else {
        tx.commit()?;
        return Ok(());
    };
    let docs = app.docs.canonicalize()?;
    let live=Archive::current(&tx,&docs,&day)?;
    if let Some(hold) = transfer_gate(&tx,&live,&url,Some(&origin))? {
        finish_without_request(&tx,&day,&id,&hold)?;
        tx.commit()?;
        return Ok(());
    }
    let proof = parsed(release.as_bytes())?;
    let source_queue = frozen_queue(&tx,&docs,&day,app.w1==Execution::Fixture).ok()
        .filter(|(_,_,kind)|*kind!="refresh_only").map(|(raw,_,_)|sha(&raw));
    let (frozen_queue,opening):(String,bool) = tx.query_row(
        "SELECT queue_sha,json_extract(meta,'$.opening_confirmed') IS 1 FROM w1_rounds WHERE day=?1",
        [&day],
        |r| Ok((r.get(0)?,r.get(1)?)),
    )?;
    let accepted: Option<String> = tx
        .query_row(
            "SELECT sha FROM w1_release_head WHERE day=?1",
            [&day],
            |r| r.get(0),
        )
        .optional()?;
    let document: Option<Vec<u8>> = tx
        .query_row(
            "SELECT body FROM w1_release_documents WHERE day=?1 AND sha=?2",
            params![day, proof["release_sha256"].as_str()],
            |r| r.get(0),
        )
        .optional()?;
    let authority_ok=document.as_deref().is_some_and(|raw|authority_matches(&tx,&docs,&day,raw).unwrap_or(false));
    if !authority_ok
        || accepted.as_deref() != proof["release_sha256"].as_str()
        || document.as_deref().map(sha).as_deref() != proof["release_sha256"].as_str()
        || !opening || source_queue.as_deref() != Some(&frozen_queue)
    {
        let reason = "原队列或交接凭证变化，等待原采集核对";
        tx.execute(
            "UPDATE w1_groups SET result=?3 WHERE day=?1 AND id=?2
            AND coalesce(json_extract(result,'$.reason'),'')<>?4",
            params![
                day,
                id,
                json!({"outcome":"not_read","reason":reason,"request_sent":false,
                "recipient":"采集","observed_at":now()})
                .to_string(),
                reason
            ],
        )?;
        tx.commit()?;
        return Ok(());
    }
    let markers: Vec<String> = serde_json::from_value(proof["markers"].clone())?;
    let dispatch_document=document.context("缺本次领取的授权原件")?;
    tx.execute("UPDATE w1_groups SET state='in_flight',started_at=?3 WHERE day=?1 AND id=?2 AND state='claimed'",
        params![day,id,now()])?;
    tx.commit()?;
    let owned = app.clone();
    app.w1_busy.store(true, Ordering::Release);
    thread::Builder::new()
        .name("w1-official-source".into())
        .spawn(move || {
            let worked = (|| -> Result<()> {
                let is_fixture = owned.w1 == Execution::Fixture;
                let mut db = connection(&owned.db)?;
                {
                    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    if !authority_matches(&tx,&docs,&day,&dispatch_document).unwrap_or(false) {
                        finish_without_request(&tx,&day,&id,&json!({"reason":"authority_changed"}))?;
                        tx.commit()?;
                        return Ok(());
                    }
                    let live = Archive::current(&tx,&docs,&day)?;
                    if let Some(hold)=transfer_gate(&tx,&live,&url,Some(&origin))? {
                        finish_without_request(&tx,&day,&id,&hold)?;
                        tx.commit()?;
                        return Ok(());
                    }
                    tx.commit()?;
                }
                let (mut outcome, raw, stopped) =
                    public_read::official_w1_one(&url, &markers, is_fixture)?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mode = if is_fixture { "fixture" } else { "native" };
                let sources: Vec<String> = serde_json::from_str(&members)?;
                let at = outcome["observed_at"].as_str().unwrap_or("").to_owned();
                let status = outcome["outcome"].as_str().unwrap_or("").to_owned();
                if let Some(bytes) = raw {
                    outcome["original"] = save(
                        &tx,
                        &day,
                        &id,
                        &url,
                        &sources.join("、"),
                        &at,
                        mode,
                        &status,
                        &bytes,
                    )?
                    .into();
                }
                outcome["source_ids"] = json!(sources);
                outcome["recipient"] = "采集".into();
                outcome["mode"] = mode.into();
                if stopped {
                    tx.execute(
                        "INSERT OR IGNORE INTO w1_origin_holds VALUES (?1,?2,?3,?4)",
                        params![day, origin, at, outcome.to_string()],
                    )?;
                }
                finish(&tx, &day, &id, &outcome)?;
                tx.commit()?;
                Ok(())
            })();
            if let Err(error) = worked {
                eprintln!("W1 回执未完成，保留 in_flight：{error:#}");
            }
            owned.w1_busy.store(false, Ordering::Release);
        })
        .inspect_err(|_| app.w1_busy.store(false, Ordering::Release))?;
    Ok(())
}

pub(crate) fn raw(db: &Connection, day: &str, id: &str) -> Result<Option<(Vec<u8>,String,Option<String>)>> {
    Ok(db
        .query_row(
            "SELECT m.body,m.sha,CASE WHEN json_extract(g.result,'$.original')=m.id
                THEN json_extract(g.result,'$.content_encoding') END
            FROM w1_materials m LEFT JOIN w1_groups g ON g.day=m.day AND g.id=m.group_id
            WHERE m.day=?1 AND m.id=?2",
            params![day, id],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        )
        .optional()?)
}
pub(crate) fn materials(db: &Connection, day: &str) -> Result<Vec<Value>> {
    let mut q = db.prepare(
        "SELECT id,url,source,at,sha,length(body),mode,disposition FROM w1_materials
        WHERE day=?1 AND mode<>'archive' AND disposition IN ('read','partial') ORDER BY at,id",
    )?;
    let rows=q.query_map([day],|r|{
        let mode:String=r.get(6)?;
        Ok(json!({"id":r.get::<_,String>(0)?,"url":r.get::<_,String>(1)?,"source":r.get::<_,String>(2)?,
            "received_at":r.get::<_,String>(3)?,"sha256":r.get::<_,String>(4)?,"bytes":r.get::<_,u64>(5)?,"mode":mode,
            "fixture":mode=="fixture","kind":"W1","recipient":"采集","status":if r.get::<_,String>(7)?=="read"{"官网原件待核"}else{"官网部分原件待核"}}))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
pub(crate) fn inbox(db: &Connection, day: &str, doc: &mut Value) -> Result<()> {
    let n: i64 = db.query_row(
        "SELECT count(*) FROM w1_groups WHERE day=?1 AND state='settled'",
        [day],
        |r| r.get(0),
    )?;
    if n > 0 {
        let count = materials(db, day)?.len();
        if let Some(items) = doc["inbox"].as_array_mut() {
            items.push(json!({"id":"w1-official-native","role":"采集","title":"W1 官网回执",
                "summary":format!("已处置 {n} 个网址组；{count} 份网页原件待核。拒绝、未读和传输失败另有逐组回执。"),
                "status":"待采集核对","evidence_url":format!("/api/days/{day}/morning-w1"),"fact_ids":[]}));
        }
    }
    Ok(())
}
