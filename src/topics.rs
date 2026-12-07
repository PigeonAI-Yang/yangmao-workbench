use crate::{connection, invalid, same_host, valid_day, writing_source, ApiError, ApiResult, App};
use anyhow::Result;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub(crate) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS topic_notes (
        day TEXT NOT NULL,fact TEXT NOT NULL,rev INTEGER NOT NULL,audience TEXT NOT NULL,question TEXT NOT NULL,owner TEXT NOT NULL,
        updated_at TEXT NOT NULL,PRIMARY KEY(day,fact,rev));
      CREATE TABLE IF NOT EXISTS topic_feedback (
        day TEXT NOT NULL,fact TEXT NOT NULL,id TEXT NOT NULL,kind TEXT NOT NULL,channel TEXT NOT NULL,
        publication TEXT NOT NULL,source TEXT NOT NULL,quote TEXT NOT NULL,decision TEXT NOT NULL,
        owner TEXT NOT NULL,review_day TEXT NOT NULL,observed_at TEXT NOT NULL,added_at TEXT NOT NULL,
        PRIMARY KEY(day,fact,id));")?;
    Ok(())
}
fn sql(e: rusqlite::Error) -> ApiError {
    anyhow::Error::from(e).into()
}
fn conflict(msg: &str) -> ApiError {
    invalid(StatusCode::CONFLICT, msg)
}
fn snapshot(db: &Connection, docs: &std::path::Path, day: &str, fact: &str) -> ApiResult<Value> {
    let source = writing_source::resolve(db, docs, day, fact)?
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "没有对应的事实卡或候选"))?;
    let topic=db.query_row("SELECT rev,audience,question,owner,updated_at FROM topic_notes
        WHERE day=?1 AND fact=?2 ORDER BY rev DESC LIMIT 1",params![day,fact],|r|Ok(json!({
            "revision":r.get::<_,i64>(0)?,"audience":r.get::<_,String>(1)?,"question":r.get::<_,String>(2)?,
            "owner":r.get::<_,String>(3)?,"updated_at":r.get::<_,String>(4)?
        }))).optional().map_err(sql)?.unwrap_or(Value::Null);
    let mut q = db
        .prepare(
            "SELECT id,kind,channel,publication,source,quote,decision,owner,review_day,observed_at
       FROM topic_feedback WHERE day=?1 AND fact=?2 ORDER BY observed_at DESC,id",
        )
        .map_err(sql)?;
    let records=q.query_map(params![day,fact],|r|Ok(json!({"id":r.get::<_,String>(0)?,"kind":r.get::<_,String>(1)?,
        "channel":r.get::<_,String>(2)?,"publication":r.get::<_,String>(3)?,"source":r.get::<_,String>(4)?,
        "quote":r.get::<_,String>(5)?,"decision":r.get::<_,String>(6)?,"owner":r.get::<_,String>(7)?,
        "review_day":r.get::<_,String>(8)?,"observed_at":r.get::<_,String>(9)?}))).map_err(sql)?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?;
    Ok(json!({"source":source,"topic":topic,"feedback":records}))
}

pub async fn read(
    State(app): State<Arc<App>>,
    Path((day, fact)): Path<(String, String)>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    Ok(Json(snapshot(
        &connection(&app.db)?,
        &app.docs,
        &day,
        &fact,
    )?))
}

#[derive(Deserialize)]
pub struct Topic {
    revision: i64,
    audience: String,
    question: String,
    owner: String,
}

fn bounded(s: &str, cap: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= cap
}

pub(crate) fn followups(db: &Connection, through: &str) -> Result<Vec<Value>> {
    let mut q = db.prepare(
        "SELECT day,fact,id,kind,channel,decision,owner,review_day FROM topic_feedback
        WHERE day<=?1 ORDER BY review_day,day,fact,id LIMIT 50",
    )?;
    let rows=q.query_map([through],|r|Ok(json!({"day":r.get::<_,String>(0)?,"fact":r.get::<_,String>(1)?,
        "id":r.get::<_,String>(2)?,"kind":r.get::<_,String>(3)?,"channel":r.get::<_,String>(4)?,
        "decision":r.get::<_,String>(5)?,"owner":r.get::<_,String>(6)?,"review_day":r.get::<_,String>(7)?})))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub async fn save(
    State(app): State<Arc<App>>,
    Path((day, fact)): Path<(String, String)>,
    h: HeaderMap,
    Json(topic): Json<Topic>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    if !bounded(&topic.audience, 200)
        || !bounded(&topic.question, 600)
        || !bounded(&topic.owner, 100)
    {
        return Err(invalid(
            StatusCode::BAD_REQUEST,
            "请填写读者、要回答的问题与负责人",
        ));
    }
    let mut db = connection(&app.db)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let old = snapshot(&tx, &app.docs, &day, &fact)?;
    let old_topic = &old["topic"];
    if old_topic["audience"] == topic.audience
        && old_topic["question"] == topic.question
        && old_topic["owner"] == topic.owner
    {
        return Ok(Json(old));
    }
    let existing = old_topic["revision"].as_i64().unwrap_or(0);
    if existing != topic.revision {
        return Err(conflict("共享选题已有新版，请重新载入"));
    }
    tx.execute(
        "INSERT INTO topic_notes VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            day,
            fact,
            existing + 1,
            topic.audience,
            topic.question,
            topic.owner,
            chrono::Utc::now().to_rfc3339()
        ],
    )
    .map_err(sql)?;
    let out = snapshot(&tx, &app.docs, &day, &fact)?;
    tx.commit().map_err(sql)?;
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct Feedback {
    kind: String,
    channel: String,
    publication: String,
    source: String,
    quote: String,
    decision: String,
    owner: String,
    review_day: String,
    observed_at: String,
}

pub async fn feedback(
    State(app): State<Arc<App>>,
    Path((day, fact)): Path<(String, String)>,
    h: HeaderMap,
    Json(f): Json<Feedback>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    valid_day(&f.review_day)?;
    let observed = chrono::DateTime::parse_from_rfc3339(&f.observed_at)
        .map_err(|_| invalid(StatusCode::BAD_REQUEST, "请填写带时区的观察时间"))?;
    if !matches!(f.channel.as_str(), "x" | "x_article" | "web")
        || !bounded(&f.quote, 1200)
        || !bounded(&f.decision, 1000)
        || !bounded(&f.owner, 100)
        || !bounded(&f.source, 100)
        || !bounded(&f.publication, 1024)
        || f.review_day.as_str()
            < observed
                .with_timezone(&chrono::FixedOffset::east_opt(28800).unwrap())
                .format("%Y-%m-%d")
                .to_string()
                .as_str()
        || observed > chrono::Utc::now()
    {
        return Err(invalid(
            StatusCode::BAD_REQUEST,
            "请提供渠道、观察原话、决定、负责人和有效复查日期",
        ));
    }
    let mut db = connection(&app.db)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    snapshot(&tx, &app.docs, &day, &fact)?;
    match f.kind.as_str() {
        "simulation" => {
            let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM simulated_publications p JOIN simulated_receiver r USING(job_id)
                WHERE p.day=?1 AND p.fact=?2 AND p.channel=?3 AND p.job_id=?4 AND r.receipt_id=?5 AND p.confirmed_at IS NOT NULL)",
                params![day,fact,f.channel,f.publication,f.source],|r|r.get(0)).map_err(sql)?;
            if !valid {
                return Err(conflict("请提供同选题、同渠道已对账的模拟任务与回执"));
            }
        }
        "observed" => {
            let row = crate::day(&tx, &day)?.ok_or_else(|| conflict("该业务日尚无来源归档"))?;
            let path = row["evidence"][&f.source]
                .as_str()
                .ok_or_else(|| conflict("请输入本业务日的原件编号"))?;
            let root = app.docs.canonicalize().map_err(anyhow::Error::from)?;
            let file = std::path::Path::new(path)
                .canonicalize()
                .map_err(anyhow::Error::from)?;
            let valid_link = match f.channel.as_str() {
                "web" => f.publication.starts_with("https://ymtuan.live/"),
                _ => {
                    f.publication.starts_with("https://x.com/")
                        && f.publication.contains("/status/")
                }
            };
            if !valid_link
                || !file.starts_with(root)
                || file.metadata().map_err(anyhow::Error::from)?.len() > 32 * 1024 * 1024
            {
                return Err(conflict("请提供公开稿件链接及对应归档原件"));
            }
            let raw = std::fs::read_to_string(file).map_err(anyhow::Error::from)?;
            fn named_observation(v: &Value, url: &str, quote: &str) -> bool {
                match v {
                    Value::Array(items) => {
                        items.iter().any(|row| named_observation(row, url, quote))
                    }
                    Value::Object(fields) => {
                        let linked = fields.iter().any(|(key, value)| {
                            matches!(key.as_str(), "url" | "publication_url" | "post_url")
                                && value == url
                        });
                        (linked
                            && fields
                                .values()
                                .filter_map(Value::as_str)
                                .any(|value| value.contains(quote)))
                            || fields
                                .values()
                                .any(|row| named_observation(row, url, quote))
                    }
                    _ => false,
                }
            }
            let matched = match serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) {
                Ok(doc) => named_observation(&doc, &f.publication, &f.quote),
                Err(_) => raw
                    .replace("\r\n", "\n")
                    .split("\n\n")
                    .any(|section| section.contains(&f.publication) && section.contains(&f.quote)),
            };
            if !matched {
                return Err(conflict("原件没有同时记录该稿件链接与这段原话"));
            }
        }
        _ => return Err(invalid(StatusCode::BAD_REQUEST, "请选择真实记录或模拟回执")),
    }
    let id = format!(
        "{:x}",
        Sha256::digest(
            json!([f.kind, f.channel, f.publication, f.source, f.quote])
                .to_string()
                .as_bytes()
        )
    );
    let existing=tx.query_row("SELECT decision,owner,review_day FROM topic_feedback WHERE day=?1 AND fact=?2 AND id=?3",
        params![day,fact,id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional().map_err(sql)?;
    if let Some(old) = existing {
        if old != (f.decision, f.owner, f.review_day) {
            return Err(conflict("同一反馈已有决定，工作台保留原记录"));
        }
    } else {
        tx.execute(
            "INSERT INTO topic_feedback VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                day,
                fact,
                id,
                f.kind,
                f.channel,
                f.publication,
                f.source,
                f.quote,
                f.decision,
                f.owner,
                f.review_day,
                observed.to_rfc3339(),
                chrono::Utc::now().to_rfc3339()
            ],
        )
        .map_err(sql)?;
    }
    let out = snapshot(&tx, &app.docs, &day, &fact)?;
    tx.commit().map_err(sql)?;
    Ok(Json(out))
}
