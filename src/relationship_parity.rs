use crate::growth_policy::GrowthPolicy;
use crate::{invalid, same_host, valid_day, ApiResult, App};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Path as Route, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::Arc,
};

fn local() -> FixedOffset {
    FixedOffset::east_opt(28_800).unwrap()
}
fn timestamp(v: &Value) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok()
}
fn handle(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches('@');
    ((1..=15).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .then(|| s.to_ascii_lowercase())
}
fn numeric_uid(v: &Value) -> Option<String> {
    let uid = v
        .as_u64()
        .map(|n| n.to_string())
        .or_else(|| v.as_str().map(str::to_owned))?;
    (!uid.is_empty()
        && uid.len() <= 24
        && !uid.starts_with('0')
        && uid.bytes().all(|b| b.is_ascii_digit()))
    .then_some(uid)
}
fn text(path: &Path, max: u64) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= max,
        "旧业务原件类型或大小变化"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, "旧业务原件不得重定向");
    }
    let raw = fs::read_to_string(path)?;
    Ok(raw.trim_start_matches('\u{feff}').to_owned())
}

const UNFOLLOW_EXCLUDED: &[&str] = &[
    "markbaii", "solivagant7777", "shangguanjunyi", "fengshaol", "sex_please__19",
];

#[derive(Clone, Copy)]
pub(crate) enum UnfollowProtection {
    Permanent,
    RecentExclusion,
    Keep,
    Grace(DateTime<FixedOffset>),
}

impl UnfollowProtection {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Permanent => "legacy_permanent_exclusion",
            Self::RecentExclusion => "legacy_recent_exclusion",
            Self::Keep => "legacy_keep_list",
            Self::Grace(_) => "legacy_review_grace",
        }
    }

    pub(crate) fn explanation(self) -> String {
        match self {
            Self::Permanent => "该账号在原夜审永久排除名单中".into(),
            Self::RecentExclusion => "该账号在原夜审近期排除名单中".into(),
            Self::Keep => "该账号在原夜审保留名单中".into(),
            Self::Grace(until) => format!("该账号的原夜审宽限尚未结束（至 {}）",
                until.with_timezone(&local()).format("%Y-%m-%d %H:%M:%S %:z")),
        }
    }

    pub(crate) fn until(self) -> Option<DateTime<FixedOffset>> {
        match self {
            Self::Grace(until) => Some(until.with_timezone(&local())),
            _ => None,
        }
    }
}

pub(crate) fn permanent_unfollow_protection(target: &str)->Option<UnfollowProtection> {
    UNFOLLOW_EXCLUDED.iter().any(|name|target.eq_ignore_ascii_case(name))
        .then_some(UnfollowProtection::Permanent)
}

fn dynamic_unfollow_protections(db:&Connection, dir:&Path, as_of:DateTime<FixedOffset>)
    -> Result<BTreeMap<String,UnfollowProtection>>
{
    let mut holds = BTreeMap::new();
    let mut q = db.prepare("SELECT handle,until_at FROM review_grace")?;
    for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (user, until) = row?;
        let until=DateTime::parse_from_rfc3339(&until).context("原夜审宽限缺有效时间")?;
        if until > as_of {
            let user=handle(&user).context("原夜审宽限缺有效账号")?;
            holds.insert(user, UnfollowProtection::Grace(until));
        }
    }
    let manifest=dir.join("unfollow_final.json");
    if manifest.try_exists()? {
        let doc: Value=serde_json::from_str(&text(&manifest,256*1024)?)?;
        ensure!(doc.is_object(),"原夜审排除清单格式变化");
        for (key,reason) in [("excluded_recent",UnfollowProtection::RecentExclusion),("big_v_keep",UnfollowProtection::Keep)] {
            let Some(values)=doc.get(key) else {continue};
            for value in values.as_array().context("原夜审排除清单格式变化")? {
                let user=value.as_str().and_then(handle).context("原夜审排除清单缺有效账号")?;
                holds.insert(user,reason);
            }
        }
    }
    Ok(holds)
}

pub(crate) fn current_unfollow_protections(reader:&Path, now:DateTime<Utc>)
    -> Result<BTreeMap<String,UnfollowProtection>>
{
    let dir=reader.join(".scratch");
    let db=Connection::open_with_flags(dir.join("firefox_nightly_review.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .context("无法读取原夜审宽限账，不能确认保护状态")?;
    dynamic_unfollow_protections(&db,&dir,now.with_timezone(&local()))
        .context("原夜审保护原件未能核对")
}

fn old_batch(db: &Connection, day: &str) -> Result<Value> {
    let entry=db.query_row("SELECT r.id,r.apply,r.started FROM review_day d JOIN run r ON r.id=d.run_id WHERE d.business_date=?1",
        [day],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,bool>(1)?,r.get::<_,String>(2)?))).optional()?;
    let batch = |id: i64, apply: bool, started: String| -> Result<Value> {
        let mut q = db.prepare(
            "SELECT coalesce(outcome,'pending'),count(*) FROM target WHERE run_id=?1 GROUP BY 1",
        )?;
        let counts = q
            .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        let submissions:u64=db.query_row("SELECT count(*) FROM review_submit s JOIN target t ON t.id=s.target_id WHERE t.run_id=?1",[id],|r|r.get(0))?;
        Ok(
            json!({"status":"archived","source":"原 Firefox 夜审 SQLite","run":id,"started_at":started,
        "legacy_apply_mode":apply,"total":counts.values().sum::<u64>(),"counts":counts,"submission_records":submissions}),
        )
    };
    let mut main = match entry {
        Some((id, apply, started)) => batch(id, apply, started)?,
        None => json!({"status":"not_found","source":"旧夜审库未登记该业务日"}),
    };
    let mut q = db.prepare(
        "SELECT r.id,r.apply,r.started FROM run r LEFT JOIN review_day d ON r.id=d.run_id
        WHERE d.run_id IS NULL AND substr(r.started,1,10)=?1 ORDER BY r.id",
    )?;
    let extra = q
        .query_map([day], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .map(|r| {
            let (id, apply, started) = r?;
            batch(id, apply, started)
        })
        .collect::<Result<Vec<_>>>()?;
    main["manual_batches"] = json!(extra);
    Ok(main)
}

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct LegacyFollow {
    pub(crate) target: String,
    pub(crate) uid: String,
    pub(crate) followed_at: String,
    pub(crate) archive_file: String,
    pub(crate) line: usize,
    pub(crate) uid_evidence: &'static str,
}

pub(crate) struct LegacyNight {
    pub(crate) summary: Value,
    pub(crate) eligible: Vec<LegacyFollow>,
}

fn current_ledger(db: &Connection, dir: &Path, as_of: DateTime<FixedOffset>) -> Result<LegacyNight> {
    let actions = Connection::open_with_flags(
        dir.join("x_executor.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut prior_actions = actions.prepare(
        "SELECT button_id FROM follow_action WHERE handle=?1 COLLATE NOCASE
        AND pressed_at>=?2 AND pressed_at<?3 AND verdict='followed'",
    )?;
    let mut updated = actions.prepare(
        "SELECT EXISTS(SELECT 1 FROM follow_action WHERE handle=?1 COLLATE NOCASE
        AND pressed_at>=?2 AND pressed_at<=?3 AND (verdict IS NULL OR verdict='followed'))",
    )?;
    let mut files = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    files.sort_by_key(|entry| entry.file_name());
    let mut latest = BTreeMap::<String, (DateTime<FixedOffset>, Value, String, usize)>::new();
    let mut rows = 0usize;
    let mut source_files = 0usize;
    for file in files {
        let name = file.file_name();
        let Some(day) = name
            .to_str()
            .and_then(|s| s.strip_prefix("silent_follows_"))
            .and_then(|s| s.strip_suffix(".jsonl"))
        else {
            continue;
        };
        let Ok(day) = NaiveDate::parse_from_str(day, "%Y-%m-%d") else {
            continue;
        };
        if day > as_of.date_naive() {
            continue;
        }
        source_files += 1;
        for (line_index,line) in text(&file.path(), 64 * 1024 * 1024)?
            .lines()
            .enumerate()
            .filter(|(_,l)| !l.trim().is_empty())
        {
            let row: Value = serde_json::from_str(line)?;
            let Some(user) = row["handle"]
                .as_str()
                .and_then(handle)
                .filter(|h| h != "example_workbench_account")
            else {
                continue;
            };
            let time = timestamp(&row["followed_at"]).context("原关注流水缺有时区的关注时间")?;
            if time > as_of {
                continue;
            }
            rows += 1;
            if latest
                .get(&user)
                .is_none_or(|(previous, _,_,_)| time >= *previous)
            {
                latest.insert(user, (time, row, name.to_string_lossy().into_owned(),line_index+1));
            }
        }
    }
    ensure!(source_files > 0, "未找到原关注流水");
    let holds=dynamic_unfollow_protections(db,dir,as_of)?;
    let unresolved = {
        let mut q = db.prepare(
            "SELECT DISTINCT lower(t.handle) FROM review_submit s JOIN target t ON t.id=s.target_id
            WHERE s.confirmed_at IS NULL AND s.cancelled_at IS NULL",
        )?;
        let collected = q
            .query_map([], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        collected
    };
    let mut counts = BTreeMap::<&str, usize>::new();
    for group in [
        "not_due",
        "already_unfollowed",
        "confirmed_followback",
        "grace_held",
        "legacy_unresolved",
        "uid_unconfirmed",
        "uid_conflict",
        "follow_episode_changed",
        "needs_current_relationship",
    ] {
        counts.insert(group, 0);
    }
    let mut due = 0;
    let mut fallback_uid = 0;
    let mut missing_uid_before_protections = 0;
    let mut fallback_before_protections = 0;
    let mut eligible=Vec::new();
    for (user, (at, row,archive_file,line)) in &latest {
        let category = if as_of - *at < Duration::hours(24) {
            "not_due"
        } else if timestamp(&row["unfollowed_at"]).is_some_and(|ended| ended <= as_of) {
            "already_unfollowed"
        } else if row["follow_back"] == true {
            "confirmed_followback"
        } else {
            due += 1;
            let when = at.timestamp_millis() as f64 / 1000.;
            let from_ledger = numeric_uid(&row["user_id"]);
            let mut ids = from_ledger.iter().cloned().collect::<BTreeSet<_>>();
            for event in prior_actions
                .query_map(params![user, when, when + 1.], |r| r.get::<_, String>(0))?
            {
                if let Some(uid) = event?
                    .strip_suffix("-follow")
                    .and_then(|s| numeric_uid(&Value::String(s.into())))
                {
                    ids.insert(uid);
                }
            }
            if from_ledger.is_none() {
                missing_uid_before_protections += 1;
                fallback_before_protections += usize::from(ids.len() == 1);
            }
            if permanent_unfollow_protection(user).is_some() || holds.contains_key(user) {
                "grace_held"
            } else if row["unfollow_status"] == "reconcile_required" || unresolved.contains(user)
            {
                "legacy_unresolved"
            } else {
                let cutoff = as_of.timestamp_millis() as f64 / 1000.;
                let changed: bool =
                    updated.query_row(params![user, when + 1., cutoff], |r| r.get(0))?;
                if changed {
                    "follow_episode_changed"
                } else if ids.len() > 1 {
                    "uid_conflict"
                } else if ids.is_empty() {
                    "uid_unconfirmed"
                } else {
                    if from_ledger.is_none() {
                        fallback_uid += 1
                    };
                    eligible.push(LegacyFollow{target:user.clone(),uid:ids.into_iter().next().unwrap(),
                        followed_at:at.to_rfc3339(),archive_file:archive_file.clone(),line:*line,
                        uid_evidence:if from_ledger.is_none() {"same_second_confirmed_follow"} else {"legacy_follow_ledger"}});
                    "needs_current_relationship"
                }
            }
        };
        *counts.get_mut(category).unwrap() += 1;
    }
    Ok(LegacyNight {
        summary:json!({"status":"prior_follow_evidence","as_of":as_of.to_rfc3339(),"ledger_files":source_files,"ledger_rows":rows,
        "latest_follows":latest.len(),"due_before_holds":due,"counts":counts,"uid_from_confirmed_same_second":fallback_uid,
        "uid_before_protections":{"missing_from_ledger":missing_uid_before_protections,
            "resolved_from_same_second":fallback_before_protections},"platform_actions":0,
        "scope":"流水 UID 和同秒已确认关注的按钮 UID 合并，冲突或无证保留；历史日期以归档班次为准，旧未决不补做",
        "action_guard":"保留同一数值 UID、当前仍关注、当天独立 followed_by 证据及现行宽限；底账不判定未回关"}),
        eligible,
    })
}

pub(crate) fn legacy_night(reader:&Path, as_of:DateTime<FixedOffset>)->Result<LegacyNight> {
    let dir=reader.join(".scratch");
    let db=Connection::open_with_flags(dir.join("firefox_nightly_review.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .context("原夜审底账不可读")?;
    current_ledger(&db,&dir,as_of)
}

pub(crate) fn local_inputs(reader:&Path,day:NaiveDate,c:&Connection)->Result<Value> {
    let now=Utc::now();
    let cn=now.with_timezone(&local());
    ensure!(day<=cn.date_naive(),"不能查询未来关系业务日");
    let cutoff=if day==cn.date_naive() {cn} else {
        local().from_local_datetime(&day.succ_opt().context("无业务次日")?.and_hms_opt(0,0,0).unwrap())
            .single().context("无北京时间截止")?
    };
    let legacy=legacy_night(reader,cutoff)?;
    let (version,policy,_)=crate::growth_policy::active(c)?;
    let dir=reader.join(".scratch");
    let capture=load_dispatch_capture(&dir);
    let eligible=dispatch_capture(&dir,&capture,day,now,&policy);
    let hold=crate::browser_work::held_for(c,crate::relationship::ACCOUNT,"x-follow").map_err(|e|anyhow::anyhow!("{}",e.1))?;
    Ok(json!({"date":day,"scope":"local_inputs_read_only","legacy_follow_baseline":legacy.summary,
        "growth":{"status":eligible["status"],"reason":eligible["reason"],"artifact":eligible["artifact"],
            "sha256":eligible["sha256"],"strategy_version":version,
            "qualified": if eligible["status"]=="available" {Some(eligible["candidates"].as_array().into_iter().flatten().filter(|r|r["verdict"]=="high").count())}else{None}},
        "online_hold":hold,"platform_requests":0,"legacy_queue_imported":false}))
}

fn metrics(line: &str) -> Option<(String, usize, usize, usize, usize, usize, &str)> {
    let (_, row) = line.split_once("Firefox activity @")?;
    let parts = row.split_ascii_whitespace().collect::<Vec<_>>();
    let user = handle(parts.first()?)?;
    let (replies, total) = parts.get(1)?.strip_prefix("replies=")?.split_once('/')?;
    let recent = parts.get(2)?.strip_prefix("recent=")?.parse().ok()?;
    let days = parts.get(3)?.strip_prefix("days=")?.parse().ok()?;
    let peers = parts.get(4)?.strip_prefix("peers=")?.parse().ok()?;
    let verdict = parts.get(5)?.strip_prefix("verdict=")?;
    Some((
        user,
        replies.parse().ok()?,
        total.parse().ok()?,
        recent,
        days,
        peers,
        verdict,
    ))
}
fn growth(dir: &Path, version: i64, policy: &GrowthPolicy) -> Result<Value> {
    let log = text(&dir.join("falcon_firefox_worker.log"), 16 * 1024 * 1024)?;
    let mut samples = vec![];
    let mut assessed = 0;
    let mut original_other = BTreeMap::<String, usize>::new();
    let mut mismatches = 0;
    let mut mismatch_samples = vec![];
    let defaults = GrowthPolicy::default();
    let compatible =
        policy.sample_limit == defaults.sample_limit && policy.recent_days == defaults.recent_days;
    let mut changed_by_current = 0usize;
    for line in log.lines().rev() {
        let Some((user, replies, total, recent, days, peers, original)) = metrics(line) else {
            continue;
        };
        if matches!(
            original,
            "high"
                | "insufficient_sample"
                | "low_visible_reply_share"
                | "low_recent_reply_frequency"
        ) {
            assessed += 1;
            let score = defaults.score(replies, total, recent, days, peers);
            let candidate = compatible.then(|| policy.score(replies, total, recent, days, peers));
            if candidate.is_some_and(|new| new != score) {
                changed_by_current += 1
            }
            let row = json!({"handle":user,"replies":replies,"sampled":total,"recent_replies":recent,
                "recent_days":days,"recent_peers":peers,"original_verdict":original,"recomputed":score,"current_policy_verdict":candidate});
            if samples.len() < 30 || matches!(user.as_str(), "drewproudx" | "jayintechinfo") {
                samples.push(row.clone());
            }
            if score != original {
                mismatches += 1;
                if mismatch_samples.len() < 10 {
                    mismatch_samples.push(row)
                }
            }
        } else {
            *original_other.entry(original.to_owned()).or_default() += 1;
        }
    }
    let capture = dir.join("workbench-growth-capture.json");
    let recovered = if capture.is_file() {
        let source: Value = serde_json::from_str(&text(&capture, 2 * 1024 * 1024)?)?;
        let observed = timestamp(&source["observed_at"]).context("增长采样缺时间")?;
        let skip = legacy_skip(dir, &source, observed)?;
        evaluate_capture(&source, policy, &skip)?
    } else {
        json!({"status":"not_connected","reason":"没有从原正式专窗采到可复核的最新评论正文和作者样本"})
    };
    Ok(
        json!({"status":"historical_profile_sample_replay","source":"原 Firefox worker 活跃样本统计",
        "log_sha256":format!("{:x}",Sha256::digest(log.as_bytes())),"scored_observations":assessed,
        "other_observations":original_other.values().sum::<usize>(),"other_states":original_other,
        "mismatches":mismatches,"mismatch_samples":mismatch_samples,
        "profile_scores":samples,"policy_version":version,"policy":policy,"count_changed_with_current_policy":compatible.then_some(changed_by_current),
        "current_policy_can_recompute_log":compatible,"latest_sort_and_reply_text_replayed":false,"capture_evaluation":recovered,
        "upstream_rule":"AI 话题原帖，确认最新评论排序后只看认证回复者；短回复 60 字以内，或 80 字以内命中旧关键词，排除旧程序排除账号",
        "profile_rule":"最多 12 条去重样本、至少 5 条，回复占比至少 60%；近七天至少 3 条且跨两天，或至少 6 条且对三个不同账号",
        "scope":"历史统计可复算；原日志不保留每条认证回复正文，不能当成本轮新候选或新采样"}),
    )
}

pub(crate) fn legacy_skip(
    dir: &Path,
    capture: &Value,
    as_of: DateTime<FixedOffset>,
) -> Result<BTreeSet<String>> {
    let c = Connection::open_with_flags(
        dir.join("x_executor.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let epoch = as_of.timestamp_millis() as f64 / 1000.;
    let mut set = BTreeSet::new();
    let mut q = c.prepare("SELECT DISTINCT handle FROM follow_action WHERE pressed_at<=?1")?;
    for row in q.query_map([epoch], |r| r.get::<_, String>(0))? {
        if let Some(user) = handle(&row?) {
            set.insert(user);
        }
    }
    let ledger = dir.join(format!(
        "silent_follows_{}.jsonl",
        as_of.with_timezone(&local()).date_naive()
    ));
    if ledger.is_file() {
        for row in text(&ledger, 64 * 1024 * 1024)?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let row: Value = serde_json::from_str(row)?;
            if timestamp(&row["followed_at"]).is_some_and(|t| t <= as_of) {
                if let Some(user) = row["handle"].as_str().and_then(handle) {
                    set.insert(user);
                }
            }
        }
    }
    let snapshot = dir.join("following_scan_full.json");
    if let Ok(meta) = snapshot.metadata() {
        let observed = DateTime::<Utc>::from(meta.modified()?);
        if observed <= as_of && as_of.signed_duration_since(observed) <= Duration::hours(24) {
            let v: Value = serde_json::from_str(&text(&snapshot, 2 * 1024 * 1024)?)?;
            if v["handle"].as_str().and_then(handle).as_deref() == Some("example_workbench_account") {
                for row in v["not_back"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|row| row["parseOk"] == true)
                {
                    if let Some(user) = row["handle"].as_str().and_then(handle) {
                        set.insert(user);
                    }
                }
                for name in v["mutuals"].as_array().into_iter().flatten() {
                    if let Some(user) = name.as_str().and_then(handle) {
                        set.insert(user);
                    }
                }
            }
        }
    }
    if let Some(queue) = c
        .query_row(
            "SELECT value FROM meta WHERE key='firefox_follow_candidates_v1'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        let saved: Value = serde_json::from_str(&queue)?;
        for row in saved["items"].as_array().into_iter().flatten() {
            let when = row["scored_at"]
                .as_f64()
                .filter(|v| *v > 0.)
                .or_else(|| row["found_at"].as_f64());
            if when.is_some_and(|t| t <= epoch && epoch - t < 2700.) {
                if let Some(user) = row["handle"].as_str().and_then(handle) {
                    set.insert(user);
                }
            }
        }
        for (user, until) in saved["recent"].as_object().into_iter().flatten() {
            if until
                .as_f64()
                .is_some_and(|t| t > epoch && t <= epoch + 2700.)
            {
                if let Some(user) = handle(user) {
                    set.insert(user);
                }
            }
        }
    }
    for key in [
        "queue_recent",
        "queue_items",
        "approved_in_this_lane",
        "test_exclusions",
    ] {
        for name in capture["batch_skip"][key].as_array().into_iter().flatten() {
            if let Some(user) = name.as_str().and_then(handle) {
                set.insert(user);
            }
        }
    }
    Ok(set)
}

pub(crate) const FOLLOW_ROLLING_HOUR_LIMIT: usize = 20;
pub(crate) const FOLLOW_BEIJING_DAY_LIMIT: usize = 400;

pub(crate) fn legacy_follow_turn_block(dir: &Path, now: DateTime<FixedOffset>) -> Result<Option<&'static str>> {
    if dir.join("falcon_firefox_follow.pause").try_exists()? {
        return Ok(Some("legacy_follow_paused"));
    }
    let c=Connection::open_with_flags(dir.join("x_executor.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    let unresolved:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM follow_action WHERE verdict IS NULL)",
        [],|r|r.get(0))?;
    let has_restore:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='follow_restore')",
        [],|r|r.get(0))?;
    if unresolved || (has_restore && c.query_row("SELECT EXISTS(SELECT 1 FROM follow_restore WHERE state<>'confirmed')",
        [],|r|r.get::<_,bool>(0))?) {
        return Ok(Some("legacy_follow_needs_reconciliation"));
    }
    let meta=|key:&str| -> Result<Option<String>> {
        Ok(c.query_row("SELECT value FROM meta WHERE key=?1",[key],|r|r.get::<_,String>(0)).optional()?)
    };
    let resume=meta("firefox_follow_resume_after_action")?.unwrap_or_else(||"0".into()).parse::<i64>()?;
    let halted:bool=c.query_row("SELECT count(*)=3 AND sum(verdict='not_applied')=3
         FROM (SELECT verdict FROM follow_action WHERE id>?1 AND verdict IS NOT NULL ORDER BY id DESC LIMIT 3)",
         [resume],|r|r.get(0))?;
    if halted {
        return Ok(Some("legacy_follow_needs_reconciliation"));
    }
    let epoch=now.timestamp_millis() as f64/1000.;
    if meta("follow_next_at")?.map(|v| v.parse::<f64>()).transpose()?.is_some_and(|at| at>epoch) {
        return Ok(Some("legacy_follow_cooldown"));
    }
    // Expired queue entries never put retired jobs back into the running queue.
    if let Some(queue)=meta("firefox_follow_candidates_v1")? {
        let queue:Value=serde_json::from_str(&queue)?;
        if queue["items"].as_array().into_iter().flatten().any(|row| {
            let at=row["scored_at"].as_f64().filter(|v|*v>0.).or_else(||row["found_at"].as_f64());
            row["handle"].as_str().and_then(handle).is_some() &&
                at.is_some_and(|at| at<=epoch && epoch-at<2700.)
        }) {
            return Ok(Some("legacy_candidate_queue_active"));
        }
    }
    let attempts=legacy_follow_attempts(&c,dir,now)?;
    let midnight=local().from_local_datetime(&now.date_naive().and_hms_opt(0,0,0).unwrap()).single().unwrap();
    let day_start=midnight.timestamp() as f64;
    let hour_start=epoch-3600.;
    if attempts.values().filter(|t|**t>=day_start).count()>=FOLLOW_BEIJING_DAY_LIMIT {
        return Ok(Some("legacy_daily_limit"));
    }
    if attempts.values().filter(|t|**t>hour_start).count()>=FOLLOW_ROLLING_HOUR_LIMIT {
        return Ok(Some("legacy_rolling_hour_limit"));
    }
    Ok(None)
}

pub(crate) fn legacy_follow_attempts(c: &Connection, dir: &Path, now: DateTime<FixedOffset>)
    -> Result<BTreeMap<(String,i64),f64>> {
    let epoch=now.timestamp_millis() as f64/1000.;
    let midnight=local().from_local_datetime(&now.date_naive().and_hms_opt(0,0,0).unwrap()).single().unwrap();
    let day_start=midnight.timestamp() as f64;
    let hour_start=epoch-3600.;
    let earliest=day_start.min(hour_start);
    let mut attempts=BTreeMap::<(String,i64),f64>::new();
    let mut q=c.prepare("SELECT handle,pressed_at FROM follow_action WHERE pressed_at BETWEEN ?1 AND ?2")?;
    for row in q.query_map(params![earliest,epoch],|r|Ok((r.get::<_,String>(0)?,r.get::<_,f64>(1)?)))? {
        let (name,stamp)=row?;
        attempts.insert((name.to_ascii_lowercase(),stamp.trunc() as i64),stamp);
    }
    for date in [now.date_naive().pred_opt().unwrap(),now.date_naive()] {
        let ledger=dir.join(format!("silent_follows_{date}.jsonl"));
        if !ledger.try_exists()? { continue; }
        for line in text(&ledger,64*1024*1024)?.lines().filter(|l|!l.trim().is_empty()) {
            let row:Value=serde_json::from_str(line)?;
            let name=row["handle"].as_str().and_then(handle).context("原关注流水缺有效账号")?;
            let stamp=timestamp(&row["followed_at"]).context("原关注流水缺有效时间")?;
            let secs=stamp.timestamp_millis() as f64/1000.;
            if (earliest..=epoch).contains(&secs) {
                attempts.entry((name,secs.trunc() as i64)).or_insert(secs);
            }
        }
    }
    Ok(attempts)
}

const CAPTURE_NAME: &str = "workbench-growth-capture.json";
pub(crate) struct DispatchCapture {
    raw: Option<String>,
    pub(crate) sha: Option<String>,
    unavailable: &'static str,
}

impl DispatchCapture {
    pub(crate) fn record(&self)->Option<(&str,&str)> {
        self.sha.as_deref().zip(self.raw.as_deref())
    }
}

pub(crate) fn load_dispatch_capture(dir: &Path) -> DispatchCapture {
    let path = dir.join(CAPTURE_NAME);
    match text(&path, 2 * 1024 * 1024) {
        Ok(raw) => DispatchCapture {
            sha: Some(format!("{:x}", Sha256::digest(raw.as_bytes()))),
            raw: Some(raw),
            unavailable: "",
        },
        Err(_) => DispatchCapture {
            raw: None,
            sha: None,
            unavailable: if path.exists() {
                "capture_unreadable"
            } else {
                "capture_missing"
            },
        },
    }
}

pub(crate) fn has_current_growth_capture(dir: &Path, day: &str, now: DateTime<Utc>) -> bool {
    let input = load_dispatch_capture(dir);
    input
        .raw
        .as_deref()
        .and_then(|r| serde_json::from_str::<Value>(r).ok())
        .is_some_and(|v| {
            v["schema"] == "yangmao.growth.visible.v1"
                && v["account"] == crate::relationship::ACCOUNT
                && v["thread"]["sort"] == "latest_confirmed"
                && timestamp(&v["observed_at"]).is_some_and(|at| {
                    at <= now && at.with_timezone(&local()).date_naive().to_string() == day
                })
        })
}

pub(crate) fn dispatch_capture(
    dir: &Path,
    input: &DispatchCapture,
    day: NaiveDate,
    now: DateTime<Utc>,
    policy: &GrowthPolicy,
) -> Value {
    let incomplete = |reason: &str| {
        json!({"status":"incomplete","reason":reason,"artifact":CAPTURE_NAME,
        "sha256":input.sha,"candidates":[],"complete":false})
    };
    let Some(raw) = input.raw.as_deref() else {
        return incomplete(input.unavailable);
    };
    let Ok(capture) = serde_json::from_str::<Value>(raw) else {
        return incomplete("capture_invalid");
    };
    let Some(observed) = timestamp(&capture["observed_at"]) else {
        return incomplete("capture_time_missing");
    };
    if observed > now || observed.with_timezone(&local()).date_naive() != day {
        return incomplete("capture_outside_business_day");
    }
    let Ok(exclusions) = legacy_skip(dir, &capture, now.with_timezone(&local())) else {
        return incomplete("exclusion_ledger_unavailable");
    };
    let Ok(mut result) = evaluate_capture(&capture, policy, &exclusions) else {
        return incomplete("capture_invalid");
    };
    result["artifact"] = CAPTURE_NAME.into();
    result["sha256"] = json!(input.sha);
    result["observed_at"] = observed.to_rfc3339().into();
    let available = result["status"] == "read_only_replay";
    result["status"] = if available { "available" } else { "incomplete" }.into();
    result["complete"] = json!(
        available
            && capture["coverage"] == "complete_visible_batch"
            && !result["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|r| matches!(
                    r["verdict"].as_str(),
                    Some("profile_or_relationship_unconfirmed" | "insufficient_sample")
                ))
    );
    result
}

fn evaluate_capture(
    capture: &Value,
    policy: &GrowthPolicy,
    skip: &BTreeSet<String>,
) -> Result<Value> {
    ensure!(
        capture["schema"] == "yangmao.growth.visible.v1" && capture["account"] == "@example_workbench_account",
        "证据格式或账号不符"
    );
    let observed = timestamp(&capture["observed_at"]).context("增长采样缺时间")?;
    ensure!(observed <= Utc::now(), "增长采样时间在未来");
    let root = capture["thread"]["url"]
        .as_str()
        .filter(|s| post_id(s).is_some())
        .context("增长采样缺原帖链接")?;
    if capture["thread"]["sort"] != "latest_confirmed" {
        return Ok(json!({"status":"partial","reason":"latest_sort_unconfirmed","candidates":[]}));
    }
    let topic = capture["thread"]["text"].as_str().context("缺原帖文本")?;
    let replies = capture["replies"].as_array().context("缺回复样本")?;
    ensure!(replies.len() <= 500, "回复导出超安全上限");
    let mut seen = BTreeSet::new();
    let mut result = vec![];
    let mut excluded = 0;
    let mut skipped = vec![];
    for r in replies {
        let Some(url) = r["url"].as_str() else {
            continue;
        };
        let Some((user, _)) = post_id(url) else {
            continue;
        };
        if url == root {
            continue;
        }
        if !policy.eligible_reply(
            topic,
            &user,
            r["verified"] == true,
            r["text"].as_str().unwrap_or_default(),
        ) {
            skipped.push(json!({"target":user,"reply":url,"reason":"reply_not_eligible"}));
            continue;
        }
        if !seen.insert(user.clone()) {
            skipped.push(json!({"target":user,"reply":url,"reason":"duplicate_reply_author"}));
            continue;
        }
        if skip.contains(&user) {
            excluded += 1;
            skipped.push(json!({"target":user,"reply":url,"reason":"legacy_batch_exclusion"}));
            continue;
        }
        let sample = &capture["profiles"][&user];
        if sample["state"] != "verified_follow_control"
            || sample["already_followed"] != false
            || numeric_uid(&sample["uid"]).is_none()
        {
            result.push(
                json!({"handle":user,"reply":url,"verdict":"profile_or_relationship_unconfirmed"}),
            );
            continue;
        }
        let mut ids = BTreeSet::new();
        let mut total = 0;
        let mut count_replies = 0;
        let mut recent = 0;
        let mut days = BTreeSet::new();
        let mut peers = BTreeSet::new();
        for row in sample["rows"].as_array().into_iter().flatten() {
            let Some(id) = row["id"]
                .as_str()
                .filter(|id| numeric_uid(&Value::String((*id).into())).is_some())
            else {
                continue;
            };
            if row["pinned"] == true || !ids.insert(id) {
                continue;
            }
            total += 1;
            if row["reply"] == true && row["repost"] != true {
                count_replies += 1;
                if let Some(at) = timestamp(&row["timestamp"]).filter(|t| {
                    *t <= observed && observed - *t <= Duration::days(policy.recent_days as i64)
                }) {
                    recent += 1;
                    days.insert(at.with_timezone(&Utc).date_naive());
                    if let Some(peer) = row["peer"].as_str().and_then(handle) {
                        peers.insert(peer);
                    }
                }
            }
            if total >= policy.sample_limit {
                break;
            }
        }
        result.push(
            json!({"handle":user,"uid":numeric_uid(&sample["uid"]),"reply":url,"sampled":total,"replies":count_replies,
            "recent_replies":recent,"recent_days":days.len(),"recent_peers":peers.len(),
            "verdict":policy.score(count_replies,total,recent,days.len(),peers.len())}),
        );
    }
    Ok(
        json!({"status":"read_only_replay","thread":root,"observed_at":observed.to_rfc3339(),"candidates":result,
        "skipped_by_batch_exclusions":excluded,"skipped":skipped,"queue_written":false,"platform_actions":0}),
    )
}

fn post_id(s: &str) -> Option<(String, &str)> {
    let (who, id) = s.strip_prefix("https://x.com/")?.split_once("/status/")?;
    let user = handle(who)?;
    ((15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())).then_some((user, id))
}

pub(crate) async fn read(
    State(app): State<Arc<App>>,
    Route(day): Route<String>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let requested = NaiveDate::parse_from_str(&day, "%Y-%m-%d").map_err(anyhow::Error::from)?;
    let now = Utc::now().with_timezone(&local());
    if requested > now.date_naive() {
        return Err(invalid(StatusCode::BAD_REQUEST, "不能预览未来业务日"));
    }
    let directory = app.reader.join(".scratch");
    let cutoff = local()
        .from_local_datetime(&requested.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "无效北京时间日期"))?;
    let db_path = app.db.clone();
    let data=tokio::task::spawn_blocking(move || -> Result<Value> {
        let file=directory.join("firefox_nightly_review.sqlite3");
        let db=Connection::open_with_flags(file,OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        let historical=old_batch(&db,&day)?;
        let mut latest=current_ledger(&db,&directory,cutoff)?.summary;
        latest["status"]="preview_only".into();
        let c=crate::connection(&db_path)?;
        let (version,policy,_)=crate::growth_policy::active(&c)?;
        Ok(json!({"historical_night":historical,"current_night_preview":latest,"growth":growth(&directory,version,&policy)?,
            "editorial_sources_separate":true,"wrote_legacy_queue":false,"wrote_workbench_queue":false,"contacted_platform":false}))
    }).await.map_err(anyhow::Error::from)??;
    Ok(Json(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_short_reply_with_good_profile_is_excluded_by_batch_skip() {
        let policy = GrowthPolicy::default();
        let sample = json!({"state":"verified_follow_control","already_followed":false,"uid":"9876543210",
            "rows":(0..6).map(|i|json!({"id":(1000+i).to_string(),"reply":true,
            "peer":format!("peer{}",i%3),"timestamp":"2026-11-28T01:02:00+08:00"})).collect::<Vec<_>>()});
        let capture = json!({"schema":"yangmao.growth.visible.v1","account":"@example_workbench_account",
            "observed_at":"2026-11-28T02:00:00+08:00",
            "thread":{"sort":"latest_confirmed","url":"https://x.com/fixture/status/2126300000000000000","text":"AI 工具新模型"},
            "replies":[{"url":"https://x.com/validsample/status/2126300000000000001","verified":true,"text":"不错"}],
            "profiles":{"validsample":sample}});
        let unscreened = evaluate_capture(&capture, &policy, &BTreeSet::new()).unwrap();
        assert_eq!(unscreened["candidates"][0]["verdict"], "high");
        let skipped =
            evaluate_capture(&capture, &policy, &BTreeSet::from(["validsample".into()])).unwrap();
        assert_eq!(skipped["skipped_by_batch_exclusions"], 1);
        assert_eq!(skipped["candidates"], json!([]));
    }
}
