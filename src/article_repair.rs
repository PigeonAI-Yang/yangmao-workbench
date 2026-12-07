use crate::{
    article_delivery::{self, Pack},
    browser_work, connection, daily_database,
    firefox_observer::RepairTab,
    invalid, same_host, valid_day, ApiError, ApiResult, App,
};
use anyhow::Context;
use axum::{
    extract::{Path as Route, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{fs::OpenOptions, path::PathBuf, sync::Arc};

const ACCOUNT: &str = "@example_workbench_account";
const PREFIX: &str = "https://x.com/example_workbench_account/status/";
const ACKNOWLEDGEMENT: &str = "我确认允许这篇文章短时下线";

pub(crate) fn schema(db: &Connection) -> anyhow::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS article_repairs(
      task INTEGER PRIMARY KEY, day TEXT NOT NULL, actor TEXT NOT NULL, origin TEXT NOT NULL,
      post TEXT NOT NULL, draft TEXT NOT NULL, version INTEGER NOT NULL, fingerprint TEXT NOT NULL,
      plan TEXT NOT NULL, stage TEXT NOT NULL, applied INTEGER NOT NULL, pending TEXT,
      baseline TEXT, preview TEXT, result TEXT, granted_at TEXT NOT NULL,
      UNIQUE(origin,post));
      CREATE TABLE IF NOT EXISTS article_repair_events(
      seq INTEGER PRIMARY KEY,task INTEGER NOT NULL,step TEXT NOT NULL,kind TEXT NOT NULL,
      at TEXT NOT NULL,evidence TEXT NOT NULL,UNIQUE(task,step,kind));",
    )?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replacement {
    position: usize,
    old_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Grant {
        actor: String,
        acknowledgement: String,
        account: String,
        original_url: String,
        draft_id: String,
        revision: i64,
        replacements: Vec<Replacement>,
    },
    Withdraw {
        actor: String,
    },
    ReplaceNext {
        actor: String,
    },
    VerifyPreview {
        actor: String,
    },
    Republish {
        actor: String,
    },
    Reconcile {
        actor: String,
    },
}

struct Repair {
    post: String,
    draft: String,
    origin: String,
    actor: String,
    version: i64,
    fingerprint: String,
    plan: Value,
    stage: String,
    applied: usize,
    pending: Option<String>,
    baseline: Value,
    preview: Value,
}

fn conflict(s: &str) -> ApiError {
    invalid(StatusCode::CONFLICT, s)
}
fn sql(err: rusqlite::Error) -> ApiError {
    anyhow::Error::from(err).into()
}
fn now() -> String {
    Utc::now().to_rfc3339()
}
fn object_id(s: &str) -> bool {
    (15..=24).contains(&s.len()) && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
}

fn load(db: &Connection, day: &str, task: i64) -> ApiResult<Option<Repair>> {
    let raw=db.query_row("SELECT post,draft,origin,actor,version,fingerprint,plan,stage,applied,pending,baseline,preview
        FROM article_repairs WHERE task=?1 AND day=?2",params![task,day],|r|Ok((
        r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get::<_,String>(6)?,r.get(7)?,
        r.get(8)?,r.get(9)?,r.get::<_,Option<String>>(10)?,r.get::<_,Option<String>>(11)?
    ))).optional().map_err(sql)?;
    raw.map(
        |(
            post,
            draft,
            origin,
            actor,
            version,
            fingerprint,
            plan,
            stage,
            applied,
            pending,
            baseline,
            preview,
        )| {
            let parse = |text: Option<String>| -> anyhow::Result<Value> {
                text.map(|s| serde_json::from_str(&s))
                    .transpose()
                    .map(|v| v.unwrap_or_default())
                    .map_err(Into::into)
            };
            Ok(Repair {
                post,
                draft,
                origin,
                actor,
                version,
                fingerprint,
                plan: parse(Some(plan))?,
                stage,
                applied,
                pending,
                baseline: parse(baseline)?,
                preview: parse(preview)?,
            })
        },
    )
    .transpose()
}

fn view(db: &Connection, day: &str, task: i64) -> ApiResult<Value> {
    let Some(r) = load(db, day, task)? else {
        return Ok(Value::Null);
    };
    let mut q = db
        .prepare(
            "SELECT step,kind,at,evidence FROM article_repair_events WHERE task=?1 ORDER BY seq",
        )
        .map_err(sql)?;
    let logs = q
        .query_map([task], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(sql)?;
    let events=logs.map(|row|->anyhow::Result<Value>{
        let (step,kind,at,body)=row?;
        Ok(json!({"step":step,"kind":kind,"at":at,"evidence":serde_json::from_str::<Value>(&body)?}))
    }).collect::<anyhow::Result<Vec<_>>>()?;
    Ok(
        json!({"scope":"loopback_article_repair","task":task,"day":day,"account":ACCOUNT,
        "original_url":format!("{PREFIX}{}",r.post),"draft_id":r.draft,
        "revision":r.version,"fingerprint":r.fingerprint,"stage":r.stage,"pending":r.pending,
        "replacements":r.plan,"applied":r.applied,"events":events}),
    )
}

fn evt(db: &Connection, task: i64, step: &str, kind: &str, data: Value) -> ApiResult<()> {
    db.execute(
        "INSERT INTO article_repair_events(task,step,kind,at,evidence) VALUES(?1,?2,?3,?4,?5)",
        params![task, step, kind, now(), data.to_string()],
    )
    .map_err(sql)?;
    Ok(())
}

fn isolation(app: &App) -> ApiResult<&str> {
    app.firefox_observer
        .as_ref()
        .and_then(|cfg| cfg.fixture_origin())
        .filter(|_| app.x_dispatch_fixture && !daily_database(&app.db))
        .ok_or_else(|| conflict("已发稿撤下和重发只在隔离站点演练；真实 X 未开放"))
}

fn checked_pack(db: &Connection, day: &str, task: i64, actor: &str) -> ApiResult<Pack> {
    let claimed: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM role_work WHERE id=?1 AND day=?2
        AND kind='publish' AND assignee=?3 AND state='claimed')",
            params![task, day, actor],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if !claimed {
        return Err(conflict("请从原发布任务领取并签收本版修图包"));
    }
    article_delivery::package(db, day, task, actor)
}

fn start_tab(db: &Connection, app: &App, r: &Repair) -> ApiResult<RepairTab> {
    if browser_work::held_for(db,ACCOUNT,"x-article")?.is_some() {
        return Err(conflict("原账号存在访问停点，未打开修图标签"));
    }
    let profile: Option<String> = db
        .query_row(
            "SELECT profile FROM firefox_profiles WHERE lane='x-article' AND account=?1",
            [ACCOUNT],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    let busy: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM firefox_slots WHERE lane='x-article'
        AND state IN ('reserved','attached','human','reconcile'))",
            [],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if busy {
        return Err(conflict("原长文专窗已有任务，未打开第二个写入窗口"));
    }
    let profile = PathBuf::from(profile.ok_or_else(|| conflict("没有登记隔离长文 profile"))?);
    let cfg = app.firefox_observer.clone().context("没有受管 Firefox")?;
    Ok(RepairTab::fixture(
        cfg, profile, &app.db, &r.post, &r.draft,
    )?)
}

fn desired(pack: &Pack, r: &Repair, applied: usize) -> Value {
    let mut doc = pack.input(false);
    let images = doc["images"].as_array_mut().unwrap();
    for step in r.plan.as_array().unwrap().iter().skip(applied) {
        let i = step["position"].as_u64().unwrap() as usize - 1;
        images[i]["id"] = step["old_id"].clone();
    }
    doc
}

fn matches(page: &Value, expected: &Value, baseline: &Value, state: &str) -> bool {
    if page["state"] != state
        || page["title"] != expected["title"]
        || page["cover"] != expected["cover"]["id"]
        || page["images"] != expected["images"]
    {
        return false;
    }
    let Some(blocks) = page["blocks"].as_array() else {
        return false;
    };
    let Some(wanted) = expected["blocks"].as_array() else {
        return false;
    };
    if blocks.len() != wanted.len()
        || !blocks
            .iter()
            .zip(wanted)
            .all(|(got, want)| got["kind"] == want["kind"] && got["text"] == want["text"])
    {
        return false;
    }
    baseline.is_null() || page["blocks"] == baseline["blocks"]
}

fn proof(page: &Value) -> Value {
    use sha2::{Digest, Sha256};
    json!({"state":page["state"],"blocks":page["blocks"].as_array().map(Vec::len),
        "unchanged_text_markup_sha256":page["blocks"].is_array().then(||format!("{:x}",Sha256::digest(page["blocks"].to_string()))),
        "cover":page["cover"],"images":page["images"]})
}

fn execute(app: &App, day: &str, task: i64, action: Action) -> ApiResult<Value> {
    let origin = isolation(app)?;
    let lockfile = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(app.db.with_extension("article-repair.lock"))
        .map_err(anyhow::Error::from)?;
    lockfile
        .try_lock()
        .map_err(|_| conflict("有修图动作正在核对，请等它留下回执"))?;
    let mut db = connection(&app.db)?;
    if let Action::Grant {
        actor,
        acknowledgement,
        account,
        original_url,
        draft_id,
        revision,
        replacements,
    } = action
    {
        let post = original_url
            .strip_prefix(PREFIX)
            .filter(|id| object_id(id))
            .ok_or_else(|| conflict("须指定该账号的精确原帖链接"))?;
        if actor != "统筹"
            || account != ACCOUNT
            || acknowledgement != ACKNOWLEDGEMENT
            || !object_id(&draft_id)
            || replacements.is_empty()
        {
            return Err(conflict(
                "统筹须明确确认这篇指定文章会短时下线，并核本稿和账号",
            ));
        }
        if load(&db, day, task)?.is_some() {
            return Err(conflict("本单已有放行记录，禁止重复开启修复"));
        }
        let pack = checked_pack(&db, day, task, &actor)?;
        if revision != pack.revision || !pack.input(false)["cover"].is_object() {
            return Err(conflict("修图须绑定当前审定稿和封面"));
        }
        let mut prior = 0;
        let mut plan = Vec::new();
        for next in replacements {
            let new = next
                .position
                .checked_sub(1)
                .and_then(|i| pack.images.get(i))
                .ok_or_else(|| conflict("图位不在本稿"))?;
            if next.position <= prior
                || next.old_id == new.id
                || next.old_id.len() != 64
                || !next
                    .old_id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(conflict("图位须按顺序唯一，必须提供旧图身份且新图与其不同"));
            }
            prior = next.position;
            plan.push(json!({"position":next.position,"after":new.after,"old_id":next.old_id,"new_id":new.id}));
        }
        let tx = db.transaction().map_err(sql)?;
        tx.execute("INSERT INTO article_repairs(task,day,actor,origin,post,draft,version,fingerprint,plan,stage,applied,granted_at)
          VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'granted',0,?10)",
            params![task,day,actor,origin,post,draft_id,revision,pack.fingerprint,json!(plan).to_string(),now()])
            .map_err(|e|if matches!(e,rusqlite::Error::SqliteFailure(ref inner,_) if inner.code==rusqlite::ErrorCode::ConstraintViolation) {
                conflict("该原帖已有修图单，须先对账") } else {sql(e)})?;
        evt(
            &tx,
            task,
            "authorization",
            "observed",
            json!({"actor":actor,"acknowledgement":acknowledgement,
            "account":account,"original_url":original_url,"draft_id":draft_id,"revision":revision,"fingerprint":pack.fingerprint}),
        )?;
        tx.commit().map_err(sql)?;
        return view(&db, day, task);
    }
    let (verb, actor) = match action {
        Action::Withdraw { actor } => ("withdraw", actor),
        Action::ReplaceNext { actor } => ("replace", actor),
        Action::VerifyPreview { actor } => ("preview", actor),
        Action::Republish { actor } => ("republish", actor),
        Action::Reconcile { actor } => ("reconcile", actor),
        Action::Grant { .. } => unreachable!(),
    };
    let r = load(&db, day, task)?.ok_or_else(|| conflict("未明确放行本篇短时下线"))?;
    if r.origin != origin || r.actor != actor {
        return Err(conflict("本次承办人或隔离站点与放行记录不符"));
    }
    let pack = checked_pack(&db, day, task, &actor)?;
    if r.version != pack.revision || r.fingerprint != pack.fingerprint {
        return Err(conflict("稿图已经改版，禁止沿用旧放行"));
    }
    let count = r.plan.as_array().unwrap().len();

    if verb == "reconcile" {
        let pending = r
            .pending
            .as_deref()
            .ok_or_else(|| conflict("没有待核动作"))?;
        let mut tab = start_tab(&db, app, &r)?;
        let (ok, page, next, applied) = if pending == "withdraw" {
            let public = tab.read("public")?;
            if public["state"] != "withdrawn" {
                return Ok(view(&db, day, task)?);
            }
            let draft = tab.read("draft")?;
            (
                matches(&draft, &desired(&pack, &r, 0), &r.baseline, "draft"),
                draft,
                "editing",
                0,
            )
        } else if pending == "republish" {
            let public = tab.read("public")?;
            (
                matches(
                    &public,
                    &desired(&pack, &r, count),
                    &r.baseline,
                    "published",
                ),
                public,
                "verified",
                count,
            )
        } else {
            let draft = tab.read("draft")?;
            (
                matches(
                    &draft,
                    &desired(&pack, &r, r.applied + 1),
                    &r.baseline,
                    "draft",
                ),
                draft,
                "editing",
                r.applied + 1,
            )
        };
        if ok {
            let tx = db.transaction().map_err(sql)?;
            tx.execute("UPDATE article_repairs SET stage=?2,applied=?3,pending=NULL,result=?4 WHERE task=?1",
                params![task,next,applied,proof(&page).to_string()]).map_err(sql)?;
            evt(
                &tx,
                task,
                pending,
                "observed",
                json!({"readback":proof(&page),"original_url":format!("{PREFIX}{}",r.post),"draft_id":r.draft}),
            )?;
            tx.commit().map_err(sql)?;
        }
        return view(&db, day, task);
    }
    if r.pending.is_some() {
        return Err(conflict(
            "上一步结果待核；只可对账，禁止重复撤下、替换或提交",
        ));
    }
    let admitted = match verb {
        "withdraw" => r.stage == "granted",
        "replace" => r.stage == "editing" && r.applied < count,
        "preview" => r.stage == "editing" && r.applied == count,
        "republish" => r.stage == "previewed" && r.applied == count,
        _ => false,
    };
    if !admitted {
        return Err(conflict("本阶段不允许该动作"));
    }
    let mut tab = start_tab(&db, app, &r)?;
    let expected = desired(&pack, &r, r.applied);
    if verb == "preview" {
        let page = tab.read("preview")?;
        if !matches(&page, &expected, &r.baseline, "preview") {
            return Err(conflict("预览的正文、封面或图位与审定版不符"));
        }
        let tx = db.transaction().map_err(sql)?;
        tx.execute(
            "UPDATE article_repairs SET stage='previewed',preview=?2 WHERE task=?1",
            params![task, proof(&page).to_string()],
        )
        .map_err(sql)?;
        evt(&tx, task, "preview", "observed", proof(&page))?;
        tx.commit().map_err(sql)?;
        return view(&db, day, task);
    }
    let (surface, state) = if verb == "withdraw" {
        ("public", "published")
    } else {
        ("draft", "draft")
    };
    let page = tab.read(surface)?;
    if !matches(&page, &expected, &r.baseline, state)
        || (verb == "republish"
            && r.preview["unchanged_text_markup_sha256"]
                != proof(&page)["unchanged_text_markup_sha256"])
    {
        return Err(conflict("当前页面与原稿、指定图位或审定预览不符"));
    }
    let media = if verb == "replace" {
        let step = &r.plan[r.applied];
        let position = step["position"].as_u64().unwrap() as usize;
        Some((position, pack.image_input(position - 1)))
    } else {
        None
    };
    let step = media
        .as_ref()
        .map(|(position, _)| format!("replace_{position}"))
        .unwrap_or_else(|| verb.into());
    // This record is committed before the browser receives any irreversible action.
    let tx = db.transaction().map_err(sql)?;
    tx.execute(
        "UPDATE article_repairs SET pending=?2,baseline=coalesce(baseline,?3) WHERE task=?1",
        params![task, step, (verb == "withdraw").then(|| page.to_string())],
    )
    .map_err(sql)?;
    evt(
        &tx,
        task,
        &step,
        "intent",
        json!({"before":proof(&page),"replacement":media.as_ref().map(|(position,input)|
        json!({"position":position,"after":input["after"],"id":input["id"]})),
        "original_url":format!("{PREFIX}{}",r.post),"draft_id":r.draft,"fingerprint":r.fingerprint}),
    )?;
    tx.commit().map_err(sql)?;
    let sent = tab.action(surface, verb, &page, media.as_ref().map(|(p, v)| (*p, v)));
    let mut result = view(&db, day, task)?;
    result["dispatch"] = if sent.is_ok() {
        "awaiting_readback"
    } else {
        "unknown"
    }
    .into();
    Ok(result)
}

pub(crate) async fn read(
    State(app): State<Arc<App>>,
    Route((day, task)): Route<(String, i64)>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let db = connection(&app.db)?;
    Ok(Json(view(&db, &day, task)?))
}

pub(crate) async fn apply(
    State(app): State<Arc<App>>,
    Route((day, task)): Route<(String, i64)>,
    h: HeaderMap,
    Json(action): Json<Action>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let result = tokio::task::spawn_blocking(move || execute(&app, &day, task, action))
        .await
        .map_err(anyhow::Error::from)??;
    Ok(Json(result))
}
