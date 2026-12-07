use super::{account_guard, guard, persist};
use crate::{invalid, ApiResult, App};
use anyhow::{ensure, Context, Result};
use axum::http::StatusCode;
use chrono::{DateTime, Duration, FixedOffset, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Input {
    Status,
    Next,
    Authorize {
        source_url: String,
        approval_reference: String,
    },
    Close {
        id: i64,
    },
    Claim {
        id: i64,
    },
    Check {
        id: i64,
        lease: String,
    },
    ResumeThread {
        id: i64,
        #[serde(default)]
        existing_source_url: Option<String>,
    },
    OriginalBindingMissing {
        id: i64,
    },
    Thread {
        id: i64,
        lease: String,
        thread: Value,
    },
    Complete {
        id: i64,
        lease: String,
        profiles: Map<String, Value>,
    },
    ProfileProgress {
        id: i64,
        lease: String,
        profiles: Map<String, Value>,
    },
    Stop {
        id: i64,
        lease: String,
        reason: String,
        #[serde(default)]
        profiles: Map<String, Value>,
    },
}

impl Input {
    pub(super) fn paired(&self) -> bool {
        !matches!(
            self,
            Self::Status | Self::Authorize { .. } | Self::Close { .. }
        )
    }
}

pub(super) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS growth_chrome_samples(
       id INTEGER PRIMARY KEY, day TEXT NOT NULL, task_run INTEGER NOT NULL, policy_version INTEGER NOT NULL,
       source_id TEXT NOT NULL UNIQUE, source_url TEXT NOT NULL, authorizer TEXT NOT NULL,
       approval_reference TEXT NOT NULL, authorized_at TEXT NOT NULL, phase TEXT NOT NULL,
       claimed_at TEXT, lease TEXT, thread TEXT, receipt TEXT);")?;
    Ok(())
}

fn local_now() -> DateTime<FixedOffset> {
    Utc::now().with_timezone(&FixedOffset::east_opt(28_800).unwrap())
}

fn read(c: &Connection, day: &str) -> Result<Value> {
    let run = round(c, day)?;
    let held = account_guard(c, "x-follow")?;
    let mut q = c.prepare(
        "SELECT id,source_url,phase,authorized_at,claimed_at,receipt FROM growth_chrome_samples
        WHERE day=?1 ORDER BY id DESC LIMIT 20",
    )?;
    let rows = q.query_map([day], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let samples=rows.map(|row| -> Result<Value> {
        let (id,url,phase,authorized,claimed,raw)=row?;
        let receipt:Option<Value>=raw.as_deref().map(serde_json::from_str).transpose()?;
        let sha=receipt.as_ref().and_then(|v|v["sha256"].as_str());
        let consumed:Option<(String,Option<i64>)>=if let Some(sha)=sha {
            c.query_row("SELECT state,json_array_length(body,'$.assigned') FROM relationship_rounds
              WHERE day=?1 AND kind='follow_candidate' AND json_extract(body,'$.growth_evidence.sha256')=?2
              ORDER BY snapshot_rev DESC LIMIT 1",params![day,sha],|r|Ok((r.get(0)?,r.get(1)?))).optional()?
        } else {None};
        Ok(json!({"id":id,"source_url":url,"phase":phase,"authorized_at":authorized,"claimed_at":claimed,
            "receipt":receipt,"same_round":consumed.map(|(state,assigned)|json!({"state":state,"assigned":assigned}))}))
    }).collect::<Result<Vec<_>>>()?;
    Ok(
        json!({"status":"chrome_growth","business_day":day,"run_id":run.map(|(id,_)|id),
        "online_hold":held.and_then(|v|v.get("stop").cloned()),"samples":samples}),
    )
}

fn round(c: &Connection, day: &str) -> Result<Option<(i64, i64)>> {
    let found=c.query_row("SELECT r.id,r.body FROM task_runs r JOIN task_configs cfg ON cfg.task=r.task
        WHERE r.task='relationship_follow' AND r.business_day=?1 AND r.slot_day=?1 AND cfg.enabled=1
        AND r.started IS NOT NULL AND r.finished IS NOT NULL AND r.status IN ('success','partial','empty')
        ORDER BY r.id DESC LIMIT 1",[day],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()?;
    found
        .map(|(id, body)| {
            let body: Value = serde_json::from_str(&body)?;
            let version = body["strategy_version"]
                .as_i64()
                .unwrap_or(crate::growth_policy::active(c)?.0);
            Ok((id, version))
        })
        .transpose()
}

fn source_url(url: &str) -> Option<(String, String)> {
    let (handle, id) = url
        .trim()
        .strip_prefix("https://x.com/")?
        .split_once("/status/")?;
    ((1..=15).contains(&handle.len())
        && handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && (15..=20).contains(&id.len())
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit()))
    .then(|| {
        (
            format!("https://x.com/{}/status/{id}", handle.to_ascii_lowercase()),
            id.into(),
        )
    })
}

fn active(c: &Connection, day: &str, run: i64) -> Result<()> {
    ensure!(
        round(c, day)?.map(|r| r.0) == Some(run),
        "当前不是已运行的原 09:30 关注班，或该班已关闭"
    );
    if let Some(stop) = guard(c)? {
        anyhow::bail!(
            "关注采样暂停：{}",
            stop["status"].as_str().unwrap_or("unavailable")
        );
    }
    Ok(())
}

fn require_previous_consumed(
    c: &Connection,
    app: &App,
    day: &str,
    now: DateTime<FixedOffset>,
) -> Result<()> {
    let input = crate::relationship_parity::load_dispatch_capture(&app.reader.join(".scratch"));
    if let Some((sha, raw)) = input.record() {
        let v: Value = serde_json::from_str(raw).context("当前增长原件不可读，先核对再采样")?;
        let observed = DateTime::parse_from_rfc3339(
            v["observed_at"]
                .as_str()
                .context("当前增长原件缺观测时间")?,
        )?;
        if observed
            .with_timezone(now.offset())
            .date_naive()
            .to_string()
            == day
        {
            let consumed:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_rounds
                WHERE day=?1 AND kind='follow_candidate' AND json_extract(body,'$.growth_evidence.sha256')=?2)",
                params![day,sha],|r|r.get(0))?;
            ensure!(consumed, "前一份本班原件尚未被 09:30 班签收");
            ensure!(
                now >= observed + Duration::seconds(24),
                "还未到前批的接续时间"
            );
            let open:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_cases k JOIN role_work w ON w.id=k.task
                WHERE k.account=?1 AND k.intent='follow_candidate' AND
                ((w.request_key LIKE 'relationship:follow_candidate:%' AND w.state<>'received')
                OR (SELECT outcome FROM relationship_observations WHERE task=k.task ORDER BY seq DESC LIMIT 1)='action_unknown'))",
                [crate::relationship::ACCOUNT],|r|r.get(0))?;
            ensure!(!open, "前批候选尚未签收或有未决办理，先回原单");
            if let Some(reason) = crate::relationship_parity::legacy_follow_turn_block(
                &app.reader.join(".scratch"),
                now,
            )? {
                anyhow::bail!("原关注班接续条件未满足：{reason}");
            }
        }
    } else {
        ensure!(
            !app.reader
                .join(".scratch/workbench-growth-capture.json")
                .try_exists()?,
            "增长原件已存在但不可读，先保留原件核对"
        );
    }
    Ok(())
}

struct Job {
    run: i64,
    version: i64,
    url: String,
    phase: String,
    lease: Option<String>,
    thread: Option<String>,
}
fn get(c: &Connection, day: &str, id: i64) -> Result<Job> {
    c.query_row("SELECT task_run,policy_version,source_url,phase,lease,thread FROM growth_chrome_samples WHERE day=?1 AND id=?2",
        params![day,id],|r|Ok(Job{run:r.get(0)?,version:r.get(1)?,url:r.get(2)?,phase:r.get(3)?,lease:r.get(4)?,thread:r.get(5)?}))
        .optional()?.context("没有由原岗放行的本单采样")
}

fn as_authors(
    c: &Connection,
    app: &App,
    topic: &str,
    replies: &[Value],
    version: i64,
    now: DateTime<FixedOffset>,
) -> Result<(Vec<String>, BTreeSet<String>)> {
    let policy = crate::growth_policy::at_version(c, version)?;
    let mut skip =
        crate::relationship_parity::legacy_skip(&app.reader.join(".scratch"), &Value::Null, now)?;
    let mut ids = c.prepare(
        "SELECT target FROM relationship_cases WHERE account=?1 AND intent='follow_candidate'",
    )?;
    for row in ids.query_map([crate::relationship::ACCOUNT], |r| r.get::<_, String>(0))? {
        skip.insert(row?);
    }
    let mut seen = BTreeSet::new();
    let authors = replies
        .iter()
        .filter_map(|r| {
            let (url, _) = source_url(r["url"].as_str()?)?;
            let author = url.strip_prefix("https://x.com/")?.split_once('/')?.0;
            let body = r["text"].as_str()?;
            (policy.eligible_reply(topic, author, r["verified"] == true, body)
                && !skip.contains(author)
                && seen.insert(author.to_owned()))
            .then(|| author.to_owned())
        })
        .take(3)
        .collect();
    Ok((authors, skip))
}

fn checked_profiles(
    c: &Connection,
    thread: &Value,
    version: i64,
    profiles: Map<String, Value>,
    now: DateTime<FixedOffset>,
) -> Result<Map<String, Value>> {
    let authors = thread["authors"].as_array().context("缺本单作者样本清单")?;
    ensure!(
        profiles.len() <= authors.len()
            && profiles
                .keys()
                .all(|author| authors.iter().any(|v| v.as_str() == Some(author))),
        "资料样本有原帖以外的对象"
    );
    let policy = crate::growth_policy::at_version(c, version)?;
    let mut checked = Map::new();
    for (author, profile) in profiles {
        let state = profile["state"].as_str().context("资料样本缺状态")?;
        if !matches!(state, "verified_follow_control" | "activity_incomplete") {
            ensure!(
                matches!(
                    state,
                    "already_followed"
                        | "profile_unconfirmed"
                        | "uid_unconfirmed"
                        | "loading"
                        | "wrong_page"
                        | "page_unconfirmed"
                        | "account_unconfirmed"
                        | "response_incomplete"
                        | "original_tab_unconfirmed"
                        | "browser_tab_error"
                ),
                "资料样本状态不明确"
            );
            checked.insert(author, json!({"state":state}));
            continue;
        }
        let uid = profile["uid"]
            .as_str()
            .filter(|uid| {
                (1..=24).contains(&uid.len())
                    && !uid.starts_with('0')
                    && uid.bytes().all(|c| c.is_ascii_digit())
            })
            .context("资料样本缺可核 UID")?;
        ensure!(profile["already_followed"] == false, "资料页关系状态未核清");
        let rows = profile["rows"].as_array().context("资料页缺活动样本")?;
        ensure!(rows.len() <= 60, "资料页活动样本超出原可见范围");
        let mut seen = BTreeSet::new();
        let rows=rows.iter().filter_map(|row|{
            let id=row["id"].as_str()?;
            let at=DateTime::parse_from_rfc3339(row["timestamp"].as_str()?).ok()?;
            if at>now || !(15..=20).contains(&id.len())||!id.bytes().all(|n|n.is_ascii_digit())||!seen.insert(id) {return None;}
            let reply=row["reply"].as_bool()?;
            let peer=row["peer"].as_str().filter(|peer|(1..=15).contains(&peer.len())&&
                peer.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_'));
            Some(json!({"id":id,"timestamp":at,"reply":reply&&peer.is_some(),"peer":peer}))
        }).take(policy.sample_limit).collect::<Vec<_>>();
        let activity_end = profile["activity_end"].as_str().filter(|v| {
            matches!(*v, "sample_limit" | "no_new_posts" | "scroll_limit" | "deadline"
                | "document_changed" | "interrupted" | "scroll_unconfirmed")
        });
        checked.insert(
            author,
            json!({"state":state,"uid":uid,"already_followed":false,"rows":rows,"activity_end":activity_end}),
        );
    }
    Ok(checked)
}

fn profile_report(thread: &Value, checked: &Map<String, Value>, min_samples: usize) -> Value {
    let authors = thread["authors"].as_array().map(Vec::as_slice).unwrap_or_default();
    let gaps: Vec<_> = authors.iter().filter_map(|a| {
        let author = a.as_str()?;
        let row = checked.get(author);
        let state = row.and_then(|r| r["state"].as_str()).unwrap_or("not_read");
        let samples = row.and_then(|r| r["rows"].as_array()).map_or(0, Vec::len);
        let state = match state {
            "verified_follow_control" if samples < min_samples => "sample_insufficient",
            "verified_follow_control" | "already_followed" => return None,
            state => state,
        };
        Some(json!({"author":author,"state":state,"samples":samples,
            "reason":row.and_then(|r|r["activity_end"].as_str())}))
    }).collect();
    let count = checked.values().filter(|row| matches!(
        row["state"].as_str(),Some("verified_follow_control" | "already_followed"))).count();
    json!({"planned":authors.len(),"read":count,"gaps":gaps})
}

fn recorded_profiles(thread: &Value) -> Map<String, Value> {
    thread["recorded_profiles"].as_object().cloned().unwrap_or_default()
}

fn merge_profiles(recorded: &mut Map<String, Value>, incoming: Map<String, Value>) {
    for (author, value) in incoming {
        recorded.entry(author).or_insert(value);
    }
}

fn apply_inner(app: &App, day: &str, actor: &str, input: Input) -> Result<Value> {
    ensure!(
        app.daily && actor == "采集",
        "仅日常工作台原采集岗可操作增长素材"
    );
    let mut c = crate::connection(&app.db)?;
    if matches!(input, Input::Status) {
        return read(&c, day);
    }
    let now = local_now();
    ensure!(
        day == now.date_naive().to_string()
            || matches!(&input, Input::Check { .. } | Input::Stop { .. }),
        "只能为当前北京时间业务日采样"
    );
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let value = match input {
        Input::Status => unreachable!(),
        Input::Next => {
            let pending: Option<(i64, String, i64)> = tx.query_row(
                "SELECT id,phase,task_run FROM growth_chrome_samples WHERE day=?1
                 AND phase IN ('authorized','thread_pending','profiles_pending')
                 ORDER BY phase='authorized',id LIMIT 1",
                [day], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
            ).optional()?;
            let job = match pending {
                Some((id, phase, run))
                    if phase != "authorized" ||
                        (round(&tx, day)?.map(|row| row.0) == Some(run) && guard(&tx)?.is_none()) =>
                    Some(json!({"id":id,"phase":phase})),
                _ => None,
            };
            json!({"status":"growth_dispatch","business_day":day,"job":job})
        }

        Input::Authorize {
            source_url: url,
            approval_reference,
        } => {
            let (url, post) =
                source_url(&url).context("请选择获准的 X 原帖永久链接，不要附查询参数")?;
            let note = approval_reference.trim();
            ensure!(
                !note.is_empty() && note.chars().count() <= 200,
                "请记明这条原帖的来源或放行依据"
            );
            let (run, version) =
                round(&tx, day)?.context("今天的 09:30 关注班尚未运行，或该班已关闭")?;
            active(&tx, day, run)?;
            let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM growth_browser_threads WHERE post_id=?1
                UNION SELECT 1 FROM growth_chrome_samples WHERE source_id=?1
                UNION SELECT 1 FROM relationship_rounds WHERE json_extract(body,'$.growth_evidence.thread') LIKE '%/status/'||?1)",
                [&post],|r|r.get(0))?;
            ensure!(!exists, "同一原帖已有采样或已领取，不再重开");
            tx.execute("INSERT INTO growth_chrome_samples(day,task_run,policy_version,source_id,source_url,
                authorizer,approval_reference,authorized_at,phase) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'authorized')",
                params![day,run,version,post,url,actor,note,now.to_rfc3339()])?;
            json!({"status":"authorized","id":tx.last_insert_rowid(),"source_url":url,"run":run})
        }
        Input::Close { id } => {
            let job = get(&tx, day, id)?;
            ensure!(
                matches!(
                    job.phase.as_str(),
                    "authorized" | "thread_pending" | "profiles_pending"
                ),
                "本单已经结束"
            );
            let reason = if job.phase == "authorized" {
                "closed_before_browser_claim"
            } else {
                "closed_without_complete_observation"
            };
            let receipt = json!({"status":"stopped","reason":reason,"actor":actor,"parent_run":job.run,
                "thread":job.url,"finished_at":now.to_rfc3339(),"platform_actions":0});
            tx.execute("UPDATE growth_chrome_samples SET phase='stopped',receipt=?2,lease=NULL WHERE id=?1",
                params![id,receipt.to_string()])?;
            receipt
        }
        Input::Claim { id } => {
            let job = get(&tx, day, id)?;
            if job.phase != "authorized" {
                return Ok(json!({"status":"observation_already_claimed","phase":job.phase}));
            }
            active(&tx, day, job.run)?;
            require_previous_consumed(&tx, app, day, now)?;
            let in_flight: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM growth_chrome_samples
                 WHERE day=?1 AND phase IN ('thread_pending','profiles_pending'))",
                [day], |r| r.get(0),
            )?;
            ensure!(!in_flight, "本班已有在办的采样");
            let lease: String =
                tx.query_row("SELECT lower(hex(randomblob(24)))", [], |r| r.get(0))?;
            let (_, post) = source_url(&job.url).context("原帖链接不可用")?;
            tx.execute(
                "INSERT INTO growth_browser_threads VALUES(?1,?2,?3,?4)",
                params![post, day, format!("chrome-{id}"), job.url],
            )?;
            tx.execute("UPDATE growth_chrome_samples SET phase='thread_pending',lease=?2,claimed_at=?3 WHERE id=?1",
                params![id,lease,now.to_rfc3339()])?;
            json!({"status":"thread_pending","id":id,"lease":lease,"source_url":job.url,
                "account":crate::relationship::ACCOUNT})
        }
        Input::Check { id, lease } => {
            let job = get(&tx, day, id)?;
            if matches!(job.phase.as_str(), "captured" | "stopped" | "access_stop") {
                return Ok(json!({"status":job.phase,"dispatch":"terminal"}));
            }
            ensure!(
                job.lease.as_deref() == Some(&lease)
                    && matches!(job.phase.as_str(), "thread_pending" | "profiles_pending"),
                "此采样没有可续读的同一领取凭证"
            );
            if day != now.date_naive().to_string()
                || round(&tx, day)?.map(|row| row.0) != Some(job.run) {
                return Ok(json!({"status":job.phase,"dispatch":"round_closed"}));
            }
            if let Some(stop) = guard(&tx)? {
                return Ok(json!({"status":job.phase,"dispatch":stop["status"],"stop":stop["stop"]}));
            }
            let thread = job
                .thread
                .as_deref()
                .map(serde_json::from_str::<Value>)
                .transpose()?.unwrap_or(Value::Null);
            let sample_limit = crate::growth_policy::at_version(&tx, job.version)?.sample_limit;
            json!({"status":job.phase,"authors":thread["authors"],"sample_limit":sample_limit,
                "recorded_profiles":recorded_profiles(&thread)})
        }
        Input::ResumeThread { id, existing_source_url } => {
            let job = get(&tx, day, id)?;
            ensure!(matches!(job.phase.as_str(), "thread_pending" | "profiles_pending") && job.lease.is_some(),
                "仅能续读已领取且未结束的采样单");
            active(&tx, day, job.run)?;
            let authors = job.thread.as_deref().map(serde_json::from_str::<Value>).transpose()?
                .map(|thread| thread["authors"].clone());
            let mut result = json!({"status":job.phase,"id":id,"source_url":job.url,
                "authors":authors,"account":crate::relationship::ACCOUNT});
            if let Some(url) = existing_source_url {
                ensure!(url == job.url, "现有标签不是本单登记的原帖");
                let lease: String =
                    tx.query_row("SELECT lower(hex(randomblob(24)))", [], |r| r.get(0))?;
                tx.execute("UPDATE growth_chrome_samples SET lease=?2 WHERE id=?1", params![id, lease])?;
                result["lease"] = json!(lease);
            }
            result
        }
        Input::OriginalBindingMissing { id } => {
            let job = get(&tx, day, id)?;
            if !matches!(job.phase.as_str(), "thread_pending" | "profiles_pending") {
                return Ok(json!({"status":job.phase}));
            }
            let claimed: String = tx.query_row(
                "SELECT claimed_at FROM growth_chrome_samples WHERE id=?1", [id], |r| r.get(0),
            )?;
            if now - DateTime::parse_from_rfc3339(&claimed)? < Duration::minutes(2) {
                return Ok(json!({"status":job.phase,"reason":"original_tab_unconfirmed"}));
            }
            let thread = job.thread.as_deref().map(serde_json::from_str::<Value>).transpose()?.unwrap_or(Value::Null);
            let partial = recorded_profiles(&thread);
            let report = profile_report(&thread, &partial,
                crate::growth_policy::at_version(&tx, job.version)?.min_samples);
            let receipt = json!({"status":"stopped","reason":"original_tab_unconfirmed","parent_run":job.run,
                "thread":job.url,"profile_report":report,"partial_profiles":partial,
                "finished_at":now.to_rfc3339(),"platform_actions":0});
            tx.execute("UPDATE growth_chrome_samples SET phase='stopped',receipt=?2,lease=NULL WHERE id=?1",
                params![id,receipt.to_string()])?;
            receipt
        }
        Input::Thread { id, lease, thread } => {
            let job = get(&tx, day, id)?;
            ensure!(
                job.lease.as_deref() == Some(&lease) && job.phase == "thread_pending",
                "原帖采样阶段已变化"
            );
            active(&tx, day, job.run)?;
            ensure!(
                thread["account"] == crate::relationship::ACCOUNT
                    && thread["sort"] == "latest_confirmed"
                    && thread["url"] == job.url,
                "缺同账号、精确原帖或可见的最新排序证据"
            );
            let topic = thread["text"]
                .as_str()
                .filter(|s| !s.is_empty() && s.chars().count() <= 2000)
                .context("缺原帖正文")?;
            let policy = crate::growth_policy::at_version(&tx, job.version)?;
            ensure!(policy.matches_topic(topic), "原帖正文未通过本班 AI 话题规则");
            let raw = thread["replies"].as_array().context("缺当前可见回复")?;
            ensure!(raw.len() <= 60, "来源回复超出原可见范围");
            let mut seen = BTreeSet::new();
            let replies = raw
                .iter()
                .map(|r| -> Result<Value> {
                    let (url, id) = source_url(r["url"].as_str().unwrap_or_default())
                        .context("回复缺永久链接")?;
                    ensure!(url != job.url && seen.insert(id), "回复重复或等于原帖");
                    let text = r["text"]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.chars().count() <= 2000)
                        .context("缺回复文本")?;
                    let verified = r["verified"].as_bool().context("缺认证观察结果")?;
                    Ok(json!({"url":url,"text":text,"verified":verified}))
                })
                .collect::<Result<Vec<_>>>()?;
            let (authors, skip) = as_authors(&tx, app, topic, &replies, job.version, now)?;
            let saved = json!({"url":job.url,"text":topic,"sort":"latest_confirmed","replies":replies,
                "unverified_reply_context":thread["context_unconfirmed"].as_u64().unwrap_or(0),
                "authors":authors,"exclusions":skip,"observed_at":now.to_rfc3339()});
            tx.execute(
                "UPDATE growth_chrome_samples SET phase='profiles_pending',thread=?2 WHERE id=?1",
                params![id, saved.to_string()],
            )?;
            json!({"status":"profiles_pending","authors":authors,"sample_limit":policy.sample_limit})
        }
        Input::ProfileProgress { id, lease, profiles } => {
            let job = get(&tx, day, id)?;
            ensure!(job.lease.as_deref() == Some(&lease) && job.phase == "profiles_pending",
                "原采样已结束或不是采样资料阶段");
            let mut thread: Value =
                serde_json::from_str(job.thread.as_deref().context("缺本单已核原帖")?)?;
            let mut recorded = recorded_profiles(&thread);
            merge_profiles(&mut recorded, checked_profiles(&tx, &thread, job.version, profiles, now)?);
            thread["recorded_profiles"] = json!(recorded);
            tx.execute("UPDATE growth_chrome_samples SET thread=?2 WHERE id=?1",params![id,thread.to_string()])?;
            json!({"status":"profiles_pending","recorded_profiles":recorded})
        }
        Input::Complete {
            id,
            lease,
            profiles,
        } => {
            let job = get(&tx, day, id)?;
            ensure!(
                job.lease.as_deref() == Some(&lease) && job.phase == "profiles_pending",
                "原采样已结束或不是采样资料阶段"
            );
            active(&tx, day, job.run)?;
            require_previous_consumed(&tx, app, day, now)?;
            let thread: Value =
                serde_json::from_str(job.thread.as_deref().context("缺本单已核原帖")?)?;
            let mut checked = recorded_profiles(&thread);
            merge_profiles(&mut checked, checked_profiles(&tx, &thread, job.version, profiles, now)?);
            let report = profile_report(&thread, &checked,
                crate::growth_policy::at_version(&tx, job.version)?.min_samples);
            let captured = json!({"schema":"yangmao.growth.visible.v1","account":crate::relationship::ACCOUNT,
                "observed_at":now.to_rfc3339(),"thread":{"url":job.url,"text":thread["text"],"sort":"latest_confirmed"},
                "replies":thread["replies"],"profiles":checked,"batch_skip":{"queue_items":thread["exclusions"]},
                "coverage":"bounded_visible_batch"});
            let sha = persist(&tx, &app.reader, &captured)?;
            let receipt = json!({"status":"captured","source":"workbench_chrome","parent_run":job.run,
                "policy_version":job.version,"thread":job.url,"sha256":sha,"finished_at":now.to_rfc3339(),
                "reply_count":thread["replies"].as_array().map_or(0,Vec::len),
                "unverified_reply_context":thread["unverified_reply_context"],
                "profile_count":report["read"],"profile_report":report,"business_day":day,"platform_actions":0});
            tx.execute("UPDATE growth_chrome_samples SET phase='captured',receipt=?2,lease=NULL WHERE id=?1",params![id,receipt.to_string()])?;
            tx.execute(
                "INSERT INTO growth_browser_batches VALUES(?1,?2,?3,?4,?4,?5)",
                params![
                    day,
                    format!("chrome-{id}"),
                    job.run,
                    now.to_rfc3339(),
                    receipt.to_string()
                ],
            )?;
            receipt
        }
        Input::Stop { id, lease, reason, profiles } => {
            let job = get(&tx, day, id)?;
            ensure!(
                job.lease.as_deref() == Some(&lease)
                    && matches!(job.phase.as_str(), "thread_pending" | "profiles_pending"),
                "没有可结束的同一采样"
            );
            let remote = matches!(
                reason.as_str(),
                "login" | "challenge" | "forbidden" | "rate_limit"
            );
            ensure!(
                remote
                    || matches!(
                        reason.as_str(),
                        "wrong_page" | "wrong_account" | "topic_unconfirmed" | "operator_cancelled"
                            | "latest_sort_unconfirmed" | "thread_not_ready" | "browser_tab_error"
                            | "account_unconfirmed" | "page_unconfirmed" | "thread_unconfirmed"
                            | "loading"
                            | "original_tab_unconfirmed" | "round_closed" | "existing_access_stop"
                    ),
                "不识别的结束原因"
            );
            if remote && account_guard(&tx, "x-follow")?.is_none() {
                crate::browser_work::record_observed_stop(
                    &tx,
                    crate::relationship::ACCOUNT,
                    0,
                    &reason,
                    "x-follow",
                    "x_growth_sources",
                    "Chrome 增长采样",
                    &Value::Null,
                )?;
            }
            let phase = if remote || reason == "existing_access_stop" { "access_stop" } else { "stopped" };
            let thread = job.thread.as_deref().map(serde_json::from_str::<Value>).transpose()?;
            let (partial, report) = if let Some(thread) = thread {
                let mut checked = recorded_profiles(&thread);
                merge_profiles(&mut checked, checked_profiles(&tx, &thread, job.version, profiles, now)?);
                let report = profile_report(&thread, &checked,
                    crate::growth_policy::at_version(&tx, job.version)?.min_samples);
                (json!(checked), report)
            } else {
                ensure!(profiles.is_empty(), "原帖未核，不能交回资料样本");
                (Value::Null, Value::Null)
            };
            let receipt = json!({"status":phase,"reason":reason,"parent_run":job.run,"thread":job.url,
                "profile_report":report,"partial_profiles":partial,
                "finished_at":now.to_rfc3339(),"platform_actions":0});
            tx.execute(
                "UPDATE growth_chrome_samples SET phase=?2,receipt=?3,lease=NULL WHERE id=?1",
                params![id, phase, receipt.to_string()],
            )?;
            receipt
        }
    };
    tx.commit()?;
    Ok(value)
}

pub(super) fn apply(app: &App, day: &str, actor: &str, input: Input) -> ApiResult<Value> {
    apply_inner(app, day, actor, input).map_err(|e| invalid(StatusCode::CONFLICT, &e.to_string()))
}
