use crate::{public_read, window, x_source};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

#[path = "round_native.rs"]
pub(crate) mod native;

#[path = "x_list_handoff.rs"]
pub(crate) mod x_lists;

struct Source(&'static str, &'static str, &'static str);
pub(crate) fn manual_browser_sources(lane:&str)->Vec<(&'static str,&'static str)>{
    if lane!="x-intake"{return vec![];}
    QUEUE.iter().filter(|s|s.1=="x").map(|s|(s.0,s.2)).collect()
}
const QUEUE: &[Source] = &[
    Source(
        "2082851520417255750",
        "x",
        "https://x.com/i/lists/0",
    ),
    Source(
        "2082167563086151821",
        "x",
        "https://x.com/i/lists/0",
    ),
    Source(
        "2083262800521224237",
        "x",
        "https://x.com/i/lists/0",
    ),
    Source(
        "2082177169078251627",
        "x",
        "https://x.com/i/lists/0",
    ),
    Source(
        "2082167416352579643",
        "x",
        "https://x.com/i/lists/0",
    ),
    Source(
        "2102660574173606223",
        "x",
        "https://x.com/i/lists/0",
    ),
    Source("linux-do-welfare", "forum", "https://linux.do/c/welfare/36"),
    Source("v2ex-deals", "forum", "https://www.v2ex.com/go/deals"),
    Source(
        "v2ex-coupon-hunting",
        "forum",
        "https://www.v2ex.com/go/coupon-hunting",
    ),
    Source("v2ex-gemini", "forum", "https://www.v2ex.com/go/gemini"),
    Source("v2ex-create", "forum", "https://www.v2ex.com/go/create"),
    Source("W1", "official", ""),
    Source(
        "LocalLLaMA",
        "reddit",
        "https://www.reddit.com/r/LocalLLaMA/new/",
    ),
    Source(
        "ClaudeAI",
        "reddit",
        "https://www.reddit.com/r/ClaudeAI/new/",
    ),
    Source("cursor", "reddit", "https://www.reddit.com/r/cursor/new/"),
    Source(
        "GoogleGeminiAI",
        "reddit",
        "https://www.reddit.com/r/GoogleGeminiAI/new/",
    ),
    Source("HN", "hn", "https://news.ycombinator.com/newest"),
    Source("routine-search", "routine", ""),
];

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS native_round_plans(
        day TEXT PRIMARY KEY,plan BLOB NOT NULL,digest TEXT NOT NULL,site TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS native_round_stages(
        day TEXT NOT NULL,ordinal INTEGER NOT NULL,source TEXT NOT NULL,state TEXT NOT NULL,body TEXT NOT NULL,
        PRIMARY KEY(day,source),UNIQUE(day,ordinal));
      CREATE TABLE IF NOT EXISTS native_round_materials(
        day TEXT NOT NULL,source TEXT NOT NULL,id TEXT NOT NULL,expected_url TEXT NOT NULL,mode TEXT NOT NULL,
        observed_at TEXT NOT NULL,body BLOB NOT NULL,PRIMARY KEY(day,id));
      CREATE TABLE IF NOT EXISTS native_round_source_grants(
        day TEXT NOT NULL,source TEXT NOT NULL,grant_sha TEXT NOT NULL,body TEXT NOT NULL,
        PRIMARY KEY(day,source));
      CREATE TABLE IF NOT EXISTS native_round_requests(
        day TEXT NOT NULL,source TEXT NOT NULL,url TEXT NOT NULL,state TEXT NOT NULL,at TEXT NOT NULL,raw TEXT,
        PRIMARY KEY(day,source,url));
      CREATE TABLE IF NOT EXISTS native_round_site_holds(
        origin TEXT PRIMARY KEY,at TEXT NOT NULL,body TEXT NOT NULL);")?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    date: String,
    mode: String,
    firefox: Option<PathBuf>,
    loopback: Option<String>,
    w1_plan: Option<PathBuf>,
    w1_sha256: Option<String>,
    #[serde(default)]
    holds: BTreeMap<String, String>,
}

pub(crate) struct Input {
    raw: Vec<u8>,
    digest: String,
}
fn digest(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn read(path: &Path, cap: u64) -> Result<Vec<u8>> {
    ensure!(
        path.metadata()?.is_file() && path.metadata()?.len() <= cap,
        "原件超过限制或不是文件"
    );
    Ok(fs::read(path)?)
}
fn value(raw: &[u8]) -> Result<Value> {
    Ok(serde_json::from_str(
        std::str::from_utf8(raw)?.trim_start_matches('\u{feff}'),
    )?)
}
fn parse(raw: &[u8], day: &str) -> Result<Plan> {
    let p: Plan = serde_json::from_str(std::str::from_utf8(raw)?.trim_start_matches('\u{feff}'))?;
    ensure!(p.date == day, "整班计划与业务日不匹配");
    ensure!(
        p.holds.iter().all(|(id, s)| QUEUE.iter().any(|r| r.0 == id)
            && !s.trim().is_empty()
            && s.len() < 500),
        "整班访问停点缺来源或证据"
    );
    match p.mode.as_str() {
        "archive" => ensure!(
            p.firefox.is_none()
                && p.loopback.is_none()
                && p.w1_plan.is_none()
                && p.w1_sha256.is_none()
                && p.holds.is_empty(),
            "归档回放不能附带浏览器和网络参数"
        ),
        "fixture" => {
            crate::firefox_observer::Config::new(
                p.firefox
                    .as_ref()
                    .and_then(|p| p.to_str())
                    .context("缺 Firefox")?,
                Some(p.loopback.as_deref().context("缺隔离回环来源")?),
                false,
            )?;
            let w1 = read(
                p.w1_plan.as_deref().context("缺静态来源测试计划")?,
                512 * 1024,
            )?;
            let (sha, _) = public_read::identity(&w1, true, day)?;
            ensure!(
                p.w1_sha256.as_deref() == Some(&sha),
                "静态子计划在登记后已变化"
            );
        }
        _ => bail!("正式线上权限尚未交接；整班入口当前只接受归档回放和隔离 Firefox"),
    }
    Ok(p)
}

pub(crate) fn is_round(v: &Value) -> bool {
    v == "first_pass_round"
}

pub(crate) fn input(path: &str, day: &str, db: &Path, site: &Path) -> Result<Input> {
    ensure!(
        !crate::daily_database(db),
        "现役晨班未交接；不能在日常库启动独立整班"
    );
    let raw = read(Path::new(path), 128 * 1024)?;
    let plan = parse(&raw, day)?;
    if plan.mode == "archive" {
        archive_root(site, day)?;
    }
    Ok(Input {
        digest: digest(&raw),
        raw,
    })
}

pub(crate) fn bind(c: &Connection, day: &str, site: &Path, input: &Input) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO native_round_plans VALUES(?1,?2,?3,?4)",
        params![
            day,
            input.raw,
            input.digest,
            site.to_str().context("无法编码项目路径")?
        ],
    )?;
    let expected: String = c.query_row(
        "SELECT digest FROM native_round_plans WHERE day=?1",
        [day],
        |r| r.get(0),
    )?;
    ensure!(expected == input.digest, "续跑只能沿用原整班计划");
    Ok(())
}

fn load(c: &Connection, day: &str) -> Result<(Plan, String, PathBuf)> {
    let (raw, sha, site): (Vec<u8>, String, String) = c.query_row(
        "SELECT plan,digest,site FROM native_round_plans WHERE day=?1",
        [day],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(digest(&raw) == sha, "整班计划指纹不一致");
    Ok((parse(&raw, day)?, sha, site.into()))
}

fn write_stage(
    c: &Connection,
    day: &str,
    idx: usize,
    s: &Source,
    state: &str,
    body: &Value,
) -> Result<()> {
    c.execute(
        "INSERT INTO native_round_stages VALUES (?1,?2,?3,?4,?5)
        ON CONFLICT(day,source) DO UPDATE SET state=excluded.state,body=excluded.body",
        params![day, idx, s.0, state, body.to_string()],
    )?;
    Ok(())
}

fn save(
    c: &Connection,
    day: &str,
    source: &Source,
    mode: &str,
    url: &str,
    raw: &[u8],
) -> Result<String> {
    let sha = digest(&[source.0.as_bytes(), b"\0", raw].concat());
    c.execute(
        "INSERT OR IGNORE INTO native_round_materials VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![day, source.0, sha, url, mode, Utc::now().to_rfc3339(), raw],
    )?;
    Ok(sha)
}

pub(crate) fn remaining(c: &Connection, day: &str) -> Result<bool> {
    let n: usize = c.query_row(
        "SELECT count(*) FROM native_round_stages WHERE day=?1 AND state<>'in_flight'",
        [day],
        |r| r.get(0),
    )?;
    Ok(n < QUEUE.len())
}

pub(crate) fn reconcile(c: &Connection, day: &str) -> Result<()> {
    c.execute(
        "UPDATE native_round_stages SET state='interrupted',body=json_set(body,
        '$.state','interrupted','$.reason','进程中断；上一次请求结果未知，不会自动重发')
        WHERE day=?1 AND state='in_flight'",
        [day],
    )?;
    Ok(())
}

fn archive_root(site: &Path, day: &str) -> Result<(PathBuf, PathBuf, Value)> {
    let ops = site.join("docs/operations").canonicalize()?;
    let run = ops.join("runs").join(day).canonicalize()?;
    ensure!(run.starts_with(ops.join("runs")), "回放目录越界");
    let summary = archived(&ops, &run.join("first-pass/morning/receipt.json"))?.1;
    ensure!(
        summary["date"] == day
            && summary["round"] == "morning"
            && summary["cutoff"] == format!("{day}T07:30:00+08:00"),
        "缺本业务日 07:30 的同轮原回执"
    );
    Ok((ops, run, summary))
}

fn archived(root: &Path, path: &Path) -> Result<(Vec<u8>, Value)> {
    let file = path.canonicalize()?;
    ensure!(
        file.starts_with(root) && file.extension().is_some_and(|s| s == "json"),
        "原件路径越界"
    );
    let data = read(&file, 16 * 1024 * 1024)?;
    let parsed = value(&data)?;
    Ok((data, parsed))
}
fn source_record<'a>(summary: &'a Value, source: &Source) -> Result<&'a Value> {
    let mut matches = summary["stages"]
        .as_array()
        .context("正式原件缺有序来源")?
        .iter()
        .filter(|row| row["id"] == source.0);
    let found = matches.next().context("正式原件缺来源")?;
    ensure!(matches.next().is_none(), "同轮归档发现重复来源");
    Ok(found)
}

fn inherited_x_hold(row: &Value, end: DateTime<chrono::FixedOffset>) -> Option<&Value> {
    let hold = &row["access_hold"];
    let observed = hold["observed_at"].as_str().and_then(stamp)?;
    let reason = hold["reason"].as_str().filter(|r| !r.trim().is_empty())?;
    let valid = row["status"] == "access_stop"
        && row["reason"] == reason
        && row["receipt"].is_null()
        && hold["source"] == "workbench_account_stop"
        && hold["account"] == "@example_workbench_account"
        && hold["id"].as_u64().is_some_and(|n| n > 0)
        && hold["source_task"].as_u64().is_some_and(|n| n > 0)
        && observed.with_timezone(end.offset()).date_naive() <= end.date_naive()
        && hold
            .get("not_before")
            .is_some_and(|value| value.is_null() || value.as_str().and_then(stamp).is_some());
    valid.then_some(hold)
}

fn routine_inherited_x_hold<'a>(
    row: &Value,
    summary: &'a Value,
    end: DateTime<chrono::FixedOffset>,
) -> Option<&'a Value> {
    if row["outcome"] != "access_stop" || !row["receipt"].is_null() {
        return None;
    }
    let checked = row["observed_at"].as_str().and_then(stamp)?;
    if checked < end || checked.with_timezone(end.offset()).date_naive() != end.date_naive() {
        return None;
    }
    let (id, _) = row["scope"]
        .as_str()?
        .strip_prefix("X account workbench hold #")?
        .strip_suffix("; no request")?
        .split_once(' ')?;
    let id = id.parse::<u64>().ok()?;
    let mut holds = QUEUE
        .iter()
        .filter(|item| item.1 == "x")
        .filter_map(|item| source_record(summary, item).ok())
        .filter_map(|row| inherited_x_hold(row, end))
        .filter(|hold| hold["id"] == id);
    let hold = holds.next()?;
    let observed = hold["observed_at"].as_str().and_then(stamp)?;
    (observed <= checked && holds.all(|other| other == hold)).then_some(hold)
}

fn archive_hold(
    c: &Connection,
    day: &str,
    src: &Source,
    file: &str,
    row: &Value,
    hold: &Value,
) -> Result<Value> {
    let witness = json!({"date":day,"round":"morning","source":src.0,"archive_file":file,
        "original_record":row,"access_hold":hold,"original_request_sent":false});
    let id = save(
        c,
        day,
        src,
        "archive",
        src.2,
        &serde_json::to_vec(&witness)?,
    )?;
    Ok(
        json!({"state":"archive_access_hold","raw":[id],"fixture":false,
        "stop":hold["reason"],"access_hold":hold,"new_request":false,"original_request_sent":false,
        "new_coverage_claim":false}),
    )
}

fn archive_stage(
    c: &Connection,
    day: &str,
    s: &Source,
    ops: &Path,
    run: &Path,
    summary: &Value,
) -> Result<Value> {
    let (start, end) = x_source::bounds(day)?;
    let mut refs = Vec::new();
    if s.1 == "x" {
        let row = source_record(summary, s)?;
        if let Some(hold) = inherited_x_hold(row, end) {
            return archive_hold(c, day, s, "first-pass/morning/receipt.json", row, hold);
        }
        let path = Path::new(row["receipt"].as_str().context("缺名单原件")?).canonicalize()?;
        ensure!(
            path.starts_with(ops.join("sources/x/raw"))
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with(&format!("{day}-list-{}-morning-", s.0))),
            "名单回执与来源不一致"
        );
        let (bytes, raw) = archived(ops, &path)?;
        let (ids, complete) = window::inspect_x(&raw, day, &format!("{day}T07:30:00+08:00"), s.0)
            .context("名单原件不能证明同日窗和身份")?;
        refs.push(save(c, day, s, "archive", s.2, &bytes)?);
        return Ok(
            json!({"state":if complete{"archive_window_verified"}else{"archive_partial"},
            "raw":refs,"window_ids":ids,"window_count":ids.len(),"stop":raw["boundary"]["stop_reason"],
            "historical_gaps":row["historical_gaps"]}),
        );
    }
    if s.1 == "forum" {
        let row = source_record(summary, s)?;
        ensure!(row["url"] == s.2, "论坛归档节点与正式来源不符");
        if row["status"] == "access_stop" {
            let stop = archived(ops, Path::new(row["receipt"].as_str().context("缺原停点")?))?;
            ensure!(stop.1["denial"].is_object(), "缺有效平台停点原件");
            refs.push(save(c, day, s, "archive", s.2, &stop.0)?);
            return Ok(
                json!({"state":"archive_access_hold","raw":refs,"new_request":false,"fixture":false}),
            );
        }
        let folder = run.join("first-pass/morning").join(s.0).canonicalize()?;
        let mut entries = fs::read_dir(&folder)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("forum-page-")
                && name.ends_with(".json")
                && e.file_type()?.is_file()
            {
                let (bytes, raw) = archived(&folder, &e.path())?;
                if raw["first_pass_window"]["start"].as_str().and_then(stamp) == Some(start)
                    && raw["first_pass_window"]["end"].as_str().and_then(stamp) == Some(end)
                {
                    refs.push(save(c, day, s, "archive", s.2, &bytes)?);
                }
            }
        }
        if let Some(p) = row["coverage_receipt"].as_str().filter(|p| !p.is_empty()) {
            let path = Path::new(p);
            if let Ok((bytes, data)) = archived(
                &folder,
                &if path.is_absolute() {
                    path.to_owned()
                } else {
                    run.join(path)
                },
            ) {
                if data["url"] == s.2 && data["window"]["end"].as_str().and_then(stamp) == Some(end)
                {
                    refs.push(save(c, day, s, "archive", s.2, &bytes)?);
                }
            }
        }
        return Ok(
            json!({"state":if refs.is_empty(){"archive_missing"}else{"archive_forum_evidence"},
            "raw":refs,"prior_verdict":row["status"],"prior_detail":row["reason"],
            "new_coverage_claim":false}),
        );
    }
    if s.1 == "official" {
        let dir = ops
            .join("sources/official/raw")
            .join(format!("{day}-morning"))
            .canonicalize()?;
        let (_bytes, index) = archived(&dir, &dir.join("index.json"))?;
        let as_of = index["as_of_beijing"]
            .as_str()
            .and_then(stamp)
            .context("官方归档缺时窗")?;
        ensure!(
            as_of >= end && as_of.date_naive() == end.date_naive(),
            "官方归档不属于同日晨班"
        );
        let mut dispositions = Vec::new();
        let mut seen = BTreeSet::new();
        let mut requests: BTreeMap<PathBuf, String> = BTreeMap::new();
        let mut referenced = BTreeSet::new();
        for row in index["by_source"].as_array().context("缺官方逐源归档")? {
            let id = row["id"].as_str().context("缺官方来源 ID")?;
            ensure!(seen.insert(id), "官方来源 ID 重复");
            let selection = &row["selection"];
            let observation = &row["observation"];
            let mut raw_id = None;
            if let Some(file) = observation["file"]
                .as_str()
                .or_else(|| row["evidence"].as_str())
            {
                let name = Path::new(file)
                    .file_name()
                    .and_then(|f| f.to_str())
                    .unwrap_or("");
                if name.starts_with("morning-") && name.ends_with(".json") {
                    let path = dir.join(name);
                    referenced.insert(path.clone());
                    if !requests.contains_key(&path) {
                        if let Ok((data, parsed)) = archived(&dir, &path) {
                            if parsed["url"] == row["url"] || parsed["requested_url"] == row["url"]
                            {
                                let key = save(
                                    c,
                                    day,
                                    s,
                                    "archive",
                                    row["url"].as_str().unwrap_or(""),
                                    &data,
                                )?;
                                requests.insert(path.clone(), key);
                            }
                        }
                    }
                    raw_id = requests.get(&path).cloned();
                }
            }
            dispositions.push(json!({"id":id,"url":row["url"],"selection":selection,
                "original_reported_outcome":observation["outcome"],"raw":raw_id,"observed_at":observation["observed_at"]}));
        }
        let missing = referenced.len().saturating_sub(requests.len());
        refs.extend(requests.into_values());
        return Ok(
            json!({"state":"archive_official_evidence","raw":refs,"dispositions":dispositions,
            "distinct_saved_urls":refs.len(),"referenced_raw_files":referenced.len(),"raw_files_missing_or_unconfirmed":missing,
            "counts_from_original":index["counts"],"new_coverage_claim":false}),
        );
    }
    if s.1 == "reddit" {
        let (_, data) = archived(run, &run.join("reddit-morning.json"))?;
        let rows = data.as_array().context("Reddit 归档不是逐社区记录")?;
        let matching: Vec<_> = rows
            .iter()
            .filter(|r| r["community"] == s.0 && r["url"] == s.2)
            .collect();
        let [row] = matching.as_slice() else {
            bail!("缺同轮唯一 Reddit 社区回执");
        };
        ensure!(
            row["observed_at"]
                .as_str()
                .and_then(stamp)
                .is_some_and(|t| t >= end && t.date_naive() == end.date_naive()),
            "Reddit 原件不属于同日晨班"
        );
        refs.push(save(c, day, s, "archive", s.2, &serde_json::to_vec(row)?)?);
        let mut linked = BTreeSet::new();
        for post in row["posts"].as_array().into_iter().flatten() {
            if let Some(post) = post["permalink"].as_str() {
                linked.insert(post.to_string());
            }
        }
        let mut details = 0;
        if let Ok((_, raw)) = archived(run, &run.join("reddit-morning-details.json")) {
            let prefix = format!("https://www.reddit.com/r/{}/comments/", s.0);
            let mut seen = BTreeSet::new();
            for r in raw.as_array().into_iter().flatten() {
                let url = r["url"].as_str().filter(|url| url.starts_with(&prefix));
                if r["community"] == s.0
                    && r["url"] == r["final_url"]
                    && r["observed_at"]
                        .as_str()
                        .and_then(stamp)
                        .is_some_and(|t| t >= end && t.date_naive() == end.date_naive())
                {
                    if let Some(url) = url.filter(|url| seen.insert(*url)) {
                        refs.push(save(c, day, s, "archive", url, &serde_json::to_vec(r)?)?);
                        details += 1;
                    }
                }
            }
        }
        return Ok(
            json!({"state":"archive_reddit_discovery","raw":refs,"posts":linked.len(),"outcome":row["outcome"],"detail_records":details,
            "detail_scope":"no thread completeness inferred"}),
        );
    }
    let (_, index) = archived(run, &run.join("first-pass/morning/w2-checks.json"))?;
    let row = &index[s.0];
    if s.0 == "routine-search" {
        if let Some(hold) = routine_inherited_x_hold(row, summary, end) {
            return archive_hold(c, day, s, "first-pass/morning/w2-checks.json", row, hold);
        }
    }
    ensure!(
        row["observed_at"]
            .as_str()
            .and_then(stamp)
            .is_some_and(|t| t >= end),
        "常规检查缺同轮时间"
    );
    let evidence = run.join(row["receipt"].as_str().context("常规检查没有原件")?);
    let (bytes, _) = archived(run, &evidence)?;
    refs.push(save(c, day, s, "archive", s.2, &bytes)?);
    Ok(
        json!({"state":"archive_routine_evidence","raw":refs,"outcome":row["outcome"],"original_scope":row["scope"]}),
    )
}
fn stamp(s: &str) -> Option<DateTime<chrono::FixedOffset>> {
    DateTime::parse_from_rfc3339(s).ok()
}

struct Fixture {
    origin: String,
    config: crate::firefox_observer::Config,
    db: PathBuf,
    tabs: BTreeMap<&'static str, crate::firefox_observer::IntakeTab>,
}
impl Fixture {
    fn new(p: &Plan, db: &Path, _day: &str) -> Result<Self> {
        let origin = p.loopback.as_ref().context("缺回环地址")?.clone();
        let exe = p
            .firefox
            .as_ref()
            .and_then(|e| e.to_str())
            .context("缺 Firefox 路径")?;
        let config = crate::firefox_observer::Config::new(exe, Some(&origin), false)?;
        Ok(Self {
            origin,
            config,
            db: db.to_owned(),
            tabs: BTreeMap::new(),
        })
    }

    fn stage(&mut self, c: &mut Connection, day: &str, s: &Source, p: &Plan) -> Result<Value> {
        if let Some(reason) = p.holds.get(s.0) {
            return Ok(
                json!({"state":"fixture_protected_hold","reason":reason,"new_request":false}),
            );
        }
        if s.1 == "official" {
            let plan = p.w1_plan.as_deref().context("缺 W1 子计划")?;
            let (hash, _) = public_read::identity(&read(plan, 512 * 1024)?, true, day)?;
            ensure!(p.w1_sha256.as_deref() == Some(&hash), "W1 计划指纹已变化");
            let base = self
                .db
                .parent()
                .context("缺隔离数据库目录")?
                .join(format!("round-{day}-w1"));
            fs::create_dir_all(&base)?;
            let capture = base.join("public.sqlite3");
            let args = vec![
                "public-read".into(),
                "run".into(),
                "--fixture".into(),
                "--plan".into(),
                plan.to_str().context("W1 子计划路径无效")?.into(),
                "--db".into(),
                capture.to_str().context("W1 原件地址无效")?.into(),
            ];
            let mut raw = Vec::new();
            let receipt = public_read::run_with(&args, |m| {
                let data =
                    public_read::raw_material(&capture, &m.id)?.context("静态原件没有落盘")?;
                raw.push(save(c, day, s, "fixture", &m.url, &data)?);
                Ok(())
            })?;
            return Ok(
                json!({"state":"fixture_official_slice","raw":raw,"dispositions":receipt["records"],"planned":receipt["planned"]}),
            );
        }
        let lane = match s.1 {
            "x" | "routine" => "x-intake",
            "forum" => "forum",
            _ => "reddit",
        };
        if !self.tabs.contains_key(lane) {
            let profile: String = c
                .query_row(
                    "SELECT profile FROM firefox_profiles WHERE lane=?1",
                    [lane],
                    |r| r.get(0),
                )
                .with_context(|| format!("缺 {lane} 的独立 Firefox 配置"))?;
            let tab = crate::firefox_observer::IntakeTab::fixture(
                self.config.clone(),
                profile.into(),
                &self.db,
            )?;
            self.tabs.insert(lane, tab);
        }
        let tab = self.tabs.get_mut(lane).unwrap();
        let url = format!("{}/round/{}", self.origin, s.0);
        if let Some(stop) = tab.status() {
            return Ok(json!({"state":"fixture_protected_hold","stop":stop,"new_request":false}));
        }
        tab.open(&url)?;
        if let Some(stop) = tab.status() {
            return Ok(json!({"state":"fixture_access_stop","stop":stop,"new_request":true}));
        }
        if s.1 == "x" {
            return fixture_x(c, day, s, tab, &url);
        }
        if s.1 == "forum" {
            return fixture_forum(c, day, s, tab, &url, &self.origin);
        }
        let raw = read_page(
            tab,
            &url,
            if s.1 == "reddit" { "reddit" } else { "routine" },
        )?;
        let mut refs = vec![save(
            c,
            day,
            s,
            "fixture",
            &url,
            &serde_json::to_vec(&raw)?,
        )?];
        if raw["stop"].is_string() {
            return Ok(json!({"state":"fixture_access_stop","stop":raw["stop"],"raw":refs}));
        }
        if s.1 == "reddit" {
            let mut attempted = BTreeSet::new();
            let mut usable = 0;
            for item in raw["posts"].as_array().into_iter().flatten() {
                let Some(link) = item["url"]
                    .as_str()
                    .filter(|r| valid_fixture_topic(r, &self.origin, "reddit"))
                else {
                    continue;
                };
                if !attempted.insert(link) {
                    continue;
                }
                thread::sleep(Duration::from_millis(200));
                tab.open(link)?;
                let page = read_page(tab, link, "reddit_topic")?;
                refs.push(save(
                    c,
                    day,
                    s,
                    "fixture",
                    link,
                    &serde_json::to_vec(&page)?,
                )?);
                if page["stop"].is_string() {
                    return Ok(
                        json!({"state":"fixture_access_stop","stop":page["stop"],"raw":refs}),
                    );
                }
                if page["body"].as_str().is_some_and(|b| !b.trim().is_empty()) {
                    usable += 1;
                }
            }
            return Ok(
                json!({"state":"fixture_discovery_sample","raw":refs,"posts":raw["posts"].as_array().map_or(0,Vec::len),
                "usable_details":usable,"coverage":false}),
            );
        }
        Ok(
            json!({"state":if raw["text"].as_str().is_some_and(|v|!v.trim().is_empty()){"fixture_discovery_sample"}else{"partial"},
            "raw":refs,"coverage":false}),
        )
    }
}

type Tab = crate::firefox_observer::IntakeTab;
fn read_page(tab: &mut Tab, url: &str, kind: &str) -> Result<Value> {
    if let Some(stop) = tab.status() {
        return Ok(stop);
    }
    let expression = format!(
        "({})({})",
        include_str!("intake_view.js").trim(),
        serde_json::to_string(kind)?
    );
    let raw = tab.snapshot(url, &expression)?;
    Ok(tab.status().unwrap_or(raw))
}

fn fixture_x(c: &Connection, day: &str, s: &Source, tab: &mut Tab, url: &str) -> Result<Value> {
    let mut refs = Vec::new();
    let mut accepted = Vec::new();
    let mut coverage = x_source::Coverage::new(day)?;
    let start = Instant::now();
    let mut no_movement = 0;
    let mut stop = "observer_window_ending".to_string();
    let mut can_prove = true;
    while start.elapsed() < Duration::from_secs(25) {
        let view = tab.snapshot(url, include_str!("x_view.js").trim())?;
        let previous: Option<&Value> = accepted.last();
        let state = tab.status();
        refs.push(save(
            c,
            day,
            s,
            "fixture",
            url,
            &serde_json::to_vec(&view)?,
        )?);
        if let Some(reason) = state
            .as_ref()
            .and_then(|p| p["stop"].as_str())
            .or_else(|| x_source::visible_stop(&view))
        {
            stop = reason.to_owned();
            can_prove = false;
            break;
        }
        if x_source::validate(&view, url).is_err() || x_source::has_bad_rows(&view) {
            stop = "view_unconfirmed".into();
            can_prove = false;
            break;
        }
        if previous.is_none() && x_source::y(&view) > 2.
            || previous.is_some_and(|p| !x_source::continuous(p, &view))
        {
            stop = "timeline_gap".into();
            can_prove = false;
            break;
        }
        if previous.is_some_and(|p| (x_source::y(p) - x_source::y(&view)).abs() <= 0.5) {
            no_movement += 1;
        } else {
            no_movement = 0;
        }
        coverage.observe(accepted.len(), &view);
        accepted.push(view);
        if coverage.complete() {
            stop = "boundary_reached".into();
            break;
        }
        if coverage.gap {
            stop = "timeline_gap".into();
            can_prove = false;
            break;
        }
        if no_movement >= 3 {
            stop = "scroll_stalled".into();
            break;
        }
        // Each step must begin in the same document and at the last measured position.
        let v = accepted.last().unwrap();
        let parameters = json!({"url":url,"epoch":v["epoch"],"y":v["y"]});
        let moved = tab.snapshot(
            url,
            &format!(
                r#"(() => {{
          const e={parameters};
          if (location.href!==e.url||performance.timeOrigin!==e.epoch||Math.abs(scrollY-e.y)>1||
             document.visibilityState!=='visible') return false;
          scrollBy({{top:Math.min(480,Math.floor(innerHeight*.48)),behavior:'instant'}});
          return true;
        }})()"#
            ),
        )?;
        if moved != true {
            stop = "scroll_checkpoint_changed".into();
            can_prove = false;
            break;
        }
        thread::sleep(Duration::from_millis(230));
    }
    let archive = x_source::archive_list(day, s.2, &accepted, &stop, can_prove)?;
    let (begin, end) = x_source::bounds(day)?;
    let ids: BTreeSet<_> = archive["posts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["posted_at_raw"]
                .as_str()
                .and_then(stamp)
                .is_some_and(|t| t > begin && t <= end)
        })
        .filter_map(x_source::post)
        .collect();
    Ok(
        json!({"state":if archive["boundary"]["complete"]==true{"fixture_window_verified"}else{"fixture_window_partial"},
        "raw":refs,"window_ids":ids,"window_count":ids.len(),"stop":stop,"boundary":archive["boundary"]}),
    )
}

fn valid_fixture_topic(link: &str, origin: &str, kind: &str) -> bool {
    link.strip_prefix(origin).is_some_and(|path| {
        let prefix = if kind == "reddit" {
            "/round/reddit-topic/"
        } else {
            "/round/forum-topic/"
        };
        path.strip_prefix(prefix).is_some_and(|id| {
            !id.is_empty()
                && id.len() <= 30
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    })
}

fn fixture_forum(
    c: &Connection,
    day: &str,
    s: &Source,
    tab: &mut Tab,
    head: &str,
    origin: &str,
) -> Result<Value> {
    let (lower, upper) = x_source::bounds(day)?;
    let mut refs = Vec::new();
    let mut page_url = head.to_owned();
    let mut signatures = BTreeSet::new();
    let mut in_window = BTreeMap::new();
    let mut pages = 0;
    let mut tail = false;
    let mut uncertain = false;
    let mut reason = "listing_budget";
    for index in 1..=6 {
        let page = read_page(tab, &page_url, "forum")?;
        refs.push(save(
            c,
            day,
            s,
            "fixture",
            &page_url,
            &serde_json::to_vec(&page)?,
        )?);
        if page["stop"].is_string() {
            return Ok(json!({"state":"fixture_access_stop","stop":page["stop"],"raw":refs}));
        }
        let Some(rows) = page["items"].as_array().filter(|rows| !rows.is_empty()) else {
            reason = "listing_unconfirmed";
            break;
        };
        if index > 1 && page["page"] != index.to_string() {
            reason = "page_marker_mismatch";
            break;
        }
        let signature: BTreeSet<_> = rows
            .iter()
            .filter_map(|r| r["url"].as_str().map(str::to_owned))
            .collect();
        if signature.is_empty() || !signatures.insert(signature) {
            reason = "repeated_listing";
            break;
        }
        pages += 1;
        for row in rows {
            let Some(link) = row["url"]
                .as_str()
                .filter(|r| valid_fixture_topic(r, origin, "forum"))
            else {
                uncertain = true;
                continue;
            };
            match row["active_at"].as_str().and_then(stamp) {
                Some(t) if t > lower && t <= upper => {
                    in_window.insert(link.to_owned(), row.clone());
                }
                Some(_) => {}
                None => {
                    uncertain = true;
                }
            }
        }
        let next = page["next"].as_str();
        if next.is_none() {
            tail = page["tail"] == true;
            reason = if tail {
                "listing_end"
            } else {
                "listing_tail_unconfirmed"
            };
            break;
        }
        let next = next.unwrap();
        if !next
            .strip_prefix(head)
            .and_then(|p| p.strip_prefix("?p="))
            .is_some_and(|n| n.parse::<usize>().ok() == Some(index + 1))
        {
            reason = "invalid_next_link";
            break;
        }
        if index == 6 {
            break;
        }
        thread::sleep(Duration::from_millis(200));
        tab.open(next)?;
        page_url = next.into();
    }
    let mut pages_with_content = 0;
    let mut missing = 0;
    for (link, listing) in in_window.iter().take(12) {
        thread::sleep(Duration::from_millis(200));
        tab.open(link)?;
        let raw = read_page(tab, link, "topic")?;
        refs.push(save(
            c,
            day,
            s,
            "fixture",
            link,
            &serde_json::to_vec(&raw)?,
        )?);
        if raw["stop"].is_string() {
            return Ok(json!({"state":"fixture_access_stop","stop":raw["stop"],"raw":refs}));
        }
        let reported = listing["reported_replies"]
            .as_str()
            .and_then(|s| s.trim().parse::<usize>().ok());
        let visible = raw["replies"].as_array().map_or(0, Vec::len);
        if raw["body"].as_str().is_some_and(|s| !s.trim().is_empty())
            && reported != None
            && (reported == Some(0) || visible > 0)
        {
            pages_with_content += 1;
        } else {
            missing += 1;
        }
    }
    let verified = tail && !uncertain && missing == 0 && pages_with_content == in_window.len();
    Ok(
        json!({"state":if verified{"fixture_forum_boundary"}else{"fixture_forum_partial"},
        "raw":refs,"listing_pages":pages,"in_window_topics":in_window.len(),"topic_bodies":pages_with_content,
        "pending_topics":in_window.len()-pages_with_content,"stop":reason,"missing_timestamp_or_id":uncertain}),
    )
}

pub(crate) fn view(c: &Connection, day: &str) -> Result<Value> {
    let mut q = c.prepare(
        "SELECT ordinal,source,state,body FROM native_round_stages WHERE day=?1 ORDER BY ordinal",
    )?;
    let records = q
        .query_map([day], |r| {
            Ok((
                r.get::<_, usize>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stages = Vec::new();
    let mut union = BTreeSet::new();
    let mut x_proven = 0;
    for (i, s) in QUEUE.iter().enumerate() {
        let mut body = records
            .iter()
            .find(|r| r.0 == i)
            .map(|r| value(r.3.as_bytes()))
            .transpose()?
            .unwrap_or(json!({"state":"not_run"}));
        if s.1 == "x" {
            for id in body["window_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                union.insert(id.to_owned());
            }
            if matches!(
                body["state"].as_str(),
                Some("archive_window_verified" | "fixture_window_verified")
            ) {
                x_proven += 1;
            }
            if let Some(o) = body.as_object_mut() {
                o.remove("window_ids");
            }
        }
        body["source"] = s.0.into();
        body["kind"] = s.1.into();
        body["expected_url"] = s.2.into();
        stages.push(body);
    }
    Ok(
        json!({"date":day,"stages":stages,"x_window_unique":union.len(),"x_proven_lists":x_proven,
        "settled":records.iter().filter(|r|!matches!(r.2.as_str(),"in_flight"|"receiving")).count(),"required":QUEUE.len(),
        "x_native_inputs":native::x_inputs(),
        "native_production_complete":false,"selection_allowed":false}),
    )
}

pub(crate) fn materials(c: &Connection, day: &str) -> Result<Vec<Value>> {
    let mut q = c.prepare(
        "SELECT id,source,expected_url,mode,observed_at,length(body) FROM native_round_materials
        WHERE day=?1 ORDER BY observed_at,id",
    )?;
    let rows=q.query_map([day],|r|Ok(json!({"id":r.get::<_,String>(0)?,"source":r.get::<_,String>(1)?,
        "url":r.get::<_,String>(2)?,"mode":r.get::<_,String>(3)?,"received_at":r.get::<_,String>(4)?,
        "bytes":r.get::<_,usize>(5)?,"fixture":r.get::<_,String>(3)?=="fixture",
        "kind":match r.get::<_,String>(3)?.as_str() {"native"|"native_local_evidence"=>"morning-source",_=>"round"},
        "receipt":format!("/api/days/{day}/native-material/{}",r.get::<_,String>(0)?),
        "status":match r.get::<_,String>(3)?.as_str(){
            "archive"=>"旧班原件回放","native"=>"实际采集原件待核",
            "native_local_evidence"=>"原岗已获准原件待核",_=>"隔离读取原件"}})))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
pub(crate) fn raw(c: &Connection, day: &str, id: &str) -> Result<Option<Vec<u8>>> {
    Ok(c.query_row(
        "SELECT body FROM native_round_materials WHERE day=?1 AND id=?2",
        params![day, id],
        |r| r.get(0),
    )
    .optional()?)
}

pub(crate) fn verify(c: &Connection, day: &str, attempt: i64, path: &Path) -> bool {
    let saved = read(path, 16 * 1024 * 1024)
        .and_then(|bytes| value(&bytes))
        .ok();
    saved.is_some_and(|r| {
        r["date"] == day
            && r["attempt"] == attempt
            && r["result"] == "partial"
            && c.query_row(
                "SELECT digest FROM native_round_plans WHERE day=?1",
                [day],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .is_some_and(|sha| r["plan_sha256"] == sha)
    })
}

pub(crate) fn execute(db: &Path, args: &[String], day: &str) -> Result<Value> {
    ensure!(!crate::daily_database(db), "未交接的正式晨班不能启动");
    let mut c = crate::connection(db)?;
    let own = crate::jobs::view(&c, day)?;
    let attempt = own["attempt"].as_i64().context("缺原整班尝试")?;
    ensure!(
        is_round(&own["mode"])
            && own["state"] == "running"
            && crate::opt(args, "--ticket") == Some(format!("{day}:{attempt}").as_str()),
        "未取得原整班执行权"
    );
    let (plan, sha, site) = load(&c, day)?;
    let archive = if plan.mode == "archive" {
        Some(archive_root(&site, day)?)
    } else {
        None
    };
    let mut fixture = if plan.mode == "fixture" {
        Some(Fixture::new(&plan, db, day)?)
    } else {
        None
    };
    let limit = crate::opt(args, "--round-limit")
        .map(str::parse::<usize>)
        .transpose()?
        .unwrap_or(QUEUE.len());
    let mut attempted = 0;
    for (idx, s) in QUEUE.iter().enumerate() {
        let state: Option<String> = c
            .query_row(
                "SELECT state FROM native_round_stages WHERE day=?1 AND source=?2",
                params![day, s.0],
                |r| r.get(0),
            )
            .optional()?;
        if state.is_some() {
            continue;
        }
        if attempted >= limit {
            break;
        }
        attempted += 1;
        let inflight =
            json!({"state":"in_flight","started_at":Utc::now().to_rfc3339(),"attempt":attempt});
        write_stage(&c, day, idx, s, "in_flight", &inflight)?;
        let result = if let Some((ops, run, summary)) = archive.as_ref() {
            archive_stage(&c, day, s, ops, run, summary)
        } else {
            fixture
                .as_mut()
                .context("缺本机 Firefox 执行器")?
                .stage(&mut c, day, s, &plan)
        };
        let mut body =
            result.unwrap_or_else(|error| json!({"state":"partial","reason":format!("{error:#}")}));
        body["attempt"] = attempt.into();
        body["finished_at"] = Utc::now().to_rfc3339().into();
        let state = body["state"].as_str().context("缺来源完成状态")?;
        write_stage(&c, day, idx, s, state, &body)?;
    }
    let mut report = view(&c, day)?;
    report["attempt"] = attempt.into();
    report["plan_sha256"] = sha.into();
    report["result"] = "partial".into();
    report["mode"] = plan.mode.into();
    let path = Path::new(own["evidence"].as_str().context("缺整班回执地址")?);
    let mut receipt = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    receipt.write_all(&serde_json::to_vec_pretty(&report)?)?;
    receipt.sync_all()?;
    Ok(report)
}
