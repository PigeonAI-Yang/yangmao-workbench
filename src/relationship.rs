use crate::{invalid, ApiResult};
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[path = "relationship_execution.rs"]
mod execution;
#[path = "relationship_follow_queue.rs"]
pub(crate) mod follow_queue;

pub(crate) const ACCOUNT: &str = "@example_workbench_account";

fn intent_scope(intent:&str)->&'static str {
    match intent { "follow_candidate"=>"x-follow","unfollow_review"=>"x-unfollow",_=>"x-nightly" }
}

pub(crate) fn case_scope(c:&Connection,task:i64)->ApiResult<&'static str> {
    let intent=c.query_row("SELECT intent FROM relationship_cases WHERE task=?1",[task],
        |r|r.get::<_,String>(0)).optional().map_err(sql)?.ok_or_else(||conflict("没有原关系单"))?;
    Ok(intent_scope(&intent))
}

pub(crate) fn execution_lane(c: &Connection, intent: &str) -> rusqlite::Result<Option<Value>> {
    execution::lane(intent).map(|lane|lane.view(c)).transpose()
}

pub fn schema(c: &Connection) -> anyhow::Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS relationship_cases(
          task INTEGER PRIMARY KEY,account TEXT NOT NULL,target TEXT NOT NULL,intent TEXT NOT NULL,source TEXT NOT NULL,
          rationale TEXT NOT NULL,FOREIGN KEY(task) REFERENCES role_work(id));
        CREATE INDEX IF NOT EXISTS relationship_target ON relationship_cases(account,target);
        CREATE TABLE IF NOT EXISTS relationship_observations(
          seq INTEGER PRIMARY KEY,task INTEGER NOT NULL,account TEXT NOT NULL,target TEXT NOT NULL,
          key TEXT NOT NULL,actor TEXT NOT NULL,outcome TEXT NOT NULL,at TEXT NOT NULL,evidence TEXT NOT NULL,
          UNIQUE(task,key),FOREIGN KEY(task) REFERENCES role_work(id));
        CREATE TABLE IF NOT EXISTS relationship_legacy_episodes(
          task INTEGER PRIMARY KEY,target TEXT NOT NULL,uid TEXT NOT NULL,followed_at TEXT NOT NULL,body TEXT NOT NULL,
          FOREIGN KEY(task) REFERENCES role_work(id));
        CREATE TABLE IF NOT EXISTS relationship_manual_actions(
          task INTEGER PRIMARY KEY, account TEXT NOT NULL, target TEXT NOT NULL,
          intent TEXT NOT NULL, actor TEXT NOT NULL, uid TEXT NOT NULL,
          prepared_at TEXT NOT NULL, before_state TEXT NOT NULL, decision_evidence TEXT,
          last_readback TEXT, confirmed_at TEXT, FOREIGN KEY(task) REFERENCES role_work(id));
        CREATE UNIQUE INDEX IF NOT EXISTS relationship_one_manual_pending
          ON relationship_manual_actions(account,target) WHERE confirmed_at IS NULL;
        CREATE TABLE IF NOT EXISTS relationship_follow_authorizations(
          task INTEGER PRIMARY KEY, actor TEXT NOT NULL, uid TEXT NOT NULL,
          observation_id TEXT NOT NULL, authorized_at TEXT NOT NULL,
          FOREIGN KEY(task) REFERENCES relationship_cases(task));
        CREATE TABLE IF NOT EXISTS relationship_unfollow_approvals(
          task INTEGER PRIMARY KEY, actor TEXT NOT NULL, uid TEXT NOT NULL, observation_seq INTEGER NOT NULL,
          approved_at TEXT NOT NULL, FOREIGN KEY(task) REFERENCES role_work(id));")?;
    follow_queue::schema(c)
}

pub(crate) fn legacy_episode(c:&Connection,task:i64)->anyhow::Result<Option<Value>> {
    let raw=c.query_row("SELECT body FROM relationship_legacy_episodes WHERE task=?1",
        [task],|r|r.get::<_,String>(0)).optional()?;
    Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub intent: String,
    pub target: String,
    pub source: String,
    pub rationale: String,
}

fn sql(e: rusqlite::Error) -> crate::ApiError {
    anyhow::Error::from(e).into()
}
fn bad(s: &str) -> crate::ApiError {
    invalid(StatusCode::BAD_REQUEST, s)
}
fn conflict(s: &str) -> crate::ApiError {
    invalid(StatusCode::CONFLICT, s)
}
fn text(s: &str, l: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= l
}

pub fn target(s: &str) -> Option<String> {
    let name = s
        .trim()
        .strip_prefix("https://x.com/")?
        .trim_end_matches('/');
    ((1..=15).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.eq_ignore_ascii_case("example_workbench_account"))
    .then(|| name.to_ascii_lowercase())
}

pub fn normalize(mut draft: Draft, kind: &str) -> ApiResult<Draft> {
    let who =
        target(&draft.target).ok_or_else(|| bad("从 X 用户主页登记对象，不能登记当前账号"))?;
    if kind != "interaction"
        || !matches!(
            draft.intent.as_str(),
            "follow_candidate" | "unfollow_review" | "nightly_audit"
        )
        || !text(&draft.rationale, 1000)
        || !text(&draft.source, 500)
        || !draft.source.starts_with("https://x.com/")
        || draft.source.contains(['\r', '\n', '\\'])
    {
        return Err(bad("请提供互动用途、来源和理由"));
    }
    draft.target = who;
    Ok(draft)
}

pub fn same(c: &Connection, id: i64, draft: Option<&Draft>) -> ApiResult<bool> {
    let old = c
        .query_row(
            "SELECT target,intent,source,rationale FROM relationship_cases WHERE task=?1",
            [id],
            |r| {
                Ok(Draft {
                    target: r.get(0)?,
                    intent: r.get(1)?,
                    source: r.get(2)?,
                    rationale: r.get(3)?,
                })
            },
        )
        .optional()
        .map_err(sql)?;
    Ok(old.as_ref() == draft)
}

pub(crate) fn has_conflict(c: &Connection, day: &str, d: &Draft) -> rusqlite::Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_cases x JOIN role_work w ON w.id=x.task
        WHERE account=?1 AND target=?2 AND (w.day=?3 AND x.intent=?4 OR
          x.intent<>'nightly_audit' AND ?4<>'nightly_audit' AND (w.state<>'received' OR
              EXISTS(SELECT 1 FROM relationship_manual_actions a WHERE a.task=x.task AND a.confirmed_at IS NULL) OR
              (SELECT outcome FROM relationship_observations o WHERE o.task=x.task
                AND outcome IN ('action_unknown','followed_manually','unfollowed_manually','no_action')
                ORDER BY seq DESC LIMIT 1)='action_unknown')))",
        params![ACCOUNT,d.target,day,d.intent],|r|r.get(0))
}

pub fn insert(c: &Connection, id: i64, day: &str, d: &Draft) -> ApiResult<()> {
    if has_conflict(c, day, d).map_err(sql)? {
        return Err(conflict(
            "此账号和目标已有同类单或结果未清的关系动作，先处理原单",
        ));
    }
    c.execute(
        "INSERT INTO relationship_cases VALUES (?1,?2,?3,?4,?5,?6)",
        params![id, ACCOUNT, d.target, d.intent, d.source, d.rationale],
    )
    .map_err(sql)?;
    Ok(())
}

pub fn read(c: &Connection, id: i64) -> anyhow::Result<Option<Value>> {
    let Some((account, target, intent, source, rationale)) = c
        .query_row(
            "SELECT account,target,intent,source,rationale FROM relationship_cases WHERE task=?1",
            [id],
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
        .optional()?
    else {
        return Ok(None);
    };
    let mut q = c.prepare(
        "SELECT task,actor,outcome,at,evidence FROM relationship_observations
        WHERE account=?1 AND target=?2 ORDER BY seq DESC LIMIT 30",
    )?;
    let observations = q
        .query_map(params![account, target], |r| {
            Ok(json!({"task":r.get::<_,i64>(0)?,
        "actor":r.get::<_,String>(1)?,"outcome":r.get::<_,String>(2)?,"at":r.get::<_,String>(3)?,
        "evidence":r.get::<_,String>(4)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let latest_observation = observations
        .iter()
        .find_map(|o| match o["outcome"].as_str() {
            Some("followback_confirmed") => Some("confirmed"),
            Some("no_followback_observed") => Some("explicitly_not_seen"),
            Some("observation_unknown") => Some("unknown"),
            _ => None,
        })
        .unwrap_or("unknown");
    Ok(Some(
        json!({"account":account,"target":target,"url":format!("https://x.com/{target}"),
        "intent":intent,"source":source,"rationale":rationale,"observations":observations,"followback":latest_observation,
        "legacy_follow_baseline":legacy_episode(c,id)?,
        "browser_observation":crate::growth_observation::case_readback(c,id)?,
        "manual_action":manual_status(c,id)?,"unfollow_approval":approval(c,id)?,
        "follow_schedule":if intent=="follow_candidate"{follow_queue::view(c,id)?}else{None},
        "execution_lane":execution_lane(c,&intent)?,
        "account_held":crate::browser_work::held_for(c,&account,intent_scope(&intent)).map_err(|e|anyhow::anyhow!("{}",e.1))?.is_some(),
        "operation":"human_only"}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub key: String,
    pub outcome: String,
    pub evidence: String,
}

pub fn record(
    c: &Connection,
    _reader: &Path,
    day: &str,
    id: i64,
    actor: &str,
    at: &str,
    o: Observation,
) -> ApiResult<()> {
    let (account,target,assignee,recipient,state)=c.query_row("SELECT x.account,x.target,
        w.assignee,w.recipient,w.state FROM relationship_cases x JOIN role_work w ON w.id=x.task WHERE x.task=?1 AND w.day=?2",
        params![id,day],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
        r.get::<_,String>(3)?,r.get::<_,String>(4)?))).optional().map_err(sql)?
        .ok_or_else(||conflict("没有该互动单的关联对象"))?;
    if state == "assigned" || (actor != assignee && actor != recipient) {
        return Err(conflict("仅原单领取方或接收方可以登记观察"));
    }
    if !text(&o.key, 100)
        || !text(&o.evidence, 1500)
        || !matches!(
            o.outcome.as_str(),
            "followback_confirmed"
                | "no_followback_observed"
                | "observation_unknown"
                | "followed_manually"
                | "unfollowed_manually"
                | "no_action"
                | "action_unknown"
        )
    {
        return Err(bad("请填写明确观察或人工动作结果和可核的回执"));
    }
    if let Some((a, s, e)) = c
        .query_row(
            "SELECT actor,outcome,evidence FROM relationship_observations WHERE task=?1 AND key=?2",
            params![id, o.key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(sql)?
    {
        if a != actor || s != o.outcome || e != o.evidence {
            return Err(conflict("同一观察编号已登记为不同记录"));
        }
        return Ok(());
    }
    if matches!(o.outcome.as_str(), "followed_manually" | "unfollowed_manually" | "action_unknown") {
        return Err(conflict("实际关系动作须从本单核对对象、登记人工操作前状态，再读回结果；文字不能替代执行"));
    }
    if o.outcome=="no_action" && manual_status(c,id)?.is_some_and(|v|v["status"]=="pending_reconciliation") {
        return Err(conflict("已经进入人工操作阶段；结果未知不能记为不操作"));
    }
    c.execute(
        "INSERT INTO relationship_observations(task,account,target,key,actor,outcome,at,evidence)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id, account, target, o.key, actor, o.outcome, at, o.evidence],
    )
    .map_err(sql)?;
    Ok(())
}

pub(crate) fn manual_status(c: &Connection, id: i64) -> anyhow::Result<Option<Value>> {
    let exists: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='relationship_manual_actions')",
        [], |r|r.get(0))?;
    if !exists { return Ok(None); }
    Ok(c.query_row("SELECT actor,intent,uid,prepared_at,before_state,last_readback,confirmed_at,
            CASE WHEN json_valid(decision_evidence) THEN json_extract(decision_evidence,'$.handoff.config') END
        FROM relationship_manual_actions WHERE task=?1", [id], |r| {
        let before: String = r.get(4)?;
        let last: Option<String> = r.get(5)?;
        let confirmed: Option<String> = r.get(6)?;
        let handoff: Option<String> = r.get(7)?;
        Ok(json!({"status":if confirmed.is_some() {"confirmed"} else {"pending_reconciliation"},
            "actor":r.get::<_,String>(0)?,"intent":r.get::<_,String>(1)?,"uid":r.get::<_,String>(2)?,
            "prepared_at":r.get::<_,String>(3)?,"before":serde_json::from_str::<Value>(&before).ok(),
            "last_readback":last.and_then(|s|serde_json::from_str::<Value>(&s).ok()),"confirmed_at":confirmed,
            "execution_config_at_intent":handoff.and_then(|s|serde_json::from_str::<Value>(&s).ok())}))
    }).optional()?)
}

fn approval(c: &Connection, id: i64) -> anyhow::Result<Option<Value>> {
    let exists: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='relationship_unfollow_approvals')",
        [], |r|r.get(0))?;
    if !exists { return Ok(None); }
    Ok(c.query_row("SELECT actor,uid,observation_seq,approved_at FROM relationship_unfollow_approvals WHERE task=?1", [id], |r| {
        Ok(json!({"actor":r.get::<_,String>(0)?,"uid":r.get::<_,String>(1)?,
            "observation_seq":r.get::<_,i64>(2)?,"approved_at":r.get::<_,String>(3)?}))
    }).optional()?)
}

fn recent(at: &Value, minutes: i64) -> bool {
    let now=Utc::now();
    at.as_str().and_then(|s|DateTime::parse_from_rfc3339(s).ok())
        .is_some_and(|at| at<=now && now-at.with_timezone(&Utc)<=Duration::minutes(minutes))
}

fn follow_identity(c: &Connection, day: &str, id: i64, actor: &str) -> ApiResult<(String, String)> {
    claim_role(c,day,id,actor,false)?;
    let (target, uid): (String, String)=c.query_row(
        "SELECT k.target,json_extract(item.value,'$.uid') FROM relationship_cases k
         JOIN relationship_rounds r ON r.day=?1 AND r.kind=k.intent
         JOIN json_each(r.body,'$.assigned') item
         WHERE k.task=?2 AND k.account=?3 AND k.intent='follow_candidate'
           AND json_extract(item.value,'$.task')=k.task AND json_extract(item.value,'$.target')=k.target
           AND json_type(item.value,'$.uid')='text' LIMIT 1",
        params![day,id,ACCOUNT],|r|Ok((r.get(0)?,r.get(1)?)))
        .optional().map_err(sql)?.ok_or_else(||conflict("本单未由本业务日原策略按 UID 派出"))?;
    if crate::growth_observation::known_uid(c,id,&target)?.as_deref()!=Some(uid.as_str()) {
        return Err(conflict("本单对象 UID 不一致，不能开始关注"));
    }
    Ok((target,uid))
}

pub(crate) fn follow_context(c: &Connection, day: &str, id: i64, actor: &str) -> ApiResult<Value> {
    let (target,uid)=follow_identity(c,day,id,actor)?;
    let lane=execution_lane(c,"follow_candidate").map_err(sql)?.unwrap_or_default();
    let action=manual_status(c,id)?;
    let hold=crate::browser_work::held_for(c,ACCOUNT,"x-follow")?;
    let scheduled=follow_queue::active(c,id).map_err(sql)?;
    let ready:bool=!scheduled&&c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_follow_authorizations
        WHERE task=?1 AND actor=?2 AND uid=?3 AND julianday(authorized_at)>=julianday('now','-5 minutes'))",
        params![id,actor,uid],|r|r.get(0)).map_err(sql)?;
    let status=if action.as_ref().is_some_and(|v|v["status"]=="confirmed") {"confirmed"}
        else if hold.is_some() {"access_stop"}
        else if action.is_some() {"reconciliation_only"}
        else if scheduled {"follow_scheduled"}
        else if lane["enabled"]!=true {"disabled"} else {"awaiting_browser_observation"};
    Ok(json!({"status":status,"business_day":day,"task":id,"actor":actor,"account":ACCOUNT,
        "target":target,"uid":uid,"profile_url":format!("https://x.com/{target}"),"execution_lane":lane,
        "action":action,"stop":hold,"schedule":follow_queue::view(c,id).map_err(sql)?,
        "authorized_to_submit":ready && status=="awaiting_browser_observation"}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FollowBrowserRead {
    account: String,
    profile_url: String,
    uid: String,
    viewer_relationship: String,
    observed_at: DateTime<Utc>,
    tab_id: i64,
    document_id: String,
}

fn follow_browser_evidence(c: &Connection, day: &str, id: i64, actor: &str, input: FollowBrowserRead)
    -> ApiResult<Value> {
    let (target_name,uid)=follow_identity(c,day,id,actor)?;
    if crate::browser_work::held_for(c,ACCOUNT,"x-follow")?.is_some() {
        return Err(conflict("关注车道有访问停点，保留原单和未决动作"));
    }
    let observed=json!(input.observed_at);
    if !input.account.eq_ignore_ascii_case(ACCOUNT) || target(&input.profile_url).as_deref()!=Some(&target_name) ||
        uid!=input.uid || !recent(&observed,5) || input.tab_id<0 || !valid_browser_document(&input.document_id) ||
        !matches!(input.viewer_relationship.as_str(),"following"|"not_following") {
        return Err(conflict("浏览器读回缺同账号、同 UID、当前关系或可核对的页面身份"));
    }
    Ok(json!({"status":"observed","task":id,"account":ACCOUNT,"target":target_name,"uid":uid,
        "uid_binding":"matches_existing_evidence","profile_url":input.profile_url,
        "viewer_relationship":input.viewer_relationship,"followback":"unknown",
        "source":"workbench_extension_readback","observer":actor,"observed_at":observed,
        "browser":{"tab_id":input.tab_id,"document_id":input.document_id},
        "evidence":"本单工作台扩展读回页面账号、目标 UID 与当前关系"}))
}

fn valid_browser_document(id:&str)->bool{
    let doc=id.as_bytes();
    (doc.len()==32 && doc.iter().all(u8::is_ascii_hexdigit)) ||
        (doc.len()==36 && doc.iter().enumerate().all(|(i,b)|
            if matches!(i,8|13|18|23) {*b==b'-'} else {b.is_ascii_hexdigit()}))
}

pub(crate) fn prepare_follow(c: &mut Connection,reader: &Path,day: &str,id: i64,actor: &str,
    confirmed_uid: Option<&str>, observation_id: Option<&str>) -> ApiResult<Value> {
    let (_,uid)=follow_identity(c,day,id,actor)?;
    if let Some(existing)=manual_status(c,id)? { return Ok(existing); }
    if confirmed_uid!=Some(uid.as_str()) { return Err(conflict("本次关注须由原接单人确认这个 UID")); }
    let before=crate::growth_observation::case_readback(c,id)?.filter(|v|
        v["source"]=="workbench_extension_readback" && v["observer"]==actor &&
        v["observation_id"].as_str().is_some_and(|i| Some(i)==observation_id) && recent(&v["observed_at"],5))
        .ok_or_else(||conflict("缺本单新鲜的已配对浏览器前态"))?;
    prepare(c,reader,day,id,actor,before)
}

pub(crate) fn authorize_chrome_follow(c:&mut Connection,reader:&Path,day:&str,id:i64,actor:&str,
    confirmed_uid:Option<&str>,observation_id:Option<&str>)->ApiResult<Value>{
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    let (who,uid)=follow_identity(&tx,day,id,actor)?;
    if let Some(existing)=manual_status(&tx,id)? {return Ok(existing);}
    if follow_queue::active(&tx,id).map_err(sql)?{return Err(conflict("此单已安排到点办理"));}
    if confirmed_uid!=Some(&uid){return Err(conflict("须由原接单人确认本单 UID"));}
    let read=crate::growth_observation::case_readback(&tx,id)?.filter(|v|
        v["source"]=="workbench_extension_readback"&&v["observer"]==actor&&
        v["observation_id"].as_str().is_some_and(|s|Some(s)==observation_id)&&recent(&v["observed_at"],5))
        .ok_or_else(||conflict("请先读回本单当前关系"))?;
    preflight(&tx,reader,id,&read)?;
    execution::lane("follow_candidate").unwrap().authorize(&tx,reader,&who,&uid,Utc::now())?;
    tx.execute("INSERT INTO relationship_follow_authorizations VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(task) DO UPDATE SET actor=excluded.actor,uid=excluded.uid,
        observation_id=excluded.observation_id,authorized_at=excluded.authorized_at",
        params![id,actor,uid,observation_id,Utc::now().to_rfc3339()]).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(json!({"status":"chrome_follow_authorized"}))
}

pub(crate) fn begin_chrome_follow(c:&mut Connection,reader:&Path,day:&str,id:i64,actor:&str,
    input:Option<FollowBrowserRead>)->ApiResult<Value>{
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    let (_,uid)=follow_identity(&tx,day,id,actor)?;
    if manual_status(&tx,id)?.is_some(){return Ok(json!({"status":"reconciliation_only"}));}
    let read=crate::growth_observation::case_readback(&tx,id)?
        .ok_or_else(||conflict("本单原浏览器前态不存在"))?;
    let approval_at:Option<String>=tx.query_row("SELECT authorized_at FROM relationship_follow_authorizations
        WHERE task=?1 AND actor=?2 AND uid=?3 AND observation_id=?4",
        params![id,actor,uid,read["observation_id"].as_str()],|r|r.get(0)).optional().map_err(sql)?;
    let approved=approval_at.as_ref().filter(|at|recent(&json!(at),5))
        .ok_or_else(||conflict("本单没有针对当前版本前态的有效放行"))?;
    let before=follow_browser_evidence(&tx,day,id,actor,input.ok_or_else(||bad("缺浏览器当前关系"))?)?;
    if before["browser"]!=read["browser"]||before["viewer_relationship"]!="not_following"||
        read["observer"]!=actor||read["source"]!="workbench_extension_readback"||!recent(&read["observed_at"],5) {
        return Err(conflict("原标签、文档或当前关系已变化，未登记意图"));
    }
    let permit=prepare_inner(&tx,reader,day,id,actor,before,"chrome_follow_once",
        Some(json!({"actor":actor,"source":"assignee_explicit_chrome_authorization",
            "browser_observation_id":read["observation_id"],"authorized_at":approved})))?;
    tx.commit().map_err(sql)?;
    Ok(permit)
}

pub(crate) fn observe_follow(c: &mut Connection,day: &str,id: i64,actor: &str,
    input: Option<FollowBrowserRead>) -> ApiResult<Value> {
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    follow_identity(&tx,day,id,actor)?;
    if let Some(existing)=manual_status(&tx,id)? { return Ok(existing); }
    let input=input.ok_or_else(||bad("缺少本单真实浏览器前态"))?;
    let mut value=follow_browser_evidence(&tx,day,id,actor,input)?;
    let observation_id:String=tx.query_row("SELECT lower(hex(randomblob(16)))",[],|r|r.get(0)).map_err(sql)?;
    value["observation_id"]=observation_id.into();
    tx.execute("INSERT INTO relationship_browser_reads VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(task) DO UPDATE SET observed_at=excluded.observed_at,body=excluded.body",
        params![id,day,value["target"].as_str(),value["observed_at"].as_str(),value.to_string()]).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(value)
}

pub(crate) fn reconcile_follow(c: &mut Connection,day: &str,id: i64,actor: &str,
    input: Option<FollowBrowserRead>) -> ApiResult<Value> {
    follow_identity(c,day,id,actor)?;
    let existing=manual_status(c,id)?.ok_or_else(||conflict("本单未登记操作意图"))?;
    if existing["status"]=="confirmed" { return Ok(existing); }
    let input=input.ok_or_else(||bad("缺少本单真实浏览器回读"))?;
    let after=follow_browser_evidence(c,day,id,actor,input)?;
    reconcile(c,day,id,actor,after)
}

pub(crate) fn night_review_context(c:&Connection,day:&str,id:i64,actor:&str)->ApiResult<Value>{
    claim_role(c,day,id,actor,false)?;
    let case=read(c,id)?.filter(|v|v["intent"]=="unfollow_review")
        .ok_or_else(||conflict("只读回夜审原单的到期对象"))?;
    let target=case["target"].as_str().ok_or_else(||conflict("缺夜审原单对象"))?;
    let old=legacy_episode(c,id)?;
    let uid:Option<String>=if let Some(episode)=old{
        episode["uid"].as_str().map(str::to_owned)
    }else{
        c.query_row("SELECT DISTINCT a.uid FROM relationship_rounds r
          JOIN json_each(r.body,'$.assigned') item
          JOIN relationship_observations o ON o.seq=json_extract(item.value,'$.original_observation')
          JOIN relationship_manual_actions a ON a.task=o.task AND a.confirmed_at IS NOT NULL
          WHERE r.day=?1 AND r.kind='unfollow_review' AND json_extract(item.value,'$.task')=?2
          AND o.account=?3 AND o.target=?4 AND o.outcome='followed_manually'",
          params![day,id,ACCOUNT,target],|r|r.get(0)).optional().map_err(sql)?
    };
    let known=crate::growth_observation::known_uid(c,id,target)?;
    let uid=uid.filter(|uid|known.as_ref().is_none_or(|known|known==uid))
        .ok_or_else(||conflict("夜审原关注记录的 UID 尚未绑定或有冲突"))?;
    let action=manual_status(c,id)?;
    let hold=crate::browser_work::held_for(c,ACCOUNT,"x-unfollow")?;
    let status=if action.as_ref().is_some_and(|a|a["status"]=="confirmed"){"confirmed"}
        else if hold.is_some(){"access_stop"}
        else if action.is_some(){"reconciliation_only"}else{"awaiting_browser_observation"};
    Ok(json!({"status":status,"task":id,"account":ACCOUNT,"target":target,"uid":uid,
        "profile_url":case["url"],"review":true,"stop":hold}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NightRead {browser:FollowBrowserRead,badge:bool,profile_signal:Option<NightSignal>}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NightSignal {uid:String,followed_by:bool,observed_at:DateTime<Utc>}

pub(crate) fn observe_night_review(c:&mut Connection,day:&str,id:i64,actor:&str,input:NightRead)->ApiResult<Value>{
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    let ctx=night_review_context(&tx,day,id,actor)?;
    if ctx["status"]=="access_stop" {return Err(conflict("夜审有访问停点，暂不登记"));}
    if ctx["status"]=="confirmed" {return Ok(manual_status(&tx,id)?.unwrap_or_default());}
    let b=input.browser;
    if ctx["uid"]!=b.uid||ctx["account"]!=b.account||ctx["profile_url"]!=b.profile_url||
        !recent(&json!(b.observed_at),5)||b.tab_id<0||!valid_browser_document(&b.document_id)||
        !matches!(b.viewer_relationship.as_str(),"following"|"not_following"){
        return Err(conflict("夜审回读未证实原账号、主页、UID 或当前关系"));
    }
    let evidence=input.profile_signal.filter(|s|s.uid==b.uid&&s.observed_at<=b.observed_at&&
        b.observed_at-s.observed_at<=Duration::seconds(30)&&recent(&json!(s.observed_at),5));
    let (relation,kind)=match (input.badge,evidence.as_ref().map(|s|s.followed_by)){
        (true,Some(false))=>("unknown","profile_signal_conflicts_with_badge"),
        (true,_)=>("confirmed","visible_follow_badge"),
        (false,Some(true))=>("confirmed","profile_followed_by_true"),
        (false,Some(false))=>("explicitly_not_seen","profile_followed_by_false"),
        (false,None)=>("unknown","no_explicit_followback_signal"),
    };
    let note=match kind{
        "profile_signal_conflicts_with_badge"=>"主页明确回关标识与当次关系信号冲突；保持未知。",
        "visible_follow_badge"=>"同 UID 主页显示回关标识。",
        "profile_followed_by_true"=>"同 UID 当次主页响应明确显示已回关。",
        "profile_followed_by_false"=>"同 UID 当次主页响应明确显示未回关。",
        _=>"已核对当前关注关系；未读到明确回关证据，不推断未回关。",
    };
    let value=json!({"status":"observed","task":id,"account":ACCOUNT,"target":ctx["target"],"uid":b.uid,
        "uid_binding":"matches_existing_evidence","profile_url":b.profile_url,"viewer_relationship":b.viewer_relationship,
        "followback":relation,"source":"workbench_chrome_night_review","observer":actor,"observed_at":b.observed_at,
        "browser":{"tab_id":b.tab_id,"document_id":b.document_id},"evidence_kind":kind,"evidence":note});
    if ctx["status"]=="reconciliation_only"{
        tx.commit().map_err(sql)?;
        return reconcile(c,day,id,actor,value);
    }
    save_observation(&tx,day,id,actor,&value,"night-chrome")?;
    tx.commit().map_err(sql)?;
    Ok(value)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManualEvidence {
    account: String,
    profile_url: String,
    uid: String,
    viewer_relationship: String,
    followback: String,
    evidence: String,
}

pub(crate) fn manual_evidence(c: &Connection, day: &str, id: i64, actor: &str, input: ManualEvidence) -> ApiResult<Value> {
    claim_role(c,day,id,actor,false)?;
    if crate::browser_work::held_for(c,ACCOUNT,case_scope(c,id)?)?.is_some() {
        return Err(conflict("此关系业务的访问停点未解除，保留原单和未决动作"));
    }
    let case=read(c,id)?.ok_or_else(||conflict("没有原关系单"))?;
    let who=case["target"].as_str().unwrap_or_default();
    let uid=input.uid.trim();
    let expected=crate::growth_observation::known_uid(c,id,who)?;
    if !input.account.trim().eq_ignore_ascii_case(ACCOUNT) || target(&input.profile_url).as_deref()!=Some(who)
        || expected.as_deref()!=Some(uid) {
        return Err(conflict("请核对页面上的账号、原对象主页和原证据中的 UID"));
    }
    if !matches!(input.viewer_relationship.as_str(),"following"|"not_following") ||
        !matches!(input.followback.as_str(),"unknown"|"confirmed"|"explicitly_not_seen") ||
        !text(&input.evidence,1500) {
        return Err(bad("请填写页面当前关系与可核观察依据；不能用无徽标判定未回关"));
    }
    Ok(json!({"status":"observed","task":id,"account":ACCOUNT,"target":who,"uid":uid,
        "uid_binding":"matches_existing_evidence","profile_url":format!("https://x.com/{who}"),
        "viewer_relationship":input.viewer_relationship,"followback":input.followback,
        "evidence":input.evidence,"source":"human_confirmed_page","observer":actor,
        "observed_at":Utc::now().to_rfc3339()}))
}

pub(crate) fn save_manual_observation(c: &mut Connection, day: &str, id: i64, actor: &str, input: ManualEvidence) -> ApiResult<Value> {
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    if manual_status(&tx,id)?.is_some() { return Err(conflict("已登记操作的单只读回结果")); }
    let value=manual_evidence(&tx,day,id,actor,input)?;
    save_observation(&tx,day,id,actor,&value,"manual-page")?;
    tx.commit().map_err(sql)?;
    Ok(value)
}

fn save_observation(c:&Connection,day:&str,id:i64,actor:&str,value:&Value,key:&str)->ApiResult<()>{
    let at=value["observed_at"].as_str().unwrap();
    c.execute("INSERT INTO relationship_browser_reads VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(task) DO UPDATE SET observed_at=excluded.observed_at,body=excluded.body",
        params![id,day,value["target"].as_str(),at,value.to_string()]).map_err(sql)?;
    let observation=match value["followback"].as_str() {
        Some("confirmed")=>"followback_confirmed",
        Some("explicitly_not_seen")=>"no_followback_observed",
        _=>"observation_unknown",
    };
    c.execute("INSERT INTO relationship_observations(task,account,target,key,actor,outcome,at,evidence)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id,ACCOUNT,value["target"].as_str(),format!("{key}:{at}"),actor,observation,at,
            value["evidence"].as_str()]).map_err(sql)?;
    Ok(())
}

pub(crate) fn claim_role(c: &Connection, day: &str, id: i64, actor: &str, recipient: bool) -> ApiResult<()> {
    let ok: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM role_work w JOIN relationship_cases k ON k.task=w.id
        WHERE w.id=?1 AND w.day=?2 AND w.state='claimed' AND k.account=?4
        AND k.intent IN ('follow_candidate','unfollow_review')
        AND CASE WHEN ?5 THEN w.recipient ELSE w.assignee END=?3)",
        params![id,day,actor,ACCOUNT,recipient], |r|r.get(0)).map_err(sql)?;
    if !ok { return Err(conflict("请由本张已领取关系单的指定岗位办理")); }
    Ok(())
}

fn preflight(c: &Connection, reader: &Path, id: i64, readback: &Value) -> ApiResult<(Value, Option<Value>)> {
    if crate::browser_work::held_for(c,ACCOUNT,case_scope(c,id)?)?.is_some() {
        return Err(conflict("此关系业务的访问停点未解除"));
    }
    let case = read(c,id)?.ok_or_else(||conflict("缺本单对象"))?;
    let target=case["target"].as_str().unwrap_or_default();
    let uid=readback["uid"].as_str().filter(|uid| !uid.is_empty())
        .ok_or_else(||conflict("未读到目标 UID"))?;
    if readback["status"]!="observed" || readback["task"]!=id || readback["account"]!=ACCOUNT ||
        readback["target"]!=target || readback["uid_binding"]!="matches_existing_evidence" ||
        !(readback["source"]=="human_confirmed_page" ||
            (case["intent"]=="follow_candidate" && readback["source"]=="workbench_extension_readback") ||
            (case["intent"]=="unfollow_review" && readback["source"]=="workbench_chrome_night_review"
                && readback["evidence_kind"]=="profile_followed_by_false")) ||
        !recent(&readback["observed_at"],10) {
        return Err(conflict("缺同一账号、同一对象 UID 的新鲜受管页面证据"));
    }
    if case["intent"]=="follow_candidate" {
        let selected:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_rounds r,
            json_each(r.body,'$.assigned') item WHERE r.kind='follow_candidate'
              AND json_extract(item.value,'$.task')=?1 AND json_extract(item.value,'$.uid')=?2
              AND json_extract(item.value,'$.target')=?3)",
            params![id,uid,target],|r|r.get(0)).map_err(sql)?;
        if !selected || readback["viewer_relationship"]!="not_following" {
            return Err(conflict("没有本轮按策略筛出的同 UID 候选，或页面已不是未关注"));
        }
        return Ok((case,None));
    }
    if case["intent"]!="unfollow_review" || readback["viewer_relationship"]!="following"
        || readback["followback"]!="explicitly_not_seen" {
        return Err(conflict("只对仍在关注且有明确未回关证据的到期对象办理"));
    }
    use crate::relationship_parity::{current_unfollow_protections, permanent_unfollow_protection};
    let hold = if let Some(hold)=permanent_unfollow_protection(target) { Some(hold) } else {
        current_unfollow_protections(reader,Utc::now())
            .map_err(|_|conflict("原关系保护账不可读，只留待核"))?.get(target).copied()
    };
    if let Some(hold)=hold { return Err(conflict(&format!("{}（{}）",hold.explanation(),hold.code()))); }
    let episode=legacy_episode(c,id)?;
    if let Some(episode)=&episode {
        let now=Utc::now().with_timezone(&chrono::FixedOffset::east_opt(28800).unwrap());
        let still_same=crate::relationship_parity::legacy_night(reader,now)
            .map_err(|_|conflict("原关注底账或未决记录不可读，只留待核"))?
            .eligible.into_iter().any(|row|row.target==target && episode["uid"]==uid &&
                episode["uid"]==row.uid && episode["followed_at"]==row.followed_at);
        let changed:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_observations
            WHERE account=?1 AND target=?2 AND julianday(at)>=julianday(?3)
              AND outcome IN ('followed_manually','unfollowed_manually','followback_confirmed','action_unknown'))",
            params![ACCOUNT,target,episode["followed_at"].as_str()],|r|r.get(0)).map_err(sql)?;
        if !still_same || changed { return Err(conflict("原关注、宽限或未决状态已变化，先对账")); }
    } else {
        let original:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_rounds r, json_each(r.body,'$.assigned') item
            JOIN relationship_observations o ON o.seq=json_extract(item.value,'$.original_observation')
            JOIN relationship_manual_actions a ON a.task=o.task AND a.confirmed_at IS NOT NULL
            WHERE r.kind='unfollow_review' AND json_extract(item.value,'$.task')=?1
              AND a.uid=?2 AND o.account=?3 AND o.target=?4 AND o.outcome='followed_manually'
              AND julianday(o.at)<=julianday('now','-24 hours')
              AND NOT EXISTS(SELECT 1 FROM relationship_observations n WHERE n.account=o.account AND n.target=o.target AND n.seq>o.seq
                AND n.outcome IN ('followed_manually','unfollowed_manually','followback_confirmed','action_unknown')))",
            params![id,uid,ACCOUNT,target],|r|r.get(0)).map_err(sql)?;
        if !original { return Err(conflict("缺同 UID 的原关注回执、到期证据，或已有较新关系记录")); }
    }
    let negative=c.query_row("SELECT seq,task,outcome,evidence,at FROM relationship_observations
        WHERE account=?1 AND target=?2 AND outcome IN ('followback_confirmed','no_followback_observed','observation_unknown')
        ORDER BY seq DESC LIMIT 1", params![ACCOUNT,target],|r|Ok(json!({"seq":r.get::<_,i64>(0)?,
            "task":r.get::<_,i64>(1)?,"outcome":r.get::<_,String>(2)?,
            "evidence":r.get::<_,String>(3)?,"at":r.get::<_,String>(4)?}))).optional().map_err(sql)?;
    let negative=negative.filter(|v|v["task"]==id && v["outcome"]=="no_followback_observed"
        && v["at"]==readback["observed_at"] && recent(&v["at"],30))
        .ok_or_else(||conflict("本单须有新鲜且明确的未回关证据；页面无徽标不能作为证据"))?;
    Ok((case,Some(negative)))
}

pub(crate) fn approve(c: &mut Connection, reader: &Path, day: &str, id: i64, actor: &str) -> ApiResult<Value> {
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    claim_role(&tx,day,id,actor,true)?;
    if manual_status(&tx,id)?.is_some() { return Err(conflict("该单已登记人工操作，只能对账")); }
    let before=crate::growth_observation::case_readback(&tx,id)?.unwrap_or_default();
    let (_,negative)=preflight(&tx,reader,id,&before)?;
    let negative=negative.ok_or_else(||conflict("仅取关复核需要接收岗放行"))?;
    tx.execute("INSERT INTO relationship_unfollow_approvals VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(task) DO UPDATE SET actor=excluded.actor,uid=excluded.uid,
        observation_seq=excluded.observation_seq,approved_at=excluded.approved_at",
        params![id,actor,before["uid"].as_str(),negative["seq"].as_i64(),Utc::now().to_rfc3339()]).map_err(sql)?;
    let result=approval(&tx,id)?;
    tx.commit().map_err(sql)?;
    Ok(json!({"status":"approved","approval":result}))
}

pub(crate) fn prepare(c: &mut Connection, reader: &Path, day: &str, id: i64, actor: &str, before: Value) -> ApiResult<Value> {
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    claim_role(&tx,day,id,actor,false)?;
    if let Some(existing)=manual_status(&tx,id)? {return Ok(existing);}
    if before["source"]=="workbench_extension_readback" &&
        !crate::growth_observation::case_readback(&tx,id)?.is_some_and(|v|
            v["observation_id"]==before["observation_id"] && v["source"]==before["source"]) {
        return Err(conflict("前态读回已变化，请核对最新结果"));
    }
    let result=prepare_inner(&tx,reader,day,id,actor,before,"manual_platform_action_only",None)?;
    tx.commit().map_err(sql)?;
    Ok(result)
}

fn prepare_inner(c:&Connection,reader:&Path,day:&str,id:i64,actor:&str,before:Value,
    mode:&str,chrome_approval:Option<Value>)->ApiResult<Value>{
    let scheduled=chrome_approval.as_ref().and_then(|v|v["scheduled_claim_expires_at"].as_str())
        .and_then(|at|DateTime::parse_from_rfc3339(at).ok()).map(|at|at.with_timezone(&Utc));
    if scheduled.is_none()&&follow_queue::active(c,id).map_err(sql)?{
        return Err(conflict("本关注单已排期，只能按排期办理"));
    }
    let (case,negative)=preflight(c,reader,id,&before)?;
    let evidence=if let Some(negative)=negative {
        let approved=approval(c,id)?.filter(|p|p["uid"]==before["uid"] &&
            p["observation_seq"]==negative["seq"] && recent(&p["approved_at"],30))
            .ok_or_else(||conflict("仅原接收岗可为本次同 UID、同一份未回关证据放行"))?;
        json!({"evidence":negative,"approval":approved})
    }else{json!({"approval":chrome_approval.unwrap_or_else(||json!({"actor":actor,"source":"assignee_explicit_prepare",
        "browser_observation_id":before["observation_id"]}))})};
    let who=case["target"].as_str().ok_or_else(||conflict("缺本单对象"))?;
    let uid=before["uid"].as_str().ok_or_else(||conflict("未读到目标 UID"))?;
    let lane=execution::lane(case["intent"].as_str().unwrap_or_default())
        .ok_or_else(||conflict("本单只用于复核"))?;
    let mut config=lane.authorize(c,reader,who,uid,Utc::now())?;
    let issued_at=Utc::now();
    let expires=before["observed_at"].as_str().and_then(|at|DateTime::parse_from_rfc3339(at).ok())
        .map(|at|at.with_timezone(&Utc)+Duration::minutes(10)).filter(|at|*at>issued_at)
        .ok_or_else(||conflict("操作前证据已过期，请重新核对"))?;
    config["pacing_decision"]=lane.choose_pacing(c,id,issued_at)?;
    if mode=="chrome_follow_once"{config["mode"]=json!(mode);}
    let expires=if mode=="chrome_follow_once"{expires.min(issued_at+Duration::seconds(12))}else{expires};
    let expires=scheduled.map_or(expires,|end|expires.min(end));
    if expires<=issued_at{return Err(conflict("原单领取窗口已结束"));}
    let handoff=json!({"mode":mode,"intent_id":id,"task":id,"business_day":day,
        "actor":actor,"account":ACCOUNT,"target":who,"uid":uid,"profile_url":case["url"],
        "intent":case["intent"],"lane":config["lane"],"config":config,
        "expected_before":before["viewer_relationship"],"observed_at":before["observed_at"],
        "browser":before["browser"],
        "issued_at":issued_at.to_rfc3339(),"evidence_valid_until":expires,
        "reconcile_action":if before["source"]=="workbench_extension_readback" {"reconcile_follow"} else {"reconcile"}});
    let mut permit=evidence;
    permit["handoff"]=handoff.clone();
    c.execute("INSERT INTO relationship_manual_actions(task,account,target,intent,actor,uid,prepared_at,before_state,decision_evidence)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![id,ACCOUNT,who,case["intent"].as_str(),actor,uid,
            issued_at.to_rfc3339(),before.to_string(),permit.to_string()]).map_err(sql)?;
    let result=manual_status(c,id)?;
    Ok(json!({"status":if mode=="chrome_follow_once"{"chrome_follow_once"}else{"manual_step_ready"},
        "action":result,"execution_handoff":handoff}))
}

pub(crate) fn reconcile(c: &mut Connection, day: &str, id: i64, actor: &str, after: Value) -> ApiResult<Value> {
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    claim_role(&tx,day,id,actor,false)?;
    let action=manual_status(&tx,id)?.ok_or_else(||conflict("本单未登记人工操作前状态"))?;
    if action["status"]=="confirmed" {return Ok(action);}
    if action["actor"]!=actor {return Err(conflict("请回原领取岗对账"));}
    let change=if action["intent"]=="follow_candidate" {"following"} else {"not_following"};
    let confirmed=after["status"]=="observed" && (after["source"]=="human_confirmed_page" ||
        (action["intent"]=="follow_candidate" && after["source"]=="workbench_extension_readback") ||
        (action["intent"]=="unfollow_review" && after["source"]=="workbench_chrome_night_review"))
        && crate::browser_work::held_for(&tx,ACCOUNT,case_scope(&tx,id)?)?.is_none() && after["task"]==id && after["account"]==ACCOUNT &&
        after["target"]==action["before"]["target"] && after["uid"]==action["uid"] &&
        after["viewer_relationship"]==change && recent(&after["observed_at"],5) &&
        after["observed_at"].as_str().and_then(|s|DateTime::parse_from_rfc3339(s).ok())
            .zip(action["prepared_at"].as_str().and_then(|s|DateTime::parse_from_rfc3339(s).ok()))
            .is_some_and(|(after,before)|after>before);
    if confirmed {
        let at=after["observed_at"].as_str().unwrap();
        let method=if action["execution_config_at_intent"]["mode"]=="chrome_follow_once" {
            "workbench:chrome-follow"
        } else {"workbench:manual-readback"};
        tx.execute("INSERT INTO relationship_observations(task,account,target,key,actor,outcome,at,evidence)
            VALUES (?1,?2,?3,?8,?4,?5,?6,?7)",
            params![id,ACCOUNT,after["target"].as_str(),actor,
                if change=="following" {"followed_manually"} else {"unfollowed_manually"},at,
                format!("本单关系读回：同账号同 UID {}，当前关系为 {}。{}",
                    action["uid"].as_str().unwrap_or_default(),change,after["evidence"].as_str().unwrap_or_default()),method]).map_err(sql)?;
        tx.execute("UPDATE relationship_manual_actions SET last_readback=?2,confirmed_at=?3 WHERE task=?1",
            params![id,after.to_string(),at]).map_err(sql)?;
        tx.execute("UPDATE relationship_follow_queue SET state='confirmed',reason=NULL,finished_at=?2
            WHERE task=?1 AND state='unknown'",params![id,at]).map_err(sql)?;
    } else {
        tx.execute("UPDATE relationship_manual_actions SET last_readback=?2 WHERE task=?1",
            params![id,after.to_string()]).map_err(sql)?;
    }
    let result=manual_status(&tx,id)?.unwrap_or_default();
    tx.commit().map_err(sql)?;
    Ok(result)
}
