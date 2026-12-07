use crate::{
    relationship::{self, Draft},
    relationship_parity::{current_unfollow_protections,permanent_unfollow_protection},
    work_handoffs,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS relationship_rounds(
        day TEXT NOT NULL,kind TEXT NOT NULL,due TEXT NOT NULL,snapshot_rev INTEGER NOT NULL,
        state TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(kind,due,snapshot_rev));",
    )?;
    Ok(())
}

pub(crate) fn view(c: &Connection, day: &str) -> Result<Vec<Value>> {
    let mut q = c.prepare(
        "SELECT body FROM relationship_rounds WHERE day=?1 ORDER BY due,kind,snapshot_rev",
    )?;
    let rows = q.query_map([day], |r| r.get::<_, String>(0))?;
    Ok(rows
        .map(|r| Ok(serde_json::from_str(&r?)?))
        .collect::<Result<_>>()?)
}

pub(crate) fn inbox(c: &Connection, day: &str) -> Result<Vec<Value>> {
    let mut q=c.prepare("SELECT w.id,w.title,w.assignee,w.state,x.intent FROM role_work w JOIN relationship_cases x ON x.task=w.id
        WHERE w.day=?1 AND w.state IN ('assigned','claimed') AND x.intent IN ('follow_candidate','unfollow_review')
        ORDER BY w.id")?;
    let rows = q.query_map([day], |r| {
        Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
            r.get::<_,String>(3)?,r.get::<_,String>(4)?))
    })?;
    rows.map(|row| {
        let (id,title,assignee,state,intent)=row?;
        let ledger=relationship::manual_status(c,id)?;
        let phase=ledger.as_ref().and_then(|action|action["status"].as_str())
            .unwrap_or(if state=="claimed" {"awaiting_human_preparation"} else {"awaiting_assignee"});
        Ok(json!({"id":id,"title":title,"assignee":assignee,"intent":intent,
            "phase":phase,"execution_lane":relationship::execution_lane(c,&intent)?}))
    }).collect()
}

pub(crate) fn has_review_day(c: &Connection, day: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM relationship_rounds WHERE day=?1 AND kind='unfollow_review')",
        [day],
        |r| r.get(0),
    )?)
}

fn beijing() -> FixedOffset {
    FixedOffset::east_opt(28800).unwrap()
}

pub(crate) struct Clock {
    from: NaiveDate,
    test_at: Option<DateTime<FixedOffset>>,
}
impl Clock {
    pub(crate) fn managed_from(&self) -> Option<NaiveDate> {
        self.test_at.is_none().then_some(self.from)
    }
    pub(crate) fn from_args(args: &[String], canonical_daily: bool) -> Result<Option<Self>> {
        let sample = crate::opt(args, "--relationship-test-at");
        let Some(date) = crate::opt(args, "--relationship-from") else {
            ensure!(sample.is_none(), "联调时刻需要同时给 --relationship-from");
            return Ok(None);
        };
        let from = NaiveDate::parse_from_str(date, "%Y-%m-%d")?;
        let test_at = sample.map(DateTime::parse_from_rfc3339).transpose()?;
        if let Some(at) = test_at {
            let now = Utc::now();
            ensure!(
                !canonical_daily
                    && at.offset() == &beijing()
                    && at.date_naive() == from
                    && at.signed_duration_since(now) >= -Duration::minutes(10)
                    && at.signed_duration_since(now) <= Duration::hours(4),
                "联调时刻只允许隔离库，匹配启用日并位于近时窗口；十分钟内可重启校验"
            );
        }
        Ok(Some(Self { from, test_at }))
    }

    fn slots(&self, now: DateTime<Utc>) -> Result<Vec<Slot>> {
        let wall = now.with_timezone(&beijing());
        let today = wall.date_naive();
        if today < self.from {
            return Ok(vec![]);
        }
        let at = |hour, minute| -> Result<DateTime<FixedOffset>> {
            Ok(beijing()
                .from_local_datetime(&today.and_hms_opt(hour, minute, 0).context("无效班次")?)
                .single()
                .context("北京时间班次不唯一")?)
        };
        let zero = self.test_at.unwrap_or(at(0, 0)?);
        let morning = self.test_at.unwrap_or(at(9, 30)?);
        let review_day = if self.test_at.is_some() {
            today
        } else {
            today.pred_opt().context("无法取得前一业务日")?
        };
        let candidates = [
            Slot {
                day: review_day,
                kind: "unfollow_review",
                due: zero,
            },
            Slot {
                day: today,
                kind: "follow_candidate",
                due: morning,
            },
        ];
        Ok(candidates
            .into_iter()
            .filter(|s| s.due <= wall && s.due.date_naive() == today)
            .collect())
    }
}

struct Slot {
    day: NaiveDate,
    kind: &'static str,
    due: DateTime<FixedOffset>,
}
struct Item {
    case: Draft,
    fact: Option<String>,
    brief: String,
    original_task: Option<i64>,
    original_observation: Option<i64>,
}

fn official_label(label: &str) -> bool {
    let label = label.trim();
    label == "官号"
        || label == "官方 X"
        || label == "官方 X 帖"
        || (label.ends_with(" 官号") && !label.starts_with("非"))
}

fn status_url(url: &str) -> Option<(String, String)> {
    let (head, post) = url.split_once("/status/")?;
    let who = relationship::target(head)?;
    ((15..=20).contains(&post.len())
        && !post.starts_with('0')
        && post.bytes().all(|b| b.is_ascii_digit()))
    .then(|| (who, post.to_owned()))
}

fn follow(snapshot: &Value) -> Vec<Item> {
    let ready: BTreeSet<_> = snapshot["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["status"] == "ready")
        .filter_map(|r| r["fact"].as_str())
        .collect();
    let mut out = BTreeMap::new();
    for fact in snapshot["facts"].as_array().into_iter().flatten() {
        let Some(fact_id) = fact["id"].as_str().filter(|id| ready.contains(id)) else {
            continue;
        };
        let Some(title) = fact["title"].as_str().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        for link in fact["links"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|l| l["label"].as_str().is_some_and(official_label))
        {
            let Some((target, id)) = link["url"].as_str().and_then(status_url) else {
                continue;
            };
            let source = format!("https://x.com/{target}/status/{id}");
            out.entry(target.clone()).or_insert_with(||Item{
                fact:Some(fact_id.to_string()),original_task:None,original_observation:None,
                brief:"核对来源归属、是否已关注，以及是否值得持续跟踪，记录证据和结论交统筹。此单不授权关注，不把已覆盖信源计为新增关注。".into(),
                case:Draft{intent:"follow_candidate".into(),target,source,
                    rationale:format!("已核事实卡 {fact_id} 将其列为官号来源：{}",title.chars().take(180).collect::<String>())},
            });
        }
    }
    out.into_values().collect()
}

fn review(c: &Connection, due: DateTime<FixedOffset>) -> Result<Vec<Item>> {
    let mut q=c.prepare("SELECT a.target,a.task,a.seq,a.at,k.source,
        (SELECT outcome FROM relationship_observations r WHERE r.account=a.account AND r.target=a.target
            AND r.seq>a.seq AND outcome IN ('followback_confirmed','no_followback_observed','observation_unknown')
            ORDER BY seq DESC LIMIT 1)
        FROM relationship_observations a JOIN relationship_cases k ON k.task=a.task
        WHERE a.account=?1 AND a.outcome='followed_manually' AND k.intent='follow_candidate'
        AND a.seq=(SELECT max(m.seq) FROM relationship_observations m WHERE m.account=a.account AND m.target=a.target
         AND m.outcome IN ('followed_manually','unfollowed_manually')) ORDER BY a.at,a.target")?;
    let rows = q.query_map([relationship::ACCOUNT], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (target, task, seq, at, source, seen) = row?;
        let Ok(at) = DateTime::parse_from_rfc3339(&at) else {
            continue;
        };
        if due.signed_duration_since(at) < Duration::hours(24)
            || seen.as_deref() == Some("followback_confirmed")
        {
            continue;
        }
        let evidence = if seen.as_deref() == Some("no_followback_observed") {
            "旧观察曾明确未回关，需要重新核对"
        } else {
            "回关状态未知，不能视为未回关"
        };
        out.push(Item{
            fact:None,original_task:Some(task),original_observation:Some(seq),
            brief:format!("只读核对同账号和同目标当前关系，记录实际观察时间和证据，交统筹决定。{evidence}。本单不授权取关。"),
            case:Draft{intent:"unfollow_review".into(),target,source,
                rationale:format!("工作台人工关注回执 #{task}、记录 {seq}，{} 入账；到本轮零点已满 24 小时。",at.with_timezone(&beijing()).to_rfc3339())},
        });
    }
    Ok(out)
}

fn skip(c: &Connection, day: &str, item: &Item) -> Result<Option<&'static str>> {
    let t = &item.case.target;
    if relationship::has_conflict(c, day, &item.case)? {
        return Ok(Some("existing_case_or_unresolved_action"));
    }
    let taken:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_cases x JOIN role_work w ON w.id=x.task
        LEFT JOIN firefox_slots f ON f.task=x.task WHERE x.account=?1 AND x.target=?2 AND x.intent<>'nightly_audit'
        AND ((w.day=?3 AND ?4='follow_candidate') OR f.state IN ('waiting','reserved','attached','human','reconcile')))",
        params![relationship::ACCOUNT,t,day,item.case.intent],|r|r.get(0))?;
    if taken {
        return Ok(Some("same_day_or_reserved"));
    }
    if item.case.intent == "follow_candidate" {
        let known: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM relationship_observations WHERE account=?1 AND target=?2
            AND outcome IN ('followed_manually','unfollowed_manually'))",
            params![relationship::ACCOUNT, t],
            |r| r.get(0),
        )?;
        if known {
            return Ok(Some("existing_relationship_history"));
        }
        let mut statement=c.prepare("SELECT source FROM relationship_cases WHERE account=?1 AND target=?2 AND intent='follow_candidate'")?;
        let rows =
            statement.query_map(params![relationship::ACCOUNT, t], |r| r.get::<_, String>(0))?;
        let current = status_url(&item.case.source);
        for row in rows {
            if status_url(&row?) == current {
                return Ok(Some("same_source_already_reviewed"));
            }
        }
    }
    Ok(None)
}

fn run(c: &Connection, reader: &Path, s: &Slot, now: DateTime<Utc>, include_legacy:bool) -> Result<()> {
    let day = s.day.to_string();
    let due = s.due.to_rfc3339();
    let snap = c
        .query_row("SELECT body,rev FROM snapshots WHERE day=?1", [&day], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .optional()?;
    let rev = snap.as_ref().map_or(0, |s| s.1);
    let key = if s.kind == "follow_candidate" { rev } else { 0 };
    let old: Option<String> = c
        .query_row(
            "SELECT state FROM relationship_rounds WHERE kind=?1 AND due=?2 AND snapshot_rev=?3",
            params![s.kind, due, key],
            |r| r.get(0),
        )
        .optional()?;
    if old
        .as_deref()
        .is_some_and(|st| !matches!(st, "awaiting_material" | "account_held"))
    {
        return Ok(());
    }
    let mut assigned = Vec::new();
    let mut skipped = Vec::new();
    let mut scanned = 0;
    let mut source_complete = None;
    let mut legacy_summary=Value::Null;
    let state = if snap.is_some() || s.kind == "unfollow_review" {
        let items = if s.kind == "follow_candidate" {
            let snapshot: Value =
                serde_json::from_str(&snap.as_ref().context("缺关注候选材料")?.0)?;
            source_complete = Some(snapshot["counts"]["pools_complete"] == true);
            follow(&snapshot)
        } else {
            review(c, s.due)?
        };
        scanned = items.len();
        let protections=if s.kind=="unfollow_review"
            && items.iter().any(|item|permanent_unfollow_protection(&item.case.target).is_none()) {
            current_unfollow_protections(reader,now)?
        } else {
            BTreeMap::new()
        };
        for item in items {
            if s.kind=="unfollow_review" {
                if let Some(protection)=permanent_unfollow_protection(&item.case.target)
                    .or_else(||protections.get(&item.case.target).copied()) {
                    skipped.push(json!({"target":item.case.target,"reason":protection.code(),
                        "detail":protection.explanation(),"protected_until":protection.until(),"source":item.case.source,
                        "original_task":item.original_task,"original_observation":item.original_observation}));
                    continue;
                }
            }
            if let Some(reason) = skip(c, &day, &item)? {
                skipped.push(json!({"target":item.case.target,"reason":reason,"source":item.case.source}));
                continue;
            }
            let id = work_handoffs::assign_relationship(
                c,
                &day,
                &now.to_rfc3339(),
                &item.case,
                item.fact.as_deref(),
                &item.brief,
            )
            .map_err(|e| anyhow::anyhow!("关系单写入失败：{}", e.1))?;
            assigned.push(json!({"task":id,"target":item.case.target,"fact":item.fact,"source":item.case.source,
                "original_task":item.original_task,"original_observation":item.original_observation}));
        }
        if s.kind=="unfollow_review" && include_legacy {
            let legacy=crate::relationship_parity::legacy_night(reader,s.due)?;
            legacy_summary=legacy.summary;
            scanned+=legacy.eligible.len();
            let current_protections=if legacy.eligible.is_empty() {BTreeMap::new()}
                else {current_unfollow_protections(reader,now)?};
            let mut uid_counts=BTreeMap::new();
            for item in &legacy.eligible {*uid_counts.entry(item.uid.clone()).or_insert(0usize)+=1;}
            for baseline in legacy.eligible {
                let target=&baseline.target;
                if let Some(hold)=permanent_unfollow_protection(target)
                    .or_else(||current_protections.get(target).copied()) {
                    skipped.push(json!({"target":target,"reason":hold.code(),"detail":hold.explanation(),"protected_until":hold.until()}));
                    continue;
                }
                if uid_counts.get(&baseline.uid).is_some_and(|n|*n>1) {
                    skipped.push(json!({"target":target,"reason":"legacy_shared_uid_requires_review","uid":baseline.uid}));
                    continue;
                }
                let stamped=DateTime::parse_from_rfc3339(&baseline.followed_at)?;
                let newer:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_observations
                    WHERE account=?1 AND target=?2 AND julianday(at)>=julianday(?3)
                    AND outcome IN ('followed_manually','unfollowed_manually','followback_confirmed','action_unknown'))",
                    params![relationship::ACCOUNT,target,stamped.to_rfc3339()],|r|r.get(0))?;
                let item=Item{fact:None,original_task:None,original_observation:None,
                    brief:format!("旧关注底账已核同一关注记录和 UID {}。只读核对当前仍关注及回关证据，回关未知就保留待核。此单不授权取关。",baseline.uid),
                    case:Draft{intent:"unfollow_review".into(),target:target.clone(),source:format!("https://x.com/{target}"),
                        rationale:format!("原关注底账 {} 第 {} 条，{}；当前派单不补做旧队列。",
                            baseline.archive_file,baseline.line,baseline.followed_at)}};
                let reason=if newer {Some("newer_workbench_relationship")} else {skip(c,&day,&item)?};
                if let Some(reason)=reason {
                    skipped.push(json!({"target":target,"reason":reason,"source":item.case.source}));
                    continue;
                }
                let id=work_handoffs::assign_relationship(c,&day,&now.to_rfc3339(),&item.case,None,&item.brief)
                    .map_err(|e|anyhow::anyhow!("历史底账复核单写入失败：{}",e.1))?;
                c.execute("INSERT INTO relationship_legacy_episodes(task,target,uid,followed_at,body) VALUES(?1,?2,?3,?4,?5)",
                    params![id,target,baseline.uid,baseline.followed_at,serde_json::to_string(&baseline)?])?;
                assigned.push(json!({"task":id,"target":target,"source":item.case.source,"baseline":"legacy_follow_ledger",
                    "uid":baseline.uid,"followed_at":baseline.followed_at}));
            }
        }
        if !assigned.is_empty() {
            "assigned"
        } else if source_complete == Some(false) {
            "source_incomplete"
        } else {
            "no_eligible"
        }
    } else {
        "awaiting_material"
    };
    if old.as_deref() == Some(state) {
        return Ok(());
    }
    let note = json!({"state":state,"kind":s.kind,"business_day":day,"due":due,
        "checked_at":now.with_timezone(&beijing()).to_rfc3339(),"snapshot_revision":rev,
        "account":relationship::ACCOUNT,"assignee":"采集","recipient":"统筹",
        "candidate_source_complete":source_complete,"eligible_before_dedup":scanned,"assigned":assigned,
        "skipped":skipped,"scope":"local_assignment_only","platform_actions_by_scheduler":0,
        "night_audit":"read_local_ledger_only","legacy_follow_baseline":legacy_summary});
    c.execute("INSERT INTO relationship_rounds (day,kind,due,snapshot_rev,state,body) VALUES(?1,?2,?3,?4,?5,?6)
        ON CONFLICT(kind,due,snapshot_rev) DO UPDATE SET state=excluded.state,body=excluded.body",
        params![day,s.kind,due,key,state,note.to_string()])?;
    Ok(())
}

pub(crate) fn run_managed(
    c: &Connection,
    reader: &Path,
    day: NaiveDate,
    kind: &'static str,
    due: DateTime<FixedOffset>,
    now: DateTime<Utc>,
    growth_update: Option<crate::relationship_parity::DispatchCapture>,
    include_legacy: bool,
) -> Result<Value> {
    let revision: i64 = c.query_row(
        "SELECT coalesce((SELECT rev FROM snapshots WHERE day=?1),0)",
        [day.to_string()],
        |r| r.get(0),
    )?;
    if kind == "follow_candidate" {
        let date = day.to_string();
        let plan = due.to_rfc3339();
        let prior: Option<(i64, Value)> = c
            .query_row(
                "SELECT snapshot_rev,body FROM relationship_rounds
            WHERE day=?1 AND kind=?2 AND due=?3 AND json_type(body,'$.growth_evidence')='object'
            ORDER BY snapshot_rev DESC LIMIT 1",
                params![date, kind, plan],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
            .map(|(rev, body)| Ok::<_, anyhow::Error>((rev, serde_json::from_str(&body)?)))
            .transpose()?;
        if growth_update.is_none() {
            if let Some((_, note)) = &prior {
                let mut note = note.clone();
                note["prior_slot"] = true.into();
                return Ok(note);
            }
        }
        let (version, policy) = if let Some((_, note)) = &prior {
            let version = note["strategy_version"]
                .as_i64()
                .context("原增长班缺策略版本")?;
            (version, crate::growth_policy::at_version(c, version)?)
        } else {
            let (version, policy, _) = crate::growth_policy::active(c)?;
            (version, policy)
        };
        let dir = reader.join(".scratch");
        let input = growth_update
            .unwrap_or_else(|| crate::relationship_parity::load_dispatch_capture(&dir));
        let evidence =
            crate::relationship_parity::dispatch_capture(&dir, &input, day, now, &policy);
        let mut skipped = evidence["skipped"].as_array().cloned().unwrap_or_default();
        let screened = evidence["candidates"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut assigned: Vec<Value> = vec![];
        if let Some(source) = evidence["thread"]
            .as_str()
            .filter(|_| evidence["status"] == "available")
        {
            for row in screened {
                let verdict = row["verdict"]
                    .as_str()
                    .unwrap_or("profile_or_relationship_unconfirmed");
                let target = row["handle"].as_str().context("增长证据缺对象")?;
                if verdict != "high" {
                    skipped.push(json!({"target":target,"reply":row["reply"],"reason":verdict}));
                    continue;
                }
                let uid = row["uid"].as_str().context("合格对象缺已核 UID")?;
                let reply = row["reply"].as_str().context("合格对象缺原回复")?;
                let previous:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_rounds rounds,
                    json_each(rounds.body,'$.assigned') item
                    WHERE rounds.kind='follow_candidate' AND json_type(rounds.body,'$.growth_evidence')='object'
                    AND (json_extract(item.value,'$.uid')=?1 OR json_extract(item.value,'$.target')=?2))",
                    params![uid,target],|r|r.get(0))?;
                if previous || assigned.iter().any(|item| item["uid"] == uid) {
                    skipped.push(json!({"target":target,"reply":reply,"reason":"growth_target_already_dispatched"}));
                    continue;
                }
                let item=Item { case:Draft{intent:"follow_candidate".into(),target:target.into(),source:source.into(),
                    rationale:format!("AI 原帖最新评论候选。证据 {}，策略版本 {version}，活跃回复样本 {}/{}。",
                        evidence["sha256"].as_str().unwrap_or_default(),row["replies"],row["sampled"])},
                    fact:None,original_task:None,original_observation:None,
                    brief:format!("对照原帖 {source} 与原回复 {reply}，核对对象 UID {uid}、关系和候选资格。只派人工复核，本单不授权关注。")};
                if let Some(reason) = skip(c, &date, &item)? {
                    skipped.push(json!({"target":target,"reply":reply,"reason":reason}));
                    continue;
                }
                let id = work_handoffs::assign_relationship(
                    c,
                    &date,
                    &now.to_rfc3339(),
                    &item.case,
                    None,
                    &item.brief,
                )
                .map_err(|e| anyhow::anyhow!("增长复核单写入失败：{}", e.1))?;
                assigned.push(
                    json!({"task":id,"target":target,"uid":uid,"source":source,"reply":reply}),
                );
            }
        }
        let newly_assigned = assigned.clone();
        if let Some((_, note)) = &prior {
            let mut combined = note["assigned"].as_array().cloned().unwrap_or_default();
            combined.extend(assigned);
            assigned = combined;
        }
        let complete = evidence["complete"] == true;
        let state = if !assigned.is_empty() {
            if complete {
                "assigned"
            } else {
                "growth_assigned_partial"
            }
        } else if complete {
            "no_eligible"
        } else {
            "growth_evidence_incomplete"
        };
        let report = json!({"state":state,"kind":kind,"business_day":date,"due":plan,
            "checked_at":now.with_timezone(&beijing()).to_rfc3339(),"snapshot_revision":revision,
            "strategy_version":version,"track":"growth","account":relationship::ACCOUNT,"assignee":"采集","recipient":"统筹",
            "growth_evidence":{"artifact":evidence["artifact"],"sha256":evidence["sha256"],"thread":evidence["thread"],
                "observed_at":evidence["observed_at"],"status":evidence["status"],"reason":evidence["reason"]},
            "candidate_source_complete":complete,
            "eligible_before_dedup":screened.iter().filter(|r|r["verdict"]=="high").count(),
            "screened":screened,"assigned":assigned,"newly_assigned":newly_assigned,"skipped":skipped,
            "editorial_sources_not_growth_candidates":true,"platform_actions_by_scheduler":0,"online_requests":0});
        let written = if let Some((original_revision, _)) = prior {
            c.execute(
                "UPDATE relationship_rounds SET state=?5,body=?6
                WHERE day=?1 AND kind=?2 AND due=?3 AND snapshot_rev=?4",
                params![
                    date,
                    kind,
                    plan,
                    original_revision,
                    state,
                    report.to_string()
                ],
            )?
        } else {
            c.execute(
                "INSERT INTO relationship_rounds(day,kind,due,snapshot_rev,state,body)
          VALUES(?1,?2,?3,?4,?5,?6)
          ON CONFLICT(kind,due,snapshot_rev) DO UPDATE SET state=excluded.state,body=excluded.body
          WHERE relationship_rounds.state IN ('awaiting_material','account_held')",
                params![date, kind, plan, revision, state, report.to_string()],
            )?
        };
        ensure!(written == 1, "已有原班回执，未覆盖先前派单结果");
        return Ok(report);
    }
    let previous = |c: &Connection| -> Result<Option<Value>> {
        let note: Option<String> = c
            .query_row(
                "SELECT body FROM relationship_rounds WHERE day=?1 AND kind=?2
                AND state NOT IN ('awaiting_material','account_held')
                AND (?2 <> 'follow_candidate' OR snapshot_rev=?3)
                ORDER BY due DESC,snapshot_rev DESC LIMIT 1",
                params![day.to_string(), kind, revision],
                |r| r.get(0),
            )
            .optional()?;
        note.map(|raw| -> Result<Value> {
            let mut v: Value = serde_json::from_str(&raw)?;
            v["prior_slot"] = json!(true);
            Ok(v)
        })
        .transpose()
    };
    if let Some(note) = previous(c)? {
        return Ok(note);
    }
    run(c, reader, &Slot { day, kind, due }, now,include_legacy)?;
    Ok(c.query_row(
        "SELECT body FROM relationship_rounds WHERE day=?1 AND kind=?2 AND due=?3
         AND snapshot_rev=CASE WHEN ?2='follow_candidate' THEN ?4 ELSE 0 END",
        params![day.to_string(), kind, due.to_rfc3339(), revision],
        |r| r.get::<_, String>(0),
    )
    .map(|raw| serde_json::from_str(&raw))??)
}

pub(crate) fn tick(db: &Path, reader: &Path, config: &Clock) -> Result<()> {
    let now = Utc::now();
    let slots = config.slots(now)?;
    if slots.is_empty() {
        return Ok(());
    }
    let mut c = crate::connection(db)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for s in slots {
        run(&tx, reader, &s, now,false)?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relationship_rounds_use_original_beijing_windows() {
        let config = Clock {
            from: NaiveDate::from_ymd_opt(2026, 11, 29).unwrap(),
            test_at: None,
        };
        let at = |s| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
        assert!(config
            .slots(at("2026-11-28T23:59:59+08:00"))
            .unwrap()
            .is_empty());
        let midnight = config.slots(at("2026-11-29T00:00:00+08:00")).unwrap();
        assert_eq!(midnight.len(), 1);
        assert_eq!(midnight[0].kind, "unfollow_review");
        assert_eq!(midnight[0].day.to_string(), "2026-11-28");
        let morning = config.slots(at("2026-11-29T09:30:00+08:00")).unwrap();
        assert_eq!(morning.len(), 2);
        assert_eq!(morning[1].kind, "follow_candidate");
        assert_eq!(morning[1].day.to_string(), "2026-11-29");
    }
}
