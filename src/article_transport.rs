use crate::{invalid,ApiResult,App};
use axum::{extract::{Path,Query,State},http::{header,HeaderMap,StatusCode},response::{IntoResponse,Response},Json};
use rusqlite::{params,Connection,OptionalExtension,Transaction,TransactionBehavior};
use serde_json::{json,Value};
use std::sync::Arc;

// ===== X 长文 · 日常 Chrome 传输窄入口 =====
// 本模块是已配对扩展与工作台长文账本之间的唯一通道。它不推断授权：
// 能办什么动作完全由 article_workbench_receipts（装版账本）与
// x_local_dispatch（本机排期账）里已有的事实推导——装版是人办的
// prepare_layout，排期是人办的 schedule，本模块只把这些已授权动作的
// 浏览器执行面递给扩展，并把执行结果记账。配对令牌只能走到这里能
// 拿到的动作；计划建稿、排期、角色放行这些授权步骤不在这条通道上。

const ACCOUNT:&str="@example_workbench_account";
const EDITOR:&str="https://x.com/compose/articles/edit/";
const LANE:&str="x-article";
const CAPABILITY:&str="article-transport-v1";
const READBACK_HEAD_START_SECONDS:i64=60;

fn no(m:&str)->crate::ApiError{invalid(StatusCode::CONFLICT,m)}
fn sql(e:rusqlite::Error)->crate::ApiError{invalid(StatusCode::INTERNAL_SERVER_ERROR,&format!("本地记录读取或写入失败:{e}"))}

fn has_task_column(c:&Connection)->rusqlite::Result<bool>{
    c.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('article_transport_runs') WHERE name='task')",
        [],|r|r.get(0))
}

pub(crate) fn schema(c:&Connection)->anyhow::Result<()>{
    c.execute_batch("CREATE TABLE IF NOT EXISTS article_transport_runs(
      operation TEXT NOT NULL,action TEXT NOT NULL,task INTEGER NOT NULL,offered_at TEXT NOT NULL,
      finished_at TEXT,result TEXT,PRIMARY KEY(operation,action));
      CREATE TABLE IF NOT EXISTS article_transport_driver(
        id INTEGER PRIMARY KEY CHECK(id=1),version TEXT NOT NULL,last_seen_at TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS article_public_readback_requests(
        operation TEXT PRIMARY KEY,task INTEGER NOT NULL,url TEXT NOT NULL,
        requested_by TEXT NOT NULL,requested_at TEXT NOT NULL);")?;
    if !has_task_column(c)?{
        let tx=Transaction::new_unchecked(c,TransactionBehavior::Immediate)?;
        if !has_task_column(&tx)?{
            // 旧派发没有原单编号，保留回执，但不能把它当成可执行的派发。
            tx.execute("ALTER TABLE article_transport_runs ADD COLUMN task INTEGER",[])?;
        }
        tx.commit()?;
    }
    Ok(())
}

pub(crate) fn projection(c:&Connection,task:i64,operation:Option<&str>)->ApiResult<Value>{
    let driver:Option<(String,String)>=c.query_row("SELECT version,last_seen_at FROM article_transport_driver WHERE id=1",
        [],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql)?;
    let online=driver.as_ref().and_then(|(_,seen)|chrono::DateTime::parse_from_rfc3339(seen).ok())
        .is_some_and(|seen|(0..=90).contains(&chrono::Utc::now().signed_duration_since(seen).num_seconds()));
    let mut runs=Vec::new();
    if let Some(operation)=operation{
        let mut q=c.prepare("SELECT action,offered_at,finished_at,result FROM article_transport_runs
            WHERE task=?1 AND operation=?2 ORDER BY offered_at,action").map_err(sql)?;
        let rows=q.query_map(params![task,operation],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,
            r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?))).map_err(sql)?;
        for row in rows{
            let (action,offered_at,finished_at,result)=row.map_err(sql)?;
            let result=result.and_then(|s|serde_json::from_str::<Value>(&s).ok());
            runs.push(json!({"action":action,"offered_at":offered_at,"finished_at":finished_at,
                "result":result.as_ref().map(|r|r["status"].clone()),
                "reason":result.as_ref().map(|r|r.get("stop").unwrap_or(&r["reason"]).clone())}));
        }
    }
    let requested=match operation {
        Some(op)=>c.query_row("SELECT url,requested_at FROM article_public_readback_requests
            WHERE task=?1 AND operation=?2",params![task,op],|r|
            Ok(json!({"url":r.get::<_,String>(0)?,"requested_at":r.get::<_,String>(1)?})))
            .optional().map_err(sql)?,
        None=>None,
    };
    Ok(json!({"capability":CAPABILITY,"online":online,"engine":"chrome",
        "version":driver.as_ref().map(|(v,_)|v),"last_seen_at":driver.as_ref().map(|(_,at)|at),
        "channel_enabled":crate::task_admin::dispatch_enabled(c,"x_article")?,
        "public_readback_request_supported":true,"public_readback_request":requested,"runs":runs}))
}

// 执行包与 Inspect 的投影同源:editor 在 firefox_article_work.object,
// material/revision/fingerprint 在账本 expected 顶层(即 read_receipts
// 里的 "package" 本体,没有包装层)。
fn packet_from_parts(operation:&str,object:&str,expected:&Value)->Value{
    json!({"operation":operation,"account":ACCOUNT,
        "editor":object,
        "draft_id":object.strip_prefix(EDITOR),
        "material":expected["material"],
        "revision":expected["revision"],
        "fingerprint":expected["fingerprint"]})
}

// 装版是写动作:articles.js 只接受 prepare_layout 签发的 adapter_required 包。
// 派发表的收据行存在本身就是已领取装版的证明(装版由人办理 prepare_layout
// 建立账本),这里沿同一形状补签执行字段,不是重新授权。
fn layout_packet(operation:&str,object:&str,expected:&Value)->Value{
    let mut packet=packet_from_parts(operation,object,expected);
    packet["execution"]="adapter_required".into();
    packet
}

fn load_receipts(c:&Connection)->rusqlite::Result<Vec<(i64,String,String,String)>>{
    let mut q=c.prepare("SELECT b.task,b.operation,b.expected,w.object
        FROM article_workbench_receipts b JOIN firefox_article_work w USING(task)
        ORDER BY b.started_at")?;
    let rows=q.query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn due_submissions(c:&Connection,at:&str,include_inflight:bool)->ApiResult<Vec<(i64,String,String,String,String,String)>> {
    let mut q=c.prepare("SELECT d.task,d.day,d.due,b.operation,b.expected,f.object
        FROM x_local_dispatch d LEFT JOIN x_dispatch_windows w USING(task)
        JOIN article_workbench_receipts b USING(task) JOIN firefox_article_work f USING(task)
        JOIN role_work rw ON rw.id=d.task AND rw.day=d.day AND rw.assignee=d.actor
        WHERE d.carrier='article_workbench' AND d.state='ready_for_browser' AND d.intent IS NULL
        AND d.account=?3 AND rw.kind='publish' AND rw.state='claimed'
        AND b.intent_at IS NULL AND b.public IS NULL AND f.public_url IS NULL
        AND julianday(d.due)<=julianday(?1)
        AND julianday(coalesce(w.catchup_closes,w.closes,datetime(d.due,'+5 minutes')))>julianday(?1)
        AND NOT EXISTS(SELECT 1 FROM article_transport_runs r WHERE r.operation=b.operation
          AND ((r.action='submit_due' AND (?2=0 OR r.finished_at IS NOT NULL
            OR julianday(r.offered_at)<=julianday(?1,'-90 seconds'))) OR json_extract(r.result,'$.status')='access_stop'))
        ORDER BY d.due,d.task").map_err(sql)?;
    let rows=q.query_map(params![at,include_inflight,ACCOUNT],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,
        r.get(3)?,r.get(4)?,r.get(5)?))).map_err(sql)?;
    let mut eligible=Vec::new();
    for row in rows {
        let row:(i64,String,String,String,String,String)=row.map_err(sql)?;
        if crate::x_dispatch::live_article_gate(c,ACCOUNT,row.0)?.is_none() {
            eligible.push(row);
        }
    }
    Ok(eligible)
}

// 短帖先回收已经发出的本次回执；失联超过原短帖的 60 秒对账起点后，
// 别让一张待核单长期冻结长文。这只是等待已开始的读取，不触发新请求。
pub(crate) fn short_readback_in_progress(c:&Connection,now:chrono::DateTime<chrono::Utc>)->ApiResult<bool> {
    let since=(now-chrono::Duration::seconds(READBACK_HEAD_START_SECONDS)).to_rfc3339();
    c.query_row("SELECT EXISTS(SELECT 1 FROM browser_extension_jobs
        WHERE purpose='publish' AND state='unknown' AND receipt IS NULL
        AND julianday(intent_at)>julianday(?1) AND julianday(intent_at)<=julianday(?2))",
        params![since,now.to_rfc3339()],|r|r.get(0)).map_err(sql)
}

pub(crate) fn article_precedes_short(c:&Connection,now:chrono::DateTime<chrono::Utc>)->ApiResult<bool> {
    let at=now.to_rfc3339();
    let since=(now-chrono::Duration::seconds(READBACK_HEAD_START_SECONDS)).to_rfc3339();
    if c.query_row("SELECT EXISTS(SELECT 1 FROM x_local_dispatch d
        JOIN article_workbench_receipts b USING(task) JOIN article_transport_runs r
          ON r.task=d.task AND r.operation=b.operation AND r.action='submit_due'
        WHERE d.carrier='article_workbench' AND d.account=?3 AND d.state='intent' AND b.public IS NULL
        AND r.finished_at IS NULL AND julianday(d.intent)>julianday(?1) AND julianday(d.intent)<=julianday(?2))",
        params![since,at,ACCOUNT],|r|r.get::<_,bool>(0)).map_err(sql)? {
        return Ok(true);
    }
    if !crate::task_admin::dispatch_enabled(c,"x_article")? ||
        crate::browser_work::held_for(c,ACCOUNT,LANE)?.is_some() {
        return Ok(false);
    }
    let online:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM article_transport_driver
        WHERE id=1 AND julianday(last_seen_at) BETWEEN julianday(?1,'-90 seconds') AND julianday(?1))",
        [&at],|r|r.get(0)).map_err(sql)?;
    Ok(online && due_submissions(c,&at,true)?.iter().any(|(_,_,_,_,expected,object)|
        !object.is_empty() && serde_json::from_str::<Value>(expected).is_ok_and(|v|!v.is_null())))
}

// 推导下一个可派发动作。返回 (task, day, action, packet, public_url)。
// 优先级:submit_due（时钟已放行到点,过期不候）在前,其余按账本先后。
fn derive(tx:&Connection,at:&str)->ApiResult<Option<Value>>{
    // 长文开关或账号停点在：整条通道静默,不派任何动作。
    if !crate::task_admin::dispatch_enabled(tx,"x_article")?{
        return Ok(None);
    }
    if crate::browser_work::held_for(tx,ACCOUNT,LANE)?.is_some(){
        return Ok(None);
    }
    let mut candidates=Vec::new();
    for job in crate::browser_work::article_workbench::creation_transport_jobs(tx)?{
        candidates.push((2,job));
    }
    // —— 链式动作:装版 → 私有预览 → 重开 ——
    for (task,operation,expected_raw,object) in load_receipts(tx).map_err(sql)?{
        let expected:Value=serde_json::from_str(&expected_raw).unwrap_or_default();
        if expected.is_null(){continue}
        // 读 article_workbench_receipts 的相位列
        let cols:(Option<String>,Option<String>,Option<String>,Option<String>,Option<String>)=tx.query_row(
            "SELECT layout,preview,reopened,intent_at,public FROM article_workbench_receipts WHERE task=?1",
            [task],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))
            .optional().map_err(sql)?.unwrap_or_default();
        if cols.4.is_some(){continue} // 原帖已核,链条终结
        if cols.3.is_some(){
            // 已有提交意图:链只剩公开回读
            if let Some(job)=public_job(tx,task,&operation,&object,&expected)?{
                candidates.push((3_i32,job));
            }
            continue;
        }
        if cols.0.is_none(){
            candidates.push((2,json!({"task":task,"action":"layout","operation":operation,
                "packet":layout_packet(&operation,&object,&expected)})));
            continue;
        }
        if cols.1.is_none(){
            candidates.push((2,json!({"task":task,"action":"private_preview","operation":operation,
                "packet":packet_from_parts(&operation,&object,&expected)})));
            continue;
        }
        if cols.2.is_none(){
            candidates.push((2,json!({"task":task,"action":"reopen_draft","operation":operation,
                "packet":packet_from_parts(&operation,&object,&expected)})));
            continue;
        }
        // 相位齐全但尚未排期/提交:等待人办 schedule,无浏览器动作。
    }
    // —— 到点提交:本机时钟已把单标为 ready_for_browser ——
    if !short_readback_in_progress(tx,chrono::Utc::now())? {
        for (task,day,due,operation,expected_raw,object) in due_submissions(tx,at,false)? {
            let expected:Value=serde_json::from_str(&expected_raw).unwrap_or_default();
            if expected.is_null(){continue}
            if object.is_empty(){continue}
            let mut packet=packet_from_parts(&operation,&object,&expected);
            // 最后时限用排期账的实际截止,扩展不得在此之后使用写动作。
            if let Ok(view)=crate::x_dispatch::dispatch_view(tx,&day,task,true){
                if !view.is_null(){
                    packet["expires_at"]=view["effective_deadline_at"].clone();
                }
            }
            candidates.push((1,json!({"task":task,"action":"submit_due","operation":operation,
                "packet":packet,"due_at":due})));
        }
    }
    if candidates.is_empty(){return Ok(None)}
    // 每个相位只派一次；停点回执即使未写到账户停点，也不再自动推进本操作。
    candidates.sort_by_key(|(prio,_)|*prio);
    for (_prio,mut job) in candidates{
        let action=job["action"].as_str().unwrap_or("");
        let operation=job["operation"].as_str().unwrap_or("");
        let already_attempted:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM article_transport_runs
            WHERE operation=?1 AND (action=?2 OR json_extract(result,'$.status')='access_stop'))",
            params![operation,action],|r|r.get(0)).map_err(sql)?;
        if already_attempted{continue}
        // 扩展办 command 需要原业务日与办理人;两者取自原单本身,
        // article_workbench::apply 内部仍会复核 actor 是否本单办理人。
        let task_id=job["task"].as_i64().unwrap_or(0);
        let meta:Option<(String,String)>=tx.query_row("SELECT day,assignee FROM role_work WHERE id=?1",
            [task_id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql)?;
        let Some((day,actor))=meta else{continue};
        job["day"]=day.into();
        job["actor"]=actor.into();
        return Ok(Some(job));
    }
    Ok(None)
}

fn valid_public_url(url:&str)->bool {
    url.strip_prefix("https://x.com/example_workbench_account/status/").is_some_and(|id|
        (15..=20).contains(&id.len()) && !id.starts_with('0') && id.bytes().all(|b|b.is_ascii_digit()))
}

fn requested_public_url(c:&Connection,task:i64,operation:&str)->ApiResult<Option<String>> {
    Ok(c.query_row("SELECT url FROM article_public_readback_requests WHERE task=?1 AND operation=?2",
        params![task,operation],|r|r.get(0)).optional().map_err(sql)?)
}

pub(crate) fn request_public_readback(c:&Connection,task:i64,operation:&str,actor:&str,url:&str)->ApiResult<bool> {
    if !valid_public_url(url) {
        return Err(no("请填写 @example_workbench_account 原帖的完整永久链接，去掉查询参数"));
    }
    if let Some(prior)=requested_public_url(c,task,operation)? {
        return if prior==url { Ok(false) } else {Err(no("原单已有对账链接，不能改为另一条"))};
    }
    let offered:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM article_transport_runs
        WHERE task=?1 AND operation=?2 AND action='observe_public')",params![task,operation],
        |r|r.get(0)).map_err(sql)?;
    if offered {
        return Err(no("原单已经派出一次原帖回读，请核本次回执"));
    }
    c.execute("INSERT INTO article_public_readback_requests(operation,task,url,requested_by,requested_at)
        VALUES(?1,?2,?3,?4,?5)",params![operation,task,url,actor,chrono::Utc::now().to_rfc3339()]).map_err(sql)?;
    Ok(true)
}

pub(crate) fn public_readback_url(c:&Connection,task:i64,operation:&str)->ApiResult<Option<String>>{
    if let Some(url)=requested_public_url(c,task,operation)? {
        return Ok(valid_public_url(&url).then_some(url));
    }
    let result:Option<String>=c.query_row(
        "SELECT result FROM article_transport_runs WHERE task=?1 AND operation=?2 AND action='submit_due'",
        params![task,operation],|r|r.get(0)).optional().map_err(sql)?.flatten();
    let candidate=result.and_then(|s|serde_json::from_str::<Value>(&s).ok())
        .and_then(|v|v["public_url_candidate"].as_str().map(str::to_owned));
    Ok(candidate.filter(|url|valid_public_url(url)))
}

fn public_job(tx:&Connection,task:i64,operation:&str,object:&str,expected:&Value)->ApiResult<Option<Value>>{
    let Some(url)=public_readback_url(tx,task,operation)? else{return Ok(None)};
    Ok(Some(json!({"task":task,"action":"observe_public","operation":operation,
        "packet":packet_from_parts(operation,object,expected),"public_url":url})))
}

pub(crate) async fn apply(State(app):State<Arc<App>>,h:HeaderMap,Json(v):Json<Value>)->ApiResult<Json<Value>>{
    // 本通道只面向已配对扩展:next/report/command 三个动作都是纯执行通道,
    // 浏览器以外的调用只会白白消耗写动作的一次派发,所以不接受工作台页面
    // 身份。授权步骤不在这条通道上,配对令牌买不来放行、排期或建稿计划。
    crate::extension_jobs::require_paired(&app,&h)?;
    // command 是原单后端的窄代理:apply 自己开自己的事务,外层绝不能再
    // 持一个 IMMEDIATE 事务,否则同库自锁。所以代理动作在事务外先办。
    if v["action"].as_str()==Some("command"){
        let day=v["day"].as_str().filter(|s|s.len()==10).unwrap_or("");
        crate::valid_day(day)?;
        let task_id=v["task"].as_i64().ok_or_else(||no("缺原单编号"))?;
        let actor=v["actor"].as_str().unwrap_or("").trim().to_string();
        if actor.is_empty(){return Err(no("缺办理人"))}
        let command=v["command"].clone();
        let step=command["step"].as_str().unwrap_or("");
        let action=v["run_action"].as_str().unwrap_or("");
        let phase=command["phase"].as_str().unwrap_or("");
        let known_action=matches!(action,"create_draft"|"reconcile_create"|"layout"|
            "private_preview"|"reopen_draft"|"submit_due"|"observe_public");
        let permitted=known_action && (step=="record_stop" || match (action,step,phase){
            ("create_draft","begin_create"|"bind_created",_)|("reconcile_create","bind_created",_)|
            ("layout"|"submit_due","inspect",_)|("submit_due","claim_scheduled",_)|
            ("observe_public","read_public",_)=>true,
            ("layout","readback","layout")|("private_preview","readback","private_preview")|
            ("reopen_draft","readback","reopened")=>true,
            _=>false,
        });
        if !permitted{
            return Err(invalid(StatusCode::FORBIDDEN,
                "本次派发不允许此执行步骤；授权步骤须在工作台由原角色办理"));
        }
        let operation=command["operation"].as_str().filter(|s|!s.is_empty())
            .ok_or_else(||no("缺本次派发操作号"))?;
        let typed:crate::browser_work::article_workbench::Command=serde_json::from_value(command.clone())
            .map_err(|_|no("执行步骤格式不符"))?;
        return crate::browser_work::article_workbench::apply_transport(&app,day,task_id,&actor,typed,Some((operation,action))).map(Json);
    }
    let mut c=crate::connection(&app.db)?;
    let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(sql)?;
    let at=chrono::Utc::now().to_rfc3339();
    let action=v["action"].as_str().unwrap_or("");
    let response=match action{
        "next"=>{
            let version=v["version"].as_str().filter(|s|!s.is_empty()&&s.len()<=24&&
                s.bytes().all(|b|b.is_ascii_digit()||b==b'.'));
            let Some(version)=version.filter(|_|v["engine"]=="chrome" && v["capability"]==CAPABILITY)else{
                return Err(invalid(StatusCode::CONFLICT,"请使用支持长文通道的 Chrome 工作台扩展"));
            };
            tx.execute("INSERT INTO article_transport_driver VALUES(1,?1,?2) ON CONFLICT(id)
                DO UPDATE SET version=excluded.version,last_seen_at=excluded.last_seen_at",
                params![version,at]).map_err(sql)?;
            let hold=crate::browser_work::held_for(&tx,ACCOUNT,LANE)?;
            let enabled=crate::task_admin::dispatch_enabled(&tx,"x_article")?;
            match derive(&tx,&at)?{
                Some(job)=>{
                    let operation=job["operation"].as_str().unwrap_or("").to_string();
                    let act=job["action"].as_str().unwrap_or("").to_string();
                    let task_id=job["task"].as_i64().unwrap_or(0);
                     tx.execute("INSERT INTO article_transport_runs(operation,action,task,offered_at) VALUES(?1,?2,?3,?4)",
                        params![operation,act,task_id,at]).map_err(sql)?;
                    json!({"job":job,"channel_enabled":enabled})
                },
                None=>json!({"job":null,"channel_enabled":enabled,
                    "lane_hold":hold.map(|h|h["reason"].clone()).unwrap_or(Value::Null)}),
            }
        },
        "report"=>{
            // 客户端回执是原单证据；候选链接只供原帖回读，不代表发布已核实。
            let operation=v["operation"].as_str().unwrap_or("");
            let act=v["run_action"].as_str().unwrap_or("");
            if operation.is_empty()||act.is_empty(){return Err(no("回执缺原操作或动作"))}
            let run:Option<(i64,Option<String>)>=tx.query_row(
                "SELECT task,result FROM article_transport_runs WHERE operation=?1 AND action=?2 AND task IS NOT NULL",
                params![operation,act],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql)?;
            let Some((task_id,prior))=run else{return Err(no("该动作未曾派发,回执拒收"))};
            let reported_task=v["task"].as_i64();
            if reported_task!=Some(task_id){return Err(no("回执的原单编号与派发不符"))}
            if prior.is_some(){
                // 同一派发的重复回执:只允许完全相同的结果原样再来一次
                // (网络重试),不许用新结果覆盖已记账的第一次。
                let incoming=serde_json::to_string(&v["result"]).map_err(anyhow::Error::from)?;
                if prior.as_deref()==Some(incoming.as_str()){return Ok(Json(json!({"ok":true})))}
                return Err(no("该派发已有回执,保留第一次记录"))
            }
            let result=serde_json::to_string(&v["result"]).map_err(anyhow::Error::from)?;
            tx.execute("UPDATE article_transport_runs SET finished_at=?3,result=?4
                WHERE operation=?1 AND action=?2",params![operation,act,at,result]).map_err(sql)?;
            crate::browser_work::event(&tx,task_id,"article-transport-report",
                &json!({"operation":operation,"run_action":act,"result":v["result"],"at":at}).to_string())?;
            json!({"ok":true})
        },
        _=>return Err(no("未知动作")),
    };
    tx.commit().map_err(sql)?;
    Ok(Json(response))
}

pub(crate) fn require_offer(c:&Connection,day:&str,task:i64,actor:&str,operation:&str,action:&str)->ApiResult<()> {
    let offered:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM article_transport_runs run
        JOIN role_work w ON w.id=run.task
        WHERE run.task=?1 AND run.operation=?2 AND run.action=?3 AND run.finished_at IS NULL
        AND w.day=?4 AND w.assignee=?5)",
        params![task,operation,action,day,actor],|r|r.get(0)).map_err(sql)?;
    if !offered{return Err(invalid(StatusCode::FORBIDDEN,"本原单没有这项仍在办理的派发"));}
    Ok(())
}

#[derive(serde::Deserialize)]
pub(crate) struct MediaScope {
    task:i64,
    operation:String,
}

// 只能读取本次已派装版包里的原图。
pub(crate) async fn media(State(app):State<Arc<App>>,Path((day,fact,id)):Path<(String,String,String)>,
    Query(scope):Query<MediaScope>,h:HeaderMap)->ApiResult<Response>{
    crate::extension_jobs::require_paired(&app,&h)?;
    crate::valid_day(&day)?;
    if fact.len()>200||id.len()!=64||!id.bytes().all(|b|b.is_ascii_hexdigit()){
        return Err(invalid(StatusCode::BAD_REQUEST,"材料地址不符"))
    }
    let c=crate::connection(&app.db)?;
    let expected:Option<String>=c.query_row("SELECT r.expected FROM article_transport_runs run
        JOIN article_workbench_receipts r ON r.task=run.task AND r.operation=run.operation
        JOIN role_work w ON w.id=run.task WHERE run.task=?1 AND run.operation=?2
        AND run.action='layout' AND run.finished_at IS NULL AND r.layout IS NULL AND r.intent_at IS NULL
        AND w.day=?3 AND w.fact=?4 AND json_extract(r.expected,'$.revision')=(SELECT max(v.rev)
            FROM draft_versions v WHERE v.day=w.day AND v.fact=w.fact AND v.channel='x_article')",
        params![scope.task,scope.operation,day,fact],|r|r.get(0)).optional().map_err(sql)?;
    let href=format!("/api/days/{day}/media/{fact}/{id}");
    let included=expected.and_then(|raw|serde_json::from_str::<Value>(&raw).ok()).is_some_and(|v|{
        let material=&v["material"];
        material["cover"]["href"]==href || material["images"].as_array()
            .is_some_and(|images|images.iter().any(|image|image["href"]==href))
    });
    if !included {return Err(invalid(StatusCode::FORBIDDEN,"图片不属于本次已派发的装版包"));}
    let row=c.query_row("SELECT mime,bytes FROM local_media WHERE day=?1 AND fact=?2 AND id=?3",
            params![day,fact,id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Vec<u8>>(1)?)))
        .optional().map_err(anyhow::Error::from)?
        .ok_or_else(||invalid(StatusCode::NOT_FOUND,"未找到本选题的图片"))?;
    Ok(([(header::CONTENT_TYPE,row.0.as_str()),
        (header::X_CONTENT_TYPE_OPTIONS,"nosniff"),
        (header::CACHE_CONTROL,"no-store")],row.1).into_response())
}
