use super::{external_dispatch, platform_id, timestamp, ACCOUNT, EDITOR};
use crate::{
    article_delivery::Pack,
    browser_work::{event, no, sql},
    ApiResult,
};
use chrono::{Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const HOME: &str = "https://x.com/compose/articles";
const CARRIER: &str = "article_workbench";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Baseline {
    url: String,
    account: String,
    tab_id: i64,
    browser_session: String,
    document_id: String,
    observed_at: String,
    prior_draft_ids: Vec<String>,
    create_ready: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreatedDraft {
    url: String,
    draft_id: String,
    account: String,
    tab_id: i64,
    browser_session: String,
    home_document_id: String,
    document_id: String,
    observed_at: String,
    continuity: String,
    title: String,
    blocks: Vec<Value>,
    cover_known: bool,
    cover: Option<Value>,
    images: Vec<Value>,
}

fn journal(c: &Connection, id: i64) -> ApiResult<Option<(Value, String)>> {
    c.query_row(
        "SELECT baseline,stage FROM firefox_draft_create_journal WHERE task=?1",
        [id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )
    .optional()
    .map_err(sql)?
    .map(|(raw, stage)| {
        Ok((
            serde_json::from_str(&raw).map_err(anyhow::Error::from)?,
            stage,
        ))
    })
    .transpose()
}

fn state(c: &Connection, id: i64) -> ApiResult<Option<String>> {
    c.query_row(
        "SELECT state FROM firefox_draft_creations WHERE task=?1",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql)
}

pub(super) fn view(c: &Connection, id: i64) -> ApiResult<Value> {
    let state = state(c, id)?;
    let record = journal(c, id)?;
    let owned = record.as_ref().filter(|(v, _)| v["carrier"] == CARRIER);
    Ok(if let Some((v, stage)) = owned {
        json!({"state":match stage.as_str(){"planned"=>"planned","bound"=>"bound",_=>"awaiting_reconciliation"},
            "carrier":CARRIER,"operation":v["operation"],"intent_at":v["intent_at"],"revision":v["revision"],
            "draft_id":v["result"]["draft_id"]})
    } else if state.as_deref() == Some("pending") {
        json!({"state":"legacy_reconciliation_required"})
    } else {
        Value::Null
    })
}

fn checked_journal(
    c: &Connection,
    id: i64,
    actor: &str,
    operation: &str,
) -> ApiResult<(Value, String)> {
    journal(c, id)?
        .filter(|(v, _)| {
            v["carrier"] == CARRIER && v["actor"] == actor && v["operation"] == operation
        })
        .ok_or_else(|| no("没有这张原单对应的建稿记录"))
}

fn reuse(editor: String) -> Value {
    json!({"execution":"reuse_draft","editor":editor,"account":ACCOUNT,
        "draft_id":editor.strip_prefix(EDITOR)})
}

fn packet(v: &Value, execution: &str) -> Value {
    json!({"execution":execution,"home":HOME,"account":ACCOUNT,"operation":v["operation"],
        "revision":v["revision"],"fingerprint":v["fingerprint"],"title":v["title"],
        "intent_at":v["intent_at"],"baseline":v["browser"]})
}

pub(super) fn plan(
    c: &Connection,
    day: &str,
    id: i64,
    actor: &str,
    pack: &Pack,
) -> ApiResult<Value> {
    if let Some(editor) = super::bound_editor(c, id)? {
        return Ok(reuse(editor));
    }
    external_dispatch(c, day, &pack.fact)?;
    if state(c, id)?.is_some() {
        return Err(no("原单已有建稿记录，先对账，不能再点创建"));
    }
    let prior: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM firefox_article_work WHERE task=?1
        UNION SELECT 1 FROM firefox_slot_events WHERE task=?1
        AND action IN ('bind-draft','create-draft','verified-existing-draft'))",
            [id],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if prior {
        return Err(no("原单有既往草稿操作，需先找回原绑定，不能新建"));
    }
    if let Some((v, stage)) = journal(c, id)? {
        if v["carrier"] != CARRIER || stage != "planned" {
            return Err(no("原单已有旧建稿对账记录，不覆盖"));
        }
        if v["actor"] == actor
            && v["revision"] == pack.revision
            && v["fingerprint"] == pack.fingerprint
        {
            return Ok(packet(&v, "observe_create_home"));
        }
    }
    let operation: String = c
        .query_row("SELECT lower(hex(randomblob(24)))", [], |r| r.get(0))
        .map_err(sql)?;
    let record = json!({"carrier":CARRIER,"operation":operation,"actor":actor,"day":day,"task":id,
        "fact":pack.fact,"revision":pack.revision,"fingerprint":pack.fingerprint,"title":pack.title,"planned_at":Utc::now().to_rfc3339()});
    c.execute(
        "INSERT INTO firefox_draft_create_journal(task,baseline,stage) VALUES(?1,?2,'planned')
        ON CONFLICT(task) DO UPDATE SET baseline=excluded.baseline WHERE stage='planned'",
        params![id, record.to_string()],
    )
    .map_err(sql)?;
    Ok(packet(&record, "observe_create_home"))
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn document(value: &str) -> bool {
    hex(value, 32)
        || (value.len() == 36
            && value.split('-').map(str::len).eq([8, 4, 4, 4, 12])
            && value.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit()))
}

pub(super) fn begin(
    c: &Connection,
    day: &str,
    id: i64,
    actor: &str,
    pack: &Pack,
    operation: &str,
    mut observed: Baseline,
) -> ApiResult<Value> {
    let (mut record, stage) = checked_journal(c, id, actor, operation)?;
    if stage != "planned" || state(c, id)?.is_some() || super::bound_editor(c, id)?.is_some() {
        return Err(no("本单已有建稿意图或原稿，只能核对，不再创建"));
    }
    if record["day"] != day
        || record["revision"] != pack.revision
        || record["fingerprint"] != pack.fingerprint
        || record["fact"] != pack.fact
    {
        return Err(no("审定稿版已变化，请重新读取原单"));
    }
    external_dispatch(c, day, &pack.fact)?;
    let now = Utc::now();
    let at = timestamp(&observed.observed_at)?;
    let ids: BTreeSet<_> = observed.prior_draft_ids.iter().collect();
    if observed.url != HOME
        || observed.account != ACCOUNT
        || !observed.create_ready
        || observed.tab_id < 0
        || !hex(&observed.browser_session, 48)
        || !document(&observed.document_id)
        || ids.len() > 1000
        || ids.len() != observed.prior_draft_ids.len()
        || ids.iter().any(|id| !platform_id(id))
        || at < now - Duration::minutes(2)
        || at > now + Duration::seconds(10)
    {
        return Err(no("尚未核对正确账号、列表和唯一新建控件"));
    }
    observed.prior_draft_ids.sort_unstable();
    let at = now.to_rfc3339();
    record["browser"] = json!(observed);
    record["intent_at"] = at.clone().into();
    c.execute(
        "INSERT INTO firefox_draft_creations(task,state,at) VALUES(?1,'pending',?2)",
        params![id, at],
    )
    .map_err(sql)?;
    c.execute(
        "UPDATE firefox_draft_create_journal SET baseline=?2,stage='before_click' WHERE task=?1",
        params![id, record.to_string()],
    )
    .map_err(sql)?;
    event(
        c,
        id,
        "article-workbench-create-intent",
        &json!({"operation":operation,"revision":pack.revision,"at":at}).to_string(),
    )?;
    Ok(packet(&record, "create_once"))
}

pub(super) fn inspect(c: &Connection, id: i64, actor: &str) -> ApiResult<Value> {
    if let Some(editor) = super::bound_editor(c, id)? {
        return Ok(reuse(editor));
    }
    let (record, _) = journal(c, id)?
        .filter(|(v, stage)| {
            v["carrier"] == CARRIER
                && v["actor"] == actor
                && matches!(stage.as_str(), "before_click" | "needs_reconcile")
        })
        .ok_or_else(|| no("没有可从这条浏览器路线核对的原建稿意图"))?;
    if state(c, id)?.as_deref() != Some("pending") {
        return Err(no("原建稿意图状态不一致"));
    }
    Ok(packet(&record, "reconcile_create_only"))
}

pub(super) fn transport_jobs(c:&Connection)->ApiResult<Vec<Value>>{
    let mut q=c.prepare("SELECT j.task,j.baseline,j.stage FROM firefox_draft_create_journal j
        JOIN role_work w ON w.id=j.task WHERE w.kind='publish' AND w.state='claimed'
        AND json_extract(j.baseline,'$.carrier')=?1 AND json_extract(j.baseline,'$.actor')=w.assignee
        AND json_extract(j.baseline,'$.day')=w.day AND json_extract(j.baseline,'$.fact')=w.fact
        AND j.stage IN ('planned','before_click','needs_reconcile') ORDER BY j.task").map_err(sql)?;
    let rows=q.query_map([CARRIER],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))
        .map_err(sql)?.collect::<Result<Vec<_>,_>>().map_err(sql)?;
    let mut jobs=Vec::new();
    for (id,raw,stage) in rows{
        let record:Value=serde_json::from_str(&raw).map_err(anyhow::Error::from)?;
        let Some(operation)=record["operation"].as_str().filter(|s|hex(s,48))else{continue};
        if super::bound_editor(c,id)?.is_some(){continue}
        let (action,execution)=if stage=="planned" && state(c,id)?.is_none(){
            let latest:Option<i64>=c.query_row("SELECT max(rev) FROM draft_versions WHERE day=?1 AND fact=?2 AND channel='x_article'",
                params![record["day"].as_str(),record["fact"].as_str()],|r|r.get(0)).map_err(sql)?;
            if latest.is_none() || record["revision"].as_i64()!=latest{continue}
            ("create_draft","observe_create_home")
        }else if matches!(stage.as_str(),"before_click"|"needs_reconcile") && state(c,id)?.as_deref()==Some("pending") {
            let prior_complete:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM article_transport_runs
                WHERE task=?1 AND operation=?2 AND action='create_draft' AND finished_at IS NOT NULL
                AND json_extract(result,'$.creation_pending')=1)",params![id,operation],|r|r.get(0)).map_err(sql)?;
            if !prior_complete{continue}
            ("reconcile_create","reconcile_create_only")
        }else{continue};
        jobs.push(json!({"task":id,"operation":operation,"action":action,"packet":packet(&record,execution)}));
    }
    Ok(jobs)
}

pub(super) fn bind(
    c: &Connection,
    id: i64,
    actor: &str,
    operation: &str,
    o: CreatedDraft,
) -> ApiResult<Value> {
    let (mut record, stage) = checked_journal(c, id, actor, operation)?;
    if stage == "bound" {
        if record["result"]["draft_id"] == o.draft_id
            && record["result"]["url"] == o.url
            && super::bound_editor(c, id)?.as_deref() == Some(o.url.as_str())
        {
            return Ok(reuse(o.url));
        }
        return Err(no("原单已绑定另一草稿，不覆盖"));
    }
    if !matches!(stage.as_str(), "before_click" | "needs_reconcile")
        || state(c, id)?.as_deref() != Some("pending")
    {
        return Err(no("缺原单的持久建稿意图"));
    }
    let original = &record["browser"];
    let at = timestamp(&o.observed_at)?;
    let intent = timestamp(record["intent_at"].as_str().unwrap_or_default())?;
    let created_now = matches!(
        o.continuity.as_str(),
        "observed_transition" | "same_document_marker"
    );
    if o.account != ACCOUNT
        || o.tab_id != original["tab_id"]
        || o.browser_session != original["browser_session"]
        || o.home_document_id != original["document_id"]
        || !document(&o.document_id)
        || !created_now
        || (o.continuity == "same_document_marker" && o.document_id != o.home_document_id)
        || (o.continuity == "observed_transition" && o.document_id == o.home_document_id)
        || !platform_id(&o.draft_id)
        || o.url != format!("{EDITOR}{}", o.draft_id)
        || original["prior_draft_ids"]
            .as_array()
            .is_none_or(|ids| ids.iter().any(|v| v == &o.draft_id))
        || at < intent
        || at > Utc::now() + Duration::seconds(10)
        || !o.title.is_empty()
        || !o.blocks.is_empty()
        || !o.cover_known
        || o.cover.is_some()
        || !o.images.is_empty()
    {
        return Err(no("回执未能证明是原标签刚创建的空草稿；仍待对账"));
    }
    let used: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM firefox_draft_creations WHERE task<>?1 AND object=?2
        UNION SELECT 1 FROM firefox_article_work WHERE task<>?1 AND object=?2
        UNION SELECT 1 FROM firefox_slots WHERE task<>?1 AND lane='x-article' AND object=?2)",
            params![id, o.url],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if used {
        return Err(no("草稿已绑定其他发布单，保留原建稿意图待核"));
    }
    let evidence = json!({"url":o.url,"draft_id":o.draft_id,"observed_at":at.to_rfc3339(),
        "document_id":o.document_id,"continuity":o.continuity});
    record["result"] = evidence.clone();
    if c.execute("UPDATE firefox_draft_creations SET state='bound',object=?2 WHERE task=?1 AND state='pending'",
        params![id,o.url]).map_err(sql)?!=1 {return Err(no("原建稿意图已变化"));}
    c.execute(
        "UPDATE firefox_draft_create_journal SET baseline=?2,stage='bound' WHERE task=?1",
        params![id, record.to_string()],
    )
    .map_err(sql)?;
    event(
        c,
        id,
        "article-workbench-create-bound",
        &evidence.to_string(),
    )?;
    Ok(reuse(o.url))
}

pub(super) fn started(
    c: &Connection,
    id: i64,
    actor: &str,
    operation: &str,
) -> ApiResult<Option<String>> {
    Ok(journal(c, id)?
        .filter(|(v, _)| {
            v["carrier"] == CARRIER && v["actor"] == actor && v["operation"] == operation
        })
        .and_then(|(v, _)| {
            v["intent_at"]
                .as_str()
                .or_else(|| v["planned_at"].as_str())
                .map(str::to_owned)
        }))
}
