use crate::{connection, invalid, same_host, valid_day, ApiError, ApiResult, App};
use anyhow::Result;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub fn schema(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS draft_reviews (
        day TEXT NOT NULL, fact TEXT NOT NULL, channel TEXT NOT NULL, rev INTEGER NOT NULL,
        decision TEXT NOT NULL CHECK(decision IN ('approved','changes_requested')), note TEXT NOT NULL, reviewed_at TEXT NOT NULL,
        PRIMARY KEY(day,fact,channel,rev), FOREIGN KEY(day,fact,channel,rev) REFERENCES draft_versions(day,fact,channel,rev));
      CREATE TABLE IF NOT EXISTS simulated_publications (
        day TEXT NOT NULL, fact TEXT NOT NULL, channel TEXT NOT NULL, rev INTEGER NOT NULL,
        job_id TEXT NOT NULL UNIQUE, digest TEXT NOT NULL, submitted_at TEXT NOT NULL, confirmed_at TEXT,
        PRIMARY KEY(day,fact,channel,rev), FOREIGN KEY(day,fact,channel,rev) REFERENCES draft_reviews(day,fact,channel,rev));
      CREATE TABLE IF NOT EXISTS simulated_receiver (
        job_id TEXT PRIMARY KEY, receipt_id TEXT NOT NULL UNIQUE,
        day TEXT NOT NULL, fact TEXT NOT NULL, channel TEXT NOT NULL, rev INTEGER NOT NULL,
        digest TEXT NOT NULL, received_at TEXT NOT NULL,
        FOREIGN KEY(job_id) REFERENCES simulated_publications(job_id));
      CREATE TABLE IF NOT EXISTS layout_reviews (
        day TEXT NOT NULL,fact TEXT NOT NULL,channel TEXT NOT NULL,rev INTEGER NOT NULL,reviewed_at TEXT NOT NULL,
        PRIMARY KEY(day,fact,channel,rev),FOREIGN KEY(day,fact,channel,rev) REFERENCES draft_reviews(day,fact,channel,rev));
      CREATE TABLE IF NOT EXISTS draft_fact_checks (
        day TEXT NOT NULL, fact TEXT NOT NULL, channel TEXT NOT NULL, rev INTEGER NOT NULL,
        actor TEXT NOT NULL, note TEXT NOT NULL, recorded_at TEXT NOT NULL,
        PRIMARY KEY(day,fact,channel,rev), FOREIGN KEY(day,fact,channel,rev) REFERENCES draft_versions(day,fact,channel,rev));")?;
    Ok(())
}

pub(crate) type Key = (String, String, String);

fn validate(app: &App, h: &HeaderMap, key: &Key) -> ApiResult<()> {
    same_host(app, h)?;
    valid_day(&key.0)?;
    if !matches!(key.2.as_str(), "web" | "x" | "x_article" | crate::x_thread::CHANNEL) {
        return Err(invalid(StatusCode::BAD_REQUEST, "未知渠道"));
    }
    Ok(())
}

fn sql(error: rusqlite::Error) -> ApiError {
    anyhow::Error::from(error).into()
}
fn conflict(message: &str) -> ApiError {
    invalid(StatusCode::CONFLICT, message)
}
fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn view(db: &Connection, key: &Key) -> Result<Value> {
    let mut q = db.prepare(
        "SELECT v.rev, r.decision, r.note, r.reviewed_at,
        p.job_id, p.submitted_at, p.confirmed_at, u.receipt_id, u.received_at, l.reviewed_at, f.actor, f.note, f.recorded_at
        FROM draft_versions v LEFT JOIN draft_reviews r USING(day,fact,channel,rev)
        LEFT JOIN simulated_publications p USING(day,fact,channel,rev)
        LEFT JOIN layout_reviews l USING(day,fact,channel,rev)
        LEFT JOIN draft_fact_checks f USING(day,fact,channel,rev)
        LEFT JOIN simulated_receiver u ON u.job_id=p.job_id AND p.confirmed_at IS NOT NULL
        WHERE v.day=?1 AND v.fact=?2 AND v.channel=?3 ORDER BY v.rev DESC",
    )?;
    let mut rows=q.query_map(params![key.0,key.1,key.2], |r| {
        let decision=r.get::<_,Option<String>>(1)?;
        let task=r.get::<_,Option<String>>(4)?;
        let confirmed=r.get::<_,Option<String>>(6)?;
        let actor = r.get::<_, Option<String>>(10)?;
        let mut row = json!({"revision":r.get::<_,i64>(0)?,"layout_reviewed_at":r.get::<_,Option<String>>(9)?,
            "review":if decision.is_some() {json!({"decision":decision,"note":r.get::<_,String>(2)?,"at":r.get::<_,String>(3)?})} else {Value::Null},
            "simulation":if task.is_some() {json!({"job_id":task,
                "state":if confirmed.is_some() {"simulated_confirmed"} else {"awaiting_reconciliation"},
                "submitted_at":r.get::<_,String>(5)?,"confirmed_at":confirmed,
                "receipt_id":r.get::<_,Option<String>>(7)?,"received_at":r.get::<_,Option<String>>(8)?})} else {Value::Null}});
        if let Some(actor) = actor {
            row["fact_check"] = json!({"actor":actor,"note":r.get::<_,String>(11)?,"at":r.get::<_,String>(12)?});
        }
        Ok(row)
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    if key.2==crate::x_thread::CHANNEL {
        let mut content=db.prepare("SELECT title,body FROM draft_versions WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4")?;
        for row in &mut rows {
            let (title,body):(String,String)=content.query_row(params![key.0,key.1,key.2,row["revision"].as_i64()],
                |r|Ok((r.get(0)?,r.get(1)?)))?;
            row["title"]=title.into();
            row["segments"]=crate::x_thread::draft_segments(&body)?;
        }
    } else if key.2=="x" {
        for row in &mut rows {
            let rev=row["revision"].as_i64().unwrap_or_default();
            let layout=crate::layout::Layout::read(db,&key.0,&key.1,&key.2,rev)?;
            if let Some(relation)=layout.post_relation(){row["post_relation"]=json!(relation);}
        }
    }
    Ok(json!({"day":key.0,"fact":key.1,"channel":key.2,"versions":rows}))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Approve,
    RecordFactCheck,
    ApproveLayout,
    RequestChanges,
    Simulate,
    Reconcile,
}

#[derive(Deserialize)]
pub struct Request {
    action: Action,
    revision: i64,
    #[serde(default)]
    note: String,
    #[serde(default)]
    actor: String,
}

pub async fn read(
    State(app): State<Arc<App>>,
    Path(key): Path<Key>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    validate(&app, &h, &key)?;
    Ok(Json(view(&connection(&app.db)?, &key)?))
}

pub(crate) fn draft_version(db: &Connection, key: &Key, rev: i64) -> ApiResult<(String, String, bool)> {
    db.query_row(
        "SELECT title,body,rev=(SELECT max(v.rev) FROM draft_versions v
        WHERE v.day=?1 AND v.fact=?2 AND v.channel=?3) FROM draft_versions
        WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
        params![key.0, key.1, key.2, rev],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(sql)?
    .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "该渠道没有这个稿件版本"))
}

fn digest(db: &Connection, key: &Key, rev: i64, title: &str, body: &str) -> Result<String> {
    let layout = crate::layout::Layout::read(db, &key.0, &key.1, &key.2, rev)?;
    let value = if !layout.has_revision_content() {
        json!([key.0, key.1, key.2, rev, title, body])
    } else {
        json!([key.0, key.1, key.2, rev, title, body, layout])
    };
    Ok(format!(
        "{:x}",
        Sha256::digest(value.to_string().as_bytes())
    ))
}

pub(crate) fn approved_fingerprint(db: &Connection, key: &Key, rev: i64) -> ApiResult<String> {
    let (title, body, current) = draft_version(db, key, rev)?;
    let approved: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM draft_reviews
        WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4 AND decision='approved')",
            params![key.0, key.1, key.2, rev],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if !current || !approved {
        return Err(conflict("只能使用本渠道已审核通过的最新版"));
    }
    if key.2 == "x_article" {
        let second:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM layout_reviews WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4)",
            params![key.0,key.1,key.2,rev],|r|r.get(0)).map_err(sql)?;
        if !second {
            return Err(conflict("X 长文需要先完成本地装版二审"));
        }
    }
    Ok(digest(db, key, rev, &title, &body)?)
}

pub(crate) fn scheduled_simulation(tx: &Transaction<'_>, key: &Key, rev: i64) -> ApiResult<()> {
    perform(
        tx,
        key,
        Request {
            action: Action::Simulate,
            revision: rev,
            note: String::new(),
            actor: String::new(),
        },
        true,
    )
}

fn perform(tx: &Transaction<'_>, key: &Key, request: Request, scheduled: bool) -> ApiResult<()> {
    let rev = request.revision;
    let (title, body, current) = draft_version(tx, key, rev)?;
    let decision: Option<String> = tx
        .query_row(
            "SELECT decision FROM draft_reviews
        WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
            params![key.0, key.1, key.2, rev],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    let job: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT job_id,digest,confirmed_at FROM simulated_publications
        WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
            params![key.0, key.1, key.2, rev],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(sql)?;
    match request.action {
        Action::RecordFactCheck => {
            if key.2 != "x" {
                return Err(invalid(StatusCode::BAD_REQUEST, "事实校对登记仅用于 X 短帖"));
            }
            if !current {
                return Err(conflict("稿件已有新版，请先核对最新版"));
            }
            let actor = request.actor.trim();
            let note = request.note.trim();
            if actor.is_empty() || actor.chars().count() > 80 || note.is_empty() || note.chars().count() > 1000 {
                return Err(invalid(StatusCode::BAD_REQUEST, "请填写经办人（最多 80 字）和事实意见（最多 1000 字）"));
            }
            let old = tx.query_row(
                "SELECT actor,note FROM draft_fact_checks WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
                params![key.0, key.1, key.2, rev],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            ).optional().map_err(sql)?;
            if let Some((old_actor, old_note)) = old {
                if old_actor == actor && old_note == note {
                    return Ok(());
                }
                return Err(conflict("本版已有事实校对意见，请先回读原记录"));
            }
            tx.execute(
                "INSERT INTO draft_fact_checks(day,fact,channel,rev,actor,note,recorded_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![key.0, key.1, key.2, rev, actor, note, now()],
            ).map_err(sql)?;
        }
        Action::Approve | Action::RequestChanges => {
            if !current {
                return Err(conflict("稿件已有新版，请审核最新版"));
            }
            let note = request.note.trim();
            let approved = matches!(request.action, Action::Approve);
            let next = if approved {
                "approved"
            } else {
                "changes_requested"
            };
            if decision.as_deref() == Some(next) {
                return Ok(());
            }
            if decision.is_some() {
                return Err(conflict("本版已有审核决定；需要改稿时请保存新版"));
            }
            if (approved && body.trim().is_empty())
                || (!approved && note.is_empty())
                || note.chars().count() > 1000
            {
                return Err(invalid(
                    StatusCode::BAD_REQUEST,
                    "通过需有正文，退回需填写修改意见（最多 1000 字）",
                ));
            }
            tx.execute(
                "INSERT INTO draft_reviews VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![key.0, key.1, key.2, rev, next, note, now()],
            )
            .map_err(sql)?;
        }
        Action::ApproveLayout => {
            if key.2 != "x_article" || !current || decision.as_deref() != Some("approved") {
                return Err(conflict(
                    "只有已初审通过的最新版 X 长文可以通过本地装版二审",
                ));
            }
            tx.execute(
                "INSERT OR IGNORE INTO layout_reviews VALUES (?1,?2,?3,?4,?5)",
                params![key.0, key.1, key.2, rev, now()],
            )
            .map_err(sql)?;
        }
        Action::Simulate => {
            if key.2==crate::x_thread::CHANNEL {return Err(conflict("串帖不使用单帖模拟发布；请从发布任务办理"));}
            if job.is_some() {
                return Ok(());
            }
            if !scheduled && crate::calendar::has_slot(tx, key, rev)? {
                return Err(conflict("此版本已进入排期，请从排期页处理"));
            }
            if crate::calendar::paused(tx, &key.2)? {
                return Err(conflict("该模拟渠道已暂停"));
            }
            let fingerprint = approved_fingerprint(tx, key, rev)?;
            let job_id = format!("SIM-JOB-{}", &fingerprint[..24]);
            let receipt_id = format!("SIM-RECEIPT-{}", &fingerprint[24..48]);
            let at = now();
            tx.execute(
                "INSERT INTO simulated_publications VALUES (?1,?2,?3,?4,?5,?6,?7,NULL)",
                params![key.0, key.1, key.2, rev, job_id, fingerprint, at],
            )
            .map_err(sql)?;
            // This receiver is a local stand-in. Its result is durable, but its reply is deliberately not delivered.
            tx.execute(
                "INSERT INTO simulated_receiver VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    job_id,
                    receipt_id,
                    key.0,
                    key.1,
                    key.2,
                    rev,
                    fingerprint,
                    at
                ],
            )
            .map_err(sql)?;
        }
        Action::Reconcile => {
            let (id, fingerprint, confirmed) =
                job.ok_or_else(|| conflict("此版本还没有模拟投递记录"))?;
            if confirmed.is_some() {
                return Ok(());
            }
            let proof = tx
                .query_row(
                    "SELECT digest FROM simulated_receiver
                WHERE job_id=?1 AND day=?2 AND fact=?3 AND channel=?4 AND rev=?5",
                    params![id, key.0, key.1, key.2, rev],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(sql)?;
            if proof.as_deref() != Some(fingerprint.as_str())
                || fingerprint != digest(tx, key, rev, &title, &body)?
            {
                return Err(conflict("模拟接收记录缺失或稿件指纹不符。保留待对账状态。"));
            }
            tx.execute("UPDATE simulated_publications SET confirmed_at=?1 WHERE job_id=?2 AND confirmed_at IS NULL",
                params![now(),id]).map_err(sql)?;
        }
    }
    Ok(())
}

pub async fn apply(
    State(app): State<Arc<App>>,
    Path(key): Path<Key>,
    h: HeaderMap,
    Json(request): Json<Request>,
) -> ApiResult<Json<Value>> {
    validate(&app, &h, &key)?;
    if app.daily && matches!(request.action, Action::Simulate | Action::Reconcile) {
        return Err(invalid(
            StatusCode::FORBIDDEN,
            "日常工作台仅保留已有模拟回执",
        ));
    }
    let mut db = connection(&app.db)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    perform(&tx, &key, request, false)?;
    let result = view(&tx, &key)?;
    tx.commit().map_err(sql)?;
    Ok(Json(result))
}

pub async fn receipt(
    State(app): State<Arc<App>>,
    Path((day, fact, channel, rev)): Path<(String, String, String, i64)>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    let key = (day, fact, channel);
    validate(&app, &h, &key)?;
    let result=connection(&app.db)?.query_row("SELECT p.job_id, u.receipt_id, p.digest, p.submitted_at, u.received_at, p.confirmed_at
        FROM simulated_publications p JOIN simulated_receiver u USING(job_id)
        WHERE p.day=?1 AND p.fact=?2 AND p.channel=?3 AND p.rev=?4 AND p.confirmed_at IS NOT NULL",
        params![key.0,key.1,key.2,rev],|r|Ok(json!({"mode":"simulation","state":"simulated_confirmed",
            "day":key.0,"fact":key.1,"channel":key.2,"revision":rev,"job_id":r.get::<_,String>(0)?,
            "receipt_id":r.get::<_,String>(1)?,"draft_sha256":r.get::<_,String>(2)?,"submitted_at":r.get::<_,String>(3)?,
            "received_at":r.get::<_,String>(4)?,"confirmed_at":r.get::<_,String>(5)?}))).optional().map_err(sql)?;
    Ok(Json(result.ok_or_else(|| {
        invalid(StatusCode::NOT_FOUND, "此版本还没有已对账的模拟回执")
    })?))
}
