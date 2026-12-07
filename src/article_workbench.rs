use super::{event, held_for, no, sql, task};
use crate::{
    article_delivery::{self, Pack},
    connection, invalid, ApiResult, App,
};
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const LANE: &str = "x-article";
const ACCOUNT: &str = "@example_workbench_account";
const EDITOR: &str = "https://x.com/compose/articles/edit/";
const CONTRACT: &str = "article_workbench_v1";

#[path = "article_creation.rs"]
mod creation;

pub(crate) fn creation_transport_jobs(c:&Connection)->ApiResult<Vec<Value>>{
    creation::transport_jobs(c)
}

pub(super) fn schema(c: &Connection) -> anyhow::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS article_workbench_receipts(
        task INTEGER PRIMARY KEY REFERENCES firefox_article_work(task),
        operation TEXT NOT NULL UNIQUE, expected TEXT NOT NULL, started_at TEXT NOT NULL,
        layout TEXT, preview TEXT, reopened TEXT, intent_at TEXT, public TEXT
    )",
    )?;
    Ok(())
}

fn platform_id(value: &str) -> bool {
    (15..=20).contains(&value.len()) && value.bytes().all(|v| v.is_ascii_digit())
}

pub(super) fn bound_editor(c: &Connection, id: i64) -> ApiResult<Option<String>> {
    let pending: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM firefox_draft_creations WHERE task=?1 AND state='pending')",
        [id], |r| r.get(0)).map_err(sql)?;
    if pending {
        return Ok(None);
    }
    let mut stmt = c
        .prepare(
            "SELECT object FROM firefox_article_work WHERE task=?1
        UNION SELECT object FROM firefox_draft_creations WHERE task=?1 AND state='bound'
        UNION SELECT s.object FROM firefox_slots s JOIN firefox_profiles p USING(lane)
          WHERE s.task=?1 AND s.lane='x-article' AND p.account=?2",
        )
        .map_err(sql)?;
    let objects = stmt
        .query_map(params![id, ACCOUNT], |r| r.get::<_, Option<String>>(0))
        .map_err(sql)?;
    let mut bound = None;
    for candidate in objects {
        let Some(object) = candidate.map_err(sql)? else {
            continue;
        };
        if !object.strip_prefix(EDITOR).is_some_and(platform_id) {
            continue;
        }
        if bound.as_ref().is_some_and(|prior| prior != &object) {
            return Err(no("原单存在两个不同的草稿绑定，请先对账"));
        }
        bound = Some(object);
    }
    Ok(bound)
}

fn legacy_draft_evidence(c: &Connection, day: &str, id: i64) -> ApiResult<Option<Value>> {
    let historical = c.query_row(
        "SELECT w.object,w.rev,w.attempted_at,w.release_at,w.public_url
        FROM firefox_article_work w JOIN firefox_slots s ON s.task=w.task AND s.object=w.object
        JOIN firefox_profiles p ON p.lane=s.lane AND p.account=?3
        WHERE w.day=?1 AND w.task=?2 AND s.lane=?4 AND EXISTS(
          SELECT 1 FROM firefox_slot_events e WHERE e.task=w.task
          AND ((e.action='bind-draft' AND e.evidence=w.object)
            OR (e.action='verified-existing-draft' AND
              json_extract(CASE WHEN json_valid(e.evidence) THEN e.evidence ELSE '{}' END,'$.object')=w.object)))",
        params![day, id, ACCOUNT, LANE],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,Option<String>>(2)?,
                r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?)),
    ).optional().map_err(sql)?;
    Ok(historical.and_then(|(editor,revision,attempted,release,public)| {
        let draft_id=editor.strip_prefix(EDITOR).filter(|v|platform_id(v))?;
        Some(json!({"draft_id":draft_id,"revision":revision,"attempted_at":attempted,"release_at":release,
            "public_link_recorded":public.is_some(),"evidence":"legacy_slot_and_layout"}))
    }))
}

pub(super) fn owns_layout(c: &Connection, id: i64) -> ApiResult<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM article_workbench_receipts WHERE task=?1)",
        [id],
        |r| r.get(0),
    )
    .map_err(sql)
}

pub(super) fn owns_creation(c: &Connection, id: i64) -> ApiResult<bool> {
    Ok(creation::view(c, id)?["carrier"] == "article_workbench")
}

fn read_receipts(c: &Connection, id: i64) -> ApiResult<Option<Value>> {
    let data = c
        .query_row(
            "SELECT b.operation,b.expected,b.started_at,b.layout,b.preview,b.reopened,coalesce(d.intent,b.intent_at),
            b.public,w.release_at,w.public_url,w.object FROM article_workbench_receipts b
            JOIN firefox_article_work w USING(task) LEFT JOIN x_local_dispatch d
              ON d.task=b.task AND d.carrier='article_workbench' WHERE b.task=?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, String>(10)?,
                ))
            },
        )
        .optional()
        .map_err(sql)?;
    let Some((
        operation,
        expected,
        started,
        layout,
        preview,
        reopened,
        intent,
        public,
        release,
        url,
        object,
    )) = data
    else {
        return Ok(None);
    };
    let parse = |value: Option<String>| -> ApiResult<Value> {
        value
            .map(|v| serde_json::from_str::<Value>(&v).map_err(anyhow::Error::from))
            .transpose()
            .map(Option::unwrap_or_default)
            .map_err(Into::into)
    };
    Ok(Some(
        json!({"operation":operation,"package":parse(Some(expected))?,"started_at":started,
        "layout":parse(layout)?,"preview":parse(preview)?,"reopened":parse(reopened)?,
        "intent_at":intent,"public":parse(public)?,"release_at":release,"public_url":url,"editor":object}),
    ))
}

pub(super) fn view(
    c: &Connection,
    day: &str,
    id: i64,
    actor: &str,
    normal: bool,
    task_clock: bool,
) -> ApiResult<Value> {
    let current = article_delivery::assignment(c, day, id, actor).map_err(sql)?;
    let mut receipts = read_receipts(c, id)?;
    let draft_creation = creation::view(c, id)?;
    if current.is_none() && receipts.is_none() && draft_creation.is_null() {
        return Ok(Value::Null);
    }
    let editor = bound_editor(c, id)?;
    let approval = current.as_ref().and_then(|(_, _, fact, rev)| {
        crate::review::approved_fingerprint(
            c,
            &(day.to_owned(), fact.clone(), "x_article".into()),
            *rev,
        )
        .ok()
    });
    let up_to_date = approval.as_deref().is_some_and(|hash| {
        receipts
            .as_ref()
            .is_none_or(|r| r["package"]["fingerprint"] == hash)
    });
    let stop = held_for(c, ACCOUNT, LANE)?;
    let schedule = crate::x_dispatch::dispatch_view(c, day, id, true)?;
    let phase = match receipts.as_mut() {
        Some(r) => {
            let phase = if r["public_url"].is_string() {
                "published"
            } else if r["intent_at"].is_string() {
                "awaiting_public_readback"
            } else if !up_to_date {
                "superseded"
            } else if let Some(state) = schedule["state"].as_str() {
                match state {
                    "queued" => "scheduled",
                    "ready_for_browser" => "ready_for_browser",
                    "blocked" => "schedule_blocked",
                    "missed" => "missed",
                    _ => "scheduled",
                }
            } else if r["release_at"].is_string() {
                "released"
            } else if r["reopened"].is_object() {
                "ready_for_release"
            } else if r["preview"].is_object() {
                "awaiting_reopen"
            } else if r["layout"].is_object() {
                "awaiting_private_preview"
            } else {
                "awaiting_layout_readback"
            };
            // The frozen complete packet is only issued through the guarded command.
            r["package"].as_object_mut().map(|p| p.remove("material"));
            phase
        }
        None if editor.is_none() && draft_creation["state"] == "awaiting_reconciliation" => {
            "draft_creation_pending"
        }
        None if editor.is_none() && draft_creation["state"] == "legacy_reconciliation_required" => {
            "legacy_reconciliation_required"
        }
        None if editor.is_none() && draft_creation["state"] == "planned" => "draft_creation_planned",
        None if editor.is_none() => "awaiting_original_draft",
        None if !up_to_date => "awaiting_review",
        None if c
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM firefox_article_work WHERE task=?1
          AND (attempted_at IS NOT NULL OR release_at IS NOT NULL OR public_url IS NOT NULL))
          OR EXISTS(SELECT 1 FROM firefox_article_cover_attempt WHERE task=?1)
          OR EXISTS(SELECT 1 FROM firefox_article_inline_attempt WHERE task=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql)? =>
        {
            "legacy_reconciliation_required"
        }
        None => "ready_for_layout",
    };
    let historical = if phase=="legacy_reconciliation_required" {legacy_draft_evidence(c,day,id)?}else{None};
    let transport=if normal {
        Some(crate::article_transport::projection(c,id,receipts.as_ref().and_then(|r|r["operation"].as_str())
            .or_else(||draft_creation["operation"].as_str()))?)
    }else{None};
    Ok(
        json!({"contract":CONTRACT,"carrier":if normal {"browser_adapter_required"} else {"managed_firefox"},
        "actor":actor,"account":ACCOUNT,"editor":editor,"current_revision":current.map(|a|a.3),
        "current_fingerprint":approval,"approval_current":up_to_date,"phase":phase,"account_stop":stop,
        "run":receipts,"schedule":schedule,"clock_running":task_clock,"creation":draft_creation,
        "historical_draft":historical,"transport":transport}),
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReadbackPhase {
    Layout,
    PrivatePreview,
    Reopened,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SeenMedia {
    id: String,
    loaded: bool,
    source_sha: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SeenInline {
    id: String,
    loaded: bool,
    source_sha: Option<String>,
    after: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    url: String,
    draft_id: String,
    account: String,
    observed_at: String,
    title: String,
    blocks: Value,
    cover: Option<SeenMedia>,
    images: Vec<SeenInline>,
}

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    PlanCreate {
        revision: i64,
        fingerprint: String,
        confirmed: bool,
    },
    BeginCreate {
        operation: String,
        observed: creation::Baseline,
    },
    InspectCreate,
    BindCreated {
        operation: String,
        observed: creation::CreatedDraft,
    },
    PrepareLayout {
        revision: i64,
        fingerprint: String,
    },
    Inspect {
        operation: String,
    },
    Readback {
        operation: String,
        phase: ReadbackPhase,
        observed: Observation,
    },
    Release {
        operation: String,
        confirmed: bool,
    },
    Schedule {
        operation: String,
        confirmed: bool,
        window: crate::x_dispatch::PublishWindow,
    },
    ClaimScheduled {
        operation: String,
        observed: Observation,
    },
    BeginManualSubmit {
        operation: String,
        confirmed: bool,
        observed: Observation,
    },
    ReadPublic {
        operation: String,
        observed: PublicReadback,
    },
    RequestPublicReadback {
        operation: String,
        url: String,
    },
    RecordStop {
        operation: String,
        reason: String,
        http_status: Option<u16>,
        observed_at: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublicReadback {
    url: String,
    account: String,
    published_at: String,
    title: String,
    blocks: Value,
    media: Option<PublicMedia>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct PublicMedia {
    cover_count: Option<u16>,
    cover_id: Option<String>,
    inline: Option<Vec<PublicInline>>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct PublicInline {
    id: Option<String>,
    after: Option<usize>,
}

fn timestamp(raw: &str) -> ApiResult<DateTime<chrono::FixedOffset>> {
    DateTime::parse_from_rfc3339(raw).map_err(|_| no("回执缺少带时区的时间"))
}

fn active(c: &Connection, id: i64, operation: &str) -> ApiResult<Value> {
    read_receipts(c, id)?
        .filter(|r| r["operation"] == operation)
        .ok_or_else(|| no("回执不属于原发布单的这次长文办理"))
}

fn require_version(pack: &Pack, current: &Value) -> ApiResult<()> {
    if current["package"]["revision"] != pack.revision
        || current["package"]["fingerprint"] != pack.fingerprint
    {
        return Err(no(
            "审定稿已改版，这次装版或放行不能沿用；已有提交意图只核原稿",
        ));
    }
    Ok(())
}

fn external_dispatch(c: &Connection, day: &str, fact: &str) -> ApiResult<()> {
    let blocked: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM x_local_dispatch
        WHERE day=?1 AND fact=?2 AND channel='x_article' AND
            (carrier='article_workbench' OR intent IS NOT NULL OR state='queued'))
        OR EXISTS(SELECT 1 FROM manual_x_handoffs WHERE day=?1 AND fact=?2 AND channel='x_article'
            AND (planned_at IS NOT NULL OR post_id IS NOT NULL))",
            params![day, fact],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if blocked {
        return Err(no("原稿已有放行队列、未决提交或原帖，只能沿原记录办理"));
    }
    Ok(())
}

fn authorize_release(
    c: &Connection,
    day: &str,
    id: i64,
    actor: &str,
    operation: &str,
    current: &Value,
    pack: &Pack,
    confirmed: bool,
) -> ApiResult<()> {
    if !confirmed || !current["reopened"].is_object() {
        return Err(no("先核同稿预览和重开，再明确放行当前版本"));
    }
    if current["release_at"].is_null() {
        let cmd = super::DraftAction::AllowSubmit {
            actor: actor.to_owned(),
            account_confirmed: true,
            cover_confirmed: true,
        };
        let stage = article_delivery::stage(
            c,
            day,
            id,
            current["editor"].as_str().unwrap_or_default(),
            pack,
            false,
            &cmd,
        )?;
        article_delivery::finish(
            c,
            day,
            id,
            actor,
            pack,
            &cmd,
            &stage,
            None,
            &mut json!({"layout":"page_matches"}),
        )?;
        event(
            c,
            id,
            "article-workbench-release",
            &json!({"operation":operation,"revision":pack.revision,
            "fingerprint":pack.fingerprint,"actor":actor})
            .to_string(),
        )?;
    }
    Ok(())
}

pub(crate) fn apply(
    app: &App,
    day: &str,
    id: i64,
    actor: &str,
    command: Command,
) -> ApiResult<Value> {
    apply_transport(app,day,id,actor,command,None)
}

pub(crate) fn apply_transport(
    app: &App,
    day: &str,
    id: i64,
    actor: &str,
    command: Command,
    offered: Option<(&str,&str)>,
) -> ApiResult<Value> {
    let mut c = connection(&app.db)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    if let Some((operation,action))=offered {
        crate::article_transport::require_offer(&tx,day,id,actor,operation,action)?;
    }
    let (owner, _, state, kind) = task(&tx, day, id)?;
    if kind != "publish"
        || actor != owner
        || (state != "claimed"
            && !(matches!(&command, Command::ReadPublic { .. } | Command::RequestPublicReadback { .. })
                && matches!(state.as_str(), "delivered" | "received")))
    {
        return Err(invalid(
            StatusCode::FORBIDDEN,
            "仅原发布单办理人可操作本单长文",
        ));
    }
    if !crate::browser_routing::normal_x(app, LANE)
        && !matches!(&command, Command::ReadPublic { .. })
    {
        return Err(no("本单为受管 Firefox 路线，请从原发布单用现有装版操作"));
    }
    if !matches!(
        &command,
        Command::RecordStop { .. } | Command::ClaimScheduled { .. }
    ) && held_for(&tx, ACCOUNT, LANE)?.is_some()
    {
        return Err(no("X 长文有访问停点，保持原稿及意图，不能继续在线办理"));
    }
    let mut packet = Value::Null;
    let mut submission = Value::Null;
    match command {
        Command::PlanCreate {
            revision,
            fingerprint,
            confirmed,
        } => {
            let pack = article_delivery::package(&tx, day, id, actor)?;
            if !confirmed || pack.revision != revision || pack.fingerprint != fingerprint {
                return Err(no("请在原单确认当前审定稿的建稿动作"));
            }
            packet = creation::plan(&tx, day, id, actor, &pack)?;
        }
        Command::BeginCreate {
            operation,
            observed,
        } => {
            if !crate::task_admin::dispatch_enabled(&tx,"x_article")? {
                return Err(no("长文通道已暂停，未登记建稿意图"));
            }
            let pack = article_delivery::package(&tx, day, id, actor)?;
            packet = creation::begin(&tx, day, id, actor, &pack, &operation, observed)?;
        }
        Command::InspectCreate => {
            packet = creation::inspect(&tx, id, actor)?;
        }
        Command::BindCreated {
            operation,
            observed,
        } => {
            packet = creation::bind(&tx, id, actor, &operation, observed)?;
        }
        Command::PrepareLayout {
            revision,
            fingerprint,
        } => {
            let pack = article_delivery::package(&tx, day, id, actor)?;
            if revision != pack.revision || fingerprint != pack.fingerprint {
                return Err(no("请刷新本单审定稿版"));
            }
            external_dispatch(&tx, day, &pack.fact)?;
            let object = bound_editor(&tx, id)?
                .ok_or_else(|| no("先核对并绑定原单草稿；没有绑定时不打开或新建其它草稿"))?;
            if owns_layout(&tx, id)? {
                return Err(no("装版已领取，请核对同一草稿，不重复下发"));
            }
            let reused: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM firefox_article_work WHERE task<>?1 AND object=?2)
                OR EXISTS(SELECT 1 FROM firefox_draft_creations WHERE task<>?1 AND object=?2 AND state='bound')
                OR EXISTS(SELECT 1 FROM firefox_slots WHERE task<>?1 AND object=?2 AND lane='x-article')",
                params![id,object], |r|r.get(0)).map_err(sql)?;
            if reused {
                return Err(no("该平台草稿已绑定其它发布单，未下发装版"));
            }
            let old_cover: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM firefox_article_cover_attempt WHERE task=?1)",
                    [id],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            let old_inline: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM firefox_article_inline_attempt WHERE task=?1)",
                    [id],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            let old = tx.query_row("SELECT attempted_at,release_at,public_url FROM firefox_article_work WHERE task=?1",
                [id], |r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?)))
                .optional().map_err(sql)?;
            if old_cover
                || old_inline
                || old.is_some_and(|(a, r, u)| a.is_some() || r.is_some() || u.is_some())
            {
                return Err(no(
                    "已有旧装版或放行记录，请沿原执行器核对，不能换执行器重新装版",
                ));
            }
            let old_cmd = super::DraftAction::Layout {
                actor: actor.to_owned(),
                account_confirmed: false,
            };
            article_delivery::stage(&tx, day, id, &object, &pack, true, &old_cmd)?;
            let op: String = tx
                .query_row("SELECT lower(hex(randomblob(24)))", [], |r| r.get(0))
                .map_err(sql)?;
            let mut expected = pack.metadata();
            expected["material"] = pack.browser_packet(day);
            let at = Utc::now().to_rfc3339();
            tx.execute("INSERT INTO article_workbench_receipts(task,operation,expected,started_at) VALUES(?1,?2,?3,?4)",
                params![id,op,expected.to_string(),at]).map_err(sql)?;
            event(
                &tx,
                id,
                "article-workbench-layout-request",
                &json!({"operation":op,"object":object,
                "revision":pack.revision,"fingerprint":pack.fingerprint})
                .to_string(),
            )?;
            packet = json!({"operation":op,"account":ACCOUNT,"editor":object,"draft_id":object.strip_prefix(EDITOR),
                "material":expected["material"],"revision":pack.revision,"fingerprint":pack.fingerprint,
                "execution":"adapter_required"});
        }
        Command::Inspect { operation } => {
            let r = active(&tx, id, &operation)?;
            packet = json!({"operation":operation,"account":ACCOUNT,"editor":r["editor"],
                "draft_id":r["editor"].as_str().and_then(|url|url.strip_prefix(EDITOR)),
                "material":r["package"]["material"],"revision":r["package"]["revision"],
                "fingerprint":r["package"]["fingerprint"],"execution":"read_only"});
        }
        Command::Readback {
            operation,
            phase,
            observed,
        } => {
            let current = active(&tx, id, &operation)?;
            let pack = article_delivery::package(&tx, day, id, actor)?;
            require_version(&pack, &current)?;
            record_readback(&tx, id, &current, phase, observed)?;
        }
        Command::Release {
            operation,
            confirmed,
        } => {
            let current = active(&tx, id, &operation)?;
            let pack = article_delivery::package(&tx, day, id, actor)?;
            require_version(&pack, &current)?;
            authorize_release(&tx, day, id, actor, &operation, &current, &pack, confirmed)?;
        }
        Command::Schedule {
            operation,
            confirmed,
            window,
        } => {
            let current = active(&tx, id, &operation)?;
            let pack = article_delivery::package(&tx, day, id, actor)?;
            require_version(&pack, &current)?;
            if current["intent_at"].is_string() || current["public_url"].is_string() {
                return Err(no("已有提交意图，只能查本单排期和原帖"));
            }
            authorize_release(&tx, day, id, actor, &operation, &current, &pack, confirmed)?;
            let editor = current["editor"].as_str().unwrap_or_default();
            crate::x_dispatch::grant_article_browser(&tx, day, id, actor, &pack, editor, window)?;
        }
        Command::ClaimScheduled {
            operation,
            observed,
        } => {
            let current = active(&tx, id, &operation)?;
            if current["intent_at"].is_string() {
                submission = json!({"state":"reconcile_only","intent_recorded":true,
                    "reason":"本单已有提交意图，只能对账"});
            } else {
                let result = (|| -> ApiResult<Value> {
                    if held_for(&tx, ACCOUNT, LANE)?.is_some() {
                        return Err(no("X 长文有访问停点，未登记此次提交意图"));
                    }
                    if crate::article_transport::short_readback_in_progress(&tx,Utc::now())? {
                        return Err(no("已提交的短帖正在回读，未登记长文提交意图"));
                    }
                    let pack = article_delivery::package(&tx, day, id, actor)?;
                    require_version(&pack, &current)?;
                    let editor = current["editor"].as_str().unwrap_or_default();
                    let proof = verify_editor(
                        &current,
                        &observed,
                        editor,
                        &current["reopened"]["observed_at"],
                        false,
                    )?;
                    crate::x_dispatch::claim_article_browser(
                        &tx,
                        day,
                        id,
                        actor,
                        &pack,
                        editor,
                        timestamp(&observed.observed_at)?,
                        &proof,
                    )
                })();
                match result {
                    Ok(value) => {
                        packet = value;
                        packet["operation"] = operation.into();
                        packet["execution"] = "scheduled_browser_submit".into();
                        submission = json!({"state":"intent_recorded","intent_recorded":true});
                    }
                    Err(error) if error.0.is_client_error() => {
                        // Domain rejections above precede the intent write. Keep
                        // transport/SQLite failures unclassified for readback.
                        submission = json!({"state":"not_submitted","intent_recorded":false,"reason":error.1});
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Command::BeginManualSubmit {
            operation,
            confirmed,
            observed,
        } => {
            let current = active(&tx, id, &operation)?;
            let pack = article_delivery::package(&tx, day, id, actor)?;
            require_version(&pack, &current)?;
            external_dispatch(&tx, day, &pack.fact)?;
            if !confirmed
                || current["release_at"].is_null()
                || !current["reopened"].is_object()
                || current["intent_at"].is_string()
            {
                return Err(no("须由发布岗放行后确认一次；若已有提交意图只能核原帖"));
            }
            let checked = timestamp(&observed.observed_at)?;
            if checked < Utc::now() - Duration::minutes(2) {
                return Err(no("请先在原草稿核对当前正文及图片，再确认提交"));
            }
            let editor = current["editor"].as_str().unwrap_or_default();
            let fresh = verify_editor(
                &current,
                &observed,
                editor,
                &current["reopened"]["observed_at"],
                false,
            )?;
            if crate::x_dispatch::live_article_gate(&tx, ACCOUNT, id)?.is_some() {
                return Err(no("同账号仍有未决长文或上一小时已提交的长文；先按原单对账"));
            }
            let at = Utc::now().to_rfc3339();
            tx.execute(
                "UPDATE article_workbench_receipts SET intent_at=?2 WHERE task=?1",
                params![id, at],
            )
            .map_err(sql)?;
            event(
                &tx,
                id,
                "article-workbench-manual-submit-intent",
                &json!({"operation":operation,"actor":actor,"at":at,"before_submit":fresh})
                    .to_string(),
            )?;
            packet = json!({"operation":operation,"editor":current["editor"],"account":ACCOUNT,
                "revision":pack.revision,"fingerprint":pack.fingerprint,"execution":"manual_confirmation_only"});
        }
        Command::ReadPublic {
            operation,
            observed,
        } => {
            if offered.is_some() && crate::article_transport::public_readback_url(&tx,id,&operation)?.as_deref()
                != Some(observed.url.as_str()) {
                return Err(no("公开回执不是原单本次派发所指定的原帖"));
            }
            read_public(&tx, day, id, &active(&tx, id, &operation)?, observed)?;
        }
        Command::RequestPublicReadback { operation, url } => {
            if offered.is_some() {
                return Err(no("请从原发布单登记只读对账"));
            }
            let current=active(&tx,id,&operation)?;
            if current["intent_at"].is_null() || !current["public_url"].is_null() || !current["public"].is_null() {
                return Err(no("只有已登记提交意图且原帖未核的长文可登记只读对账"));
            }
            if crate::article_transport::request_public_readback(&tx,id,&operation,actor,url.trim())? {
                event(&tx,id,"article-public-readback-requested",
                    &json!({"operation":operation,"actor":actor,"url":url.trim()}).to_string())?;
            }
        }
        Command::RecordStop {
            operation,
            reason,
            http_status,
            observed_at,
        } => {
            let started = match read_receipts(&tx, id)?.filter(|v| v["operation"] == operation) {
                Some(r) => r["started_at"].as_str().map(str::to_owned),
                None => creation::started(&tx, id, actor, &operation)?,
            }
            .ok_or_else(|| no("停点回执不属于本次办理"))?;
            let at = timestamp(&observed_at)?;
            if at < timestamp(&started)?
                || at > Utc::now() + Duration::seconds(30)
                || !matches!(
                    (reason.as_str(), http_status),
                    ("login_required", None | Some(401))
                        | ("challenge", None | Some(403))
                        | ("access_denied", None | Some(403))
                        | ("rate_limit", None | Some(429))
                )
            {
                return Err(no("该回执无法证明本次长文出现了登录、验证、拒绝或限流停点"));
            }
            if held_for(&tx, ACCOUNT, LANE)?.is_none() {
                super::record_observed_stop(
                    &tx,
                    ACCOUNT,
                    id,
                    &reason,
                    LANE,
                    "article",
                    "原单浏览器观察",
                    &json!({"http_status":http_status,"network":{"observed_at":at.to_rfc3339()}}),
                )?;
            }
        }
    }
    tx.commit().map_err(sql)?;
    Ok(
        json!({"article_workbench":view(&c,day,id,actor,crate::browser_routing::normal_x(app,LANE),app.task_clock)?,
            "packet":packet,"submission":submission}),
    )
}

fn media_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 100
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn record_readback(
    c: &Connection,
    id: i64,
    r: &Value,
    phase: ReadbackPhase,
    o: Observation,
) -> ApiResult<()> {
    let editor = r["editor"].as_str().unwrap_or_default();
    let (field, predecessor, wanted_url) = match phase {
        ReadbackPhase::Layout => ("layout", &r["started_at"], editor.to_owned()),
        ReadbackPhase::PrivatePreview => (
            "preview",
            &r["layout"]["observed_at"],
            format!("{editor}/preview"),
        ),
        ReadbackPhase::Reopened => ("reopened", &r["preview"]["observed_at"], editor.to_owned()),
    };
    if r["release_at"].is_string() || r[field].is_object() {
        return Err(no("已登记该步骤或已放行，保留原回执"));
    }
    let proof = verify_editor(r, &o, &wanted_url, predecessor, field == "layout")?;
    c.execute(
        &format!("UPDATE article_workbench_receipts SET {field}=?2 WHERE task=?1"),
        params![id, proof.to_string()],
    )
    .map_err(sql)?;
    event(
        c,
        id,
        &format!("article-workbench-{field}-readback"),
        &proof.to_string(),
    )
}

fn verify_editor(
    r: &Value,
    o: &Observation,
    wanted_url: &str,
    predecessor: &Value,
    first: bool,
) -> ApiResult<Value> {
    let editor = r["editor"].as_str().unwrap_or_default();
    let material = &r["package"]["material"];
    let at = timestamp(&o.observed_at)?;
    let min = timestamp(
        predecessor
            .as_str()
            .ok_or_else(|| no("先交上一步同稿回执"))?,
    )?;
    if o.url != wanted_url
        || o.account != ACCOUNT
        || editor.strip_prefix(EDITOR) != Some(o.draft_id.as_str())
        || at <= min
        || at > Utc::now() + Duration::seconds(30)
        || o.title != material["title"]
        || o.blocks != material["blocks"]
    {
        return Err(no("回执的草稿、账号、顺序或正文不符；保留原办理记录"));
    }
    let old = &r["layout"];
    let cover = match (&o.cover, material["cover"]["id"].as_str()) {
        (None, None) => Value::Null,
        (Some(actual), Some(wanted))
            if actual.loaded
                && media_id(&actual.id)
                && (if first {
                    actual.source_sha.as_deref() == Some(wanted)
                } else {
                    old["cover_id"] == actual.id
                }) =>
        {
            json!(actual.id)
        }
        _ => return Err(no("原稿封面缺失或身份未核齐")),
    };
    let wanted = material["images"]
        .as_array()
        .ok_or_else(|| no("原稿图位记录缺失"))?;
    let mut images = vec![];
    let mut identities = std::collections::HashSet::new();
    if let Some(id) = cover.as_str() {
        identities.insert(id);
    }
    if o.images.len() != wanted.len() {
        return Err(no("正文图数量与审定稿不同"));
    }
    for (i, (actual, saved)) in o.images.iter().zip(wanted).enumerate() {
        if !actual.loaded
            || !media_id(&actual.id)
            || !identities.insert(actual.id.as_str())
            || saved["after"] != actual.after
            || !(if first {
                actual.source_sha.as_deref() == saved["id"].as_str()
            } else {
                old["inline"][i]["id"] == actual.id
            })
        {
            return Err(no("正文图身份、位置或加载状态未核齐"));
        }
        images.push(json!({"id":actual.id,"after":actual.after}));
    }
    Ok(
        json!({"source":"browser_adapter_observation","observed_at":at.to_rfc3339(),"account":ACCOUNT,"url":o.url,
        "draft_id":o.draft_id,"matched_blocks":o.blocks.as_array().map(Vec::len),"cover_id":cover,"inline":images}),
    )
}

fn read_public(c: &Connection, day: &str, id: i64, r: &Value, o: PublicReadback) -> ApiResult<()> {
    let intent = timestamp(
        r["intent_at"]
            .as_str()
            .ok_or_else(|| no("原发布单没有提交意图"))?,
    )?;
    let at = timestamp(&o.published_at)?;
    let now = Utc::now();
    let post = o
        .url
        .strip_prefix("https://x.com/example_workbench_account/status/")
        .filter(|s| platform_id(s));
    let material = &r["package"]["material"];
    if post.is_none()
        || o.account != ACCOUNT
        || o.title != material["title"]
        || o.blocks != material["blocks"]
        || at < intent - Duration::seconds(2)
        || at > now
    {
        return Err(no("公开原帖的作者、审定正文或实发时间未核齐；仍只对账"));
    }
    if r["public_url"].as_str().is_some_and(|v| v != o.url) {
        return Err(no("原单已有另一条原帖，保留原回执"));
    }
    let mut expected = material.clone();
    expected["expected_cover_media_id"] = r["layout"]["cover_id"].clone();
    expected["expected_inline"] = r["layout"]["inline"].clone();
    let media = if o
        .media
        .as_ref()
        .and_then(|m| m.cover_count)
        .is_some_and(|n| n > 1)
    {
        json!({"status":"mismatch","cover":"unexpected_count"})
    } else {
        crate::x_dispatch::media_check(&json!({"public_media":o.media}), &expected)
    };
    let fact = r["package"]["fact"].as_str();
    let rev = r["package"]["revision"].as_i64();
    let fingerprint = r["package"]["fingerprint"].as_str();
    let proof = json!({"state":"public_text_verified","source":"browser_adapter","url":o.url,
        "account":ACCOUNT,"post_id":post,"published_at":at.to_rfc3339(),"observed_at":now.to_rfc3339(),
        "revision":rev,"fingerprint":fingerprint,"public_media":media});
    if r["public_url"].is_null() {
        let bytes = proof.to_string();
        let sha = format!("{:x}", Sha256::digest(bytes.as_bytes()));
        let updated=c.execute("UPDATE manual_x_handoffs SET post_id=?5,url=?6,reported_at=?7,observed_at=?7,
             published_at=?8,readback_sha=?9,receipt=?10 WHERE day=?1 AND fact=?2 AND channel='x_article'
             AND rev=?3 AND digest=?4 AND planned_at IS NULL AND post_id IS NULL",
            params![day,fact,rev,fingerprint,post,o.url,now.to_rfc3339(),at.to_rfc3339(),sha,bytes]).map_err(sql)?;
        if updated != 1 {
            return Err(no("已存在其它原稿回执，未覆盖"));
        }
        c.execute(
            "UPDATE firefox_article_work SET public_url=?2 WHERE task=?1",
            params![id, o.url],
        )
        .map_err(sql)?;
    }
    c.execute(
        "UPDATE article_workbench_receipts SET public=?2 WHERE task=?1",
        params![id, proof.to_string()],
    )
    .map_err(sql)?;
    crate::x_dispatch::finish_article_browser(c, id, post.unwrap_or_default(), &proof)?;
    event(
        c,
        id,
        "article-workbench-public-readback",
        &proof.to_string(),
    )
}
