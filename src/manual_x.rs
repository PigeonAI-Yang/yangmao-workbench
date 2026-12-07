use crate::{connection, invalid, review, same_host, valid_day, ApiResult, App};
use crate::layout::post_relation::{self,Relation};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, FixedOffset, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub fn schema(db: &Connection) -> anyhow::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS manual_x_handoffs(
      day TEXT NOT NULL,fact TEXT NOT NULL,channel TEXT NOT NULL,rev INTEGER NOT NULL,
      digest TEXT NOT NULL,prepared_at TEXT NOT NULL,planned_at TEXT,post_id TEXT UNIQUE,
      url TEXT,reported_at TEXT,observed_at TEXT,published_at TEXT,readback_sha TEXT,receipt TEXT,
      PRIMARY KEY(day,fact,channel,rev));
      CREATE TABLE IF NOT EXISTS short_schedule_authorizations(
        day TEXT NOT NULL,fact TEXT NOT NULL,rev INTEGER NOT NULL,digest TEXT NOT NULL,role_task INTEGER NOT NULL,
        target_at TEXT NOT NULL,actor TEXT NOT NULL,authorized_at TEXT NOT NULL,authorization TEXT NOT NULL,
        state TEXT NOT NULL,platform_evidence TEXT,
        PRIMARY KEY(day,fact,rev),FOREIGN KEY(role_task) REFERENCES role_work(id));
      CREATE TABLE IF NOT EXISTS short_schedule_changes(
        id INTEGER PRIMARY KEY,day TEXT NOT NULL,fact TEXT NOT NULL,rev INTEGER NOT NULL,
        previous_gate TEXT NOT NULL,next_at TEXT NOT NULL,actor TEXT NOT NULL,evidence TEXT NOT NULL,at TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS x_related_post_intents(
        day TEXT NOT NULL,fact TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel='x'),rev INTEGER NOT NULL,
        actor TEXT NOT NULL,digest TEXT NOT NULL,relation TEXT NOT NULL,proof TEXT NOT NULL,started_at TEXT NOT NULL,
        PRIMARY KEY(day,fact,channel,rev),FOREIGN KEY(day,fact,channel,rev) REFERENCES draft_versions(day,fact,channel,rev));",
    )?;
    Ok(())
}

const SHORT: &str = "https://x.com/compose/post";
const ARTICLE: &str = "https://x.com/compose/articles";

fn err(e: rusqlite::Error) -> crate::ApiError {
    anyhow::Error::from(e).into()
}

fn other_short_authorization_blocks(c: &Connection, key: &review::Key, rev: i64) -> ApiResult<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM short_schedule_authorizations g
         WHERE g.day=?1 AND g.fact=?2 AND g.rev<>?3 AND g.state<>'withdrawn' AND NOT (
           g.state='authorized' AND g.platform_evidence IS NULL AND EXISTS (
             SELECT 1 FROM browser_extension_jobs j WHERE j.day=g.day AND j.rev=g.rev
             AND j.purpose='publish' AND j.state IN ('not_submitted','access_stop')
             AND j.receipt IS NOT NULL AND j.intent_at IS NULL
             AND json_extract(j.package,'$.fact')=g.fact
             AND json_extract(j.package,'$.fingerprint')=g.digest
             AND json_extract(j.package,'$.source_task')=g.role_task
           ) AND NOT EXISTS (
             SELECT 1 FROM browser_extension_jobs j WHERE j.day=g.day AND j.rev=g.rev
             AND j.purpose='publish' AND json_extract(j.package,'$.fact')=g.fact
             AND (j.intent_at IS NOT NULL OR j.state IN ('queued','preparing','unknown','confirmed'))
           )
         ))",
        params![key.0,key.1,rev], |r|r.get(0),
    ).map_err(err)
}

fn state(c: &Connection, key: &review::Key, rev: i64) -> ApiResult<Value> {
    let layout=crate::layout::Layout::read(c,&key.0,&key.1,&key.2,rev)?;
    let media=layout.media_ids().count();
    let mut receipt=c.query_row("SELECT digest,prepared_at,planned_at,post_id,url,reported_at,observed_at,published_at,readback_sha
          FROM manual_x_handoffs WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
          params![key.0,key.1,key.2,rev],|r| {
        let observed=r.get::<_,Option<String>>(6)?;
        let post=r.get::<_,Option<String>>(3)?;
        let plan=r.get::<_,Option<String>>(2)?;
        Ok(json!({"approved_fingerprint":r.get::<_,String>(0)?,"prepared_at":r.get::<_,String>(1)?,
            "planned_at":plan,"post_id":post,"url":r.get::<_,Option<String>>(4)?,"reported_at":r.get::<_,Option<String>>(5)?,
            "observed_at":observed,"published_at":r.get::<_,Option<String>>(7)?,"readback_sha":r.get::<_,Option<String>>(8)?,
            "text_verified":observed.is_some(),"media_check":if media==0{"not_required"}else{"pending"},
            "state":if observed.is_some() && media>0 {"text_verified_media_pending"}else if observed.is_some(){"verified"}
              else if post.is_some(){"reported"}else if plan.is_some(){"platform_schedule_reported"}else{"prepared"}}))
    }).optional().map_err(err)?;
    if key.2 == "x" {
        let gate = short_gate(c, key, rev)?;
        if let (Some(row), Some(gate)) = (receipt.as_mut(), gate) {
            if row["state"] == "prepared" {
                row["state"] =
                    if gate["state"] == "withdrawn" {
                        "schedule_withdrawn"
                    } else if gate["state"] == "submitting" || gate["state"] == "outcome_unknown" {
                        "schedule_reconciliation_required"
                    } else {
                        "schedule_authorized"
                    }
                    .into();
            }
            row["schedule_authorization"] = gate;
            let g=&row["schedule_authorization"];
            row["local_target_elapsed_without_platform_receipt"]=json!(g["state"]=="authorized"
                && stamp(&g["target_at"]).is_some_and(|t|t<=Utc::now())
                && row["planned_at"].is_null() && row["post_id"].is_null());
            // 原子放行后的队列读回:办理单号、到点、执行状态,全部来自冻结行。
            // 没有队列单就是明确未排——绝不从授权反推「已排」。
            let queue:Option<Value>=c.query_row("SELECT j.id,j.state,j.due_at,j.deadline,j.intent_at,j.task,j.receipt
                FROM browser_extension_jobs j WHERE j.day=?1 AND j.rev=?2 AND j.purpose='publish'
                AND EXISTS(SELECT 1 FROM role_work w WHERE w.id=j.task AND w.day=?1 AND w.fact=?3)
                ORDER BY j.id DESC LIMIT 1",
                params![key.0,rev,key.1],|r|{
                    let end=r.get::<_,Option<String>>(6)?.and_then(|s|serde_json::from_str::<Value>(&s).ok());
                    let withdrawal=end.as_ref().filter(|v|v["reason"]=="schedule_withdrawn");
                    Ok(json!({"job_id":r.get::<_,i64>(0)?,"state":r.get::<_,String>(1)?,
                    "target_at":r.get::<_,Option<String>>(2)?,"deadline":r.get::<_,String>(3)?,
                    "intent_at":r.get::<_,Option<String>>(4)?,"publish_task":r.get::<_,i64>(5)?,
                    "withdrawal":withdrawal}))
                }).optional().map_err(err)?;
            row["dispatch_queue"]=match queue{
                Some(q)=>q,
                None=>json!({"state":"not_enqueued"}),
            };
            let q=&row["dispatch_queue"];
            row["can_withdraw_schedule"]=json!(row["schedule_authorization"]["state"]=="extension_dispatch"
                && row["planned_at"].is_null() && row["post_id"].is_null()
                && matches!(q["state"].as_str(),Some("queued"|"preparing")) && q["intent_at"].is_null()
                && q["target_at"].is_string());
        }
    }
    let lane=if key.2=="x_article"{"x-article"}else{"x-short"};
    let hold=crate::browser_work::held_for(c,crate::relationship::ACCOUNT,lane)?;
    let mut view=json!({"channel":key.2,"revision":rev,"account":"@example_workbench_account",
        "editor":if key.2=="x_article"{ARTICLE}else{SHORT},"receipt":receipt,"online_hold":hold});
    if let Some(rel)=layout.post_relation(){
        view["editor"]=Value::Null;
        view["post_relation"]=json!(rel);
        view["post_relation_verified"]=view["receipt"]["readback_sha"].is_string().into();
        view["related_intent"]=related_intent(c,key,rev)?.unwrap_or(Value::Null);
        view["browser_execution"]="explicit_relation_required".into();
        view["related_browser_readback"]=json!(view["related_intent"].is_object()&&
            view["receipt"]["url"].is_string()&&view["receipt"]["readback_sha"].is_null());
    }
    Ok(view)
}

fn related_intent(c:&Connection,key:&review::Key,rev:i64)->ApiResult<Option<Value>>{
    c.query_row("SELECT actor,digest,relation,proof,started_at FROM x_related_post_intents WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
        params![key.0,key.1,key.2,rev],|r|{
            let relation=r.get::<_,String>(2)?;
            let proof=r.get::<_,String>(3)?;
            let parse=|i,v:&str|serde_json::from_str::<Value>(v).map_err(|e|rusqlite::Error::FromSqlConversionFailure(i,rusqlite::types::Type::Text,Box::new(e)));
            Ok(json!({"actor":r.get::<_,String>(0)?,"fingerprint":r.get::<_,String>(1)?,
                "post_relation":parse(2,&relation)?,"target_proof":parse(3,&proof)?,"started_at":r.get::<_,String>(4)?}))
        }).optional().map_err(err)
}

fn key(
    input: (String, String, String, i64),
    app: &App,
    h: &HeaderMap,
) -> ApiResult<(review::Key, i64)> {
    same_host(app, h)?;
    handoff_key(input)
}

fn handoff_key(input:(String,String,String,i64))->ApiResult<(review::Key,i64)> {
    let (day, fact, channel, rev) = input;
    valid_day(&day)?;
    if !matches!(channel.as_str(), "x" | "x_article") || rev < 1 {
        return Err(invalid(
            StatusCode::BAD_REQUEST,
            "请选择 X 短帖或 X 长文的已保存版本",
        ));
    }
    Ok(((day, fact, channel), rev))
}

pub async fn read(
    State(app): State<Arc<App>>,
    Path(input): Path<(String, String, String, i64)>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    let (key, rev) = key(input, &app, &h)?;
    Ok(Json(state(&connection(&app.db)?, &key, rev)?))
}

pub(crate) fn events(c: &Connection) -> anyhow::Result<Vec<Value>> {
    let mut q=c.prepare("SELECT h.channel,h.url,h.published_at,v.title,h.day,h.fact,h.rev
        FROM manual_x_handoffs h JOIN draft_versions v USING(day,fact,channel,rev)
        WHERE h.observed_at IS NOT NULL AND h.published_at IS NOT NULL AND h.readback_sha IS NOT NULL ORDER BY h.published_at")?;
    let mut all = Vec::new();
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let channel = r.get::<_, String>(0)?;
        let key = (r.get::<_, String>(4)?, r.get::<_, String>(5)?);
        let layout = crate::layout::Layout::read(c, &key.0, &key.1, &channel, r.get(6)?)?;
        all.push(json!({"platform":"x","kind":if channel=="x_article"{"article"}else{"post"},
            "url":r.get::<_,String>(1)?,"published_at":r.get::<_,String>(2)?,"title":r.get::<_,String>(3)?,
            "media_check":if layout.empty(){"not_required"}else{"pending"},
            "excerpt":(!layout.empty()).then_some("正文和实发时刻已核；平台配图待核。")}));
    }
    Ok(all)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Prepare,
    AuthorizeSchedule {
        at: String,
        actor: String,
        evidence: String,
    },
    WithdrawSchedule {
        job_id: i64,
        previous_at: String,
        authorized_at: String,
        actor: String,
    },
    BeginSchedule,
    BeginRelated {actor:String,post_relation:Relation},
    ChangeUnusedSchedule {previous_at:String,at:String,actor:String,evidence:String,confirmed_not_submitted:bool},
    ScheduleUnknown {
        evidence: String,
    },
    Schedule {
        at: String,
        platform_evidence: Option<String>,
    },
    Report {
        url: String,
    },
    Readback {
        observation: Value,
    },
    InspectRelatedOriginal {engine:String},
    ReadRelatedOriginal {engine:String,permalink:String,fingerprint:String,observation:Value},
    StopReadingRelatedOriginal {engine:String,permalink:String,fingerprint:String,stop:Value},
}

fn short_gate(c: &Connection, key: &review::Key, rev: i64) -> ApiResult<Option<Value>> {
    c.query_row("SELECT digest,role_task,target_at,actor,authorized_at,authorization,state,platform_evidence
         FROM short_schedule_authorizations WHERE day=?1 AND fact=?2 AND rev=?3",
        params![key.0,key.1,rev],|r|Ok(json!({"digest":r.get::<_,String>(0)?,"role_task":r.get::<_,i64>(1)?,
        "target_at":r.get::<_,String>(2)?,"actor":r.get::<_,String>(3)?,"authorized_at":r.get::<_,String>(4)?,
        "authorization":r.get::<_,String>(5)?,"state":r.get::<_,String>(6)?,"platform_evidence":r.get::<_,Option<String>>(7)?})))
        .optional().map_err(err)
}
fn evidence_text(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 2000
}

fn withdraw_schedule(c:&Connection,key:&review::Key,rev:i64,job_id:i64,previous_at:&str,authorized_at:&str,actor:&str,
    gate:Option<&Value>,receipt:&Value,now:DateTime<Utc>)->ApiResult<()> {
    let no=|s|invalid(StatusCode::CONFLICT,s);
    let previous=DateTime::parse_from_rfc3339(previous_at).map_err(|_|no("缺原排期时刻"))?;
    let g=gate.filter(|g|g["actor"]==actor && !actor.is_empty() && stamp(&g["target_at"])==Some(previous)
        && g["authorized_at"]==authorized_at
        && g["platform_evidence"].is_null())
        .ok_or_else(||no("请由原放行负责人撤销；排期已变更时请先刷新"))?;
    if key.2!="x" || !receipt["planned_at"].is_null() || !receipt["post_id"].is_null() {
        return Err(no("这不是尚未提交的工作台短帖排期"));
    }
    let q=&receipt["dispatch_queue"];
    if q["job_id"]!=job_id || !q["intent_at"].is_null() || stamp(&q["target_at"])!=Some(previous) {
        return Err(no("原单已变化或有提交意图；未撤销，须核对原单"));
    }
    if g["state"]=="withdrawn" && q["withdrawal"]["actor"]==actor { return Ok(()); }
    if g["state"]!="extension_dispatch" || !matches!(q["state"].as_str(),Some("queued"|"preparing")) {
        return Err(no("原排期已结算或有提交意图；未撤销"));
    }
    let at=now.to_rfc3339();
    let notice=json!({"reason":"schedule_withdrawn","actor":actor,"at":at,"target_at":previous.to_rfc3339()});
    let changed=c.execute("UPDATE browser_extension_jobs SET state='not_submitted',lease=NULL,receipt=?2
        WHERE id=?1 AND day=?3 AND rev=?4 AND actor=?5 AND purpose='publish'
        AND state IN ('queued','preparing') AND intent_at IS NULL AND receipt IS NULL
        AND json_extract(package,'$.fact')=?6 AND json_extract(package,'$.fingerprint')=?7
        AND json_extract(package,'$.source_task')=?8",params![job_id,notice.to_string(),key.0,rev,actor,
            key.1,g["digest"].as_str(),g["role_task"].as_i64()]).map_err(err)?;
    if changed!=1 { return Err(no("原单绑定不符或已取得提交意图；未撤销")); }
    let changed=c.execute("UPDATE short_schedule_authorizations SET state='withdrawn'
        WHERE day=?1 AND fact=?2 AND rev=?3 AND actor=?4 AND state='extension_dispatch'
        AND platform_evidence IS NULL",params![key.0,key.1,rev,actor]).map_err(err)?;
    if changed!=1 { return Err(no("原放行已变化；未撤销")); }
    let audit=json!({"withdrawal":notice,"previous_gate":g});
    c.execute("INSERT INTO browser_extension_preparation_events(job,kind,claimed_at,at,body)
        SELECT id,'schedule_withdrawn',coalesce(claimed_at,''),?2,?3 FROM browser_extension_jobs WHERE id=?1",
        params![job_id,at,audit.to_string()]).map_err(err)?;
    Ok(())
}

fn canonical_post(url: &str) -> Option<(&str, String)> {
    let id = url
        .trim()
        .strip_prefix("https://x.com/example_workbench_account/status/")?
        .split(['?', '#'])
        .next()?;
    ((15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| (id, format!("https://x.com/example_workbench_account/status/{id}")))
}

fn stamp(value: &Value) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value.as_str()?).ok()
}

fn normalized(body: &str) -> String {
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn verify_observation(
    observation: &Value,
    url: &str,
    channel: &str,
    title: &str,
    body: &str,
    prepared: &str,
) -> Option<(DateTime<FixedOffset>, DateTime<FixedOffset>)> {
    let raw_url = observation["final_url"]
        .as_str()
        .and_then(canonical_post)?
        .1;
    let created = stamp(&observation["published_at_utc"])?;
    let observed = stamp(&observation["fetched_at"])?;
    let minimum = DateTime::parse_from_rfc3339(prepared).ok()? - chrono::Duration::minutes(2);
    let expected = normalized(body);
    let seen = normalized(observation["clean_text"].as_str()?);
    if observation["success"] != true
        || observation["schema_version"] != "pyaireader.read_result.v1"
        || observation["url"].as_str().and_then(canonical_post)?.1 != url
        || raw_url != url
        || !matches!(
            observation["author"].as_str(),
            Some("@example_workbench_account" | "example_workbench_account")
        )
        || created < minimum
        || created > observed
        || observed > Utc::now()
        || expected.is_empty()
        || (if channel == "x" {
            seen != expected
        } else {
            !seen.contains(&expected)
        })
        || (channel == "x_article" && (observation["title"] != title || title.is_empty()))
    {
        return None;
    }
    Some((created, observed))
}


pub async fn apply(
    State(app): State<Arc<App>>,
    Path(input): Path<(String, String, String, i64)>,
    h: HeaderMap,
    Json(action): Json<Action>,
) -> ApiResult<Json<Value>> {
    let paired_read=matches!(&action,Action::InspectRelatedOriginal{..}|
        Action::ReadRelatedOriginal{..}|Action::StopReadingRelatedOriginal{..});
    let (key,rev)=if paired_read{
        crate::extension_jobs::require_paired(&app,&h)?;
        if !app.daily{return Err(invalid(StatusCode::FORBIDDEN,"原帖回读须使用正式工作台"));}
        handoff_key(input)?
    }else{key(input,&app,&h)?};
    let mut c = connection(&app.db)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let receipt = state(&tx, &key, rev)?["receipt"].clone();
    let layout=crate::layout::Layout::read(&tx,&key.0,&key.1,&key.2,rev)?;
    let relation=layout.post_relation();
    let gate = if key.2 == "x" {
        short_gate(&tx, &key, rev)?
    } else {
        None
    };
    let now = Utc::now();
    let conflict = |s| invalid(StatusCode::CONFLICT, s);
    let action=if paired_read{
        let engine=match &action{
            Action::InspectRelatedOriginal{engine}|Action::ReadRelatedOriginal{engine,..}|
            Action::StopReadingRelatedOriginal{engine,..}=>engine,
            _=>unreachable!(),
        };
        if !matches!(engine.as_str(),"chrome"|"edge")||crate::browser_routing::effective_desktop(&tx,"x-short")?.0!=*engine{
            return Err(conflict("当前浏览器与原短帖通道配置不一致，未访问平台"));
        }
        let rel=relation.ok_or_else(||conflict("本单不是引用或文章回复"))?;
        let intent=related_intent(&tx,&key,rev)?.filter(|i|i["post_relation"]==json!(rel)&&
            i["fingerprint"]==receipt["approved_fingerprint"])
            .ok_or_else(||conflict("没有同稿同目标的原提交意图"))?;
        let permalink=receipt["url"].as_str().filter(|u|canonical_post(u).is_some()&&rel.result_differs_from_targets(u))
            .ok_or_else(||conflict("请先在本单登记发出的原帖链接"))?;
        if !receipt["readback_sha"].is_null(){return Ok(Json(state(&tx,&key,rev)?));}
        let owner=gate.as_ref().filter(|g|g["digest"]==intent["fingerprint"]&&g["actor"]==intent["actor"]&&
            matches!(g["state"].as_str(),Some("submitting"|"outcome_unknown")))
            .ok_or_else(||conflict("本单已不在待核状态"))?;
        let held=crate::browser_work::held_for(&tx,crate::relationship::ACCOUNT,"x-short")?;
        match action{
            Action::InspectRelatedOriginal{..}=>{
                if held.is_some(){return Err(conflict("本渠道有访问停点，未访问平台"));}
                let (_,body,_)=review::draft_version(&tx,&key,rev)?;
                return Ok(Json(json!({"readback":{"permalink":permalink,"body":body.trim(),
                    "fingerprint":intent["fingerprint"],"intent_at":intent["started_at"],
                    "post_relation":rel,"image_count":layout.media_ids().count()}})));
            }
            Action::ReadRelatedOriginal{permalink:seen,fingerprint,observation,..}=>{
                if held.is_some()||seen!=permalink||intent["fingerprint"]!=fingerprint{
                    return Err(conflict("原帖、稿版或渠道状态已变化，未登记回执"));
                }
                let evidence=observation["relation_evidence"].as_str();
                if !match rel{
                    Relation::Quote{..}=>evidence==Some("quoted_status_card"),
                    Relation::ArticleReply{..}=>matches!(evidence,Some("visible_reply_link"|"visible_thread_connector")),
                } || observation["image_count"].as_u64()!=Some(layout.media_ids().count() as u64) {
                    return Err(conflict("回读未证实本单的引用或回复关系及配图张数"));
                }
                Action::Readback{observation}
            }
            Action::StopReadingRelatedOriginal{permalink:seen,fingerprint,stop,..}=>{
                if seen!=permalink||intent["fingerprint"]!=fingerprint{return Err(conflict("停点不属于本次原帖回读"));}
                let reason=stop["reason"].as_str().filter(|r|matches!(*r,"login"|"challenge"|"rate_limit"|"forbidden"))
                    .ok_or_else(||conflict("原帖回读没有可登记的访问停点"))?;
                // A failed subrequest ends this readback, without holding other short posts.
                let narrow=stop["http_status"]==429&&stop["network"]["request_type"]=="page_api";
                if held.is_none()&&!narrow{
                    let task=tx.query_row("SELECT id FROM role_work WHERE day=?1 AND fact=?2 AND kind='publish'
                        AND assignee=?3 AND state IN ('claimed','received') ORDER BY id LIMIT 1",
                        params![key.0,key.1,owner["actor"].as_str()],|r|r.get(0)).optional().map_err(err)?;
                    if let Some(task)=task{
                        crate::browser_work::record_observed_stop(&tx,crate::relationship::ACCOUNT,task,reason,
                            "x-short","related_public_readback","浏览器扩展",&stop)?;
                    }
                }
                tx.commit().map_err(err)?;
                return Ok(Json(json!({"state":"access_stop","reason":reason})));
            }
            _=>unreachable!(),
        }
    }else{action};
    if key.2=="x_article" && matches!(&action,Action::Schedule{..}|Action::Report{..}|Action::Readback{..}) {
        let scheduled:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM x_local_dispatch
            WHERE day=?1 AND fact=?2 AND channel='x_article' AND carrier='article_workbench')",
            params![key.0,key.1],|r|r.get(0)).map_err(err)?;
        if scheduled { return Err(conflict("该长文已有原发布单的本机排期，请在原单核对公开回执")); }
    }
    match action {
        Action::Prepare => {
            let hash = review::approved_fingerprint(&tx, &key, rev)?;
            let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM manual_x_handoffs
                WHERE day=?1 AND fact=?2 AND channel=?3 AND rev<>?4 AND (planned_at IS NOT NULL OR post_id IS NOT NULL))",
                params![key.0,key.1,key.2,rev],|r|r.get(0)).map_err(err)?;
            if active {
                return Err(conflict(
                    "该选题已有其他版本在 X 排期或发出，请先查看原记录",
                ));
            }
            if key.2 == "x" && other_short_authorization_blocks(&tx, &key, rev)? {
                return Err(conflict("其他版本已有排期放行或待对账记录，沿原版办理"));
            }
            tx.execute("INSERT OR IGNORE INTO manual_x_handoffs(day,fact,channel,rev,digest,prepared_at) VALUES (?1,?2,?3,?4,?5,?6)",
                params![key.0,key.1,key.2,rev,hash,now.to_rfc3339()]).map_err(err)?;
        }
        Action::AuthorizeSchedule {
            at,
            actor,
            evidence,
        } => {
            let due =
                DateTime::parse_from_rfc3339(&at).map_err(|_| conflict("填写带时区的目标时刻"))?;
            let hash = review::approved_fingerprint(&tx, &key, rev)?;
            if key.2 != "x"
                || receipt["approved_fingerprint"] != hash
                || receipt["planned_at"].is_string()
                || receipt["post_id"].is_string()
                || due <= now
                || !evidence_text(&evidence)
                || actor.trim().is_empty()
            {
                return Err(conflict(
                    "请由稿件接收负责人对当前已交接短帖登记具体排期授权",
                ));
            }
            // 原子放行:原业务页点一次即同时登记排期授权与队列时刻,
            // 不再去 /browser-extension 二次确认。同一决定幂等——重复点击
            // 看到相同的授权与已在办理的队列单时,照常返回成功状态。
            let publish_task_lookup:Option<i64>=tx.query_row("SELECT id FROM role_work
                WHERE day=?1 AND fact=?2 AND kind='publish' AND state IN ('claimed','received') ORDER BY id LIMIT 1",
                params![key.0,key.1],|r|r.get(0)).optional().map_err(err)?;
            let same_decision=gate.as_ref().is_some_and(|g|{
                let existing_job=publish_task_lookup.and_then(|task|
                    tx.query_row("SELECT id,state FROM browser_extension_jobs
                        WHERE day=?1 AND task=?2 AND rev=?3 AND purpose='publish'",
                        params![key.0,task,rev],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional().ok().flatten());
                g["digest"]==hash&&g["actor"]==actor.trim()&&stamp(&g["target_at"])==Some(due)
                    && if relation.is_some(){
                        g["state"]=="authorized"&&g["platform_evidence"].is_null()&&existing_job.is_none()
                    }else{
                        g["state"]=="extension_dispatch"
                            && existing_job.as_ref().is_some_and(|(_,s)|matches!(s.as_str(),"queued"|"preparing"))
                    }
            });
            if same_decision{
                // 同一放行决定只回读，不改写原记录。
                let outcome = state(&tx, &key, rev)?;
                tx.commit().map_err(err)?;
                return Ok(Json(outcome));
            }
            // 原授权退回重排:同版授权在无意图失败或过窗后由服务端结算退回
            // authorized(稿件从未投出),原负责人可以在原业务页更新目标时刻
            // 重新排期——更新的是同一条授权行,不新建第二份授权。授权行本身
            // 就是「同一决定被退回过」的证据;从未提交与平台证据为空是前提,
            // 已提交或结果未决(其余状态)在上面 gate.is_some 处已经被挡,
            // 只能对账。
            let re_release=gate.as_ref().is_some_and(|g|
                (g["state"]=="authorized" || (g["state"]=="withdrawn" && stamp(&g["target_at"])!=Some(due)))
                &&g["platform_evidence"].is_null()&&g["digest"]==hash&&g["actor"]==actor.trim());
            if gate.is_some()&&!re_release{
                if gate.as_ref().is_some_and(|g|g["state"]=="withdrawn" && stamp(&g["target_at"])==Some(due)){
                    return Err(conflict("该时刻的放行已撤销；如需发布，请由原负责人登记新的目标时刻"));
                }
                return Err(conflict("排期已放行；结果未确认时只对账，不新建、不重排"));
            }
            // A returned authorization is history. Active jobs or attempted submissions still take precedence.
            let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM manual_x_handoffs WHERE day=?1 AND fact=?2 AND channel='x' AND (planned_at IS NOT NULL OR post_id IS NOT NULL)
                UNION SELECT 1 FROM x_local_dispatch WHERE day=?1 AND fact=?2 AND channel='x' AND (state='queued' OR intent IS NOT NULL)
                UNION SELECT 1 FROM browser_extension_jobs j WHERE j.day=?1 AND json_extract(j.package,'$.fact')=?2
                  AND j.purpose='publish' AND (j.intent_at IS NOT NULL OR j.state IN ('queued','preparing','unknown','confirmed'))
                  AND NOT (j.state='not_submitted' AND EXISTS(SELECT 1 FROM browser_extension_preparation_events e WHERE e.job=j.id AND e.kind='writeoff'))
                UNION SELECT 1 FROM x_related_post_intents WHERE day=?1 AND fact=?2 AND channel='x')",
                params![key.0,key.1],|r|r.get(0)).map_err(err)?;
            if active || other_short_authorization_blocks(&tx, &key, rev)? {
                return Err(conflict("该短帖已有排期或原帖，请先对账"));
            }
            let mut q=tx.prepare("SELECT p.task_id FROM role_work_packages p JOIN role_work w ON p.task_id=w.id
                WHERE w.day=?1 AND w.kind='short' AND w.state='received' AND p.day=?1 AND p.fact=?2
                AND p.channel='x' AND p.rev=?3 AND p.received_at IS NOT NULL AND p.received_by=?4 AND w.recipient=?4").map_err(err)?;
            let rows = q
                .query_map(params![key.0, key.1, rev, actor.trim()], |r| {
                    r.get::<_, i64>(0)
                })
                .map_err(err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(err)?;
            drop(q);
            let [task] = rows.as_slice() else {
                return Err(conflict("找不到这位负责人已签收的唯一短帖交付单"));
            };
            if let Some(rel)=relation{post_relation::article_targets(&tx,&app.reader,&key,rev,rel)?;}
            if re_release{
                if let (Some(_),Some(previous))=(relation,gate.as_ref()){
                    tx.execute("INSERT INTO short_schedule_changes(day,fact,rev,previous_gate,next_at,actor,evidence,at)
                        VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                        params![key.0,key.1,rev,previous.to_string(),due.to_rfc3339(),actor.trim(),evidence.trim(),now.to_rfc3339()]).map_err(err)?;
                }
                // 退回重排更新同一条授权行:角色/指纹/办理人不变(前面已核),
                // 只换目标时刻与新证据,状态立即被下方消费为 extension_dispatch。
                // 旧的退回轨迹留在 browser_extension_regrants 与队列单回执里,
                // 授权行只承载当前有效决定。
                let changed=tx.execute("UPDATE short_schedule_authorizations SET target_at=?4,authorization=?5,authorized_at=?6,state='authorized'
                    WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?9 AND role_task=?7 AND actor=?8
                    AND state IN ('authorized','withdrawn') AND platform_evidence IS NULL",
                    params![key.0,key.1,rev,due.to_rfc3339(),evidence.trim(),now.to_rfc3339(),task,actor.trim(),hash]).map_err(err)?;
                if changed!=1{return Err(conflict("原放行已变化，未重排;请刷新后核对"))}
            }else{
                tx.execute("INSERT INTO short_schedule_authorizations VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'authorized',NULL)",
                    params![key.0,key.1,rev,hash,task,due.to_rfc3339(),actor.trim(),now.to_rfc3339(),evidence.trim()]).map_err(err)?;
            }
            // 两种发布路径均需原发布单和访问准入，失败时回滚放行。
            let publish_tasks:Vec<i64>={
                let mut q=tx.prepare("SELECT id FROM role_work WHERE day=?1 AND fact=?2 AND kind='publish'
                    AND assignee=?3 AND state='claimed'").map_err(err)?;
                let rows=q.query_map(params![key.0,key.1,actor.trim()],|r|r.get(0)).map_err(err)?
                    .collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
                rows
            };
            let &[publish_task]=publish_tasks.as_slice() else{
                return Err(conflict("找不到这位负责人已领取的唯一原发布单，未排期;请先按原接单关系领取发布单"));
            };
            if crate::browser_work::held_for(&tx,crate::relationship::ACCOUNT,"x-short")?.is_some(){
                return Err(conflict("短帖有访问停点，未排期"));
            }
            if let Some(rel)=relation{
                // 关系稿由 begin_related 办理；普通队列不接受带关系目标的包。
                let package=crate::article_delivery::short_package_with_relation(&tx,&key.0,publish_task,actor.trim(),rel)?;
                if package["fingerprint"]!=hash{
                    return Err(conflict("引用或回复稿包与已审定版本不一致，未放行"));
                }
                let outcome=state(&tx,&key,rev)?;
                tx.commit().map_err(err)?;
                return Ok(Json(outcome));
            }
            // 冻结分流与 /browser-extension 的 grant 一致:先试 v1——纯文/单图
            // 保持 v1 形状逐字不变;v1 对 2–4 张明确拒绝时才落 v2 有序多图形状,
            // v1 的其他拒绝(未签收、未审定、关系稿)原样上抛,不能被 v2 吞掉。
            let package=match crate::article_delivery::short_package(&tx,&key.0,publish_task,actor.trim()){
                Ok(mut p)=>{
                    if let Some(m)=p["media"].as_object_mut(){m.remove("data");}
                    if let Some(id)=p["media"]["id"].as_str(){
                        p["media"]["href"]=json!(format!("/api/days/{}/media/{}/{id}",key.0,key.1));
                    }
                    p
                },
                Err(v1err)=>{
                    let v2=crate::article_delivery::short_package_v2(&tx,&key.0,publish_task,actor.trim())?;
                    if v2["images"].as_array().map(|a|a.len()<=1)==Some(true){
                        return Err(v1err);
                    }
                    v2
                },
            };
            if package["fingerprint"]!=hash{
                return Err(conflict("稿图包与已审定版本不一致，未排期"));
            }
            let engine=crate::browser_routing::effective_desktop(&tx,"x-short")?.0;
            if engine!="chrome" && engine!="edge"{
                return Err(conflict("当前扩展仅接 Chrome / Edge；没有切换浏览器，未排期"));
            }
            let consumed=tx.execute("UPDATE short_schedule_authorizations SET state='extension_dispatch'
                WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND state='authorized' AND platform_evidence IS NULL",
                params![key.0,key.1,rev,hash]).map_err(err)?;
            if consumed!=1{
                return Err(conflict("本版放行登记未能消费，未排期"));
            }
            let enqueued=crate::extension_jobs::enqueue_publish(&tx,&key.0,publish_task,actor.trim(),&package,&engine,
                "publish",due.with_timezone(&Utc),due.with_timezone(&Utc)+chrono::Duration::hours(1),&now.to_rfc3339())?;
            tx.execute("INSERT INTO browser_extension_preparation_events(job,kind,claimed_at,at,body) VALUES(?1,'atomic_release','',?2,?3)",
                params![enqueued["job_id"].as_i64().unwrap_or(0),now.to_rfc3339(),
                    json!({"actor":actor.trim(),"writer_task":task,"publish_task":publish_task,
                        "target_at":due.to_rfc3339()}).to_string()]).map_err(err)?;
        }
        Action::WithdrawSchedule{job_id,previous_at,authorized_at,actor} => {
            withdraw_schedule(&tx,&key,rev,job_id,&previous_at,&authorized_at,actor.trim(),gate.as_ref(),&receipt,now)?;
        }
        Action::ChangeUnusedSchedule{previous_at,at,actor,evidence,confirmed_not_submitted} => {
            if relation.is_some(){return Err(conflict("请在原交接用本版关系稿放行入口办理改期"));}
            let Some(g)=gate.as_ref() else{return Err(conflict("原稿没有排期放行"));};
            let due=DateTime::parse_from_rfc3339(&at).map_err(|_|conflict("新时刻缺少时区"))?;
            let previous=DateTime::parse_from_rfc3339(&previous_at).map_err(|_|conflict("缺原放行时刻"))?;
            let fingerprint=review::approved_fingerprint(&tx,&key,rev)?;
            if key.2!="x" || g["state"]!="authorized" || g["actor"]!=actor.trim()
                || stamp(&g["target_at"])!=Some(previous) || due<=now || due==previous
                || !confirmed_not_submitted || !evidence_text(&evidence) || g["digest"]!=fingerprint
                || receipt["approved_fingerprint"]!=fingerprint || receipt["planned_at"].is_string()
                || receipt["post_id"].is_string() || !g["platform_evidence"].is_null() {
                return Err(conflict("仅原负责人核实尚未提交、未预约时可修改同版放行；结果不明只对账"));
            }
            let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM x_local_dispatch WHERE day=?1 AND fact=?2
                AND channel='x' AND (state='queued' OR intent IS NOT NULL))",params![key.0,key.1],|r|r.get(0)).map_err(err)?;
            if busy{return Err(conflict("有本机投递或待核意图，不可改期"));}
            tx.execute("INSERT INTO short_schedule_changes(day,fact,rev,previous_gate,next_at,actor,evidence,at)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![key.0,key.1,rev,g.to_string(),due.to_rfc3339(),actor.trim(),evidence.trim(),now.to_rfc3339()]).map_err(err)?;
            tx.execute("UPDATE short_schedule_authorizations SET target_at=?4,authorization=?5,authorized_at=?6
                WHERE day=?1 AND fact=?2 AND rev=?3",params![key.0,key.1,rev,due.to_rfc3339(),evidence.trim(),now.to_rfc3339()]).map_err(err)?;
        }
        Action::BeginSchedule => {
            if relation.is_some(){return Err(conflict("引用和文章回复必须显式核对目标，不能走普通短帖提交"));}
            let hash = review::approved_fingerprint(&tx, &key, rev)?;
            let Some(gate) = gate.as_ref().filter(|g| g["state"] == "authorized") else {
                return Err(conflict("没有可提交的排期放行；如果已经开始，只核对原结果"));
            };
            if gate["digest"] != hash
                || receipt["approved_fingerprint"] != hash
                || stamp(&gate["target_at"]).is_none_or(|at| at <= now)
                || receipt["post_id"].is_string()
                || receipt["planned_at"].is_string()
            {
                return Err(conflict("稿版或时刻已不适用，请核对原放行记录"));
            }
            tx.execute(
                "UPDATE short_schedule_authorizations SET state='submitting'
                WHERE day=?1 AND fact=?2 AND rev=?3 AND state='authorized'",
                params![key.0, key.1, rev],
            )
            .map_err(err)?;
        }
        Action::BeginRelated {actor,mut post_relation}=>{
            post_relation.normalize()?;
            let rel=relation.filter(|rel|*rel==&post_relation).ok_or_else(||conflict("页面目标与此稿版的引用或回复关系不一致"))?;
            let hash=review::approved_fingerprint(&tx,&key,rev)?;
            let g=gate.as_ref().filter(|g|g["state"]=="authorized"&&g["actor"]==actor.trim())
                .ok_or_else(||conflict("没有此发布岗可用的原放行；开始过的动作只对账"))?;
            if !app.daily||g["digest"]!=hash||receipt["approved_fingerprint"]!=hash||
                stamp(&g["target_at"]).is_none_or(|t|t>now)||receipt["planned_at"].is_string()||receipt["post_id"].is_string(){
                return Err(conflict("引用或回复必须在已放行目标时刻之后，按原审核版本办理"));
            }
            if crate::browser_work::held_for(&tx,crate::relationship::ACCOUNT,"x-short")?.is_some(){
                return Err(conflict("X 账号暂停；没有登记提交意图"));
            }
            let proof=post_relation::article_targets(&tx,&app.reader,&key,rev,rel)?.unwrap_or(Value::Null);
            let rel_json=json!(rel).to_string();
            tx.execute("INSERT INTO x_related_post_intents(day,fact,channel,rev,actor,digest,relation,proof,started_at)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![key.0,key.1,key.2,rev,actor.trim(),hash,rel_json,proof.to_string(),now.to_rfc3339()]).map_err(err)?;
            tx.execute("UPDATE short_schedule_authorizations SET state='submitting' WHERE day=?1 AND fact=?2 AND rev=?3 AND state='authorized'",
                params![key.0,key.1,rev]).map_err(err)?;
        }
        Action::ScheduleUnknown { evidence } => {
            let Some(gate) = gate
                .as_ref()
                .filter(|g| g["state"] == "submitting" || g["state"] == "outcome_unknown")
            else {
                return Err(conflict("没有待核的原短帖排期放行"));
            };
            if !evidence_text(&evidence)
                || receipt["post_id"].is_string()
                || receipt["planned_at"].is_string()
            {
                return Err(conflict("请提供本次排期结果未知的事实依据"));
            }
            if gate["state"] == "outcome_unknown" && gate["platform_evidence"] != evidence.trim() {
                return Err(conflict("已有未知回执，请对账原排期"));
            }
            tx.execute("UPDATE short_schedule_authorizations SET state='outcome_unknown',platform_evidence=?4
                WHERE day=?1 AND fact=?2 AND rev=?3 AND state='submitting'",
                params![key.0,key.1,rev,evidence.trim()]).map_err(err)?;
        }
        Action::Schedule {
            at,
            platform_evidence,
        } => {
            if relation.is_some(){return Err(conflict("这个引用或回复接口不登记平台原生预约，请按原放行办理或核对原帖"));}
            let due = DateTime::parse_from_rfc3339(&at)
                .map_err(|_| invalid(StatusCode::BAD_REQUEST, "请填写 X 原生排期时间和时区"))?;
            if receipt.is_null() || receipt["post_id"].is_string() {
                return Err(conflict("请在平台排期后登记一个未发布的已审核版本"));
            }
            if key.2 == "x" {
                let gate = gate
                    .as_ref()
                    .ok_or_else(|| conflict("文稿审批不等于实排放行"))?;
                let evidence = platform_evidence
                    .as_deref()
                    .filter(|s| evidence_text(s))
                    .ok_or_else(|| conflict("请注明 X 原生排期列表已显示本帖的证据"))?;
                if !matches!(
                    gate["state"].as_str(),
                    Some("submitting" | "outcome_unknown" | "confirmed")
                ) || gate["digest"] != receipt["approved_fingerprint"]
                    || gate["target_at"]
                        .as_str()
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        != Some(due)
                {
                    return Err(conflict("平台排期不匹配原放行稿版和目标时刻"));
                }
                if gate["state"] == "confirmed" {
                    if gate["platform_evidence"] != evidence.trim() {
                        return Err(conflict("该排期回执已锁定"));
                    }
                } else {
                    tx.execute("UPDATE short_schedule_authorizations SET state='confirmed',platform_evidence=?4
                        WHERE day=?1 AND fact=?2 AND rev=?3",params![key.0,key.1,rev,evidence.trim()]).map_err(err)?;
                }
            } else if due <= now
                || receipt["approved_fingerprint"] != review::approved_fingerprint(&tx, &key, rev)?
            {
                return Err(conflict("请登记已审核版本尚未执行的排期"));
            }
            tx.execute("UPDATE manual_x_handoffs SET planned_at=?5 WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
                params![key.0,key.1,key.2,rev,due.to_rfc3339()]).map_err(err)?;
        }
        Action::Report { url } => {
            let (post_id, canonical) = canonical_post(&url).ok_or_else(|| {
                invalid(StatusCode::BAD_REQUEST, "请填写 @example_workbench_account 的公开原帖链接")
            })?;
            if let Some(rel)=relation {
                if related_intent(&tx,&key,rev)?.is_none()||!rel.result_differs_from_targets(&canonical){
                    return Err(conflict("缺本关系稿的提交意图，或填入的是原目标而不是发出的新帖"));
                }
            }
            if receipt.is_null()
                || (receipt["post_id"].is_string() && receipt["post_id"] != post_id)
                || (key.2 == "x"
                    && !receipt["planned_at"].is_string()
                    && !gate.as_ref().is_some_and(|g| {
                        matches!(g["state"].as_str(), Some("submitting" | "outcome_unknown"))
                    }))
            {
                return Err(conflict("没有本版本交接，或它已经绑定另一个原帖"));
            }
            let other: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM manual_x_handoffs WHERE post_id=?1
              AND NOT (day=?2 AND fact=?3 AND channel=?4 AND rev=?5))",
                    params![post_id, key.0, key.1, key.2, rev],
                    |r| r.get(0),
                )
                .map_err(err)?;
            if other {
                return Err(conflict("这个平台帖号已登记到另一稿版"));
            }
            tx.execute("UPDATE manual_x_handoffs SET post_id=?5,url=?6,reported_at=coalesce(reported_at,?7)
              WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",params![key.0,key.1,key.2,rev,post_id,canonical,now.to_rfc3339()])
              .map_err(err)?;
        }
        Action::Readback { observation } => {
            let url = receipt["url"]
                .as_str()
                .ok_or_else(|| conflict("请先登记原帖"))?;
            if receipt["readback_sha"].is_null() {
                let (title, body, _) = review::draft_version(&tx, &key, rev)?;
                let prepared = receipt["prepared_at"].as_str().unwrap_or_default();
                let (published, captured) =
                    verify_observation(&observation, url, &key.2, &title, &body, prepared)
                        .ok_or_else(|| {
                            conflict("原件未同时证实同一链接、账号、正文和实发时间，继续保留待核")
                        })?;
                if let Some(rel)=relation {
                    let intent=related_intent(&tx,&key,rev)?.ok_or_else(||conflict("缺本关系稿的提交意图"))?;
                    if intent["post_relation"]!=json!(rel)||intent["fingerprint"]!=receipt["approved_fingerprint"]||
                        stamp(&intent["started_at"]).is_none_or(|at|published.timestamp()<at.timestamp())||
                        !rel.matches_readback(&observation,url,&body) {
                        return Err(conflict("原件未证同一引用目标，或同一直接父帖及链接文章；保留本次待核"));
                    }
                }
                if key.2 == "x"
                    && gate
                        .as_ref()
                        .and_then(|g| g["target_at"].as_str())
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .or_else(|| stamp(&receipt["planned_at"]))
                        .is_some_and(|due| published.timestamp() < due.timestamp())
                {
                    return Err(conflict("原帖实发早于本次排期，不归为本轮结果"));
                }
                let data = observation.to_string();
                if data.len() > 256 * 1024 {
                    return Err(invalid(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "回读原件超过 256 KiB",
                    ));
                }
                let hash = format!("{:x}", Sha256::digest(data.as_bytes()));
                tx.execute("UPDATE manual_x_handoffs SET published_at=?5,observed_at=?6,readback_sha=?7,receipt=?8
                     WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
                    params![key.0,key.1,key.2,rev,published.to_rfc3339(),captured.to_rfc3339(),hash,data]).map_err(err)?;
            }
        }
        Action::InspectRelatedOriginal{..}|Action::ReadRelatedOriginal{..}|Action::StopReadingRelatedOriginal{..}=>unreachable!(),
    }
    let outcome = state(&tx, &key, rev)?;
    tx.commit().map_err(err)?;
    Ok(Json(outcome))
}
