use crate::{invalid, ApiResult};
use anyhow::{ensure, Context, Result};
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub(super) const TASK: &str = "x_short_local_dispatch";
const ACCOUNT: &str = "@example_workbench_account";

// Ordinary short posts only. Both the immutable package and its layout can
// identify target relations; neither should ever fall into the original-post budget.
const ORDINARY: &str = "j.purpose='publish'
    AND coalesce(json_type(j.package,'$.post_relation'),'null')='null'
    AND NOT EXISTS(SELECT 1 FROM draft_layouts l WHERE l.day=j.day AND l.channel='x'
        AND l.fact=json_extract(j.package,'$.fact') AND l.rev=j.rev
        AND coalesce(json_type(l.body,'$.post_relation'),'null')<>'null')";

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Limits {
    rolling_24h_limit: usize,
    rolling_1h_limit: usize,
    min_interval_seconds: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            rolling_24h_limit: 60,
            rolling_1h_limit: 20,
            min_interval_seconds: 180,
        }
    }
}

impl Limits {
    pub(super) fn valid(&self) -> bool {
        let source = Self::default();
        (1..=source.rolling_24h_limit).contains(&self.rolling_24h_limit)
            && (1..=source.rolling_1h_limit.min(self.rolling_24h_limit))
                .contains(&self.rolling_1h_limit)
            && (source.min_interval_seconds..=86_400).contains(&self.min_interval_seconds)
    }
    pub(super) fn ranges() -> Value {
        let source = Self::default();
        json!({"rolling_24h_limit":[1,source.rolling_24h_limit],
            "rolling_1h_limit":[1,source.rolling_1h_limit],
            "min_interval_seconds":[source.min_interval_seconds,86_400]})
    }
}

pub(super) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS x_short_post_budget_decisions(
        job INTEGER PRIMARY KEY REFERENCES browser_extension_jobs(id),
        account TEXT NOT NULL, intent_at TEXT NOT NULL, parameter_version INTEGER NOT NULL,
        parameters TEXT NOT NULL);",
    )?;
    Ok(())
}

fn stamp(raw: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(raw)?.with_timezone(&Utc))
}

fn current(c: &Connection) -> Result<(i64, Limits)> {
    let (version, limits) = match super::current(c, TASK)? {
        Some((version, _, _, _, raw)) => (version, serde_json::from_str(&raw)?),
        None => (0, Limits::default()),
    };
    ensure!(limits.valid(), "短帖预算参数不在有效范围内");
    Ok((version, limits))
}

struct Usage {
    day: Vec<DateTime<Utc>>,
    hour: Vec<DateTime<Utc>>,
    confirmed_24h: usize,
    confirmed_1h: usize,
    unresolved: usize,
    queued: u64,
    due: u64,
    preparing: u64,
    claimed_at: Option<DateTime<Utc>>,
}

fn usage(c: &Connection, now: DateTime<Utc>) -> Result<Usage> {
    let now_iso = now.to_rfc3339();
    let (queued,due,preparing,claimed_at):(u64,u64,u64,Option<String>)=
        c.query_row(&format!("SELECT
            count(CASE WHEN j.state='queued' THEN 1 END),
            count(CASE WHEN j.state='queued' AND julianday(coalesce(j.due_at,j.granted_at))<=julianday(?1) THEN 1 END),
            count(CASE WHEN j.state='preparing' THEN 1 END),
            min(CASE WHEN j.state='preparing' THEN j.claimed_at END)
            FROM browser_extension_jobs j WHERE {ORDINARY}
            AND j.intent_at IS NULL AND julianday(j.deadline)>julianday(?1)"),
            [&now_iso],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let mut out = Usage {
        day: Vec::new(),
        hour: Vec::new(),
        confirmed_24h: 0,
        confirmed_1h: 0,
        unresolved: 0,
        queued,
        due,
        preparing,
        claimed_at: claimed_at.as_deref().map(stamp).transpose()?,
    };
    let cutoff = now - Duration::hours(24);
    let last_hour = now - Duration::hours(1);
    let mut q = c.prepare(&format!(
        "SELECT j.intent_at,j.state FROM browser_extension_jobs j
        WHERE {ORDINARY} AND j.intent_at IS NOT NULL
        AND (j.state<>'confirmed' OR julianday(j.intent_at)>=julianday(?1))"
    ))?;
    let rows = q.query_map([cutoff.to_rfc3339()], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (raw, state) = row?;
        let t = stamp(&raw).context("原短帖出手时间无法核实")?;
        let confirmed = state == "confirmed";
        if !confirmed {
            out.unresolved += 1;
        }
        if t > cutoff {
            out.day.push(t);
            out.confirmed_24h += usize::from(confirmed);
            if t > last_hour {
                out.hour.push(t);
                out.confirmed_1h += usize::from(confirmed);
            }
        }
    }
    out.day.sort_unstable();
    out.hour.sort_unstable();
    Ok(out)
}

struct Decision {
    next: DateTime<Utc>,
    reasons: Vec<&'static str>,
    cold_start: bool,
}

fn decide(
    used: &Usage,
    limits: &Limits,
    now: DateTime<Utc>,
    claimed_at: Option<DateTime<Utc>>,
) -> Decision {
    let cold_start = used.day.is_empty();
    let anchor = used.day.last().copied().or(claimed_at).unwrap_or(now);
    let spacing = anchor + Duration::seconds(limits.min_interval_seconds);
    let mut next = now.max(spacing);
    let mut reasons = Vec::new();
    if spacing > now {
        reasons.push(if cold_start {
            "cold_start_interval"
        } else {
            "minimum_interval"
        });
    }
    for (rows, limit, span, reason) in [
        (
            used.day.as_slice(),
            limits.rolling_24h_limit,
            Duration::hours(24),
            "rolling_24h_limit",
        ),
        (
            used.hour.as_slice(),
            limits.rolling_1h_limit,
            Duration::hours(1),
            "rolling_1h_limit",
        ),
    ] {
        // If a policy change leaves more than the cap in the window, enough
        // stamps must age out to leave one seat, not just the oldest one.
        if rows.len() >= limit {
            next = next.max(rows[rows.len() - limit] + span);
            reasons.push(reason);
        }
    }
    Decision {
        next,
        reasons,
        cold_start,
    }
}

pub(super) fn overview(c: &Connection, now: DateTime<Utc>) -> Result<Value> {
    let (version, limits) = current(c)?;
    let used = usage(c, now)?;
    let view = decide(&used, &limits, now, used.claimed_at);
    let applied = c
        .query_row(
            "SELECT job,intent_at,parameter_version FROM x_short_post_budget_decisions
        ORDER BY intent_at DESC,job DESC LIMIT 1",
            [],
            |r| {
                Ok(
                    json!({"job":r.get::<_,i64>(0)?,"intent_at":r.get::<_,String>(1)?,
            "parameter_version":r.get::<_,i64>(2)?}),
                )
            },
        )
        .optional()?;
    Ok(
        json!({"account":ACCOUNT,"scope":"workbench_extension_original_posts",
        "action":"post","as_of":now.to_rfc3339(),"parameter_version":version,"last_applied":applied,
        "queued":used.queued,"due":used.due,"preparing":used.preparing,"unresolved":used.unresolved,
        "windows":{"rolling_24h":{"used":used.day.len(),"confirmed":used.confirmed_24h,
            "unresolved":used.day.len()-used.confirmed_24h,"remaining":limits.rolling_24h_limit.saturating_sub(used.day.len())},
            "rolling_1h":{"used":used.hour.len(),"confirmed":used.confirmed_1h,
            "unresolved":used.hour.len()-used.confirmed_1h,"remaining":limits.rolling_1h_limit.saturating_sub(used.hour.len())}},
        "next_allowed_at":view.next.to_rfc3339(),
        "next_allowed_is_estimate":view.cold_start && used.claimed_at.is_none(),
        "reasons":view.reasons,"last_intent_at":used.day.last().map(|v|v.to_rfc3339())}),
    )
}

pub(crate) fn for_claim(
    c: &Connection,
    now: DateTime<Utc>,
    claimed_at: Option<DateTime<Utc>>,
    deadline: DateTime<Utc>,
) -> Result<Value> {
    let (version, limits) = current(c)?;
    let used = usage(c, now)?;
    let view = decide(&used, &limits, now, claimed_at);
    let fits = view.next < deadline;
    Ok(
        json!({"allowed":view.next<=now && fits,"can_fit_window":fits,
        "may_prepare":fits && (view.next<=now || (view.cold_start && claimed_at.is_none())),
        "next_allowed_at":view.next.to_rfc3339(),"reasons":view.reasons,"parameter_version":version}),
    )
}

pub(crate) fn admit_intent(tx: &Transaction<'_>, job: i64, now: DateTime<Utc>) -> ApiResult<()> {
    let conflict = |s| invalid(StatusCode::CONFLICT, s);
    let readback:Option<(Option<String>,String)>=tx.query_row(&format!("SELECT j.claimed_at,j.deadline
        FROM browser_extension_jobs j WHERE j.id=?1 AND {ORDINARY} AND j.state='preparing' AND j.intent_at IS NULL"),
        [job],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(anyhow::Error::from)?;
    let Some((Some(claimed_at), deadline)) = readback else {
        return Err(conflict("这张单不是可出手的普通短帖，或已有提交意图"));
    };
    let deadline = stamp(&deadline)?;
    let claimed_at = stamp(&claimed_at)?;
    let (version, limits) = current(tx)?;
    let used = usage(tx, now)?;
    let view = decide(&used, &limits, now, Some(claimed_at));
    if view.next >= deadline {
        return Err(conflict("本单执行窗口内已无短帖发布预算"));
    }
    if view.next > now {
        return Err(conflict(&format!(
            "短帖预算尚未到时，最早 {}",
            view.next
                .with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap())
                .to_rfc3339()
        )));
    }
    tx.execute("INSERT INTO x_short_post_budget_decisions(job,account,intent_at,parameter_version,parameters)
        VALUES(?1,?2,?3,?4,?5)",params![job,ACCOUNT,now.to_rfc3339(),version,
        serde_json::to_string(&limits).map_err(anyhow::Error::from)?]).map_err(anyhow::Error::from)?;
    Ok(())
}
