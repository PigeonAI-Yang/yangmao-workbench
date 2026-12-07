use super::{conflict,execution,follow_browser_evidence,follow_identity,manual_status,prepare_inner,sql,FollowBrowserRead,ACCOUNT};
use crate::{invalid,App,ApiResult};
use axum::{extract::State,http::{HeaderMap,StatusCode},Json};
use chrono::{DateTime,Duration,FixedOffset,Utc};
use rusqlite::{params,Connection,OptionalExtension,TransactionBehavior};
use serde::Deserialize;
use serde_json::{json,Value};
use std::{path::Path,sync::Arc};

pub(super) fn schema(c:&Connection)->anyhow::Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS relationship_follow_queue(
       task INTEGER PRIMARY KEY,day TEXT NOT NULL,actor TEXT NOT NULL,uid TEXT NOT NULL,
       due_at TEXT NOT NULL,deadline TEXT NOT NULL,authorized_at TEXT NOT NULL,
       state TEXT NOT NULL,lease TEXT,claimed_until TEXT,finished_at TEXT,reason TEXT,
       FOREIGN KEY(task) REFERENCES relationship_cases(task));")?;
    Ok(())
}

pub(super) fn view(c:&Connection,id:i64)->rusqlite::Result<Option<Value>>{
    c.query_row("SELECT actor,uid,due_at,deadline,state,reason,finished_at
        FROM relationship_follow_queue WHERE task=?1",[id],|r|Ok(json!({
        "actor":r.get::<_,String>(0)?,"uid":r.get::<_,String>(1)?,"due_at":r.get::<_,String>(2)?,
        "deadline":r.get::<_,String>(3)?,"state":r.get::<_,String>(4)?,
        "reason":r.get::<_,Option<String>>(5)?,"finished_at":r.get::<_,Option<String>>(6)?
    }))).optional()
}

pub(super) fn active(c:&Connection,id:i64)->rusqlite::Result<bool>{
    c.query_row("SELECT EXISTS(SELECT 1 FROM relationship_follow_queue WHERE task=?1
        AND state IN ('queued','leased'))",[id],|r|r.get(0))
}

pub(crate) fn schedule(c:&mut Connection,day:&str,id:i64,actor:&str,confirmed_uid:Option<&str>,
    at:Option<DateTime<Utc>>)->ApiResult<Value>{
    let now=Utc::now();
    let at=at.ok_or_else(||conflict("请填写本单的关注时刻"))?;
    let local=FixedOffset::east_opt(8*3600).unwrap();
    let deadline=at+Duration::minutes(15);
    if at<=now||at.with_timezone(&local).date_naive().to_string()!=day||
        deadline.with_timezone(&local).date_naive().to_string()!=day{
        return Err(conflict("关注时刻须在本业务日内，且留出十五分钟办理窗口"));
    }
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    let (_,uid)=follow_identity(&tx,day,id,actor)?;
    if Some(uid.as_str())!=confirmed_uid{return Err(conflict("须确认原班派出的 UID"));}
    if manual_status(&tx,id)?.is_some(){return Err(conflict("本单已有操作意图，只能对账"));}
    if crate::browser_work::held_for(&tx,ACCOUNT,"x-follow")?.is_some()||
        execution::lane("follow_candidate").unwrap().view(&tx).map_err(sql)?["enabled"]!=true{
        return Err(conflict("关注车道已关闭或有访问停点，未排期"));
    }
    let row=view(&tx,id).map_err(sql)?;
    if row.as_ref().is_some_and(|v|v["state"]=="queued"&&v["actor"]==actor&&v["uid"]==uid&&v["due_at"]==at.to_rfc3339()){
        return Ok(json!({"status":"follow_scheduled","schedule":row}));
    }
    if row.as_ref().is_some_and(|v|v["state"]!="cancelled"){
        return Err(conflict("此单已有排期或回执，不得覆盖"));
    }
    tx.execute("INSERT INTO relationship_follow_queue(task,day,actor,uid,due_at,deadline,authorized_at,state)
        VALUES(?1,?2,?3,?4,?5,?6,?7,'queued') ON CONFLICT(task) DO UPDATE SET
        due_at=excluded.due_at,deadline=excluded.deadline,authorized_at=excluded.authorized_at,
        state='queued',reason=NULL,finished_at=NULL WHERE relationship_follow_queue.actor=excluded.actor
        AND relationship_follow_queue.uid=excluded.uid AND relationship_follow_queue.state='cancelled'",
        params![id,day,actor,uid,at.to_rfc3339(),deadline.to_rfc3339(),now.to_rfc3339()]).map_err(sql)
        .and_then(|n|if n==1{Ok(n)}else{Err(conflict("原排期已变化"))})?;
    let row=view(&tx,id).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(json!({"status":"follow_scheduled","schedule":row}))
}

pub(crate) fn cancel(c:&mut Connection,day:&str,id:i64,actor:&str)->ApiResult<Value>{
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    follow_identity(&tx,day,id,actor)?;
    let changed=tx.execute("UPDATE relationship_follow_queue SET state='cancelled',finished_at=?4,reason='cancelled_by_assignee'
        WHERE task=?1 AND day=?2 AND actor=?3 AND state='queued'",
        params![id,day,actor,Utc::now().to_rfc3339()]).map_err(sql)?;
    if changed!=1{return Err(conflict("只能撤销尚未领取的排期"));}
    tx.commit().map_err(sql)?;
    Ok(json!({"status":"follow_schedule_cancelled"}))
}

fn settle_expired(c:&Connection)->rusqlite::Result<usize>{
    c.execute("UPDATE relationship_follow_queue AS q SET
        state=CASE WHEN EXISTS(SELECT 1 FROM relationship_manual_actions a WHERE a.task=q.task AND a.confirmed_at IS NOT NULL)
              THEN 'confirmed' WHEN EXISTS(SELECT 1 FROM relationship_manual_actions a WHERE a.task=q.task)
              THEN 'unknown' ELSE 'not_submitted' END,
        finished_at=?1,lease=NULL,reason=CASE WHEN state='queued' THEN 'window_elapsed' ELSE 'browser_receipt_missing' END
        WHERE (state='queued' AND julianday(deadline)<=julianday(?1))
        OR (state='leased' AND julianday(claimed_until)<=julianday(?1))",[Utc::now().to_rfc3339()])
}

pub(crate) fn tick(app:&App)->anyhow::Result<()> {
    if app.daily {settle_expired(&crate::connection(&app.db)?)?;}
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag="action",rename_all="snake_case",deny_unknown_fields)]
pub(crate) enum Command {
    Next,
    Begin{task:i64,lease:String,browser_evidence:FollowBrowserRead},
    Finish{task:i64,lease:String,reason:String},
}

pub(crate) async fn serve(State(app):State<Arc<App>>,headers:HeaderMap,Json(input):Json<Command>)->ApiResult<Json<Value>>{
    crate::extension_jobs::require_paired(&app,&headers)?;
    if !app.daily{return Err(invalid(StatusCode::FORBIDDEN,"关注派发仅在原日常工作台办理"));}
    let result=tokio::task::spawn_blocking(move || {
        let mut c=crate::connection(&app.db)?;
        dispatch(&mut c,&app.reader,input)
    }).await.map_err(anyhow::Error::from)??;
    Ok(Json(result))
}

fn dispatch(c:&mut Connection,reader:&Path,input:Command)->ApiResult<Value>{
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    settle_expired(&tx).map_err(sql)?;
    let now=Utc::now();
    let result=match input {
        Command::Next=>{
            let lane=execution::lane("follow_candidate").unwrap();
            let settings=lane.view(&tx).map_err(sql)?;
            let running:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM relationship_follow_queue WHERE state='leased')",
                [],|r|r.get(0)).map_err(sql)?;
            if running||settings["enabled"]!=true||settings["local_spacing_until"].is_string()||
                crate::browser_work::held_for(&tx,ACCOUNT,"x-follow")?.is_some(){
                tx.commit().map_err(sql)?;
                return Ok(json!({"job":null}));
            }
            let job=tx.query_row("SELECT task,day,actor,uid,deadline FROM relationship_follow_queue q
                WHERE q.state='queued' AND julianday(q.due_at)<=julianday(?1)
                ORDER BY julianday(q.due_at),q.task LIMIT 1",[now.to_rfc3339()],|r|Ok((r.get::<_,i64>(0)?,
                    r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?)))
                .optional().map_err(sql)?;
            if let Some((task,day,actor,uid,deadline))=job{
                match follow_identity(&tx,&day,task,&actor){
                    Ok((target,read_uid)) if read_uid==uid&&manual_status(&tx,task)?.is_none()=>{
                        match lane.authorize(&tx,reader,&target,&uid,now){
                            Ok(_)=>{},
                            Err(crate::ApiError(StatusCode::CONFLICT,reason))=>{
                                tx.commit().map_err(sql)?;
                                return Ok(json!({"job":null,"waiting_reason":reason}));
                            }
                            Err(e)=>return Err(e),
                        }
                        let lease:String=tx.query_row("SELECT lower(hex(randomblob(24)))",[],|r|r.get(0)).map_err(sql)?;
                        let until=(now+Duration::seconds(60)).min(DateTime::parse_from_rfc3339(&deadline)
                            .map_err(anyhow::Error::from)?.with_timezone(&Utc)).to_rfc3339();
                        tx.execute("UPDATE relationship_follow_queue SET state='leased',lease=?2,claimed_until=?3 WHERE task=?1",
                            params![task,lease,until]).map_err(sql)?;
                        json!({"job":{"task":task,"day":day,"actor":actor,"uid":uid,"target":target,
                            "profile_url":format!("https://x.com/{target}"),"account":ACCOUNT,"lease":lease}})
                    }
                    Ok(_)|Err(crate::ApiError(StatusCode::CONFLICT,_))=>{
                        tx.execute("UPDATE relationship_follow_queue SET state='not_submitted',finished_at=?2,
                            reason='source_order_changed' WHERE task=?1",params![task,now.to_rfc3339()]).map_err(sql)?;
                        json!({"job":null})
                    }
                    Err(e)=>return Err(e),
                }
            }else{json!({"job":null})}
        }
        Command::Begin{task,lease,browser_evidence}=>{
            let (day,actor,uid,at,until)=leased(&tx,task,&lease)?;
            if manual_status(&tx,task)?.is_some(){return Err(conflict("原单已有意图，只能对账"));}
            let before=follow_browser_evidence(&tx,&day,task,&actor,browser_evidence)?;
            if before["uid"]!=uid{return Err(conflict("浏览器对象不是本单放行对象"));}
            prepare_inner(&tx,reader,&day,task,&actor,before,"chrome_follow_once",Some(json!({
                "actor":actor,"source":"assignee_scheduled_chrome_follow","authorized_at":at,
                "scheduled_claim_expires_at":until})))?
        }
        Command::Finish{task,lease,reason}=>{
            leased(&tx,task,&lease)?;
            if reason.is_empty()||reason.len()>70||!reason.bytes().all(|b|b.is_ascii_lowercase()||b==b'_'){
                return Err(conflict("缺本次办理的结果原因"));
            }
            let action=manual_status(&tx,task)?;
            let state=if action.as_ref().is_some_and(|v|v["status"]=="confirmed"){"confirmed"}
                else if action.is_some(){"unknown"}else if reason=="access_stop"{"access_stop"}else{"not_submitted"};
            tx.execute("UPDATE relationship_follow_queue SET state=?2,reason=?3,finished_at=?4,lease=NULL
                WHERE task=?1",params![task,state,reason,now.to_rfc3339()]).map_err(sql)?;
            json!({"status":state})
        }
    };
    tx.commit().map_err(sql)?;
    Ok(result)
}

fn leased(c:&Connection,task:i64,lease:&str)->ApiResult<(String,String,String,String,String)>{
    c.query_row("SELECT day,actor,uid,authorized_at,claimed_until FROM relationship_follow_queue
        WHERE task=?1 AND lease=?2 AND state='leased' AND julianday(claimed_until)>julianday('now')",
        params![task,lease],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))
        .optional().map_err(sql)?.ok_or_else(||conflict("没有有效的原单领取；不重复办理"))
}
