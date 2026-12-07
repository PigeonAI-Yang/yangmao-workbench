use crate::{connection, invalid, same_host, valid_day, ApiError, ApiResult, App};
use anyhow::Result;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, FixedOffset, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS simulation_calendar (
      day TEXT NOT NULL,fact TEXT NOT NULL,channel TEXT NOT NULL,rev INTEGER NOT NULL,
      due TEXT NOT NULL,deadline TEXT NOT NULL,issuer TEXT NOT NULL,digest TEXT NOT NULL,
      state TEXT NOT NULL,created_at TEXT NOT NULL,modified_at TEXT NOT NULL,
      PRIMARY KEY(day,fact,channel,rev),
      FOREIGN KEY(day,fact,channel,rev) REFERENCES draft_reviews(day,fact,channel,rev));
      CREATE TABLE IF NOT EXISTS simulation_pauses(channel TEXT PRIMARY KEY,reason TEXT NOT NULL,changed_at TEXT NOT NULL);")?;
    Ok(())
}
fn sql(e: rusqlite::Error) -> ApiError {
    anyhow::Error::from(e).into()
}
fn conflict(msg: &str) -> ApiError {
    invalid(StatusCode::CONFLICT, msg)
}
fn exists(db: &Connection, q: &str, key: &crate::review::Key, rev: i64) -> Result<bool> {
    Ok(db.query_row(q, params![key.0, key.1, key.2, rev], |r| r.get(0))?)
}
pub(crate) fn has_slot(db: &Connection, key: &crate::review::Key, rev: i64) -> Result<bool> {
    exists(db,"SELECT EXISTS(SELECT 1 FROM simulation_calendar WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4)",key,rev)
}
pub(crate) fn paused(db: &Connection, channel: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM simulation_pauses WHERE channel=?1)",
        [channel],
        |r| r.get(0),
    )?)
}

fn view(db: &Connection, day: &str) -> Result<Value> {
    let mut q=db.prepare("SELECT s.fact,s.channel,s.rev,s.due,s.deadline,s.issuer,s.state,
       s.created_at,s.modified_at,v.title,p.job_id,p.confirmed_at FROM simulation_calendar s
       JOIN draft_versions v USING(day,fact,channel,rev)
       LEFT JOIN simulated_publications p USING(day,fact,channel,rev) WHERE s.day=?1 ORDER BY s.due,s.channel,s.fact")?;
    let entries=q.query_map([day],|r|Ok(json!({"fact":r.get::<_,String>(0)?,"channel":r.get::<_,String>(1)?,
        "revision":r.get::<_,i64>(2)?,"due":r.get::<_,String>(3)?,"deadline":r.get::<_,String>(4)?,"issuer":r.get::<_,String>(5)?,
        "state":r.get::<_,String>(6)?,"created_at":r.get::<_,String>(7)?,"changed_at":r.get::<_,String>(8)?,
        "title":r.get::<_,String>(9)?,"job_id":r.get::<_,Option<String>>(10)?,"confirmed_at":r.get::<_,Option<String>>(11)?,
        "account":"本地模拟","action":"模拟发布"})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut pauses =
        db.prepare("SELECT channel,reason,changed_at FROM simulation_pauses ORDER BY channel")?;
    let pauses = pauses
        .query_map([], |r| {
            Ok(
                json!({"channel":r.get::<_,String>(0)?,"reason":r.get::<_,String>(1)?,
        "at":r.get::<_,String>(2)?}),
            )
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"entries":entries,"pauses":pauses,"mode":"simulation","timezone":"Asia/Shanghai"}))
}
pub async fn read(
    State(app): State<Arc<App>>,
    Path(day): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &headers)?;
    valid_day(&day)?;
    Ok(Json(view(&connection(&app.db)?, &day)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Queue,
    Cancel,
    Manual,
    RunDue,
    Pause,
    Unpause,
}
#[derive(Deserialize)]
pub struct Request {
    action: Action,
    channel: String,
    fact: Option<String>,
    revision: Option<i64>,
    due: Option<String>,
    deadline: Option<String>,
    note: Option<String>,
}

fn beijing(value: Option<String>) -> ApiResult<DateTime<FixedOffset>> {
    value
        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .filter(|v| v.offset().local_minus_utc() == 8 * 3600)
        .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "排期时间须带北京时间 +08:00"))
}

fn resolve_due(
    tx: &Transaction<'_>,
    key: &crate::review::Key,
    rev: i64,
    due: &str,
    end: &str,
    digest: &str,
    now: DateTime<Utc>,
) -> ApiResult<&'static str> {
    let due = DateTime::parse_from_rfc3339(due).map_err(anyhow::Error::from)?;
    let deadline = DateTime::parse_from_rfc3339(end).map_err(anyhow::Error::from)?;
    if now >= deadline {
        return Ok("expired");
    }
    let current: Option<i64> = tx
        .query_row(
            "SELECT max(rev) FROM draft_versions WHERE day=?1 AND fact=?2 AND channel=?3",
            params![key.0, key.1, key.2],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if current != Some(rev) {
        return Ok("superseded");
    }
    if paused(tx, &key.2)? {
        return Err(conflict("该模拟渠道已暂停"));
    }
    if now < due {
        return Err(conflict("尚未到排定时刻"));
    }
    if crate::review::approved_fingerprint(tx, key, rev)? != digest {
        return Err(conflict("当前内容与授权版本不匹配"));
    }
    crate::review::scheduled_simulation(tx, key, rev)?;
    Ok("submitted")
}

pub(crate) fn tick(db: &std::path::Path) -> Result<Value> {
    let mut db = connection(db)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = Utc::now();
    let beijing = now
        .with_timezone(&FixedOffset::east_opt(28800).unwrap())
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, false);
    let due = {
        let mut q=tx.prepare("SELECT day,fact,channel,rev,due,deadline,digest FROM simulation_calendar c
          WHERE state='queued' AND (deadline<=?1 OR (due<=?1 AND NOT EXISTS(SELECT 1 FROM simulation_pauses p WHERE p.channel=c.channel)))
          ORDER BY due,day,channel,rev LIMIT 128")?;
        let rows = q.query_map([beijing], |r| {
            Ok((
                (
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ),
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut results = Vec::new();
    for (key, rev, due, end, digest) in due {
        let state = match resolve_due(&tx, &key, rev, &due, &end, &digest, now) {
            Ok(v) => v,
            Err(e) => {
                if e.0.is_server_error() {
                    return Err(anyhow::anyhow!(e.1));
                }
                results.push(json!({"day":key.0,"fact":key.1,"channel":key.2,"revision":rev,"state":"held","reason":e.1}));
                continue;
            }
        };
        tx.execute("UPDATE simulation_calendar SET state=?5,modified_at=?6 WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
            params![key.0,key.1,key.2,rev,state,now.to_rfc3339()])?;
        results
            .push(json!({"day":key.0,"fact":key.1,"channel":key.2,"revision":rev,"state":state}));
    }
    tx.commit()?;
    Ok(json!({"mode":"simulation","results":results}))
}

pub async fn apply(
    State(app): State<Arc<App>>,
    Path(day): Path<String>,
    h: HeaderMap,
    Json(req): Json<Request>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    if app.daily {
        return Err(invalid(StatusCode::FORBIDDEN, "日常工作台的排期只读"));
    }
    if !matches!(req.channel.as_str(), "web" | "x" | "x_article") {
        return Err(invalid(StatusCode::BAD_REQUEST, "未知渠道"));
    }
    let note = req.note.as_deref().unwrap_or("").trim();
    if note.chars().count() > 200 {
        return Err(invalid(StatusCode::BAD_REQUEST, "备注最多 200 字"));
    }
    let mut db = connection(&app.db)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let now = Utc::now();
    let stamp = now.to_rfc3339();
    if matches!(req.action, Action::Pause | Action::Unpause) {
        if matches!(req.action, Action::Pause) {
            if note.is_empty() {
                return Err(invalid(StatusCode::BAD_REQUEST, "暂停时请填写原因"));
            }
            tx.execute("INSERT INTO simulation_pauses VALUES (?1,?2,?3)
              ON CONFLICT(channel) DO UPDATE SET reason=excluded.reason,changed_at=excluded.changed_at
              WHERE reason<>excluded.reason",params![req.channel,note,stamp]).map_err(sql)?;
        } else {
            tx.execute(
                "DELETE FROM simulation_pauses WHERE channel=?1",
                [&req.channel],
            )
            .map_err(sql)?;
        }
    } else {
        let fact = req
            .fact
            .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "请选择事实卡"))?;
        let rev = req
            .revision
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "请选择稿件版本"))?;
        let key = (day.clone(), fact, req.channel);
        let slot = tx
            .query_row(
                "SELECT state,due,deadline,issuer,digest FROM simulation_calendar
          WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
                params![key.0, key.1, key.2, rev],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(sql)?;
        let next = match req.action {
            Action::Queue => {
                let due = beijing(req.due)?;
                let deadline = beijing(req.deadline)?;
                if deadline <= due
                    || deadline - due > chrono::Duration::days(7)
                    || deadline <= now
                    || note.is_empty()
                {
                    return Err(invalid(
                        StatusCode::BAD_REQUEST,
                        "请选择有效执行窗口，并填写模拟授权人",
                    ));
                }
                let (due, end) = (due.to_rfc3339(), deadline.to_rfc3339());
                let fingerprint = crate::review::approved_fingerprint(&tx, &key, rev)?;
                if let Some(old) = slot {
                    if old.0 != "queued"
                        || old.1 != due
                        || old.2 != end
                        || old.3 != note
                        || old.4 != fingerprint
                    {
                        return Err(conflict("此版本已有排期记录；请处理原任务"));
                    }
                } else {
                    if exists(&tx,"SELECT EXISTS(SELECT 1 FROM simulated_publications WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4)",&key,rev)? {
                        return Err(conflict("此版本已有模拟投递，请对账原任务"));
                    }
                    tx.execute("INSERT INTO simulation_calendar VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'queued',?9,?9)",
                        params![key.0,key.1,key.2,rev,due,end,note,fingerprint,stamp]).map_err(sql)?;
                }
                None
            }
            Action::RunDue => {
                let (state, due, end, _, digest) =
                    slot.ok_or_else(|| conflict("此版本没有排期"))?;
                if state != "queued" {
                    None
                } else {
                    Some(resolve_due(&tx, &key, rev, &due, &end, &digest, now)?)
                }
            }
            Action::Cancel | Action::Manual => {
                let next = if matches!(req.action, Action::Cancel) {
                    "cancelled"
                } else {
                    "manual"
                };
                let current = slot.ok_or_else(|| conflict("此版本没有排期"))?.0;
                if current != "queued" && current != next {
                    return Err(conflict("任务已处理，不能撤销或移交；结果待核时先对账"));
                }
                (current == "queued").then_some(next)
            }
            Action::Pause | Action::Unpause => unreachable!(),
        };
        if let Some(next) = next {
            tx.execute("UPDATE simulation_calendar SET state=?5,modified_at=?6 WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
                params![key.0,key.1,key.2,rev,next,stamp]).map_err(sql)?;
        }
    }
    let result = view(&tx, &day)?;
    tx.commit().map_err(sql)?;
    Ok(Json(result))
}
