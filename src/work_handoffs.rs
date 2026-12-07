use crate::{connection, fact_source, invalid, same_host, valid_day, ApiError, ApiResult, App};
use anyhow::Result;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS role_work (
        id INTEGER PRIMARY KEY, day TEXT NOT NULL, request_key TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL,
        brief TEXT NOT NULL, fact TEXT, dispatcher TEXT NOT NULL, assignee TEXT NOT NULL, recipient TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('assigned','claimed','delivered','received')),
        created_at TEXT NOT NULL, result TEXT, artifact TEXT,
        UNIQUE(day,request_key));
      CREATE TABLE IF NOT EXISTS role_work_events (
        task_id INTEGER NOT NULL, action TEXT NOT NULL, actor TEXT NOT NULL, at TEXT NOT NULL,
        PRIMARY KEY(task_id,action), FOREIGN KEY(task_id) REFERENCES role_work(id));
      CREATE TABLE IF NOT EXISTS role_work_packages (
        task_id INTEGER NOT NULL, seq INTEGER NOT NULL, day TEXT NOT NULL, fact TEXT NOT NULL, channel TEXT NOT NULL,
        rev INTEGER NOT NULL, result TEXT NOT NULL, artifact TEXT, delivered_at TEXT NOT NULL,
        received_by TEXT, received_at TEXT,
        PRIMARY KEY(task_id,seq), FOREIGN KEY(task_id) REFERENCES role_work(id),
        FOREIGN KEY(day,fact,channel,rev) REFERENCES draft_versions(day,fact,channel,rev));")?;
    Ok(())
}

fn sql(e: rusqlite::Error) -> ApiError {
    anyhow::Error::from(e).into()
}
fn conflict(s: &str) -> ApiError {
    invalid(StatusCode::CONFLICT, s)
}
fn bounded(s: &str, cap: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= cap
}

fn requires_draft(kind: &str) -> bool {
    matches!(kind, "short" | "article" | "thread" | "image" | "publish")
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    fact: String,
    channel: String,
    revision: i64,
}

fn packages(c: &Connection, id: i64) -> Result<Vec<Value>> {
    let mut q=c.prepare("SELECT p.seq,p.day,p.fact,p.channel,p.rev,p.result,p.artifact,p.delivered_at,p.received_by,p.received_at,
        p.rev=(SELECT max(v.rev) FROM draft_versions v WHERE v.day=p.day AND v.fact=p.fact AND v.channel=p.channel),
        (SELECT r.decision FROM draft_reviews r WHERE r.day=p.day AND r.fact=p.fact AND r.channel=p.channel AND r.rev=p.rev)
        FROM role_work_packages p WHERE task_id=?1 ORDER BY seq DESC")?;
    let mut rows = q.query([id])?;
    let mut output = Vec::new();
    while let Some(r) = rows.next()? {
        let day: String = r.get(1)?;
        let fact: String = r.get(2)?;
        let channel: String = r.get(3)?;
        let rev: i64 = r.get(4)?;
        let layout = crate::layout::Layout::read(c, &day, &fact, &channel, rev)?;
        let media=if channel==crate::x_thread::CHANNEL {crate::x_thread::version_media_ids(c,&day,&fact,rev)?}
            else{layout.media_ids().map(str::to_owned).collect()};
        output.push(json!({"sequence":r.get::<_,i64>(0)?,"fact":fact,"channel":channel,"revision":rev,
            "result":r.get::<_,String>(5)?,"artifact":r.get::<_,Option<String>>(6)?,
            "delivered_at":r.get::<_,String>(7)?,"received_by":r.get::<_,Option<String>>(8)?,
            "received_at":r.get::<_,Option<String>>(9)?,"current":r.get::<_,bool>(10)?,
            "review":r.get::<_,Option<String>>(11)?,"media_ids":media}));
    }
    Ok(output)
}

fn latest(c: &Connection, id: i64) -> Result<Option<Value>> {
    Ok(packages(c, id)?.into_iter().next())
}

fn check_draft(
    c: &Connection,
    day: &str,
    kind: &str,
    fact: Option<&str>,
    b: &Binding,
) -> ApiResult<()> {
    let valid_channel = match kind {
        "short" => b.channel == "x",
        "article" => b.channel == "x_article",
        "thread" => b.channel == crate::x_thread::CHANNEL,
        "image" | "publish" => matches!(b.channel.as_str(), "x" | "x_article" | "web" | crate::x_thread::CHANNEL),
        _ => false,
    };
    if !valid_channel || fact.is_some_and(|f| f != b.fact) {
        return Err(invalid(
            StatusCode::BAD_REQUEST,
            "请选择本任务事实卡与对应渠道的稿件",
        ));
    }
    let current: Option<i64> = c
        .query_row(
            "SELECT max(rev) FROM draft_versions WHERE day=?1 AND fact=?2 AND channel=?3",
            params![day, b.fact, b.channel],
            |r| r.get(0),
        )
        .map_err(sql)?;
    match current {
        None => return Err(invalid(StatusCode::NOT_FOUND, "请先保存关联稿件")),
        Some(v) if v != b.revision => {
            return Err(conflict("关联稿件已有新版，请在原任务选择最新稿版"))
        }
        _ => {}
    }
    if kind == "image" && if b.channel==crate::x_thread::CHANNEL {
        crate::x_thread::version_media_ids(c,day,&b.fact,b.revision)?.is_empty()
    } else {crate::layout::Layout::read(c, day, &b.fact, &b.channel, b.revision)?.empty()}
    {
        return Err(conflict("请先把配图加入该稿版并保存装版"));
    }
    if kind == "publish" {
        crate::review::approved_fingerprint(
            c,
            &(day.to_owned(), b.fact.clone(), b.channel.clone()),
            b.revision,
        )?;
    }
    Ok(())
}

fn deliver_package(
    c: &Connection,
    day: &str,
    id: i64,
    actor: &str,
    result: &str,
    artifact: Option<&str>,
    b: Binding,
    now: &str,
    prior: Option<Value>,
) -> ApiResult<()> {
    if let Some(p) = prior.as_ref() {
        if p["fact"] != b.fact || p["channel"] != b.channel {
            return Err(conflict("更新交付须沿用原事实卡和渠道"));
        }
        if p["current"] == true {
            return Err(conflict("此任务已有当前版本的交付"));
        }
    }
    c.execute("INSERT INTO role_work_packages(task_id,seq,day,fact,channel,rev,result,artifact,delivered_at)
      VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
      params![id,prior.as_ref().and_then(|x|x["sequence"].as_i64()).unwrap_or(0)+1,day,b.fact,b.channel,b.revision,result,artifact,now]).map_err(sql)?;
    c.execute("UPDATE role_work SET state='delivered' WHERE id=?1", [id])
        .map_err(sql)?;
    c.execute(
        "INSERT OR IGNORE INTO role_work_events VALUES (?1,'deliver',?2,?3)",
        params![id, actor, now],
    )
    .map_err(sql)?;
    Ok(())
}

fn tasks(c: &Connection, day: &str, id: Option<i64>) -> Result<Vec<Value>> {
    let mut q=c.prepare("SELECT id,kind,title,brief,fact,dispatcher,assignee,recipient,state,created_at,result,artifact
        FROM role_work WHERE day=?1 AND (?2 IS NULL OR id=?2) ORDER BY id DESC")?;
    let mut events = c.prepare(
        "SELECT action,actor,at FROM role_work_events WHERE task_id=?1 ORDER BY at,action",
    )?;
    let mut tasks=q.query_map(params![day,id],|r|{
        let id=r.get::<_,i64>(0)?;
        let log=events.query_map([id],|e|Ok(json!({"action":e.get::<_,String>(0)?,"actor":e.get::<_,String>(1)?,
            "at":e.get::<_,String>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"id":id,"kind":r.get::<_,String>(1)?,"title":r.get::<_,String>(2)?,"brief":r.get::<_,String>(3)?,
            "fact":r.get::<_,Option<String>>(4)?,"dispatcher":r.get::<_,String>(5)?,"assignee":r.get::<_,String>(6)?,
            "recipient":r.get::<_,String>(7)?,"state":r.get::<_,String>(8)?,"created_at":r.get::<_,String>(9)?,
            "result":r.get::<_,Option<String>>(10)?,"artifact":r.get::<_,Option<String>>(11)?,"events":log}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    for task in &mut tasks {
        let id = task["id"].as_i64().unwrap();
        task["packages"] = json!(packages(c, id)?);
        if task["kind"] == "publish" {
            let assignee = task["assignee"].as_str().unwrap_or_default();
            // Older tasks can share a fact across channels. Keep the established Articles link first.
            for (channel, author_kind) in [("x_article", "article"), ("x", "short"), (crate::x_thread::CHANNEL, "thread")] {
                if let Some((source, sequence, fact, revision)) = crate::article_delivery::signed_assignment(
                    c, day, id, assignee, channel, author_kind,
                )? {
                    task["related_draft"] = json!({"source_task":source,"sequence":sequence,"fact":fact,
                        "channel":channel,"revision":revision});
                    break;
                }
            }
        }
        if let Some(case) = crate::relationship::read(c, id)? {
            task["relationship"] = case;
        }
    }
    Ok(tasks)
}

fn view(c: &Connection, day: &str) -> Result<Value> {
    Ok(
        json!({"date":day,"tasks":tasks(c,day,None)?,"scope":"local_handoff_only",
        "relationship_rounds":crate::relationship_schedule::view(c,day)?}),
    )
}

struct Assignment<'a> {
    key: &'a str,
    kind: &'a str,
    title: &'a str,
    brief: &'a str,
    fact: Option<&'a str>,
    actor: &'a str,
    assignee: &'a str,
    recipient: &'a str,
    relationship: Option<&'a crate::relationship::Draft>,
}

fn insert_assignment(c: &Connection, day: &str, now: &str, a: Assignment<'_>) -> ApiResult<i64> {
    c.execute("INSERT INTO role_work(day,request_key,kind,title,brief,fact,dispatcher,assignee,recipient,state,created_at)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'assigned',?10)",
        params![day,a.key,a.kind,a.title,a.brief,a.fact,a.actor,a.assignee,a.recipient,now]).map_err(sql)?;
    let id = c.last_insert_rowid();
    if let Some(case) = a.relationship {
        crate::relationship::insert(c, id, day, case)?;
    }
    Ok(id)
}

pub(crate) fn assign_relationship(
    c: &Connection,
    day: &str,
    now: &str,
    case: &crate::relationship::Draft,
    fact: Option<&str>,
    brief: &str,
) -> ApiResult<i64> {
    const DISPATCHER: &str = "工作台日历";
    let title = format!(
        "{}｜@{}",
        if case.intent == "follow_candidate" {
            "关注候选复核"
        } else {
            "到期取关复核"
        },
        case.target
    );
    let key = format!("relationship:{}:{}", case.intent, case.target);
    let id = insert_assignment(
        c,
        day,
        now,
        Assignment {
            key: &key,
            kind: "interaction",
            title: &title,
            brief,
            fact,
            actor: DISPATCHER,
            assignee: "采集",
            recipient: "统筹",
            relationship: Some(case),
        },
    )?;
    c.execute(
        "INSERT INTO role_work_events VALUES (?1,'assign',?2,?3)",
        params![id, DISPATCHER, now],
    )
    .map_err(sql)?;
    Ok(id)
}

pub async fn read(
    State(app): State<Arc<App>>,
    Path(day): Path<String>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    Ok(Json(view(&connection(&app.db)?, &day)?))
}

pub(crate) async fn read_open(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let c = Connection::open_with_flags(&app.db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql)?;
    let mut q = c
        .prepare(
            "SELECT id,day,kind,title,assignee,recipient,state
        FROM role_work WHERE state IN ('assigned','claimed','delivered') ORDER BY day,id",
        )
        .map_err(sql)?;
    let rows=q.query_map([], |r| {
        let (id,day,kind,title,assignee,recipient,state)=(r.get::<_,i64>(0)?,r.get::<_,String>(1)?,
            r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,
            r.get::<_,String>(5)?,r.get::<_,String>(6)?);
        let (next_action,next_role)=match state.as_str() {
            "assigned" => ("claim",&assignee),
            "claimed" => ("deliver",&assignee),
            _ => ("receive",&recipient),
        };
        Ok(json!({"id":id,"day":day,"kind":kind,"title":title,"state":state,
            "assignee":assignee,"recipient":recipient,"next_action":next_action,"next_role":next_role,
            "href":format!("/?date={day}&view=work&task={id}"),
            "detail_url":format!("/api/days/{day}/role-work/{id}")}))
    }).map_err(sql)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?;
    Ok(Json(json!({"scope":"local_handoff_only","tasks":rows})))
}

pub(crate) async fn read_one(
    State(app): State<Arc<App>>,
    Path((day, id)): Path<(String, i64)>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let c = Connection::open_with_flags(&app.db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql)?;
    let tx = c.unchecked_transaction().map_err(sql)?;
    let task = tasks(&tx, &day, Some(id))?
        .pop()
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "该业务日没有这张任务单"))?;
    Ok(Json(
        json!({"date":day,"task":task,"scope":"local_handoff_only"}),
    ))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Assign {
        request_key: String,
        kind: String,
        title: String,
        brief: String,
        actor: String,
        assignee: String,
        recipient: String,
        fact: Option<String>,
        relationship: Option<crate::relationship::Draft>,
    },
    Claim {
        id: i64,
        actor: String,
    },
    Deliver {
        id: i64,
        actor: String,
        result: String,
        artifact: Option<String>,
        binding: Option<Binding>,
    },
    Receive {
        id: i64,
        actor: String,
        package: Option<i64>,
    },
    RecordRelationship {
        id: i64,
        actor: String,
        observation: crate::relationship::Observation,
    },
}

pub async fn apply(
    State(app): State<Arc<App>>,
    Path(day): Path<String>,
    h: HeaderMap,
    Json(action): Json<Action>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    if !app.daily {
        return Err(invalid(StatusCode::FORBIDDEN, "请在日常工作台派领新任务"));
    }
    Ok(Json(apply_local(&mut connection(&app.db)?, &app.reader, &app.docs, &day, action)?))
}

fn apply_local(c: &mut Connection, reader: &std::path::Path, docs: &std::path::Path, day: &str, action: Action) -> ApiResult<Value> {
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshots WHERE day=?1)",
            [day],
            |r| r.get(0),
        )
        .map_err(sql)?;
    let relationship_only = if !exists {
        let task = match &action {
            Action::Claim { id, .. }
            | Action::Deliver { id, .. }
            | Action::Receive { id, .. }
            | Action::RecordRelationship { id, .. } => Some(*id),
            _ => None,
        };
        if let Some(id) = task {
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM role_work w JOIN relationship_cases r ON r.task=w.id
                WHERE w.id=?1 AND w.day=?2 AND w.kind='interaction' AND r.intent IN ('unfollow_review','follow_candidate')
                AND w.request_key=('relationship:' || r.intent || ':' || r.target))",
                params![id, day],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql)?
        } else {
            false
        }
    } else {
        false
    };
    if !exists && !relationship_only {
        return Err(invalid(StatusCode::NOT_FOUND, "所选业务日没有素材快照"));
    }
    let now = chrono::Utc::now().to_rfc3339();
    let (event, event_id, actor) = match action {
        Action::Assign {
            request_key,
            kind,
            title,
            brief,
            actor,
            assignee,
            recipient,
            fact,
            relationship,
        } => {
            if !bounded(&request_key, 100)
                || !bounded(&title, 200)
                || !bounded(&brief, 4000)
                || !bounded(&actor, 100)
                || !bounded(&assignee, 100)
                || !bounded(&recipient, 100)
                || !matches!(
                    kind.as_str(),
                    "material" | "short" | "article" | "thread" | "image" | "publish" | "interaction"
                )
                || assignee.trim() == recipient.trim()
            {
                return Err(invalid(
                    StatusCode::BAD_REQUEST,
                    "请填写任务说明、负责角色和不同的接收角色",
                ));
            }
            let actor = actor.trim().to_owned();
            let assignee = assignee.trim();
            let recipient = recipient.trim();
            let fact = fact.filter(|s| !s.trim().is_empty());
            let relationship = relationship
                .map(|r| crate::relationship::normalize(r, &kind))
                .transpose()?;
            if let Some(fact) = fact.as_deref() {
                let source = if requires_draft(&kind) && fact.starts_with("C-") {
                    crate::writing_source::current_candidate(&tx, &day, fact)?
                        .filter(|s| s["status"] == "ready")
                } else {
                    fact_source(&tx, &day, fact)?
                };
                // 独立稿号的铸造键（D-）既不是快照候选也不是快照事实卡，
                // 它的真实来源记录在 drafts 行的 source_day/source_key 上，
                // writing_source::resolve 对此类键返回冻结快照与关联。派单、
                // 签收和发布链路一律走原接口，铸造键与卡号同权闭环。
                let source = source.or_else(|| {
                    crate::writing_source::resolve(&tx, docs, &day, fact)
                        .ok()
                        .flatten()
                        .filter(|s| s["draft_key"].is_string())
                });
                if source.is_none() {
                    return Err(invalid(StatusCode::BAD_REQUEST, "本日没有这张事实卡"));
                }
            }
            let old = tx
                .query_row(
                    "SELECT id,kind,title,brief,dispatcher,assignee,recipient,fact FROM role_work
                WHERE day=?1 AND request_key=?2",
                    params![day, request_key],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, Option<String>>(7)?,
                        ))
                    },
                )
                .optional()
                .map_err(sql)?;
            if let Some((id, k, t, b, d, a, r, f)) = old {
                if (
                    k.as_str(),
                    t.as_str(),
                    b.as_str(),
                    d.as_str(),
                    a.as_str(),
                    r.as_str(),
                    f.as_deref(),
                ) != (
                    kind.as_str(),
                    title.as_str(),
                    brief.as_str(),
                    actor.as_str(),
                    assignee,
                    recipient,
                    fact.as_deref(),
                ) || !crate::relationship::same(&tx, id, relationship.as_ref())?
                {
                    return Err(conflict("此派单编号已用于另一件事"));
                }
                return Ok(view(&tx, day)?);
            }
            let id = insert_assignment(
                &tx,
                day,
                &now,
                Assignment {
                    key: &request_key,
                    kind: &kind,
                    title: &title,
                    brief: &brief,
                    fact: fact.as_deref(),
                    actor: &actor,
                    assignee,
                    recipient,
                    relationship: relationship.as_ref(),
                },
            )?;
            ("assign", id, actor)
        }
        Action::RecordRelationship {
            id,
            actor,
            observation,
        } => {
            crate::relationship::record(&tx, reader, day, id, actor.trim(), &now, observation)?;
            let out = view(&tx, day)?;
            tx.commit().map_err(sql)?;
            return Ok(out);
        }
        other => {
            let (id, actor, event, before, after, result, artifact, binding, expected_package) =
                match other {
                    Action::Claim { id, actor } => (
                        id, actor, "claim", "assigned", "claimed", None, None, None, None,
                    ),
                    Action::Deliver {
                        id,
                        actor,
                        result,
                        artifact,
                        binding,
                    } => (
                        id,
                        actor,
                        "deliver",
                        "claimed",
                        "delivered",
                        Some(result),
                        artifact,
                        binding,
                        None,
                    ),
                    Action::Receive { id, actor, package } => (
                        id,
                        actor,
                        "receive",
                        "delivered",
                        "received",
                        None,
                        None,
                        None,
                        package,
                    ),
                    _ => unreachable!(),
                };
            let actor = actor.trim().to_owned();
            let row=tx.query_row("SELECT state,assignee,recipient,result,artifact,kind,fact FROM role_work WHERE day=?1 AND id=?2",
                params![day,id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
                r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,String>(5)?,r.get::<_,Option<String>>(6)?))).optional().map_err(sql)?
                .ok_or_else(||invalid(StatusCode::NOT_FOUND,"没有这条新任务"))?;
            let expected = if event == "receive" { row.2 } else { row.1 };
            if actor != expected {
                return Err(conflict("该动作由任务上指定的角色处理"));
            }
            let artifact = artifact.filter(|s| !s.trim().is_empty());
            let prior = latest(&tx, id)?;
            if event == "deliver" {
                if row.5=="interaction" && crate::relationship::manual_status(&tx,id)?
                    .is_some_and(|a|a["status"]=="pending_reconciliation") {
                    return Err(conflict("人工关系动作的结果未核清，先在同一张单对账"));
                }
                if let Some(b) = binding {
                    let note = result
                        .as_deref()
                        .filter(|s| bounded(s, 16000))
                        .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "请填写交付说明"))?;
                    if artifact.as_deref().is_some_and(|s| !bounded(s, 1500)) {
                        return Err(invalid(StatusCode::BAD_REQUEST, "产物编号或路径过长"));
                    }
                    if !matches!(row.0.as_str(), "claimed" | "delivered" | "received") {
                        return Err(conflict("请先领取再交付"));
                    }
                    check_draft(&tx, day, &row.5, row.6.as_deref(), &b)?;
                    let same = prior.as_ref().is_some_and(|p| {
                        p["fact"] == b.fact
                            && p["channel"] == b.channel
                            && p["revision"] == b.revision
                            && p["result"] == note
                            && p["artifact"].as_str() == artifact.as_deref()
                    });
                    if !same {
                        deliver_package(
                            &tx,
                            day,
                            id,
                            &actor,
                            note,
                            artifact.as_deref(),
                            b,
                            &now,
                            prior,
                        )?;
                    }
                    let out = view(&tx, day)?;
                    tx.commit().map_err(sql)?;
                    return Ok(out);
                }
                if requires_draft(&row.5) && row.0 == "claimed" {
                    return Err(conflict("请把交付绑定到已保存的稿件版本"));
                }
            }
            if event == "receive" {
                if let Some(p) = prior {
                    let seq = p["sequence"].as_i64().unwrap();
                    if expected_package != Some(seq) || p["current"] != true {
                        return Err(conflict("这份交付已不是当前版本，请在原任务确认最新版"));
                    }
                    if p["received_at"].is_null() {
                        tx.execute("UPDATE role_work_packages SET received_by=?3,received_at=?4 WHERE task_id=?1 AND seq=?2",
                            params![id,seq,actor,now]).map_err(sql)?;
                        tx.execute("UPDATE role_work SET state='received' WHERE id=?1", [id])
                            .map_err(sql)?;
                        tx.execute(
                            "INSERT OR IGNORE INTO role_work_events VALUES (?1,'receive',?2,?3)",
                            params![id, actor, now],
                        )
                        .map_err(sql)?;
                    }
                    let out = view(&tx, day)?;
                    tx.commit().map_err(sql)?;
                    return Ok(out);
                }
                if requires_draft(&row.5) && row.0 == "delivered" {
                    return Err(conflict("历史交付未绑定稿版，请负责人先在原任务补交版本"));
                }
            }
            let old_event: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM role_work_events WHERE task_id=?1 AND action=?2)",
                    params![id, event],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            if old_event {
                if event == "deliver" && (row.3 != result || row.4 != artifact) {
                    return Err(conflict("交付已登记；需要改动时另开返修任务"));
                }
                return Ok(view(&tx, day)?);
            }
            if row.0 != before {
                return Err(conflict("请先完成上一环节"));
            }
            if event == "deliver" {
                if !result.as_ref().is_some_and(|s| bounded(s, 16000))
                    || artifact.as_ref().is_some_and(|s| !bounded(s, 1500))
                {
                    return Err(invalid(
                        StatusCode::BAD_REQUEST,
                        "请填写交付内容及可选的产物编号或路径",
                    ));
                }
                tx.execute(
                    "UPDATE role_work SET state=?2,result=?3,artifact=?4 WHERE id=?1",
                    params![id, after, result, artifact],
                )
                .map_err(sql)?;
            } else {
                tx.execute(
                    "UPDATE role_work SET state=?2 WHERE id=?1",
                    params![id, after],
                )
                .map_err(sql)?;
            }
            (event, id, actor)
        }
    };
    tx.execute(
        "INSERT INTO role_work_events VALUES (?1,?2,?3,?4)",
        params![event_id, event, actor, now],
    )
    .map_err(sql)?;
    let out = view(&tx, day)?;
    tx.commit().map_err(sql)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_task_handoff_is_role_bound_and_repeatable() {
        let mut db = crate::connection(std::path::Path::new(":memory:")).unwrap();
        let day = "2026-11-28";
        db.execute(
            "INSERT INTO snapshots VALUES (?1,?2,1)",
            params![day, r#"{"facts":[{"id":"P-20261128-07"}]}"#],
        )
        .unwrap();
        fn apply(
            db: &mut Connection,
            day: &str,
            obj: Value,
        ) -> Result<Value, (StatusCode, String)> {
            apply_local(db, std::path::Path::new("."), std::path::Path::new("."), day, serde_json::from_value(obj).unwrap()).map_err(|e| (e.0, e.1))
        }
        let assignment = json!({"action":"assign","request_key":"task-1","kind":"interaction","title":"本地测试","brief":"交互动观察",
            "actor":"统筹","assignee":"写手","recipient":"发布","fact":"P-20261128-07"});
        let original = apply(&mut db, day, assignment.clone()).unwrap();
        assert_eq!(apply(&mut db, day, assignment).unwrap(), original);
        let id = original["tasks"][0]["id"].as_i64().unwrap();
        assert_eq!(
            apply(
                &mut db,
                day,
                json!({"action":"receive","id":id,"actor":"发布"})
            )
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            apply(
                &mut db,
                day,
                json!({"action":"claim","id":id,"actor":"图工"})
            )
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );
        apply(
            &mut db,
            day,
            json!({"action":"claim","id":id,"actor":"写手"}),
        )
        .unwrap();
        let deliver = json!({"action":"deliver","id":id,"actor":"写手","result":"短稿本地正文","artifact":"X 草稿第 1 版"});
        let done = apply(&mut db, day, deliver.clone()).unwrap();
        assert_eq!(apply(&mut db, day, deliver).unwrap(), done);
        assert_eq!(done["tasks"][0]["state"], "delivered");
        let final_state = apply(
            &mut db,
            day,
            json!({"action":"receive","id":id,"actor":"发布"}),
        )
        .unwrap();
        assert_eq!(final_state["tasks"][0]["state"], "received");
        assert_eq!(
            final_state["tasks"][0]["events"].as_array().unwrap().len(),
            4
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM simulation_calendar", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
