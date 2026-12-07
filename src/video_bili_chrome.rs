use super::{
    local, published_bili_receipt, resolve_bili_target, scheduled_slot, stamp, write_bili_capture,
    AutoTarget, BiliProbe, BILI_ACCOUNT,
};
use crate::{ApiResult, App};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};

const LANE: &str = "bilibili-metrics";
const SITE: &str = "bilibili-creator";
const PURPOSE: &str = "bilibili_creator_capture";
const LIST: &str = "https://member.bilibili.com/platform/upload-manager/article";
const CREATOR_ORIGIN: &str = "https://member.bilibili.com/platform/";

#[derive(Serialize, Deserialize)]
pub(crate) enum SavedCapture {
    Result(Option<Value>),
    Error(String),
}
impl SavedCapture {
    pub(crate) fn freeze(outcome: Result<Option<Value>>) -> Self {
        match outcome {
            Ok(value) => Self::Result(value),
            Err(e) => Self::Error(e.to_string()),
        }
    }
    pub(crate) fn into_result(self) -> Result<Option<Value>> {
        match self {
            Self::Result(value) => Ok(value),
            Self::Error(message) => Err(anyhow::anyhow!(message)),
        }
    }
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Siblings {
    pub x: SavedCapture,
    pub youtube: SavedCapture,
    pub wechat: SavedCapture,
}

pub(crate) enum Start {
    ParkRequired,
    Waiting,
    Immediate(Option<Value>),
}
pub(crate) enum Parent {
    NotChrome,
    Waiting,
    Ready {
        bili: Value,
        siblings: Option<Siblings>,
    },
}

pub(super) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS video_bili_chrome_transport(
        task_run INTEGER PRIMARY KEY, day TEXT NOT NULL, slot TEXT NOT NULL, state TEXT NOT NULL,
        planned_at TEXT NOT NULL, closes_at TEXT NOT NULL, delivery TEXT NOT NULL, work_id TEXT NOT NULL,
        lease TEXT, claimed_at TEXT, work_list TEXT, siblings TEXT, disposition TEXT,
        UNIQUE(day,slot), FOREIGN KEY(day,slot) REFERENCES video_collection_jobs(day,slot));")?;
    Ok(())
}

// Global desktop defaults apply to opening links, not to scheduled collection.
// The shared clock must also explicitly enable this transport before calling prepare.
pub(crate) fn selected(c: &Connection) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM desktop_browser_preferences
        WHERE scope=?1 AND engine='chrome')",
        [LANE],
        |r| r.get(0),
    )?)
}

fn logical_slot(slot: &str) -> Result<&'static str> {
    match slot {
        "scheduled-bili-evening" => Ok("video_evening"),
        "scheduled-bili-late" => Ok("video_late"),
        _ => anyhow::bail!("未知 B 站定时班次"),
    }
}

fn parent_enabled(c: &Connection, job: &Job) -> Result<bool> {
    Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM task_runs r JOIN task_configs cfg ON cfg.task=r.task
        WHERE r.id=?1 AND r.task=?2 AND r.business_day=?3 AND r.due=?4 AND r.status='running'
        AND r.enabled=1 AND cfg.enabled=1 AND r.started IS NOT NULL
        AND EXISTS(SELECT 1 FROM video_collection_jobs j WHERE j.day=?3 AND j.slot=?5 AND j.state='running'))",
        params![job.task_run,logical_slot(&job.slot)?,job.day,job.planned_at,job.slot],|r|r.get(0))?)
}

pub(crate) fn prepare(
    app: &App,
    task_run: i64,
    day: &str,
    slot: &str,
    planned_at: &str,
    window_minutes: i64,
) -> Result<Start> {
    ensure!(app.daily && app.video_clock, "此实例未接管后台视频统计");
    let child = scheduled_slot(slot).context("未知 B 站定时班次")?;
    let now = Utc::now();
    let due = stamp(planned_at).context("缺原班时刻")?;
    let date = due.with_timezone(&local()).date_naive();
    ensure!(date.to_string() == day && due <= now, "只接到点的本业务日");
    let midnight = local()
        .from_local_datetime(
            &date
                .succ_opt()
                .context("业务日无次日")?
                .and_hms_opt(0, 0, 0)
                .unwrap(),
        )
        .single()
        .context("业务日时区不明确")?;
    ensure!((1..=60).contains(&window_minutes), "缺原班领取窗");
    let closes = (due + Duration::minutes(window_minutes)).min(midnight);
    let mut c = crate::connection(&app.db)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(selected(&tx)?, "B 站统计未明确选择 Chrome");
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_runs WHERE id=?1 AND task=?2
        AND business_day=?3 AND due=?4 AND status='running' AND enabled=1 AND started IS NOT NULL)",
        params![task_run, logical_slot(child)?, day, planned_at],
        |r| r.get(0),
    )?;
    ensure!(valid, "没有相同的原班领取");
    if let Some(other) = load(&tx, task_run)? {
        ensure!(
            other.day == day && other.slot == child && other.planned_at == planned_at,
            "班次绑定发生变化"
        );
        return Ok(if other.state == "terminal" {
            Start::Immediate(read_child(&tx, &other)?)
        } else {
            Start::Waiting
        });
    }
    if let Some(previous) = child_for(&tx, day, child)? {
        return Ok(Start::Immediate(Some(previous)));
    }
    let target = match resolve_bili_target(&tx, day, slot, planned_at)? {
        AutoTarget::Found(target) => target,
        AutoTarget::Missing => {
            tx.commit()?;
            return Ok(Start::Immediate(None));
        }
        AutoTarget::Unconfirmed { episode, reason } => {
            tx.commit()?;
            return Ok(Start::Immediate(Some(
                json!({"target_resolution":{"status":"target_unconfirmed",
                "episode":(!episode.is_empty()).then_some(episode),"reason":reason}}),
            )));
        }
    };
    let mut delivery =
        published_bili_receipt(&target.episode, Path::new(&target.file), &target.work_id)?;
    ensure!(
        delivery["receipt_sha256"] == target.sha256,
        "发布助手原件已变更，同班不采样"
    );
    ensure!(
        stamp(delivery["published_at"].as_str().unwrap_or("")).is_some_and(|when| when <= due),
        "作品不属于计划时刻前的已发原件"
    );
    delivery["target_selection"] = target.selection.into();
    let frozen = json!({"episode":target.episode,"work_id":target.work_id,
        "delivery_sha":delivery["receipt_sha256"],"account":target.account,"engine":"chrome"});
    tx.execute("INSERT INTO video_collection_jobs(day,slot,due,scheduled_for,source_day,site,state,started_at)
        VALUES(?1,?2,?3,?3,?4,?5,'running',?6)",
        params![day,child,planned_at,target.episode,SITE,now.to_rfc3339()])?;
    tx.execute(
        "INSERT INTO video_bili_probes VALUES(?1,?2,?3)",
        params![day, child, frozen.to_string()],
    )?;
    tx.execute("INSERT INTO video_bili_chrome_transport(task_run,day,slot,state,planned_at,closes_at,delivery,work_id)
        VALUES(?1,?2,?3,'staging',?4,?5,?6,?7)",
        params![task_run,day,child,planned_at,closes.to_rfc3339(),delivery.to_string(),target.work_id])?;
    tx.commit()?;
    Ok(Start::ParkRequired)
}

// Publish only after the original clock has saved the other three outcomes.
pub(crate) fn park(c: &Connection, task_run: i64, siblings: &Siblings) -> Result<()> {
    let saved = c.execute(
        "UPDATE video_bili_chrome_transport SET siblings=?2,state='queued'
        WHERE task_run=?1 AND state='staging' AND siblings IS NULL",
        params![task_run, serde_json::to_string(siblings)?],
    )?;
    ensure!(saved == 1, "原班未在准备状态，不能再次交给 Chrome");
    Ok(())
}
pub(crate) fn running_ids(c: &Connection) -> Result<Vec<i64>> {
    let mut query = c.prepare(
        "SELECT t.task_run FROM video_bili_chrome_transport t
        JOIN task_runs r ON r.id=t.task_run WHERE r.status='running' ORDER BY t.task_run",
    )?;
    let ids = query
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

struct Job {
    task_run: i64,
    day: String,
    slot: String,
    state: String,
    planned_at: String,
    closes_at: String,
    delivery: Value,
    work_id: String,
    lease: Option<String>,
    claimed_at: Option<String>,
    work_list: Option<String>,
    siblings: Option<String>,
}
fn load(c: &Connection, task_run: i64) -> Result<Option<Job>> {
    let row=c.query_row("SELECT day,slot,state,planned_at,closes_at,delivery,work_id,lease,claimed_at,work_list,siblings
        FROM video_bili_chrome_transport WHERE task_run=?1",[task_run],|r|Ok((
        r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,
        r.get::<_,String>(5)?,r.get::<_,String>(6)?,r.get::<_,Option<String>>(7)?,r.get::<_,Option<String>>(8)?,
        r.get::<_,Option<String>>(9)?,r.get::<_,Option<String>>(10)?))).optional()?;
    row.map(
        |(
            day,
            slot,
            state,
            planned_at,
            closes_at,
            raw,
            work_id,
            lease,
            claimed_at,
            work_list,
            siblings,
        )| {
            Ok(Job {
                task_run,
                day,
                slot,
                state,
                planned_at,
                closes_at,
                delivery: serde_json::from_str(&raw)?,
                work_id,
                lease,
                claimed_at,
                work_list,
                siblings,
            })
        },
    )
    .transpose()
}

fn child_for(c: &Connection, day: &str, slot: &str) -> Result<Option<Value>> {
    let row = c
        .query_row(
            "SELECT state,detail FROM video_collection_jobs WHERE day=?1 AND slot=?2",
            params![day, slot],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    row.map(|(state, raw)| {
        let detail: Option<Value> = raw.as_deref().map(serde_json::from_str).transpose()?;
        Ok(json!({"state":state,"deduplicated":true,"receipt":detail}))
    })
    .transpose()
}
fn read_child(c: &Connection, job: &Job) -> Result<Option<Value>> {
    child_for(c, &job.day, &job.slot)
}
fn in_window(job: &Job, now: DateTime<Utc>) -> bool {
    stamp(&job.planned_at)
        .zip(stamp(&job.closes_at))
        .is_some_and(|(due, close)| due <= now && now < close)
}
fn current_hold(c: &Connection) -> Result<Option<Value>> {
    crate::browser_work::held_for(c, BILI_ACCOUNT, LANE).map_err(|e| anyhow::anyhow!("{}", e.1))
}

fn packet(job: &Job, lease: &str) -> Value {
    json!({"purpose":PURPOSE,"task_run":job.task_run,"business_day":job.day,"slot":job.slot,
        "planned_at":job.planned_at,"deadline":job.closes_at,"lease":lease,"target":{
            "account":BILI_ACCOUNT,"work_id":job.work_id,"url":job.delivery["url"],"episode":job.delivery["episode"],
            "receipt_sha256":job.delivery["receipt_sha256"],"published_at":job.delivery["published_at"]}})
}

const STATES: &[&str] = &[
    "observed",
    "account_unconfirmed",
    "account_mismatch",
    "backend_route_unconfirmed",
    "page_unconfirmed",
    "work_unconfirmed",
    "metric_unconfirmed",
    "analysis_not_attempted",
    "analysis_entry_not_visible",
    "analysis_entry_unconfirmed",
    "analysis_metrics_unconfirmed",
    "analysis_work_unconfirmed",
    "observer_error",
    "work_list_evidence_unconfirmed",
    "analysis_evidence_unconfirmed",
    "capture_not_authorized",
    "chrome_tab_unavailable",
    "scheduled_target_unconfirmed",
    "login",
    "login_required",
    "forbidden",
    "rate_limit",
    "verification_required",
    "challenge",
    "access_stop",
];
const LABELS: &[&str] = &[
    "平均播放时长",
    "人均观看时长",
    "累计观看时长",
    "平均观看时长",
    "5秒完播率",
    "点赞率",
    "完播率",
    "点击率",
    "播放量",
    "观看次数",
    "展示量",
    "曝光量",
    "点赞数",
    "点赞量",
    "弹幕数",
    "弹幕量",
    "评论数",
    "评论量",
    "收藏数",
    "收藏量",
    "投币数",
    "投币量",
    "分享数",
    "分享量",
    "新增粉丝",
];
const UNITS: &[&str] = &["%", "秒", "分钟", "小时", "次", "个", "人"];

fn decimal(raw: &str) -> bool {
    let mut parts = raw.split('.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    raw.len() <= 32
        && parts.next().is_some_and(digits)
        && parts.next().is_none_or(digits)
        && parts.next().is_none()
}
fn normalized_stop(status: &str) -> Option<&'static str> {
    match status {
        "login" | "login_required" => Some("login"),
        "forbidden" => Some("forbidden"),
        "rate_limit" => Some("rate_limit"),
        "verification_required" | "challenge" => Some("challenge"),
        _ => None,
    }
}
fn parse_surface(job: &Job, input: &Value, analysis: bool, now: DateTime<Utc>) -> Result<Value> {
    let status = input["status"]
        .as_str()
        .filter(|s| STATES.contains(s))
        .context("未知 B 站观察状态")?;
    let mut result = json!({"status":status,"engine":"chrome"});
    if let Some(code) = input["http_status"]
        .as_u64()
        .filter(|n| matches!(n, 401 | 403 | 429))
    {
        result["http_status"] = code.into();
    }
    if status != "observed" {
        if let Some(reason) = input["reason"]
            .as_str()
            .filter(|s| STATES.contains(s) || *s == "navigation_identity_not_bound")
        {
            result["reason"] = reason.into();
        }
        let mut counts = serde_json::Map::new();
        for key in [
            "header_regions",
            "header_uid_candidates",
            "named_menu_controls",
            "self_space_links",
            "menu_uid_candidates",
            "visible_modal_count",
            "creator_avatar_controls",
            "avatar_space_candidates",
            "avatar_bound_popovers",
            "avatar_popover_self_links",
            "avatar_popover_space_value_candidates",
            "avatar_attribute_uid_candidates",
            "avatar_panel_uid_candidates",
            "runtime_uid_candidates",
        ] {
            if let Some(n) = input["diagnostic"][key].as_u64() {
                counts.insert(key.into(), n.into());
            }
        }
        if !counts.is_empty() {
            result["diagnostic"] = Value::Object(counts);
        }
        if let Some(lookup) = input["archive_lookup"]["status"].as_str().filter(|s| {
            matches!(
                *s,
                "archives_unconfirmed" | "work_verified_metric_missing" | "work_unconfirmed"
            )
        }) {
            result["archive_lookup"] = json!({"status":lookup,"verified_work_matches":
                input["archive_lookup"]["verified_work_matches"].as_u64()});
        }
        return Ok(result);
    }
    ensure!(
        input["uid"] == BILI_ACCOUNT && input["bvid"] == job.work_id,
        "统计账号或作品未核齐"
    );
    ensure!(
        input["identity_source"].as_str().is_some_and(|s| matches!(
            s,
            "creator_avatar_space_link"
                | "creator_avatar_popover_space_link"
                | "creator_avatar_popover_space_value"
                | "creator_avatar_uid_attribute"
                | "creator_avatar_panel_uid_attribute"
                | "creator_runtime_uid"
                | "current_account_menu_space_link"
        )),
        "缺当前账号身份来源"
    );
    let url = input["backend_url"].as_str().unwrap_or("");
    ensure!(
        if analysis {
            valid_analysis_url(url, &job.work_id)
        } else {
            url == LIST
        },
        "创作中心观察地址未绑定本作品"
    );
    let source = if analysis {
        "bilibili_creator_analysis"
    } else {
        "bilibili_creator_visible_work_row"
    };
    ensure!(input["source"] == source, "统计表面与原读取器不一致");
    let observed = input["observed_at"]
        .as_str()
        .and_then(stamp)
        .context("观察时间未核实")?;
    let claimed = job
        .claimed_at
        .as_deref()
        .and_then(stamp)
        .context("原租约没有领取时间")?;
    ensure!(
        observed >= claimed && observed <= now && in_window(job, observed.with_timezone(&Utc)),
        "观察不在原领取窗口内"
    );
    let fields = input["metrics"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= LABELS.len())
        .context("缺后台指标")?;
    let mut seen = std::collections::BTreeSet::new();
    let mut readings = Vec::new();
    for field in fields {
        let label = field["label"]
            .as_str()
            .filter(|s| LABELS.contains(s))
            .context("未知指标原名")?;
        let value = field["value"]
            .as_str()
            .filter(|s| decimal(s))
            .context("指标不是确数")?;
        let unit = field["unit"].as_str().filter(|s| UNITS.contains(s));
        let raw = field["raw"]
            .as_str()
            .filter(|s| s.chars().count() <= 64)
            .context("缺指标原显示")?;
        ensure!(
            (field["unit"].is_null() || unit.is_some()) && seen.insert(label),
            "单位不明或指标重复"
        );
        let (number, suffix) = if let Some(unit) = unit {
            (
                raw.strip_suffix(unit).context("原显示缺单位")?.trim_end(),
                unit,
            )
        } else {
            (raw, "")
        };
        let clean = number.replace(',', "");
        ensure!(
            clean == value && (!suffix.is_empty() || !value.contains('.')),
            "原显示与数值不一致"
        );
        readings.push(json!({"label":label,"value":value,"unit":unit,"raw":raw}));
    }
    result["uid"] = BILI_ACCOUNT.into();
    result["bvid"] = job.work_id.as_str().into();
    result["identity_source"] = input["identity_source"].clone();
    result["source"] = source.into();
    result["backend_url"] = url.into();
    result["observed_at"] = observed.to_rfc3339().into();
    result["metrics"] = json!(readings);
    if !analysis {
        if let Some(title) = input["title"].as_str().filter(|s| s.chars().count() <= 200) {
            result["title"] = title.into();
        }
        if let Some(field) = readings.iter().find(|v| {
            v["label"] == "播放量"
                && (v["unit"].is_null() || v["unit"] == "次")
                && v["value"]
                    .as_str()
                    .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()))
        }) {
            result["label"] = "播放量".into();
            result["value"] = field["value"].clone();
        }
    }
    for key in ["ambiguous_labels", "unconfirmed_labels"] {
        result[key] = json!(input[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| LABELS.contains(s))
            .collect::<std::collections::BTreeSet<_>>());
    }
    Ok(result)
}

fn valid_analysis_url(url: &str, bvid: &str) -> bool {
    let Some(rest) = url.strip_prefix(CREATOR_ORIGIN) else {
        return false;
    };
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    if path.is_empty()
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'/' || b == b'_' || b == b'-')
    {
        return false;
    }
    if !["analysis", "analytics", "data"]
        .iter()
        .any(|part| path.to_ascii_lowercase().contains(part))
    {
        return false;
    }
    let ids = path
        .split('/')
        .filter(|s| {
            s.len() == 12 && s.starts_with("BV") && s.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .chain(query.split('&').filter_map(|s| s.strip_prefix("bvid=")))
        .collect::<Vec<_>>();
    !ids.is_empty()
        && ids.into_iter().all(|id| id == bvid)
        && (query.is_empty() || query == format!("bvid={bvid}"))
}

fn saved_list(job: &Job) -> Result<Option<Value>> {
    job.work_list
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(Into::into)
}
fn close(
    tx: &mut Transaction<'_>,
    job: &Job,
    mut result: Value,
    why: &str,
    unknown: bool,
) -> Result<Value> {
    let changed = tx.execute(
        "UPDATE video_bili_chrome_transport SET state='terminal',disposition=?2,lease=NULL
        WHERE task_run=?1 AND state=?3",
        params![job.task_run, why, job.state],
    )?;
    ensure!(changed == 1, "原单已结束，同班不重新办理");
    result["engine"] = "chrome".into();
    result["chrome_transport"] = json!({"task_run":job.task_run,"deadline":job.closes_at,
        "claimed_at":job.claimed_at,"disposition":why,"replayed":false});
    let probe = BiliProbe {
        executable: String::new(),
        origin: None,
        work_id: job.work_id.clone(),
        inspect_account: false,
    };
    let receipt = write_bili_capture(tx, &probe, &job.day, &job.slot, &job.delivery, result)?;
    if unknown {
        tx.execute(
            "UPDATE video_collection_jobs SET state='interrupted' WHERE day=?1 AND slot=?2",
            params![job.day, job.slot],
        )?;
    }
    let state = if unknown {
        "interrupted"
    } else {
        receipt["platforms"][0]["status"]
            .as_str()
            .unwrap_or("partial")
    };
    Ok(json!({"state":state,"receipt":receipt}))
}

fn lost(tx: &mut Transaction<'_>, job: &Job, why: &str, stop: Option<Value>) -> Result<Value> {
    let unknown = job.state == "claimed";
    let phase = if unknown {
        "result_unknown"
    } else if why == "expired_before_claim" {
        "missed_window"
    } else if stop.is_some() {
        "access_stop"
    } else {
        "chrome_not_started"
    };
    let mut result = saved_list(job)?.unwrap_or_else(|| json!({"status":phase}));
    result["reason"] = why.into();
    result["analysis"] = json!({"status":if unknown{"analysis_outcome_unknown"}else{"analysis_not_attempted"},"reason":why});
    if let Some(stop) = stop {
        result["stop"] = stop;
    }
    close(tx, job, result, why, unknown)
}

// Call in the original task-admin transaction, prior to its legacy restart reconciliation.
// Tick uses the same entry with recovering=false, so no second clock is required.
pub(crate) fn parent(
    tx: &mut Transaction<'_>,
    task_run: i64,
    now: DateTime<Utc>,
    recovering: bool,
) -> Result<Parent> {
    let Some(job) = load(tx, task_run)? else {
        return Ok(Parent::NotChrome);
    };
    let stop = if job.state == "terminal" {
        None
    } else {
        current_hold(tx)?
    };
    let terminal = if job.state == "terminal" {
        read_child(tx, &job)?.context("Chrome 子单缺持久回执")?
    } else if job.state == "staging" && recovering {
        lost(tx, &job, "clock_restarted_before_park", None)?
    } else if !in_window(&job, now) {
        let why = if job.state == "claimed" {
            "lease_expired_result_unknown"
        } else {
            "expired_before_claim"
        };
        lost(tx, &job, why, None)?
    } else if let Some(stop) = stop {
        // A claimed Chrome can still report samples taken before the stop; no new action is allowed.
        if job.state == "claimed" {
            return Ok(Parent::Waiting);
        }
        lost(tx, &job, "access_stop_before_claim", Some(stop))?
    } else if !selected(tx)? || !parent_enabled(tx, &job)? {
        if job.state == "claimed" {
            return Ok(Parent::Waiting);
        }
        lost(tx, &job, "disabled_before_claim", None)?
    } else {
        return Ok(Parent::Waiting);
    };
    Ok(Parent::Ready {
        bili: terminal,
        siblings: job
            .siblings
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?,
    })
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Claim,
    Guard {
        task_run: i64,
        lease: String,
    },
    Checkpoint {
        task_run: i64,
        lease: String,
        result: Value,
    },
    Finish {
        task_run: i64,
        lease: String,
        result: Value,
    },
}

fn leased(c: &Connection, task_run: i64, lease: &str, now: DateTime<Utc>) -> Result<Job> {
    let job = load(c, task_run)?.context("没有该 B 站原班")?;
    ensure!(
        job.state == "claimed" && job.lease.as_deref() == Some(lease) && in_window(&job, now),
        "租约不匹配或原班已关闭，不得重开"
    );
    Ok(job)
}

fn transport(app: &App, action: Action) -> Result<Value> {
    ensure!(app.daily && app.video_clock, "此实例没有接管原视频班");
    let mut c = crate::connection(&app.db)?;
    let mut tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = Utc::now();
    let answer = match action {
        Action::Claim => {
            if !selected(&tx)? || current_hold(&tx)?.is_some() {
                return Ok(json!({"job":null}));
            }
            let id:Option<i64>=tx.query_row("SELECT t.task_run FROM video_bili_chrome_transport t JOIN task_runs r ON r.id=t.task_run
                JOIN task_configs cfg ON cfg.task=r.task
                WHERE t.state='queued' AND t.siblings IS NOT NULL AND r.status='running' AND cfg.enabled=1
                  AND julianday(t.planned_at)<=julianday(?1) AND julianday(?1)<julianday(t.closes_at)
                AND NOT EXISTS(SELECT 1 FROM video_bili_chrome_transport WHERE state='claimed')
                ORDER BY julianday(t.planned_at),t.task_run LIMIT 1",[now.to_rfc3339()],|r|r.get(0)).optional()?;
            let Some(id) = id else {
                return Ok(json!({"job":null}));
            };
            let job = load(&tx, id)?.context("原班未准备")?;
            ensure!(parent_enabled(&tx, &job)?, "原班已关闭");
            let lease: String =
                tx.query_row("SELECT lower(hex(randomblob(24)))", [], |r| r.get(0))?;
            let n = tx.execute(
                "UPDATE video_bili_chrome_transport SET state='claimed',lease=?2,claimed_at=?3
                WHERE task_run=?1 AND state='queued'",
                params![id, lease, now.to_rfc3339()],
            )?;
            ensure!(n == 1, "原班已领取");
            json!({"job":packet(&job,&lease)})
        }
        Action::Guard { task_run, lease } => {
            let job = leased(&tx, task_run, &lease, now)?;
            let stop = current_hold(&tx)?;
            json!({"allowed":stop.is_none()&&selected(&tx)?&&parent_enabled(&tx,&job)?,
                "stop":stop.map(|s|json!({"status":"access_stop","hold":s}))})
        }
        Action::Checkpoint {
            task_run,
            lease,
            result,
        } => {
            let job = leased(&tx, task_run, &lease, now)?;
            let checked = parse_surface(&job, &result, false, now)?;
            ensure!(checked["status"] == "observed", "列表尚无确证样本");
            if let Some(prior) = saved_list(&job)? {
                ensure!(prior == checked, "本班已冻结另一份列表读回");
            } else {
                tx.execute(
                    "UPDATE video_bili_chrome_transport SET work_list=?2 WHERE task_run=?1",
                    params![task_run, checked.to_string()],
                )?;
            }
            json!({"recorded":true,"stage":"work_list"})
        }
        Action::Finish {
            task_run,
            lease,
            result,
        } => {
            let job = leased(&tx, task_run, &lease, now)?;
            let reported = parse_surface(&job, &result, false, now)?;
            let list = saved_list(&job)?;
            if let Some(prior) = &list {
                ensure!(
                    reported["status"] != "observed" || &reported == prior,
                    "列表与前序截获记录不一致"
                );
            }
            let analysis = if result["analysis"].is_null() {
                json!({"status":"analysis_not_attempted"})
            } else {
                parse_surface(&job, &result["analysis"], true, now)?
            };
            let stop = normalized_stop(analysis["status"].as_str().unwrap_or(""))
                .map(|status| (status, &analysis))
                .or_else(|| {
                    normalized_stop(reported["status"].as_str().unwrap_or(""))
                        .map(|status| (status, &reported))
                });
            if let Some((reason, observed)) = stop {
                if current_hold(&tx)?.is_none() {
                    crate::browser_work::record_observed_stop(
                        &tx,
                        BILI_ACCOUNT,
                        0,
                        reason,
                        LANE,
                        "bilibili_creator_capture",
                        "Chrome 创作中心",
                        observed,
                    )?;
                }
            }
            let stop_reason = stop.map(|(r, _)| r);
            let mut row = list.unwrap_or(reported);
            row["analysis"] = analysis;
            if let Some(menu) = result["menu_attempt"].as_str().filter(|s| {
                matches!(
                    *s,
                    "not_dispatched"
                        | "native_hover_dispatched"
                        | "control_changed_no_dispatch"
                        | "outcome_unknown"
                )
            }) {
                row["menu_attempt"] = menu.into();
            }
            if let Some(reason) = stop_reason {
                row["reason"] = reason.into();
            }
            close(
                &mut tx,
                &job,
                row,
                if stop_reason.is_some() {
                    "access_stop"
                } else {
                    "callback_received"
                },
                false,
            )?
        }
    };
    tx.commit()?;
    Ok(answer)
}

pub(crate) async fn api(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(action): Json<Action>,
) -> ApiResult<Json<Value>> {
    crate::extension_jobs::require_paired(&app, &headers)?;
    if !app.video_bili_chrome {
        return Err(crate::invalid(StatusCode::CONFLICT, "B 站原视频班未启用 Chrome 执行"));
    }
    tokio::task::spawn_blocking(move || {
        transport(&app, action)
            .map(Json)
            .map_err(|e| crate::invalid(StatusCode::CONFLICT, &e.to_string()))
    })
    .await
    .map_err(anyhow::Error::from)?
}
