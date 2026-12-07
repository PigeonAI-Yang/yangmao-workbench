use anyhow::Result;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

use crate::{connection, invalid, same_host, ApiResult, App};

#[path = "short_post_budget.rs"]
pub(crate) mod short_post_budget;

pub(crate) const FORUM_W2: &str = "morning_forum_w2";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ForumW2 {
    pub request_interval_seconds: u64,
    pub reddit_topic_limit: u64,
    pub forum_page_limit: u64,
    pub forum_topic_limit: u64,
}

impl Default for ForumW2 {
    fn default() -> Self {
        Self {
            request_interval_seconds: 4,
            reddit_topic_limit: 3,
            forum_page_limit: 96,
            forum_topic_limit: 140,
        }
    }
}

impl ForumW2 {
    fn valid(&self) -> bool {
        (4..=60).contains(&self.request_interval_seconds)
            && (1..=3).contains(&self.reddit_topic_limit)
            && (1..=96).contains(&self.forum_page_limit)
            && (1..=140).contains(&self.forum_topic_limit)
    }
}

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS task_parameter_versions(
        task TEXT NOT NULL, version INTEGER NOT NULL, saved_at TEXT NOT NULL, actor TEXT NOT NULL,
        reason TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(task,version));
        CREATE TABLE IF NOT EXISTS task_parameter_freezes(
        task TEXT NOT NULL, slot_day TEXT NOT NULL, version INTEGER NOT NULL, frozen_at TEXT NOT NULL,
        body TEXT NOT NULL, PRIMARY KEY(task,slot_day));")?;
    short_post_budget::schema(c)
}

type Version = (i64, String, String, String, String);

fn current(c: &Connection, task: &str) -> Result<Option<Version>> {
    Ok(c.query_row(
        "SELECT version,saved_at,actor,reason,body FROM task_parameter_versions
        WHERE task=?1 ORDER BY version DESC LIMIT 1",
        [task],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
    .optional()?)
}

pub(crate) fn freeze_forum_w2(c: &Connection, day: &str) -> Result<()> {
    let (version, body) = match current(c, FORUM_W2)? {
        Some(v) => (v.0, v.4),
        None => (0, serde_json::to_string(&ForumW2::default())?),
    };
    c.execute(
        "INSERT OR IGNORE INTO task_parameter_freezes VALUES (?1,?2,?3,?4,?5)",
        params![
            FORUM_W2,
            day,
            version,
            chrono::Utc::now().to_rfc3339(),
            body
        ],
    )?;
    Ok(())
}

pub(crate) fn for_day(c: &Connection, day: &str) -> Result<(i64, ForumW2)> {
    let (version, body): (i64, String) = c.query_row(
        "SELECT version,body FROM task_parameter_freezes
        WHERE task=?1 AND slot_day=?2",
        params![FORUM_W2, day],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((version, serde_json::from_str(&body)?))
}

fn show(c: &Connection, task: &str) -> Result<Value> {
    let (defaults, limits, takes_effect, owner) = if task == short_post_budget::TASK {
        (
            json!(short_post_budget::Limits::default()),
            short_post_budget::Limits::ranges(),
            "next_submit_intent",
            "统筹",
        )
    } else {
        (
            json!(ForumW2::default()),
            json!({"request_interval_seconds":[4,60],"reddit_topic_limit":[1,3],
            "forum_page_limit":[1,96],"forum_topic_limit":[1,140]}),
            "next_unfrozen_slot",
            "采集",
        )
    };
    let parameter = |v: Version| -> Result<Value> {
        Ok(
            json!({"version":v.0,"saved_at":v.1,"actor":v.2,"reason":v.3,
            "parameters":serde_json::from_str::<Value>(&v.4)?}),
        )
    };
    let latest = current(c, task)?
        .map(parameter)
        .transpose()?
        .unwrap_or_else(|| json!({"version":0,"parameters":defaults}));
    let mut q = c.prepare(
        "SELECT version,saved_at,actor,reason,body FROM task_parameter_versions
        WHERE task=?1 ORDER BY version DESC LIMIT 30",
    )?;
    let rows = q.query_map([task], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })?;
    let mut history = vec![];
    for row in rows {
        history.push(parameter(row?)?);
    }
    let mut shown = json!({"task":task,"latest":latest,"defaults":defaults,"history":history,
        "takes_effect":takes_effect,"owner":owner,"limits":limits});
    if task == short_post_budget::TASK {
        shown["budget"] = short_post_budget::overview(c, chrono::Utc::now())?;
    }
    Ok(shown)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Save {
        expected_version: i64,
        actor: String,
        reason: String,
        parameters: Value,
    },
    RestoreDefaults {
        expected_version: i64,
        actor: String,
        reason: String,
    },
}

fn known(task: &str) -> ApiResult<()> {
    if !matches!(task, FORUM_W2 | short_post_budget::TASK) {
        return Err(invalid(StatusCode::NOT_FOUND, "该任务尚未接入运行参数"));
    }
    Ok(())
}

pub(crate) async fn get(
    State(app): State<Arc<App>>,
    Path(task): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &headers)?;
    known(&task)?;
    Ok(Json(show(&connection(&app.db)?, &task)?))
}

pub(crate) async fn put(
    State(app): State<Arc<App>>,
    Path(task): Path<String>,
    headers: HeaderMap,
    Json(action): Json<Action>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &headers)?;
    known(&task)?;
    let (version, actor, reason, input) = match action {
        Action::Save {
            expected_version,
            actor,
            reason,
            parameters,
        } => (expected_version, actor, reason, Some(parameters)),
        Action::RestoreDefaults {
            expected_version,
            actor,
            reason,
        } => (expected_version, actor, reason, None),
    };
    let bad = || {
        invalid(
            StatusCode::BAD_REQUEST,
            "填写实际办理人、变更原因与范围内的参数",
        )
    };
    let actor = actor.trim();
    let reason = reason.trim();
    if actor.is_empty()
        || actor.chars().count() > 80
        || reason.is_empty()
        || reason.chars().count() > 400
        || actor.contains(['\n', '\r'])
    {
        return Err(bad());
    }
    let body = if task == short_post_budget::TASK {
        let value: short_post_budget::Limits = input
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| bad())?
            .unwrap_or_default();
        if !value.valid() {
            return Err(bad());
        }
        serde_json::to_string(&value)
    } else {
        let value: ForumW2 = input
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| bad())?
            .unwrap_or_default();
        if !value.valid() {
            return Err(bad());
        }
        serde_json::to_string(&value)
    }
    .map_err(anyhow::Error::from)?;
    let mut c = connection(&app.db)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(anyhow::Error::from)?;
    let prev = current(&tx, &task)?.map(|v| v.0).unwrap_or(0);
    if version != prev {
        return Err(invalid(
            StatusCode::CONFLICT,
            "运行参数已更新，请刷新后再保存",
        ));
    }
    tx.execute(
        "INSERT INTO task_parameter_versions VALUES (?1,?2,?3,?4,?5,?6)",
        params![
            task,
            prev + 1,
            chrono::Utc::now().to_rfc3339(),
            actor,
            reason,
            body
        ],
    )
    .map_err(anyhow::Error::from)?;
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(Json(show(&c, &task)?))
}
