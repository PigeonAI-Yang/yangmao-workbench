use crate::{browser_routing, browser_work, invalid, same_host, valid_day, ApiResult, App};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Path as Route, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
#[path="growth_chrome.rs"]
mod chrome;

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS growth_browser_observations(
      day TEXT PRIMARY KEY, started_at TEXT NOT NULL, body TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS growth_browser_batches(
      day TEXT NOT NULL, batch_key TEXT NOT NULL, run INTEGER NOT NULL, started_at TEXT NOT NULL,
      finished_at TEXT, body TEXT NOT NULL, PRIMARY KEY(day,batch_key));
      CREATE TABLE IF NOT EXISTS growth_browser_threads(
      post_id TEXT PRIMARY KEY, day TEXT NOT NULL, batch_key TEXT NOT NULL, url TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS growth_browser_artifacts(
      sha256 TEXT PRIMARY KEY, body BLOB NOT NULL);
      CREATE TABLE IF NOT EXISTS relationship_browser_reads(
      task INTEGER PRIMARY KEY, day TEXT NOT NULL, target TEXT NOT NULL, observed_at TEXT NOT NULL, body TEXT NOT NULL);",
    )?;
    chrome::schema(c)
}

pub(crate) fn latest_status(c: &Connection, day: &str, consumed_sha: Option<&str>) -> Result<Option<Value>> {
    let raw = c.query_row(
        "SELECT body FROM growth_browser_batches WHERE day=?1 AND json_extract(body,'$.sha256')=?2",
        params![day,consumed_sha], |r| r.get::<_,String>(0)).optional()?;
    match raw {
        Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
        None => status(c,day),
    }
}

pub(crate) struct BatchRead {
    db: PathBuf,
    day: String,
    key: String,
    seen: BTreeSet<String>,
    excluded: BTreeSet<String>,
}

fn post_id(path: &str) -> Option<&str> {
    let id = path.rsplit_once("/status/")?.1;
    ((15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

impl BatchRead {
    pub(crate) fn unseen(&self, path: &str) -> bool {
        post_id(path).is_some_and(|id| !self.seen.contains(id))
    }
    pub(crate) fn reserve_thread(&self, path: &str) -> Result<()> {
        let id = post_id(path).context("原帖路径未通过校验")?;
        let db = crate::connection(&self.db)?;
        ensure!(db.execute(
            "INSERT OR IGNORE INTO growth_browser_threads VALUES(?1,?2,?3,?4)",
            params![id,self.day,self.key,format!("https://x.com{path}")]
        )? == 1, "本帖已有观察意图，不再打开");
        Ok(())
    }
    pub(crate) fn excluded(&self, target: &str) -> bool {
        self.excluded.contains(target)
    }
    pub(crate) fn guard(&self, c: &Connection) -> Result<Option<Value>> {
        if let Some(stop)=guard(c)? {
            return Ok(Some(stop));
        }
        if self.key!="first" {
            let enabled:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM task_configs
               WHERE task='relationship_follow' AND enabled=1)",[],|r|r.get(0))?;
            let day=Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap()).date_naive().to_string();
            if !enabled || day!=self.day {
                return Ok(Some(json!({"status":"batch_interrupted","reason":if enabled {"business_day_ended"} else {"task_disabled"}})));
            }
        }
        Ok(None)
    }
}

pub(crate) fn status(c: &Connection, day: &str) -> Result<Option<Value>> {
    let raw = c
        .query_row(
            "SELECT body FROM growth_browser_observations WHERE day=?1",
            [day],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
}

pub(crate) fn case_readback(c: &Connection, task: i64) -> Result<Option<Value>> {
    let raw = c
        .query_row(
            "SELECT body FROM relationship_browser_reads WHERE task=?1",
            [task],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
}

fn account_guard(c: &Connection,scope:&str) -> Result<Option<Value>> {
    if let Some(stop) = browser_work::held_for(c,crate::relationship::ACCOUNT,scope)
        .map_err(|e| anyhow::anyhow!("{}", e.1))?
    {
        return Ok(Some(
            json!({"status":"account_stop","stop":stop,"tab_opened":false,"navigations":0,"platform_actions":0}),
        ));
    }
    Ok(None)
}

pub(crate) fn guard(c: &Connection) -> Result<Option<Value>> {
    if let Some(stop) = account_guard(c,"x-follow")? {
        return Ok(Some(stop));
    }
    let busy: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM firefox_slots WHERE lane='x-follow'
        AND state IN ('reserved','attached','human','reconcile'))",
        [],
        |r| r.get(0),
    )?;
    Ok(busy.then(|| json!({"status":"profile_reserved","navigations":0})))
}

type SharedRoute = (String, PathBuf, PathBuf);
fn shared_read(
    app: &App,
    route: &SharedRoute,
    check: &dyn Fn() -> Result<Option<Value>>,
    action: impl FnOnce(&crate::firefox_observer::SharedMetricsObserver) -> Result<Value>,
) -> Result<Value> {
    if let Some(stop) = check()? {
        return Ok(stop);
    }
    let (group, path, exe) = route;
    let config = app
        .firefox_observer
        .as_ref()
        .context("没有受管 Firefox")?
        .with_executable(exe, &app.db)?;
    config.check_profile(path, &app.db)?;
    let mut windows = app
        .shared_metrics
        .try_lock()
        .map_err(|_| anyhow::anyhow!("共享工作窗正在处理另一项业务"))?;
    if windows
        .get(group)
        .map(|w| w.ended())
        .transpose()?
        .unwrap_or(false)
    {
        windows.remove(group);
    }
    if let Some(stop) = check()? {
        return Ok(stop);
    }
    if !windows.contains_key(group) {
        let observer = crate::firefox_observer::SharedMetricsObserver::start(config, path.clone())?;
        windows.insert(group.to_owned(), observer);
    }
    let window = &windows[group];
    ensure!(window.profile == *path, "共享业务窗不属于已配置的 profile");
    action(window)
}

fn record_stop(c: &Connection, task: i64, scope:&str, result: &Value, label: &str) -> Result<()> {
    if matches!(
        result["status"].as_str(),
        Some("login" | "challenge" | "forbidden" | "rate_limit")
    ) {
        browser_work::record_observed_stop(c,crate::relationship::ACCOUNT,task,
            result["status"].as_str().unwrap_or_default(),scope,
            if task==0 {"x_growth_sources"} else {"x_relationship_profile"},label,result)?;
    }
    Ok(())
}

fn persist(c: &Connection, directory: &Path, value: &Value) -> Result<String> {
    let scratch = directory.join(".scratch");
    let scratch_path = scratch.canonicalize()?;
    ensure!(
        scratch_path == directory.canonicalize()?.join(".scratch"),
        "观察回执目录不得重定向"
    );
    let dest = scratch_path.join("workbench-growth-capture.json");
    if let Ok(m) = fs::symlink_metadata(&dest) {
        ensure!(m.is_file(), "观察回执路径不是普通文件");
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(m.file_attributes() & 0x400 == 0, "观察回执路径不得重定向");
        }
    }
    let data = serde_json::to_vec_pretty(value)?;
    ensure!(data.len() <= 2 * 1024 * 1024, "观察回执超出原消费者上限");
    let sha = format!("{:x}", Sha256::digest(&data));
    c.execute("INSERT OR IGNORE INTO growth_browser_artifacts VALUES(?1,?2)", params![sha,data])?;
    let name = format!(
        ".growth-observation-{}-{}.tmp",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap()
    );
    let temporary = scratch_path.join(name);
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    file.write_all(&data)?;
    file.sync_all()?;
    drop(file);
    fs::rename(temporary, dest)?;
    Ok(sha)
}

enum Next {
    Stop(Value),
    Start { run: i64, version: i64, predecessor: String },
}

enum Trigger<'a> {
    First,
    Manual(&'a str),
    Clock,
}

fn deferred(reason: &str) -> Next {
    Next::Stop(json!({"status":"batch_deferred","reason":reason,"navigations":0,"platform_actions":0}))
}

fn next_batch(c: &Connection, scratch: &Path, day: &str, now: DateTime<FixedOffset>, automatic: bool) -> Result<Next> {
    let Some((run,body))=c.query_row("SELECT r.id,r.body FROM task_runs r JOIN task_configs cfg ON cfg.task=r.task
        WHERE r.task='relationship_follow' AND r.business_day=?1 AND r.slot_day=?1 AND cfg.enabled=1
        AND r.started IS NOT NULL AND r.finished IS NOT NULL AND r.status IN ('success','partial','empty')
        ORDER BY r.id DESC LIMIT 1",[day],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()? else {
        return Ok(deferred("same_round_not_ready"));
    };
    let body:Value=serde_json::from_str(&body)?;
    let Some(first)=status(c,day)? else { return Ok(deferred("first_observation_missing")); };
    if first["status"]!="captured" {
        return Ok(deferred("first_observation_not_confirmed"));
    }
    let prior=c.query_row("SELECT body FROM growth_browser_batches WHERE day=?1 ORDER BY rowid DESC LIMIT 1",
        [day],|r|r.get::<_,String>(0)).optional()?
        .map(|raw|serde_json::from_str::<Value>(&raw)).transpose()?;
    if prior.as_ref().is_some_and(|v| matches!(v["status"].as_str(),
        Some("observation_pending"|"observer_error"|"capture_write_failed"|"wrong_page"))) {
        return Ok(deferred("prior_observation_needs_reconciliation"));
    }
    let last=prior.as_ref().unwrap_or(&first);
    let input=crate::relationship_parity::load_dispatch_capture(scratch);
    let Some((sha,raw))=input.record() else { return Ok(deferred("previous_capture_missing")); };
    if body["growth_evidence"]["sha256"]!=sha {
        return Ok(deferred("previous_capture_not_consumed"));
    }
    if automatic && prior.as_ref().is_some_and(|batch| {
        batch["previous_capture_sha256"]==sha
            || (batch["previous_capture_sha256"].is_null() && batch["status"]!="captured")
    }) {
        return Ok(deferred("previous_capture_already_continued"));
    }
    let previous:Value=serde_json::from_str(raw)?;
    let finished=last["finished_at"].as_str().or_else(|| previous["observed_at"].as_str())
        .context("前批观察没有完成时间")?;
    // Use the upper end of the old 12–24 second empty-batch pause for every follow-up.
    let next_at=DateTime::parse_from_rfc3339(finished)?+Duration::seconds(24);
    if now<next_at {
        return Ok(Next::Stop(json!({"status":"batch_deferred","reason":"batch_cooldown",
            "not_before":next_at,"navigations":0,"platform_actions":0})));
    }
    let busy:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_cases k JOIN role_work w ON w.id=k.task
        WHERE k.account=?1 AND k.intent='follow_candidate' AND
         ((w.request_key LIKE 'relationship:follow_candidate:%' AND w.state<>'received')
          OR (SELECT outcome FROM relationship_observations WHERE task=k.task ORDER BY seq DESC LIMIT 1)='action_unknown'))",
        [crate::relationship::ACCOUNT],|r|r.get(0))?;
    if busy {
        return Ok(deferred("existing_candidates_or_action_unsettled"));
    }
    if let Some(reason)=crate::relationship_parity::legacy_follow_turn_block(scratch,now)? {
        return Ok(deferred(reason));
    }
    c.execute("INSERT OR IGNORE INTO growth_browser_artifacts VALUES(?1,?2)",params![sha,raw.as_bytes()])?;
    let version=body["strategy_version"].as_i64().context("原增长班缺策略版本")?;
    Ok(Next::Start {run,version,predecessor:sha.to_owned()})
}

pub(crate) fn observe(app: &App, day: &str) -> Result<Value> {
    observe_batch(app, day, Trigger::First)
}

pub(crate) fn continue_scheduled(app: &App, day: &str) -> Result<()> {
    observe_batch(app, day, Trigger::Clock).map(|_| ())
}

fn batch_receipt(c: &Connection, day: &str, key: &str) -> Result<Option<Value>> {
    let raw=c.query_row("SELECT body FROM growth_browser_batches WHERE day=?1 AND batch_key=?2",
        params![day,key],|r|r.get::<_,String>(0)).optional()?;
    Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
}

fn observe_batch(app: &App, day: &str, trigger: Trigger<'_>) -> Result<Value> {
    ensure!(app.growth_observer, "本实例未启用增长在线观察");
    ensure!(app.firefox_observer.as_ref().and_then(|c|c.fixture_origin()).is_some(),
        "正式关系班仅消费已获准的本地原件；不会通过脚本操作 X 网站");
    let now = Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap());
    let mut c = crate::connection(&app.db)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Trigger::Manual(key)=trigger {
        if let Some(receipt)=batch_receipt(&tx,day,key)? {
            return Ok(receipt);
        }
        ensure!(!key.starts_with("clock-"), "该编号由班次时钟领取，不可人工发起");
    }
    ensure!(
        day == now.date_naive().to_string(),
        "只允许当前北京业务日观察"
    );
    if let Some(stop) = guard(&tx)? {
        return Ok(stop);
    }
    let scratch = app.reader.join(".scratch");
    let followup = if !matches!(trigger,Trigger::First) {
        match next_batch(&tx,&scratch,day,now,matches!(trigger,Trigger::Clock))? {
            Next::Stop(result) => return Ok(result),
            Next::Start {run,version,predecessor} => Some((run,version,predecessor)),
        }
    } else {
        if let Some(prior) = status(&tx, day)? {
            return Ok(prior);
        }
        if crate::relationship_parity::has_current_growth_capture(&scratch,day,Utc::now()) {
            return Ok(json!({"status":"local_capture_present","navigations":0}));
        }
        None
    };
    let auto_key = followup.as_ref().map(|(_,_,sha)| format!("clock-{}", &sha[..32]));
    let key = match trigger {
        Trigger::First => "first",
        Trigger::Manual(key) => key,
        Trigger::Clock => auto_key.as_deref().context("定时接续缺上批身份")?,
    };
    if matches!(trigger,Trigger::Clock) {
        if let Some(receipt)=batch_receipt(&tx,day,key)? {
            return Ok(receipt);
        }
    }
    let (profile, account): (String, String) = tx
        .query_row(
            "SELECT profile,account FROM firefox_profiles WHERE lane='x-follow'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("关注候选业务未登记原 Firefox 配置")?;
    ensure!(
        account == crate::relationship::ACCOUNT,
        "关注候选业务不是既定账号"
    );
    let base = app.firefox_observer.as_ref().context("没有受管 Firefox")?;
    let shared = browser_routing::shared_profile(&tx, "x-follow")?;
    let exclusive = if shared.is_none() {
        let cfg = if let Some(exe) = browser_routing::exclusive_executable(&tx, "x-follow")? {
            base.with_executable(&exe, &app.db)?
        } else {
            base.clone()
        };
        cfg.check_profile(Path::new(&profile), &app.db)?;
        Some(cfg)
    } else {
        None
    };
    let profile = shared
        .as_ref()
        .map(|(_, p, _)| p.as_path())
        .unwrap_or_else(|| Path::new(&profile));
    let lease = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(profile.join("yangmao-growth-window.lock"))?;
    if lease.try_lock().is_err() {
        return Ok(json!({"status":"profile_reserved","navigations":0}));
    }
    let (version, policy) = if let Some((_,version,_))=&followup {
        (*version,crate::growth_policy::at_version(&tx,*version)?)
    } else {
        let (version,policy,_)=crate::growth_policy::active(&tx)?;
        (version,policy)
    };
    let mut plan = BatchRead { db:app.db.clone(), day:day.into(), key:key.into(), seen:BTreeSet::new(), excluded:BTreeSet::new() };
    {
        let mut rows=tx.prepare("SELECT post_id FROM growth_browser_threads UNION
            SELECT json_extract(body,'$.thread') FROM growth_browser_observations WHERE json_type(body,'$.thread')='text'
            UNION SELECT json_extract(body,'$.growth_evidence.thread') FROM relationship_rounds WHERE json_type(body,'$.growth_evidence.thread')='text'")?;
        for value in rows.query_map([],|r|r.get::<_,String>(0))? {
            let value=value?;
            if let Some(id)=post_id(&value).or_else(|| (!value.contains('/')).then_some(value.as_str())) {
                plan.seen.insert(id.into());
            }
        }
    }
    if followup.is_some() {
        plan.excluded = crate::relationship_parity::legacy_skip(&scratch,&Value::Null,now)?;
        let mut rows=tx.prepare("SELECT target FROM relationship_cases WHERE account=?1 AND intent='follow_candidate'")?;
        for target in rows.query_map([crate::relationship::ACCOUNT],|r|r.get::<_,String>(0))? {
            plan.excluded.insert(target?);
        }
    }
    let source=if matches!(trigger,Trigger::Clock) {"wall_clock"} else {"manual"};
    let pending=json!({"status":"observation_pending","retry":false,"business_day":day,
        "batch_key":followup.as_ref().map(|_|key),"parent_run":followup.as_ref().map(|(run,_,_)|run),
        "previous_capture_sha256":followup.as_ref().map(|(_,_,sha)|sha),"policy_version":version,"trigger":source});
    if let Some((run,_,_))=&followup {
        tx.execute("INSERT INTO growth_browser_batches VALUES(?1,?2,?3,?4,NULL,?5)",
            params![day,key,run,now.to_rfc3339(),pending.to_string()])?;
    } else {
        tx.execute("INSERT INTO growth_browser_observations VALUES(?1,?2,?3)",
            params![day,now.to_rfc3339(),pending.to_string()])?;
    }
    tx.commit()?;
    let check = || guard(&c);
    let mut result = if let Some(route) = shared.as_ref() {
        shared_read(app, route, &check, |w| w.growth(&app.db, policy, plan))
    } else {
        exclusive
            .unwrap()
            .growth_observation(profile, &app.db, &policy, &|| plan.guard(&c), &plan)
    }
    .unwrap_or_else(|e| json!({"status":"observer_error","reason":e.to_string()}));
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    record_stop(&tx,0,"x-follow",&result,"关注候选观察")?;
    if let Some(capture) = result.as_object_mut().and_then(|v| v.remove("capture")) {
        match persist(&tx, &app.reader, &capture) {
            Ok(sha) => {
                result["artifact"] = "workbench-growth-capture.json".into();
                result["sha256"] = sha.into();
                result["thread"] = capture["thread"]["url"].clone();
                result["reply_count"] = capture["replies"].as_array().map_or(0, Vec::len).into();
            }
            Err(e) => {
                result["status"] = "capture_write_failed".into();
                result["reason"] = e.to_string().into();
            }
        }
    }
    result["policy_version"] = version.into();
    result["business_day"] = day.into();
    result["platform_actions"] = 0.into();
    result["finished_at"] = Utc::now().to_rfc3339().into();
    if let Some((run,_,predecessor))=followup {
        result["batch_key"]=key.into();
        result["parent_run"]=run.into();
        result["previous_capture_sha256"]=predecessor.into();
        result["trigger"]=source.into();
        result["retry"]=false.into();
        tx.execute("UPDATE growth_browser_batches SET body=?3,finished_at=?4 WHERE day=?1 AND batch_key=?2",
            params![day,key,result.to_string(),result["finished_at"].as_str()])?;
    } else {
        tx.execute(
        "UPDATE growth_browser_observations SET body=?2 WHERE day=?1",
        params![day, result.to_string()],
        )?;
    }
    tx.commit()?;
    Ok(result)
}

pub(crate) async fn run(
    State(app): State<Arc<App>>,
    Route(day): Route<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &headers)?;
    valid_day(&day)?;
    let now = Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap());
    if !app.growth_observer || day != now.date_naive().to_string() {
        return Err(invalid(
            StatusCode::CONFLICT,
            "观察仅限启用观察功能的当前北京时间业务日",
        ));
    }
    let result = tokio::task::spawn_blocking(move || observe(&app, &day))
        .await
        .map_err(anyhow::Error::from)?;
    result
        .map(Json)
        .map_err(|error| invalid(StatusCode::CONFLICT, &error.to_string()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextBatch {
    actor: String,
    #[serde(default)]
    batch_key: String,
    chrome: Option<chrome::Input>,
}

pub(crate) async fn run_next(
    State(app): State<Arc<App>>,
    Route(day): Route<String>,
    headers: HeaderMap,
    Json(batch): Json<NextBatch>,
) -> ApiResult<Json<Value>> {
    valid_day(&day)?;
    if let Some(input)=batch.chrome {
        if input.paired() { crate::extension_jobs::require_paired(&app,&headers)?; }
        else { same_host(&app,&headers)?; }
        return tokio::task::spawn_blocking(move || chrome::apply(&app,&day,&batch.actor,input).map(Json))
            .await.map_err(anyhow::Error::from)?;
    }
    same_host(&app, &headers)?;
    if !app.daily || batch.actor != "采集" {
        return Err(invalid(StatusCode::FORBIDDEN,"仅日常工作台采集岗可开始下一批"));
    }
    if batch.batch_key=="first" || !(1..=64).contains(&batch.batch_key.len()) ||
        !batch.batch_key.bytes().all(|b| b.is_ascii_alphanumeric() || b==b'-' || b==b'_') {
        return Err(invalid(StatusCode::BAD_REQUEST,"请提供有效的新批次编号"));
    }
    tokio::task::spawn_blocking(move || observe_batch(&app,&day,Trigger::Manual(&batch.batch_key))).await
        .map_err(anyhow::Error::from)?
        .map(Json).map_err(|e|invalid(StatusCode::CONFLICT,&e.to_string()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CaseRead {
    pub(crate) db: PathBuf,
    day: String,
    task: i64,
    actor: String,
    pub(crate) lane: String,
    pub(crate) target: String,
    pub(crate) expected_uid: Option<String>,
}

fn binding(c: &Connection, day: &str, task: i64, actor: &str) -> Result<Option<(String, String)>> {
    Ok(c.query_row(
        "SELECT f.lane,k.target FROM role_work w JOIN relationship_cases k ON k.task=w.id
       JOIN firefox_slots f ON f.task=w.id JOIN firefox_profiles p ON p.lane=f.lane
       WHERE w.id=?1 AND w.day=?2 AND w.kind='interaction' AND w.state='claimed'
       AND w.assignee=?3 AND f.actor=?3 AND f.state='reserved'
       AND k.account=?4 AND p.account=?4 AND f.object='https://x.com/'||k.target AND (
          f.lane='x-follow' AND k.intent='follow_candidate' OR
          f.lane='x-unfollow' AND k.intent='unfollow_review')",
        params![task, day, actor, crate::relationship::ACCOUNT],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?)
}

pub(crate) fn case_guard(c: &Connection, case: &CaseRead) -> Result<Option<Value>> {
    if let Some(stop) = account_guard(c,&case.lane)? {
        return Ok(Some(stop));
    }
    let ok = binding(c, &case.day, case.task, &case.actor)?
        .is_some_and(|(lane, target)| lane == case.lane && target == case.target);
    Ok((!ok).then(||json!({"status":"reservation_changed","tab_opened":false,"navigations":0,"platform_actions":0})))
}

pub(crate) fn known_uid(c: &Connection, task: i64, target: &str) -> Result<Option<String>> {
    let mut q = c.prepare(
        "SELECT json_extract(item.value,'$.uid') FROM relationship_rounds rounds,
        json_each(rounds.body,'$.assigned') item WHERE rounds.kind='follow_candidate'
        AND json_extract(item.value,'$.target')=?1
        AND json_type(item.value,'$.uid')='text'
      UNION SELECT json_extract(body,'$.uid') FROM relationship_browser_reads
        WHERE task<>?2 AND target=?1 AND json_extract(body,'$.status')='observed'
      UNION SELECT uid FROM relationship_legacy_episodes WHERE task=?2 AND target=?1
      UNION SELECT uid FROM relationship_manual_actions WHERE task=?2 AND target=?1",
    )?;
    let known = q
        .query_map(params![target, task], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        known.len() <= 1
            && known.iter().all(|v| !v.starts_with('0')
                && (1..=24).contains(&v.len())
                && v.bytes().all(|b| b.is_ascii_digit())),
        "同目标原证据的 UID 有冲突，未读取"
    );
    Ok(known.into_iter().next())
}

fn observe_case(app: &App, day: &str, task: i64, actor: &str) -> Result<Value> {
    ensure!(app.firefox_observer.as_ref().and_then(|c|c.fixture_origin()).is_some(),
        "正式关系单由采集岗人工核对页面，不从工作台脚本打开 X");
    let c = crate::connection(&app.db)?;
    let (lane, target) =
        binding(&c, day, task, actor)?.context("请由本单已领取角色预留对应关系标签")?;
    if let Some(stop) = account_guard(&c,&lane)? {
        return Ok(stop);
    }
    ensure!(
        crate::relationship::target(&format!("https://x.com/{target}")).as_deref() == Some(&target)
            && !matches!(
                target.as_str(),
                "home"
                    | "explore"
                    | "notifications"
                    | "messages"
                    | "settings"
                    | "compose"
                    | "search"
                    | "i"
                    | "login"
                    | "logout"
                    | "account"
                    | "intent"
                    | "jobs"
                    | "help"
                    | "privacy"
                    | "tos"
            ),
        "目标不是可核身份的独立用户主页"
    );
    let route =
        browser_routing::shared_profile(&c, &lane)?.context("此业务尚未配置共享关系只读标签")?;
    let case = CaseRead {
        db: app.db.clone(),
        day: day.into(),
        task,
        actor: actor.into(),
        lane,
        target,
        expected_uid: None,
    };
    let case = CaseRead {
        expected_uid: known_uid(&c, task, &case.target)?,
        ..case
    };
    let mut result = shared_read(app, &route, &|| case_guard(&c, &case), |w| {
        w.relationship(case.clone())
    })?;
    record_stop(&c,task,&case.lane,&result,"本单关系观察")?;
    result["scope"] = "visible_relationship_read_only".into();
    result["task"] = task.into();
    result["account"] = crate::relationship::ACCOUNT.into();
    result["target"] = case.target.clone().into();
    result["platform_actions"] = 0.into();
    result["manual_receipt_required"] = true.into();
    if result["status"] == "observed" {
        if let Some(stop) = case_guard(&c, &case)? {
            return Ok(stop);
        }
        let seen = Utc::now().to_rfc3339();
        result["observed_at"] = seen.clone().into();
        c.execute(
            "INSERT INTO relationship_browser_reads VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(task) DO UPDATE SET observed_at=excluded.observed_at,body=excluded.body",
            params![task, day, case.target, seen, result.to_string()],
        )?;
    }
    Ok(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadCase {
    actor: String,
    #[serde(default)]
    action: CaseAction,
    evidence: Option<crate::relationship::ManualEvidence>,
    reason: Option<String>,
    confirmed_uid: Option<String>,
    browser_evidence: Option<crate::relationship::FollowBrowserRead>,
    observation_id: Option<String>,
    follow_at: Option<DateTime<Utc>>,
    night_read: Option<crate::relationship::NightRead>,
}

#[derive(Default,Deserialize)]
#[serde(rename_all="snake_case")]
enum CaseAction { #[default] Observe, ApproveUnfollow, PrepareHuman, Reconcile, ReportStop,
    FollowContext, PrepareFollow, ObserveFollow, ReconcileFollow, FollowStop, AuthorizeChromeFollow, BeginChromeFollow,
    ScheduleChromeFollow, CancelScheduleChromeFollow, NightReviewContext, ObserveNightReview, NightReviewStop }

pub(crate) async fn run_case(
    State(app): State<Arc<App>>,
    Route((day, task)): Route<(String, i64)>,
    headers: HeaderMap,
    Json(input): Json<ReadCase>,
) -> ApiResult<Json<Value>> {
    if matches!(input.action,CaseAction::FollowContext|CaseAction::ObserveFollow|CaseAction::ReconcileFollow|
        CaseAction::FollowStop|CaseAction::BeginChromeFollow|CaseAction::NightReviewContext|
        CaseAction::ObserveNightReview|CaseAction::NightReviewStop) {
        crate::extension_jobs::require_paired(&app,&headers)?;
        if !app.daily { return Err(invalid(StatusCode::FORBIDDEN,"关注扩展只从原日常工作台办理")); }
    } else {
        same_host(&app, &headers)?;
    }
    valid_day(&day)?;
    tokio::task::spawn_blocking(move || -> ApiResult<Json<Value>> {
        let mut c=crate::connection(&app.db)?;
        let actor=input.actor.trim();
        let read=||observe_case(&app,&day,task,actor)
            .map_err(|e|invalid(StatusCode::CONFLICT,&e.to_string()));
        let value=match input.action {
            CaseAction::FollowContext=>crate::relationship::follow_context(&c,&day,task,actor)?,
            CaseAction::PrepareFollow=>crate::relationship::prepare_follow(&mut c,&app.reader,&day,task,actor,
                input.confirmed_uid.as_deref(),input.observation_id.as_deref())?,
            CaseAction::AuthorizeChromeFollow=>{
                if !app.daily{return Err(invalid(StatusCode::FORBIDDEN,"关注放行仅在原日常工作台办理"));}
                crate::relationship::authorize_chrome_follow(&mut c,&app.reader,&day,task,actor,
                    input.confirmed_uid.as_deref(),input.observation_id.as_deref())?
            },
            CaseAction::BeginChromeFollow=>crate::relationship::begin_chrome_follow(&mut c,&app.reader,&day,task,actor,input.browser_evidence)?,
            CaseAction::ScheduleChromeFollow|CaseAction::CancelScheduleChromeFollow=>{
                if !app.daily{return Err(invalid(StatusCode::FORBIDDEN,"仅在原日常工作台安排关注时刻"));}
                if matches!(input.action,CaseAction::ScheduleChromeFollow){
                    crate::relationship::follow_queue::schedule(&mut c,&day,task,actor,input.confirmed_uid.as_deref(),input.follow_at)?
                }else{crate::relationship::follow_queue::cancel(&mut c,&day,task,actor)?}
            },
            CaseAction::ObserveFollow=>crate::relationship::observe_follow(&mut c,&day,task,actor,input.browser_evidence)?,
            CaseAction::ReconcileFollow=>crate::relationship::reconcile_follow(&mut c,&day,task,actor,input.browser_evidence)?,
            CaseAction::NightReviewContext=>crate::relationship::night_review_context(&c,&day,task,actor)?,
            CaseAction::ObserveNightReview=>crate::relationship::observe_night_review(&mut c,&day,task,actor,
                input.night_read.ok_or_else(||invalid(StatusCode::BAD_REQUEST,"缺夜审浏览器读回"))?)?,
            CaseAction::Observe=>match input.evidence {
                Some(evidence)=>crate::relationship::save_manual_observation(&mut c,&day,task,actor,evidence)?,
                None=>read()?,
            },
            CaseAction::ApproveUnfollow=>crate::relationship::approve(&mut c,&app.reader,&day,task,actor)?,
            CaseAction::PrepareHuman=>{
                crate::relationship::claim_role(&c,&day,task,actor,false)?;
                if let Some(old)=crate::relationship::manual_status(&c,task)? {return Ok(Json(old));}
                let before=case_readback(&c,task)?.unwrap_or_default();
                crate::relationship::prepare(&mut c,&app.reader,&day,task,actor,before)?
            },
            CaseAction::Reconcile=>{
                crate::relationship::claim_role(&c,&day,task,actor,false)?;
                let old=crate::relationship::manual_status(&c,task)?
                    .ok_or_else(||invalid(StatusCode::CONFLICT,"本单未登记人工操作前状态"))?;
                if old["status"]=="confirmed" {return Ok(Json(old));}
                let evidence=input.evidence.ok_or_else(||invalid(StatusCode::BAD_REQUEST,"请提交人工回读的当前关系和可核出处"))?;
                let after=crate::relationship::manual_evidence(&c,&day,task,actor,evidence)?;
                crate::relationship::reconcile(&mut c,&day,task,actor,after)?
            },
            CaseAction::ReportStop|CaseAction::FollowStop|CaseAction::NightReviewStop=>{
                let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(anyhow::Error::from)?;
                crate::relationship::claim_role(&tx,&day,task,actor,false)?;
                let scope=crate::relationship::case_scope(&tx,task)?;
                if matches!(input.action,CaseAction::FollowStop) && scope!="x-follow" {
                    return Err(invalid(StatusCode::CONFLICT,"配对扩展只能报告本关注单的页面停点"));
                }
                if matches!(input.action,CaseAction::NightReviewStop) && scope!="x-unfollow" {
                    return Err(invalid(StatusCode::CONFLICT,"配对扩展只能报告本夜审单的页面停点"));
                }
                if let Some(stop)=browser_work::held_for(&tx,crate::relationship::ACCOUNT,scope)? {return Ok(Json(stop));}
                let reason=input.reason.as_deref().filter(|r|matches!(*r,"login"|"challenge"|"forbidden"|"rate_limit"))
                    .ok_or_else(||invalid(StatusCode::BAD_REQUEST,"请选择实际看到的页面停点"))?;
                browser_work::record_observed_stop(&tx,crate::relationship::ACCOUNT,task,reason,scope,
                    "x_relationship_profile_manual","采集岗报告页面停点",&Value::Null)?;
                let result=browser_work::held_for(&tx,crate::relationship::ACCOUNT,scope)?;
                tx.commit().map_err(anyhow::Error::from)?;
                json!({"status":"platform_stop_recorded","stop":result})
            },
        };
        Ok(Json(value))
    })
        .await
        .map_err(anyhow::Error::from)?
}
