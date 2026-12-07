use crate::{
    x_edge::{Lease, Tab},
    x_source, ApiResult,
};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Duration as ClockDuration, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const REAL_PORT: u16 = 0;
const VIEW: &str = "x-first-list";
const SCOPE: &str = "native-x-single-list";

pub fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS morning_x_plan(
      day TEXT PRIMARY KEY, raw BLOB NOT NULL, sha TEXT NOT NULL, fixture INTEGER NOT NULL,
      stop TEXT NOT NULL DEFAULT '', pending INTEGER NOT NULL DEFAULT 0,
      FOREIGN KEY(day) REFERENCES morning_jobs(day));
    CREATE TABLE IF NOT EXISTS morning_x_view(
      day TEXT NOT NULL, seq INTEGER NOT NULL, raw TEXT NOT NULL, PRIMARY KEY(day,seq));
    CREATE TABLE IF NOT EXISTS morning_x_delivery(
      day TEXT PRIMARY KEY, observed TEXT NOT NULL, sha TEXT NOT NULL, raw BLOB NOT NULL);",
    )?;
    Ok(())
}

pub fn is_x(mode: &Value) -> bool {
    matches!(mode.as_str(), Some("x_observation" | "x_fixture"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    date: String,
    list: String,
    port: u16,
    browser_pid: u32,
    browser_birth: String,
    target: String,
    profile: String,
    fixture_url: Option<String>,
    #[serde(default)]
    start_blank: bool,
    operator: Option<String>,
    valid_until: Option<DateTime<chrono::FixedOffset>>,
}

pub struct Input {
    plan: Plan,
    raw: Vec<u8>,
    sha: String,
    fixture: bool,
}

impl Input {
    fn decode(raw: Vec<u8>, day: &str, fixture: bool) -> Result<Self> {
        ensure!(raw.len() <= 16_384, "名单计划太大");
        let plan: Plan =
            serde_json::from_str(std::str::from_utf8(&raw)?.trim_start_matches('\u{feff}'))?;
        ensure!(
            plan.date == day
                && plan.list == x_source::LIST
                && crate::x_edge::valid_target(&plan.target)
                && !plan.browser_birth.is_empty()
                && plan.browser_birth.bytes().all(|b| b.is_ascii_digit()),
            "名单、日期或 Edge 身份与原任务不符"
        );
        if fixture {
            ensure!(
                plan.profile == "isolated-fixture"
                    && plan.port > 1024
                    && ![REAL_PORT].contains(&plan.port)
                    && plan.fixture_url.as_deref().is_some_and(fixture_url),
                "本地演练只能读取回环名单页"
            );
        } else {
            ensure!(
                plan.profile == "yangmao-intake"
                    && plan.port == REAL_PORT
                    && plan.fixture_url.is_none()
                    && plan.operator.as_ref().is_some_and(|s| !s.trim().is_empty())
                    && plan.valid_until.is_some(),
                "只允许指定操作者在原专用浏览器内只读验证"
            );
        }
        let sha = format!("{:x}", Sha256::digest(&raw));
        Ok(Self {
            plan,
            raw,
            sha,
            fixture,
        })
    }
    fn url(&self) -> &str {
        self.plan.fixture_url.as_deref().unwrap_or(x_source::URL)
    }
    fn time_valid(&self, day: &str) -> Result<()> {
        if !self.fixture {
            let (_, end) = x_source::bounds(day)?;
            let now = Utc::now();
            let expires = self.plan.valid_until.context("缺原时段授权")?.to_utc();
            ensure!(
                now >= end
                    && expires > now
                    && now < (end + ClockDuration::hours(16))
                    && expires <= end + ClockDuration::hours(16),
                "名单只读验收已超出绑定的当日时段"
            );
        }
        Ok(())
    }
}

fn fixture_url(url: &str) -> bool {
    let Some(port) = url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.strip_suffix("/list"))
        .and_then(|s| s.parse::<u16>().ok())
    else {
        return false;
    };
    port > 1024 && ![REAL_PORT].contains(&port)
}

fn state_root() -> Result<PathBuf> {
    Ok(Path::new(".")
        .join("state")
        .canonicalize()?)
}

pub fn input(args: &[String], site: &Path, db: &Path, day: &str, fixture: bool) -> Result<Input> {
    let root = state_root()?;
    ensure!(
        db.parent()
            .is_some_and(|p| p.starts_with(&root) && p != root),
        "名单验证使用独立状态库"
    );
    if !fixture {
        ensure!(
            site == Path::new(".")
                .join("../yangmao-web")
                .canonicalize()?,
            "原名单验收只使用原项目说定的档案和 Edge"
        );
    }
    let input = Input::decode(
        fs::read(crate::opt(args, "--x-plan").context("缺单列只读计划")?)?,
        day,
        fixture,
    )?;
    input.time_valid(day)?;
    Ok(input)
}

pub fn bind(c: &Connection, day: &str, input: &Input) -> Result<()> {
    if let Some((_, hash, _)) = bound(c, day)? {
        ensure!(hash == input.sha, "续读必须沿用原名单、原业务窗和原标签");
    } else {
        c.execute(
            "INSERT INTO morning_x_plan(day,raw,sha,fixture) VALUES (?1,?2,?3,?4)",
            params![day, input.raw, input.sha, input.fixture],
        )?;
    }
    Ok(())
}

fn bound(c: &Connection, day: &str) -> Result<Option<(Vec<u8>, String, bool)>> {
    Ok(c.query_row(
        "SELECT raw,sha,fixture FROM morning_x_plan WHERE day=?1",
        [day],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()?)
}

pub fn has_remaining(c: &Connection, day: &str) -> Result<bool> {
    Ok(c.query_row("SELECT stop IN ('','slice_budget','browser_busy') AND pending=0 FROM morning_x_plan WHERE day=?1",
        [day],|r|r.get(0)).optional()?.unwrap_or(false))
}

pub fn can_recover_start(c: &Connection, day: &str, old: &Value) -> Result<()> {
    let (raw, _, fixture) = bound(c, day)?.context("缺原名单计划")?;
    let planned = Input::decode(raw, day, fixture)?;
    let pending: bool = c.query_row(
        "SELECT pending FROM morning_x_plan WHERE day=?1",
        [day],
        |r| r.get(0),
    )?;
    let proof = &old["x_receipt"];
    ensure!(
        planned.plan.start_blank
            && old["attempt"] == 1
            && old["state"] == "partial"
            && pending
            && proof["viewports"] == 0
            && proof["pending_action"] == true
            && matches!(
                proof["status"]["reason"].as_str(),
                Some("tab_changed" | "browser_unconfirmed")
            ),
        "这条路径只用于确认原首跳待核、尚未读取、无已知平台停点的记录"
    );
    Ok(())
}

pub fn verify(c: &Connection, day: &str, attempt: i64, receipt: &Path) -> bool {
    let Some((_, sha, is_fixture)) = bound(c, day).ok().flatten() else {
        return false;
    };
    fs::read(receipt)
        .ok()
        .and_then(|s| serde_json::from_slice::<Value>(&s).ok())
        .is_some_and(|r| {
            r["day"] == day
                && r["attempt"] == attempt
                && r["plan_sha256"] == sha
                && r["fixture"] == is_fixture
                && r["scope"] == SCOPE
                && r["result"] == "partial"
        })
}

fn previous_stops(site: &Path) -> Result<Option<Value>> {
    let marker = state_root()?.join("native-x-access-stop.json");
    if marker.exists() {
        let data: Value = serde_json::from_slice(&fs::read(marker)?)?;
        return Ok(Some(data));
    }
    let dir = site.join("docs/operations/sources/x/raw");
    let mut candidates = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    candidates.sort_by_key(|f| std::cmp::Reverse(f.file_name()));
    for item in candidates {
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name
            .get(10..)
            .is_some_and(|s| s.starts_with(&format!("-list-{}-morning-", x_source::LIST)))
            || !name.ends_with(".json")
            || !item.file_type()?.is_file()
        {
            continue;
        }
        let value: Value =
            serde_json::from_str(fs::read_to_string(item.path())?.trim_start_matches('\u{feff}'))?;
        if value["list_url"] != x_source::URL {
            continue;
        }
        let reason = value["boundary"]["stop_reason"]
            .as_str()
            .context("旧名单回执缺停止原因")?;
        if x_source::access_stop(reason) {
            return Ok(Some(
                json!({"reason":reason,"legacy_receipt":name,"not_before":value["boundary"]["recovery"]["not_before"]}),
            ));
        }
        // An actual, proven newer pass supersedes historical incident receipts.
        if let Some(day) = name.get(..10) {
            if crate::window::inspect_x(
                &value,
                day,
                &format!("{day}T07:30:00+08:00"),
                x_source::LIST,
            )
            .is_some_and(|(_, proven)| proven)
            {
                break;
            }
        }
    }
    Ok(None)
}

fn shared_cooldown() -> Result<Option<String>> {
    let root = std::env::var_os("USERPROFILE").context("找不到原采集用户")?;
    let guard = Path::new(&root).join(".pyaireader/guards");
    if guard.join("x-request-guard.lock").exists() {
        bail!("正在读取其他任务持有的限流状态");
    }
    let path = guard.join("x-request-guard.json");
    match fs::read_to_string(path) {
        Ok(raw) => {
            let data: Value = serde_json::from_str(&raw)?;
            let until = data["cooldown_until"]
                .as_f64()
                .context("原 X 冷却记录不完整")?;
            if until > Utc::now().timestamp() as f64 {
                return Ok(DateTime::from_timestamp(until.ceil() as i64, 0).map(|t| t.to_rfc3339()));
            }
            let max = std::env::var("PYAIREADER_X_MAX_REQUESTS_PER_HOUR")
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(300)
                .max(1);
            let now = Utc::now().timestamp() as f64;
            let mut recent: Vec<_> = data["requests"]
                .as_array()
                .context("原 X 请求计数不完整")?
                .iter()
                .filter_map(Value::as_f64)
                .filter(|when| *when > now - 3600.)
                .collect();
            recent.sort_by(f64::total_cmp);
            if recent.len() >= max {
                return Ok(DateTime::from_timestamp(
                    recent[recent.len() - max].ceil() as i64 + 3600,
                    0,
                )
                .map(|t| t.to_rfc3339()));
            }
            Ok(None)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

fn views(c: &Connection, day: &str) -> Result<Vec<Value>> {
    let mut q = c.prepare("SELECT raw FROM morning_x_view WHERE day=?1 ORDER BY seq")?;
    let mut result = Vec::new();
    for raw in q.query_map([day], |r| r.get::<_, String>(0))? {
        result.push(serde_json::from_str(&raw?)?);
    }
    Ok(result)
}

fn save(
    c: &mut Connection,
    day: &str,
    all: &mut Vec<Value>,
    mut view: Value,
    valid: bool,
) -> Result<()> {
    if let Some(object) = view.as_object_mut() {
        object.remove("shell");
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO morning_x_view VALUES (?1,?2,?3)",
        params![day, all.len(), view.to_string()],
    )?;
    tx.execute(
        "UPDATE morning_x_plan SET pending=0,stop=?2 WHERE day=?1",
        params![day, if valid { "" } else { "timeline_gap" }],
    )?;
    tx.commit()?;
    all.push(view);
    Ok(())
}

fn tab_stop(tab: &Tab) -> Option<Value> {
    tab.stop.as_ref().map(|s| {
        json!({"reason":s.reason,"http_status":(s.status!=0).then_some(s.status),"retry_after":s.retry_after,
        "not_before": (s.status==429).then(||x_source::rate_deadline(s.retry_after.as_deref()))})
    })
}

fn read_view(tab: &mut Tab, input: &Input) -> Result<Result<Value, Value>> {
    let seen = tab.snapshot();
    if let Some(stop) = tab_stop(tab) {
        return Ok(Err(stop));
    }
    if tab.navigated {
        return Ok(Err(json!({"reason":"tab_changed"})));
    }
    let view = seen?;
    if let Some(reason) = x_source::visible_stop(&view) {
        return Ok(Err(
            json!({"reason":reason,"not_before":(reason=="x_rate_limited").then(||x_source::rate_deadline(None))}),
        ));
    }
    x_source::validate(&view, input.url())?;
    Ok(Ok(view))
}

fn wait(input: &Input) {
    thread::sleep(if input.fixture {
        Duration::from_millis(200)
    } else {
        Duration::from_secs(10)
    });
}

pub(crate) fn workbench_access_status() -> Value {
    let path = Path::new(".").join("state/ops.sqlite3");
    let account = crate::relationship::ACCOUNT;
    let result = (|| -> Result<Option<Value>> {
        let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        c.busy_timeout(Duration::from_secs(2))?;
        let scoped:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema
            WHERE name='firefox_effective_stops' AND type='view')",[],|r|r.get(0))?;
        let query=if scoped {
            "SELECT number,task,reason,at,not_before,scope FROM firefox_effective_stops
             WHERE account=?1 AND cleared_at IS NULL AND scope IN ('account','x-intake')
             ORDER BY (scope='account') DESC,number DESC LIMIT 1".to_owned()
        }else{
            format!("SELECT number,task,reason,at,not_before,'account' FROM firefox_account_stops
                WHERE account=?1 AND cleared_at IS NULL AND NOT ({})
                ORDER BY number DESC LIMIT 1",crate::browser_work::LEGACY_ARTICLE_STOP)
        };
        Ok(c.query_row(&query,[account],
            |r| {
                Ok(json!({
                    "source":"workbench_account_stop","account":account,"id":r.get::<_,i64>(0)?,
                    "source_task":r.get::<_,i64>(1)?,"reason":r.get::<_,String>(2)?,
                    "observed_at":r.get::<_,String>(3)?,"not_before":r.get::<_,Option<String>>(4)?,
                    "scope":r.get::<_,String>(5)?
                }))
            },
        )
        .optional()?)
    })();
    match result {
        Ok(None) => Value::Null,
        Ok(Some(hold)) => hold,
        Err(_) => {
            json!({"source":"workbench_account_stop","account":account,"reason":"workbench_hold_unverified"})
        }
    }
}

fn scan(
    c: &mut Connection,
    day: &str,
    input: &Input,
    site: &Path,
    all: &mut Vec<Value>,
    seconds: u64,
    batch_limit: usize,
    first_attempt: bool,
    passive_start: bool,
) -> Result<Value> {
    if !input.fixture {
        let hold = workbench_access_status();
        if !hold.is_null() {
            return Ok(json!({"reason":"x_safety_cooldown_workbench_hold","prior":hold}));
        }
        if let Some(stop) = previous_stops(site)? {
            return Ok(json!({"reason":"x_safety_cooldown_prior_stop","prior":stop}));
        }
        if let Some(not_before) = shared_cooldown()? {
            return Ok(json!({"reason":"x_safety_cooldown","not_before":not_before,"prior":true}));
        }
        thread::sleep(Duration::from_secs(30));
        input.time_valid(day)?;
        let hold = workbench_access_status();
        if !hold.is_null() {
            return Ok(json!({"reason":"x_safety_cooldown_workbench_hold","prior":hold}));
        }
    }
    let p = &input.plan;
    let allow_blank = first_attempt && !passive_start && all.is_empty() && p.start_blank;
    let mut tab = Tab::attach(
        p.port,
        p.browser_pid,
        &p.browser_birth,
        &p.target,
        input.url(),
        allow_blank,
        input.fixture,
    )?;
    let started_from_blank = tab.blank;
    if started_from_blank {
        if let Some(expires) = p.valid_until {
            ensure!(
                expires.to_utc() - Utc::now() >= ClockDuration::seconds(60),
                "现场时段即将结束，未导航"
            );
        }
        if !input.fixture {
            if let Some(not_before) = shared_cooldown()? {
                return Ok(
                    json!({"reason":"x_safety_cooldown","not_before":not_before,"prior":true}),
                );
            }
        }
        c.execute("UPDATE morning_x_plan SET pending=1 WHERE day=?1", [day])?;
        let navigation = tab.navigate_once(input.url());
        if let Some(stop) = tab_stop(&tab) {
            return Ok(stop);
        }
        navigation?;
        wait(input);
    }
    let begin = Instant::now();
    let initial = all.len();
    let mut coverage = x_source::Coverage::new(day)?;
    for (index, view) in all.iter().enumerate() {
        coverage.observe(index, view);
    }
    let mut first = read_view(&mut tab, input);
    if started_from_blank {
        for _ in 0..2 {
            if first.is_ok() {
                break;
            }
            input.time_valid(day)?;
            wait(input);
            first = read_view(&mut tab, input);
        }
    }
    let mut current = match first? {
        Ok(v) => v,
        Err(stop) => return Ok(stop),
    };
    tab.confirm_current();
    if passive_start {
        let read_at = Utc::now().timestamp_millis();
        let issued: i64 = c.query_row(
            "SELECT CAST((julianday(at)-2440587.5)*86400000 AS INTEGER)
            FROM morning_attempts WHERE day=?1 AND attempt=1 AND event='worker-started'",
            [day],
            |r| r.get(0),
        )?;
        let stopped: i64 = c.query_row(
            "SELECT CAST((julianday(at)-2440587.5)*86400000 AS INTEGER)
            FROM morning_attempts WHERE day=?1 AND attempt=1 AND event='partial'",
            [day],
            |r| r.get(0),
        )?;
        let epoch = current["epoch"].as_f64().unwrap_or_default() as i64;
        ensure!(
            all.is_empty()
                && x_source::y(&current) <= 1.0
                && !x_source::has_bad_rows(&current)
                && current["rows"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty())
                && current["navigation"]["url"] == input.url()
                && current["navigation"]["type"] == "navigate"
                && current["navigation"]["response_status"] == 200
                && matches!(current["ready"].as_str(), Some("interactive" | "complete"))
                && epoch >= issued
                && epoch <= stopped + 1000
                && epoch <= read_at,
            "原首跳不具备同一尝试的 200、已加载顶部及可读帖子证据"
        );
        let n = current["rows"].as_array().unwrap().len();
        save(c, day, all, current, true)?;
        return Ok(
            json!({"reason":"slice_budget","recovered_initial_navigation":true,
            "document_epoch":epoch,"nav_http_status":200,"visible_rows":n,"additional_navigation":false}),
        );
    }
    if let Some(prior) = all.last() {
        if !x_source::same_checkpoint(prior, &current) {
            return Ok(json!({"reason":"checkpoint_mismatch"}));
        }
    } else if x_source::y(&current) > 1.0 {
        return Ok(json!({"reason":"list_top_unconfirmed"}));
    }
    let mut idle = 0;
    loop {
        input.time_valid(day)?;
        if begin.elapsed() >= Duration::from_secs(seconds) || all.len() - initial >= batch_limit {
            return Ok(json!({"reason":"slice_budget"}));
        }
        if let Some(expires) = p.valid_until {
            if expires.to_utc() - Utc::now() < ClockDuration::seconds(24) {
                return Ok(json!({"reason":"observer_window_ending"}));
            }
        }
        if let Some(prior) = all.last() {
            if !x_source::same_checkpoint(prior, &current) {
                return Ok(json!({"reason":"checkpoint_mismatch"}));
            }
        } else {
            for _ in 0..3 {
                if !x_source::has_bad_rows(&current)
                    && current["rows"].as_array().is_some_and(|a| !a.is_empty())
                {
                    break;
                }
                wait(input);
                current = match read_view(&mut tab, input)? {
                    Ok(v) => v,
                    Err(stop) => return Ok(stop),
                };
            }
            if x_source::y(&current) > 1.0
                || current["rows"].as_array().is_none_or(|a| a.is_empty())
            {
                return Ok(json!({"reason":"list_top_unconfirmed"}));
            }
            let valid = !x_source::has_bad_rows(&current);
            coverage.observe(all.len(), &current);
            save(c, day, all, current.clone(), valid)?;
            if !valid {
                return Ok(json!({"reason":"post_not_extracted"}));
            }
            continue;
        }
        if !input.fixture {
            let min = std::env::var("PYAIREADER_X_MIN_INTERVAL_SECONDS")
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|s| s.is_finite() && *s >= 0.0)
                .unwrap_or(8.);
            ensure!(min <= 120.0, "原采集动作间隔超出本次读取窗口");
            if min > 10.0 {
                thread::sleep(Duration::from_secs_f64(min - 10.0));
                input.time_valid(day)?;
            }
            if let Some(not_before) = shared_cooldown()? {
                return Ok(
                    json!({"reason":"x_safety_cooldown","not_before":not_before,"prior":true}),
                );
            }
        }
        // Checkpoint the intent before scrolling. An abrupt exit here leaves
        // an unknown browser action; do not replay it or guess a new position.
        c.execute("UPDATE morning_x_plan SET pending=1 WHERE day=?1", [day])?;
        let moved = tab.scroll(&current);
        if let Some(stop) = tab_stop(&tab) {
            return Ok(stop);
        }
        if !moved? {
            return Ok(json!({"reason":"checkpoint_mismatch"}));
        }
        wait(input);
        let mut next = match read_view(&mut tab, input)? {
            Ok(v) => v,
            Err(stop) => return Ok(stop),
        };
        let preview = |candidate: &Value| {
            let mut test = coverage.clone();
            test.observe(all.len(), candidate);
            test
        };
        for _ in 0..2 {
            if x_source::continuous(&current, &next) && !preview(&next).gap {
                break;
            }
            wait(input);
            let candidate = match read_view(&mut tab, input)? {
                Ok(v) => v,
                Err(stop) => return Ok(stop),
            };
            if (x_source::y(&candidate) - x_source::y(&next)).abs() > 1.0 {
                break;
            }
            next = candidate;
        }
        coverage = preview(&next);
        let valid = x_source::continuous(&current, &next) && !coverage.gap;
        let delta = x_source::y(&next) - x_source::y(&current);
        idle = if delta <= 1.0 { idle + 1 } else { 0 };
        save(c, day, all, next.clone(), valid)?;
        if !valid {
            return Ok(
                json!({"reason":if x_source::has_bad_rows(&next){"post_not_extracted"}else{"timeline_gap"}}),
            );
        }
        if coverage.complete() {
            return Ok(json!({"reason":"boundary_reached"}));
        }
        if idle >= 3 {
            return Ok(json!({"reason":"scroll_stalled"}));
        }
        current = next;
    }
}

pub fn execute(db: &Path, args: &[String], day: &str) -> Result<Value> {
    let mut c = crate::connection(db)?;
    let job = crate::jobs::view(&c, day)?;
    let attempt = job["attempt"].as_i64().context("未领取原名单晨班")?;
    let passive_start = args.iter().any(|s| s == "--recover-x-start");
    ensure!(
        is_x(&job["mode"])
            && job["state"] == "running"
            && crate::opt(args, "--ticket") == Some(format!("{day}:{attempt}").as_str())
            && (has_remaining(&c, day)? || passive_start && attempt == 2),
        "不存在可继续的同一名单晨班"
    );
    let (raw, sha, fixture) = bound(&c, day)?.context("缺名单计划")?;
    let input = Input::decode(raw, day, fixture)?;
    ensure!(input.sha == sha, "冻结的名单计划已改变");
    let seconds = crate::opt(args, "--x-seconds")
        .unwrap_or("480")
        .parse::<u64>()?;
    let batch_limit = crate::opt(args, "--x-batch-fixture")
        .map(str::parse)
        .transpose()?
        .unwrap_or(usize::MAX);
    ensure!(
        (30..=900).contains(&seconds) && (fixture || batch_limit == usize::MAX),
        "无效的名单观察预算"
    );
    let mut all = views(&c, day)?;
    if passive_start {
        let pending: bool = c.query_row(
            "SELECT pending FROM morning_x_plan WHERE day=?1",
            [day],
            |r| r.get(0),
        )?;
        ensure!(
            all.is_empty() && pending && input.plan.start_blank,
            "原首跳没有可确认的未决记录"
        );
    }
    let lease = Lease::acquire(input.fixture.then_some(input.plan.port));
    let status = match &lease {
        Ok(_) => scan(
            &mut c,
            day,
            &input,
            Path::new(job["site"].as_str().context("缺原项目")?),
            &mut all,
            seconds,
            batch_limit,
            attempt == 1,
            passive_start,
        )
        .unwrap_or_else(|e| json!({"reason":"browser_unconfirmed","detail":format!("{e:#}")})),
        Err(e) => json!({"reason":"browser_busy","detail":format!("{e:#}")}),
    };
    let why = status["reason"].as_str().context("缺名单处置结果")?;
    let pending: bool = c.query_row(
        "SELECT pending FROM morning_x_plan WHERE day=?1",
        [day],
        |r| r.get(0),
    )?;
    c.execute(
        "UPDATE morning_x_plan SET stop=?2 WHERE day=?1",
        params![day, why],
    )?;
    if !fixture && x_source::access_stop(why) && status["prior"].is_null() {
        let marker = state_root()?.join("native-x-access-stop.json");
        if !marker.exists() {
            write_new(
                &marker,
                &serde_json::to_vec_pretty(
                    &json!({"day":day,"list":x_source::LIST,"observed_at":Utc::now(),
                "status":status}),
                )?,
            )?;
        }
    }
    let mut data = x_source::archive(
        day,
        &all,
        why,
        why == "boundary_reached" || !pending && why == "slice_budget",
    )?;
    if !fixture && !all.is_empty() {
        data["browser"] = json!({"profile":input.plan.profile,"pid":input.plan.browser_pid,
            "birth":input.plan.browser_birth,"target":input.plan.target});
    }
    data["stop"] = status;
    data["scope"] = json!(SCOPE);
    data["fixture"] = json!(fixture);
    data["pending_action"] = json!(pending);
    let bytes = serde_json::to_vec_pretty(&data)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let path = Path::new(job["evidence"].as_str().context("缺名单回执落点")?);
    if !all.is_empty() {
        write_new(
            &path.with_file_name(format!("{attempt}-x-list-raw.json")),
            &bytes,
        )?;
        deliver(&c, day, &digest, &bytes)?;
    }
    let proof = json!({"day":day,"attempt":attempt,"fixture":fixture,"scope":SCOPE,"result":"partial",
        "complete":false,"plan_sha256":sha,"list_id":x_source::LIST,
        "list_complete":data["boundary"]["complete"],"window_unique":data["window_unique"],"viewports":all.len(),
        "status":data["stop"],"pending_action":pending,"raw_sha256":digest,
        "unmigrated":["X 其余五列表","Linux DO 与 V2EX","W1 其余读取路径","W2 常规社区"]});
    write_new(path, &serde_json::to_vec_pretty(&proof)?)?;
    Ok(proof)
}

fn deliver(c: &Connection, day: &str, digest: &str, bytes: &[u8]) -> Result<()> {
    c.execute(
        "INSERT INTO morning_x_delivery VALUES (?1,?2,?3,?4)
      ON CONFLICT(day) DO UPDATE SET observed=excluded.observed,sha=excluded.sha,raw=excluded.raw",
        params![day, Utc::now().to_rfc3339(), digest, bytes],
    )?;
    Ok(())
}

pub fn preserve_interrupted(c: &Connection, day: &str) -> Result<()> {
    let (_, _, fixture) = bound(c, day)?.context("缺原名单计划")?;
    let (pending, stop): (bool, String) = c.query_row(
        "SELECT pending,stop FROM morning_x_plan WHERE day=?1",
        [day],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let all = views(c, day)?;
    if !all.is_empty() {
        let mut data = x_source::archive(day, &all, "process_interrupted", false)?;
        data["fixture"] = json!(fixture);
        data["scope"] = json!(SCOPE);
        data["pending_action"] = json!(pending);
        let bytes = serde_json::to_vec_pretty(&data)?;
        deliver(c, day, &format!("{:x}", Sha256::digest(&bytes)), &bytes)?;
    }
    if pending || !matches!(stop.as_str(), "" | "slice_budget" | "browser_busy") {
        c.execute(
            "UPDATE morning_x_plan SET stop='process_interrupted' WHERE day=?1",
            [day],
        )?;
    }
    Ok(())
}

pub fn materials(c: &Connection, day: &str) -> Result<Option<Value>> {
    Ok(c.query_row("SELECT observed,d.sha,length(d.raw),p.fixture FROM morning_x_delivery d JOIN morning_x_plan p USING(day) WHERE day=?1",
        [day],|r|Ok(json!({"id":VIEW,"source":"X · AI 前沿","url":x_source::URL,"received_at":r.get::<_,String>(0)?,
        "sha256":r.get::<_,String>(1)?,"bytes":r.get::<_,usize>(2)?,"fixture":r.get::<_,bool>(3)?,
        "kind":"x-list","status":"原件待核"}))).optional()?)
}

pub fn raw(c: &Connection, day: &str, id: &str) -> ApiResult<Option<Vec<u8>>> {
    if id != VIEW {
        return Ok(None);
    }
    let row = c
        .query_row(
            "SELECT sha,raw FROM morning_x_delivery WHERE day=?1",
            [day],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .optional()
        .map_err(anyhow::Error::from)?;
    match row {
        Some((digest, raw)) if format!("{:x}", Sha256::digest(&raw)) == digest => Ok(Some(raw)),
        Some(_) => Err(crate::invalid(
            axum::http::StatusCode::CONFLICT,
            "名单原件摘要不匹配",
        )),
        None => Ok(None),
    }
}
