use crate::{article_delivery,browser_work,browser_routing,connection,invalid,same_host,ApiError,ApiResult,App};
use axum::{extract::State,http::{header,HeaderMap,StatusCode},response::Html,Json};
use axum::extract::Query;
use chrono::{DateTime,Utc};
use rusqlite::{params,Connection,OptionalExtension,TransactionBehavior};
use serde_json::{json,Value};
use std::sync::Arc;

const ACCOUNT:&str="@example_workbench_account";
const ACCOUNT_PROTOCOL:&str="account-home-v6";
fn no(m:&str)->ApiError { invalid(StatusCode::CONFLICT,m) }
fn db(e:rusqlite::Error)->ApiError { anyhow::Error::from(e).into() }

// ===== 短帖审定图形状与有序多图能力 =====
// 冻结包的媒体形状决定哪一类扩展可以领这张单：
//   PureText —— 无图(v1 形状,media 为 null)
//   SingleV1 —— 单图 v1 形状(media 对象含 id/mime/href),纯文与单图
//               的已有路径逐字不变,现役扩展行为零扰动。
//   OrderedV2 —— 有序多图 v2 形状(schema:x_short_media_v2 + images[],
//               无 media 键)。只有声明了 ordered_media 能力的扩展可领。
// 分流规则：1 张及以下永远冻结 v1,2–4 张冻结 v2。旧扩展永远看不见
// v2 形状,这是「不能误激活」的结构性保证。
#[derive(PartialEq,Clone,Copy)]
enum MediaShape{PureText,SingleV1,OrderedV2}

fn media_shape(p:&Value)->MediaShape{
    if p["schema"].as_str()==Some(crate::article_delivery::SHORT_MEDIA_SCHEMA)
        && p["images"].is_array(){return MediaShape::OrderedV2}
    if p["media"]["id"].is_string(){MediaShape::SingleV1}else{MediaShape::PureText}
}

// 取包并冻结:1 张及以下走 v1(剥除内联字节、补 href,与原 compact 一致),
// 2–4 张走 v2(v2 自带 href 无内联字节,无需加工)。指纹与正文两处同源。
fn frozen_short_package(tx:&Connection,day:&str,task:i64,actor:&str)->ApiResult<Value>{
    let v1=article_delivery::short_package(tx,day,task,actor);
    if let Ok(p)=&v1{
        return Ok(compact(p.clone(),day));
    }
    // v1 对 2–4 张明确拒绝;只有这条拒绝才落到 v2,其他错误原样上抛。
    let v2=article_delivery::short_package_v2(tx,day,task,actor)?;
    if v2["images"].as_array().map(|a|a.len()<=1)==Some(true){
        // 单图/纯文必须保持 v1 形状:v1 拒绝的其他原因不能被 v2 吞掉。
        return v1.map(|p|compact(p,day));
    }
    Ok(v2)
}

// 指纹复核的读取侧:与冻结形状无关,多图稿不能被 v1 的硬拒误中和。
fn current_short_fingerprint(tx:&Connection,day:&str,task:i64,actor:&str)->Option<Value>{
    article_delivery::short_package_v2(tx,day,task,actor).ok()
        .map(|p|p["fingerprint"].clone())
        .or_else(||article_delivery::short_package(tx,day,task,actor).ok()
            .map(|p|p["fingerprint"].clone()))
}

fn ordered_positions(p:&Value)->Vec<Value>{
    p["images"].as_array().cloned().unwrap_or_default()
}

// 上传文件与审定顺序一致仍只是装版。提交与回读都必须使用同一份
// 可逐位对照的稳定媒体 ID，未升级的 blob 证据不能消费提交机会。
fn ordered_intent_ids<'a>(positions:&[Value],proof:&'a Value)->Option<Vec<&'a str>> {
    if !(2..=4).contains(&positions.len()) || proof["kind"]!="ordered_original_upload"
        || proof["empty_before_upload"]!=true || proof["upload_count"]!=1 || proof["upload_error"]!=false {
        return None;
    }
    let files=proof["bound_files"].as_array()?;
    let tiles=proof["tiles"].as_array()?;
    if files.len()!=positions.len() || tiles.len()!=positions.len() { return None; }
    let mut ids=Vec::with_capacity(positions.len());
    for (i,((position,file),tile)) in positions.iter().zip(files).zip(tiles).enumerate() {
        let order=Some((i+1) as u64);
        let expected=position["id"].as_str()?;
        let medium=tile["media_id"].as_str()?;
        if file["position"].as_u64()!=order || file["sha256"]!=expected || tile["position"].as_u64()!=order
            || tile["proof"]!="continuity_media_id" || tile["chain"]!="positional_node_continuity"
            || tile["loaded"]!=true || !(4..=64).contains(&medium.len())
            || !medium.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'-' || b==b'_')
            || ids.contains(&medium) {
            return None;
        }
        ids.push(medium);
    }
    Some(ids)
}

pub(crate) fn schema(c:&Connection)->anyhow::Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS browser_extension_jobs(
      id INTEGER PRIMARY KEY,day TEXT NOT NULL,task INTEGER NOT NULL,actor TEXT NOT NULL,rev INTEGER NOT NULL,
      purpose TEXT NOT NULL,engine TEXT NOT NULL,package TEXT NOT NULL,state TEXT NOT NULL,
      granted_at TEXT NOT NULL,deadline TEXT NOT NULL,claimed_at TEXT,intent_at TEXT,lease TEXT,receipt TEXT,
      UNIQUE(day,task,rev,purpose));
      CREATE TABLE IF NOT EXISTS browser_extension_regrants(
        id INTEGER PRIMARY KEY,job INTEGER NOT NULL REFERENCES browser_extension_jobs(id),
        actor TEXT NOT NULL,granted_at TEXT NOT NULL,prior_deadline TEXT NOT NULL,deadline TEXT NOT NULL,
        prior_state TEXT NOT NULL,prior_receipt TEXT);
      CREATE TABLE IF NOT EXISTS browser_extension_identity_resumptions(
        job INTEGER PRIMARY KEY REFERENCES browser_extension_jobs(id),actor TEXT NOT NULL,at TEXT NOT NULL,
        prior_deadline TEXT NOT NULL,prior_claimed_at TEXT NOT NULL,prior_receipt TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS browser_extension_composer_resumptions(
        job INTEGER PRIMARY KEY REFERENCES browser_extension_jobs(id),actor TEXT NOT NULL,at TEXT NOT NULL,
        prior_deadline TEXT NOT NULL,prior_claimed_at TEXT NOT NULL,prior_receipt TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS browser_extension_input_resumptions(
        job INTEGER PRIMARY KEY REFERENCES browser_extension_jobs(id),actor TEXT NOT NULL,at TEXT NOT NULL,
        prior_deadline TEXT NOT NULL,prior_claimed_at TEXT NOT NULL,prior_receipt TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS browser_extension_preparation_events(
        id INTEGER PRIMARY KEY,job INTEGER NOT NULL REFERENCES browser_extension_jobs(id),kind TEXT NOT NULL,
        claimed_at TEXT NOT NULL,at TEXT NOT NULL,body TEXT NOT NULL);
      CREATE INDEX IF NOT EXISTS browser_extension_preparation_lookup
        ON browser_extension_preparation_events(job,claimed_at,kind);
      CREATE TABLE IF NOT EXISTS browser_extension_reconcile_retries(
        job INTEGER PRIMARY KEY REFERENCES browser_extension_jobs(id),
        scheduled_at TEXT NOT NULL,retry_at TEXT NOT NULL,fired_at TEXT,receipt TEXT NOT NULL);")?;
    // 本机配对:工作台页面(同源,受 same_host 保护)经桥发放一次令牌,
    // 扩展服务工作者持久持有,之后自动接单的直发调用凭令牌通过。
    // 任意网页跨域写入没有令牌,照旧被 same_host 拒绝。
    c.execute_batch("CREATE TABLE IF NOT EXISTS browser_extension_pairing(
        id INTEGER PRIMARY KEY CHECK(id=1),token TEXT NOT NULL,paired_at TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS browser_extension_pairing_events(
        id INTEGER PRIMARY KEY,at TEXT NOT NULL,agent TEXT NOT NULL,note TEXT NOT NULL);")?;
    // due_at marks when a granted job becomes executable. SQLite predates
    // ALTER TABLE ADD COLUMN IF NOT EXISTS, so check pragma first. Jobs granted
    // before this column existed were immediate; their grant time is the due time.
    let columns=c.prepare("PRAGMA table_info(browser_extension_jobs)")?
        .query_map([],|r|r.get::<_,String>(1))?.collect::<Result<Vec<_>,_>>()?;
    let has_due=columns.iter().any(|n|n=="due_at");
    if !has_due{
        c.execute("ALTER TABLE browser_extension_jobs ADD COLUMN due_at TEXT",[])?;
        c.execute("UPDATE browser_extension_jobs SET due_at=granted_at WHERE due_at IS NULL",[])?;
    }
    // 启动兜底:服务停机期间过窗且从未有提交意图的单,授权退回 authorized、
    // 单本身落到终态。这类单从未投出,退回不影响在平台上的任何事实;
    // 有 intent 的单不在这里碰,只能走对账。
    let now=Utc::now().to_rfc3339();
    settle_expired(c,&now)?;
    // 历史行一次性修复:finish 授权退回上线前落下的无意图终态单
    // (not_submitted/access_stop),稿件同样从未投出——释放仍卡在
    // extension_dispatch 的授权,否则这些稿永远无法重排。幂等:
    // 授权已经不在 extension_dispatch 的行不受影响,之后的新终态由
    // finish 自己退回,不会再走进这里。
    {
        let mut backfill=c.prepare("SELECT package,day FROM browser_extension_jobs
            WHERE intent_at IS NULL AND purpose='publish'
            AND state IN ('not_submitted','access_stop')")?;
        let rows=backfill.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
            .collect::<Result<Vec<_>,_>>()?;
        for (package,day) in &rows{
            if let Ok(p)=serde_json::from_str::<Value>(package){
                let fact=p["fact"].as_str().unwrap_or("");
                let revision=p["revision"].as_i64().unwrap_or(0);
                // 同版授权只有一条。若另一张单(重排后的新单)已在办理或已有
                // 提交意图,extension_dispatch 属于那张单的消费,这里绝不能放。
                let consumed_elsewhere:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM browser_extension_jobs
                    WHERE day=?1 AND json_extract(package,'$.fact')=?2 AND json_extract(package,'$.revision')=?3
                    AND (intent_at IS NOT NULL OR state IN ('queued','preparing','unknown')))",
                    params![day,fact,revision],|r|r.get(0))?;
                if consumed_elsewhere{continue;}
                c.execute("UPDATE short_schedule_authorizations SET state='authorized'
                    WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND state='extension_dispatch' AND platform_evidence IS NULL",
                    params![day,fact,revision,p["fingerprint"].as_str().unwrap_or("")])?;
            }
        }
    }
    Ok(())
}
fn pairing_token(c:&Connection)->ApiResult<Option<String>>{
    c.query_row("SELECT token FROM browser_extension_pairing WHERE id=1",[],|r|r.get(0)).optional().map_err(db)
}
fn host_header_ok(app:&App,h:&HeaderMap)->bool{
    let authority = format!("127.0.0.1:{}", app.port);
    h.get(header::HOST).and_then(|v| v.to_str().ok()) == Some(authority.as_str())
}
// 本机 Host 校验不可豁免。在此之上:同源页面通行;配对扩展凭令牌也通行,
// 但令牌身份能办什么由调用方按动作另行收紧——配对只买来"扩展可以执行",
// 买不来放行、授权或维护。任意网页跨域调用拿不到令牌,行为不变。
pub(crate) fn host_or_paired(app:&App,h:&HeaderMap)->ApiResult<()>{
    if !host_header_ok(app,h){
        return Err(invalid(StatusCode::FORBIDDEN,"仅允许从本机地址访问"));
    }
    if same_host(app,h).is_ok(){return Ok(());}
    require_paired(app,h)
}
pub(crate) fn require_paired(app:&App,h:&HeaderMap)->ApiResult<()>{
    if !host_header_ok(app,h){
        return Err(invalid(StatusCode::FORBIDDEN,"仅允许从本机地址访问"));
    }
    let c=connection(&app.db)?;
    let offered=h.get("x-ym-extension-pairing").and_then(|v|v.to_str().ok());
    if let (Some(offered),Some(token))=(offered,pairing_token(&c)?){
        if !offered.is_empty()&&offered==token{return Ok(());}
    }
    Err(invalid(StatusCode::FORBIDDEN,"请使用已配对的工作台扩展"))
}
// 队列总览分两段:在途单(已入队未终态,含待核)永远全量返回,不受任何窗口
// 限制——50 篇同时排队也必须每一篇可见可办;终态单按编号倒序分页,
// 翻页游标是上一页最末编号,页大小固定 50。这样办理和待核不受最近若干条
// 窗口限制,终态历史可以完整翻看。
const TERMINAL_PAGE: i64 = 50;
fn summary(c:&Connection,terminal_after:Option<i64>)->ApiResult<Value>{
    let select="SELECT id,day,task,purpose,engine,due_at,
        CASE WHEN state IN ('queued','preparing') AND intent_at IS NULL AND julianday(deadline)<=julianday('now')
          THEN 'not_submitted' ELSE state END,
        granted_at,deadline,claimed_at,intent_at,
        CASE WHEN state IN ('queued','preparing') AND intent_at IS NULL AND julianday(deadline)<=julianday('now')
          THEN json_object('reason','expired_without_submit_intent') ELSE receipt END
        ,actor,
        (SELECT body FROM browser_extension_preparation_events WHERE job=browser_extension_jobs.id AND kind='diagnostic'
            AND claimed_at=browser_extension_jobs.claimed_at ORDER BY id DESC LIMIT 1),
        (SELECT body FROM browser_extension_preparation_events WHERE job=browser_extension_jobs.id AND kind='resume' ORDER BY id DESC LIMIT 1),
        (SELECT retry_at FROM browser_extension_reconcile_retries WHERE job=browser_extension_jobs.id),
        (SELECT fired_at FROM browser_extension_reconcile_retries WHERE job=browser_extension_jobs.id),
        package
        FROM browser_extension_jobs";
    let read=|where_clause:&str,order:&str,params:&[&dyn rusqlite::ToSql]|->ApiResult<Vec<Value>>{
        let mut q=c.prepare(&format!("{select} {where_clause} {order}")).map_err(db)?;
        let rows=q.query_map(params,|r|{
            // 逐行投影冻结包的 fact 与包级 revision:老稿已排、新稿改版后,
            // 行显示的是入队时冻结的那一版,UI 不能拿当前稿的版次来猜。
            // 包内 body/media 是只读稿件内容的原始材料,一并发给页面;
            // media.data 在入队时已被剥除,没有 base64 负荷。
            let package=serde_json::from_str::<Value>(&r.get::<_,String>(17)?).unwrap_or_default();
            Ok(json!({"id":r.get::<_,i64>(0)?,"day":r.get::<_,String>(1)?,"task":r.get::<_,i64>(2)?,
            "purpose":r.get::<_,String>(3)?,"engine":r.get::<_,String>(4)?,"due_at":r.get::<_,Option<String>>(5)?,
            "state":r.get::<_,String>(6)?,"granted_at":r.get::<_,String>(7)?,
            "deadline":r.get::<_,String>(8)?,"claimed_at":r.get::<_,Option<String>>(9)?,"intent_at":r.get::<_,Option<String>>(10)?,
            "receipt":r.get::<_,Option<String>>(11)?.and_then(|s|serde_json::from_str::<Value>(&s).ok()),
            "actor":r.get::<_,String>(12)?,
            "diagnostic":r.get::<_,Option<String>>(13)?.and_then(|s|serde_json::from_str::<Value>(&s).ok()),
            "last_preparation_resume":r.get::<_,Option<String>>(14)?.and_then(|s|serde_json::from_str::<Value>(&s).ok()),
            "retry_at":r.get::<_,Option<String>>(15)?,"retry_fired_at":r.get::<_,Option<String>>(16)?,
            "fact":package["fact"].clone(),"revision":package["revision"].clone(),"package":package}))
        }).map_err(db)?;
        Ok(rows.collect::<Result<Vec<_>,_>>().map_err(db)?)
    };
    // 在途:未到终态的全部单(queued/preparing/unknown 及过期未领取),
    // 按到点升序,最早该办的排在最前。
    let active=read("WHERE state IN ('queued','preparing','unknown')","ORDER BY COALESCE(due_at,granted_at),id", &[])?;
    // 终态:一页 50 条,游标翻页。
    let terminal_where=if terminal_after.is_some(){
        "WHERE state NOT IN ('queued','preparing','unknown') AND id<?1"
    }else{
        "WHERE state NOT IN ('queued','preparing','unknown')"
    };
    let terminal_sql=format!("ORDER BY id DESC LIMIT {}",TERMINAL_PAGE+1);
    let terminal_rows=match terminal_after{
        Some(after)=>read(terminal_where,&terminal_sql,&[&after])?,
        None=>read(terminal_where,&terminal_sql,&[])?,
    };
    // jobs 只含在途单(自动领单只吃这一段),terminal 是独立的终态分页,
    // 翻页时不会把在途单重复追加进列表。
    let mut terminal=terminal_rows;
    let next_after=(terminal.len() as i64>TERMINAL_PAGE).then(||
        terminal[TERMINAL_PAGE as usize-1]["id"].as_i64().unwrap_or(0)).filter(|id|*id>0);
    terminal.truncate(TERMINAL_PAGE as usize);
    Ok(json!({"jobs":active,"terminal":terminal,"terminal_next_after":next_after,
        "extension_protocol":ACCOUNT_PROTOCOL,"grantable":grantable(c)?,
        "channel_enabled":crate::task_admin::dispatch_enabled(c,"x").unwrap_or(false)}))
}
pub(crate) async fn list(State(app):State<Arc<App>>,h:HeaderMap,Query(q):Query<std::collections::HashMap<String,String>>)->ApiResult<Json<Value>>{
    host_or_paired(&app,&h)?; let c=connection(&app.db)?;
    let after=q.get("terminal_after").and_then(|s|s.parse::<i64>().ok());
    Ok(Json(summary(&c,after)?))
}
// 可放行的短帖：publish 单已由办理人领取，且能取出唯一一份已签收、已审定当前版本的稿图包。
fn grantable(c:&Connection)->ApiResult<Value>{
    // 在 SQL 层按 x 短帖包筛,不用先取前若干条再丢——50 篇全部合法时
    // 一篇也不能因为排序窗口被漏掉。
    let mut q=c.prepare("SELECT DISTINCT w.day,w.id,w.assignee,w.title FROM role_work w
        JOIN role_work_packages p ON p.day=w.day AND p.fact=w.fact AND p.channel='x' AND p.received_by=w.assignee
        WHERE w.kind='publish' AND w.state='claimed'
        ORDER BY w.day DESC,w.id DESC").map_err(db)?;
    let rows=q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).map_err(db)?
        .collect::<Result<Vec<_>,_>>().map_err(db)?;
    let mut out=vec![];
    for (day,id,assignee,title) in rows{
        // 形状感知:v1 对 2–4 张拒绝不代表不可放行——多图稿与单图稿走同一
        // 业务入口;能否被某个客户端领取是能力门的事,不是可放行性的事。
        let probe=article_delivery::short_package_v2(c,&day,id,&assignee).ok()
            .or_else(||article_delivery::short_package(c,&day,id,&assignee).ok());
        if let Some(p)=probe{
            let existing:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM browser_extension_jobs WHERE day=?1 AND task=?2
                AND rev=?3 AND purpose='publish')",params![day,id,p["revision"].as_i64()],|r|r.get(0)).map_err(db)?;
            let gate:Option<Value>=c.query_row("SELECT target_at,state,authorized_at FROM short_schedule_authorizations
                WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4",
                params![day,p["fact"].as_str().unwrap_or(""),p["revision"].as_i64(),p["fingerprint"].as_str().unwrap_or("")],
                |r|Ok(json!({"target_at":r.get::<_,String>(0)?,"state":r.get::<_,String>(1)?,
                    "authorized_at":r.get::<_,String>(2)?}))).optional().map_err(db)?;
            // 已放行未入队且目标时间已过：如实显示，绝不自动补发。
            let elapsed_unqueued=gate.as_ref().is_some_and(|g|g["state"]=="authorized"&&!existing
                && time(&g["target_at"].as_str().unwrap_or("")).map_or(false,|t|t<=chrono::Utc::now()));
            let image_count=if media_shape(&p)==MediaShape::OrderedV2{
                ordered_positions(&p).len()
            }else if p["media"]["id"].is_string(){1}else{0};
            out.push(json!({"day":day,"task":id,"actor":assignee,"title":title,"revision":p["revision"],
                "body":p["body"],"has_media":image_count>0,"image_count":image_count,"already_granted":existing,
                "schedule_authorization":gate,"target_elapsed_unqueued":elapsed_unqueued}));
        }
    }
    Ok(json!(out))
}
fn field<'a>(v:&'a Value,k:&str)->ApiResult<&'a str>{v[k].as_str().filter(|s|!s.is_empty()).ok_or_else(||no(k))}
fn time(s:&str)->ApiResult<DateTime<Utc>>{DateTime::parse_from_rfc3339(s).map(|v|v.with_timezone(&Utc)).map_err(|_|no("时间格式错误"))}
fn status_url(s:&str)->bool{s.strip_prefix("https://x.com/example_workbench_account/status/").is_some_and(|id|(15..=22).contains(&id.len())&&id.bytes().all(|b|b.is_ascii_digit()))}
fn active_role(c:&Connection,day:&str,task:i64,actor:&str)->ApiResult<bool>{
    Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM role_work WHERE day=?1 AND id=?2 AND
        kind='publish' AND assignee=?3 AND state='claimed')",params![day,task,actor],|r|r.get(0)).map_err(db)?)
}
fn current_assignee(c:&Connection,day:&str,task:i64)->ApiResult<Option<String>>{
    c.query_row("SELECT assignee FROM role_work WHERE day=?1 AND id=?2 AND kind='publish' AND state='claimed'",
        params![day,task],|r|r.get(0)).optional().map_err(db)
}
pub(crate) async fn page(State(app):State<Arc<App>>,h:HeaderMap)->ApiResult<([(header::HeaderName,&'static str);2],Html<&'static str>)>{
    same_host(&app,&h)?;
    Ok(([(header::CACHE_CONTROL,"no-store"),(header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; script-src 'self'; frame-ancestors 'none'; base-uri 'none'")],
        Html(include_str!("../browser-extension/workbench.html"))))
}
pub(crate) async fn page_script(State(app):State<Arc<App>>,h:HeaderMap)->ApiResult<([(header::HeaderName,&'static str);2],&'static str)>{
    same_host(&app,&h)?;
    Ok(([(header::CACHE_CONTROL,"no-store"),(header::CONTENT_TYPE,"application/javascript; charset=utf-8")],
        include_str!("../browser-extension/workbench.js")))
}
fn compact(mut p:Value,day:&str)->Value{
    if let Some(m)=p["media"].as_object_mut(){m.remove("data");}
    if let Some(id)=p["media"]["id"].as_str(){p["media"]["href"]=json!(format!("/api/days/{day}/media/{}/{id}",p["fact"].as_str().unwrap_or("")));}
    p
}
fn browser_params(mode:&str)->Value{
    json!({"origin":"https://x.com","start_url":"https://x.com/home","compose_path":"/compose/post",
        "account":ACCOUNT,"mode":mode})
}
fn valid_extension_version(value:&str)->bool{
    if value.len()>23{return false;}
    let mut nonzero=false;
    for (index,part) in value.split('.').enumerate(){
        if index>=4||part.is_empty()||(!part.eq("0")&&part.starts_with('0'))||!part.bytes().all(|b|b.is_ascii_digit()){
            return false;
        }
        let Ok(number)=part.parse::<u16>() else{return false};
        nonzero|=number!=0;
    }
    nonzero
}

fn job_tab(c:&Connection,id:i64,claimed:&str)->ApiResult<Option<(i64,String)>>{
    c.query_row("SELECT json_extract(body,'$.tab_id'),json_extract(body,'$.version')
        FROM browser_extension_preparation_events WHERE job=?1 AND kind='tab' AND claimed_at=?2 ORDER BY id DESC LIMIT 1",
        params![id,claimed],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(db)
}
fn resume_target(c:&Connection,id:i64)->ApiResult<Value>{
    let target:Option<String>=c.query_row("SELECT body FROM browser_extension_preparation_events WHERE job=?1 AND kind='resume'
        ORDER BY id DESC LIMIT 1",[id],|r|r.get(0)).optional().map_err(db)?;
    Ok(target.and_then(|raw|serde_json::from_str::<Value>(&raw).ok()).unwrap_or_default()["reuse_tab"].clone())
}
// 同版同用途只允许一张单。已有行的归宿分三类:
// 1. 在途或已有提交意图——不允许重排,有意图只能对账;
// 2. 过窗未提交的终态——这是人工改期后的同单重排:更新同一行到点/截止/
//    包,回到 queued,原过窗回执原样保留在 receipt,谁都不能把它当新单;
// 3. 其他终态(confirmed/access_stop/prepared)——不重复办理。
// 任何未实际安排的分支都必须报错,绝不能在消费授权后静默吞掉。
// 原业务页的原子放行与 /browser-extension 的 grant 走同一个入队核心。
pub(crate) fn enqueue_publish(tx:&Connection,day:&str,task:i64,actor:&str,p:&Value,engine:&str,
    purpose:&str,due:DateTime<Utc>,until:DateTime<Utc>,at:&str)->ApiResult<Value>{
    let existing:Option<(i64,String,Option<String>)>=tx.query_row("SELECT id,state,intent_at FROM browser_extension_jobs
        WHERE day=?1 AND task=?2 AND rev=?3 AND purpose=?4",
        params![day,task,p["revision"].as_i64(),purpose],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(db)?;
    match existing{
        None=>{
            tx.execute("INSERT INTO browser_extension_jobs(day,task,actor,rev,purpose,engine,package,state,granted_at,deadline,due_at)
              VALUES(?1,?2,?3,?4,?5,?6,?7,'queued',?8,?9,?10)",
              params![day,task,actor,p["revision"].as_i64(),purpose,engine,p.to_string(),at,until.to_rfc3339(),due.to_rfc3339()]).map_err(db)?;
            Ok(json!({"job_id":tx.last_insert_rowid(),"rescheduled":false}))
        },
        Some((id,state,intent)) if state=="not_submitted" && (intent.is_none() ||
            // 人工销账保留原提交意图作为防重证据，但已核实平台未发出，允许同单重排。
            tx.query_row("SELECT EXISTS(SELECT 1 FROM browser_extension_preparation_events
                WHERE job=?1 AND kind='writeoff')",[id],|r|r.get::<_,bool>(0)).map_err(db)?) =>{
            // 同单重排先把旧窗口、旧状态和旧回执原样存入重排台账,
            // 再清当前尝试的 receipt 与准备状态——否则 settle_expired 只认
            // receipt IS NULL,重排后的单浏览器没开时永远不会过窗结算。
            let prior=tx.query_row("SELECT deadline,state,receipt FROM browser_extension_jobs WHERE id=?1",
                [id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).map_err(db)?;
            tx.execute("INSERT INTO browser_extension_regrants(job,actor,granted_at,prior_deadline,deadline,prior_state,prior_receipt)
                VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![id,actor,at,prior.0,until.to_rfc3339(),prior.1,prior.2]).map_err(db)?;
            tx.execute("UPDATE browser_extension_jobs SET state='queued',granted_at=?2,deadline=?3,due_at=?4,
                package=?5,engine=?6,actor=?7,claimed_at=NULL,lease=NULL,receipt=NULL,intent_at=NULL WHERE id=?1",
                params![id,at,until.to_rfc3339(),due.to_rfc3339(),p.to_string(),engine,actor]).map_err(db)?;
            tx.execute("INSERT INTO browser_extension_preparation_events(job,kind,claimed_at,at,body) VALUES(?1,'reschedule','',?2,?3)",
                params![id,at,json!({"actor":actor,"due_at":due.to_rfc3339(),"deadline":until.to_rfc3339()}).to_string()]).map_err(db)?;
            Ok(json!({"job_id":id,"rescheduled":true}))
        },
        Some((_,state,intent))=>{
            Err(no(if intent.is_some(){"本单已有提交意图,只能对账,不能重排"}
                else if state=="confirmed"{"本版已有原帖回执,不能重复办理"}
                else if matches!(state.as_str(),"queued"|"preparing"){"本单正在办理中,不能重复入队"}
                else{"本单已有停点或预填终态,请按原回执办理"}))
        },
    }
}
// 过窗结算:窗口已过且从未产生提交意图的单,稿件不可能已投出——单落到
// not_submitted 终态,消费掉的放行授权退回 authorized。有 intent 的单
// 不在这里碰,只能走对账。这是服务端业务时钟的结算,不依赖浏览器开着、
// 不依赖有人打开扩展页;claim 领取与启动兜底共用同一结算。
pub(crate) fn settle_expired(tx:&Connection,at:&str)->ApiResult<()>{
    let mut sweep=tx.prepare("SELECT id,package,day FROM browser_extension_jobs
        WHERE intent_at IS NULL AND receipt IS NULL AND purpose='publish'
        AND state IN ('queued','preparing') AND julianday(deadline)<=julianday(?1)").map_err(db)?;
    let expired=sweep.query_map([at],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).map_err(db)?
        .collect::<Result<Vec<_>,_>>().map_err(db)?;
    for (_,package,day) in &expired{
        if let Ok(p)=serde_json::from_str::<Value>(package){
            tx.execute("UPDATE short_schedule_authorizations SET state='authorized'
                WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND state='extension_dispatch' AND platform_evidence IS NULL",
                params![day,p["fact"].as_str().unwrap_or(""),
                    p["revision"].as_i64(),p["fingerprint"].as_str().unwrap_or("")]).map_err(db)?;
        }
    }
    tx.execute("UPDATE browser_extension_jobs SET state='not_submitted',receipt='{\"reason\":\"expired_before_claim\"}'
        WHERE state='queued' AND claimed_at IS NULL AND lease IS NULL AND intent_at IS NULL
        AND receipt IS NULL AND julianday(deadline)<=julianday(?1)",[at]).map_err(db)?;
    // 领取后过窗仍未产生提交意图的单同样终结:授权已在上方退回,
    // 单本身也必须落到终态,否则永远停在 preparing 且没有回执。
    tx.execute("UPDATE browser_extension_jobs SET state='not_submitted',receipt='{\"reason\":\"expired_after_claim\"}'
        WHERE state='preparing' AND intent_at IS NULL
        AND receipt IS NULL AND julianday(deadline)<=julianday(?1)",[at]).map_err(db)?;
    Ok(())
}
// operations-clock 周期结算入口:每秒一次,独立事务。返回本次终结的单数,
// 供日志观察;没有过窗单时是一个廉价的空查询。
pub(crate) fn tick(app:&App)->anyhow::Result<usize>{
    let mut c=connection(&app.db)?;
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let at=Utc::now().to_rfc3339();
    let before:usize=tx.query_row("SELECT COUNT(*) FROM browser_extension_jobs
        WHERE intent_at IS NULL AND receipt IS NULL AND state IN ('queued','preparing')
        AND julianday(deadline)<=julianday(?1)",[&at],|r|r.get(0))?;
    settle_expired(&tx,&at)?;
    tx.commit()?;
    Ok(before)
}
pub(crate) async fn apply(State(app):State<Arc<App>>,h:HeaderMap,Json(v):Json<Value>)->ApiResult<Json<Value>>{
    // 动作分两层:扩展只能执行——领取、交回回执、与回执直接相关的绑定和
    // 只读对账;放行(grant)、授权、维护一律只在工作台页面办理。配对令牌
    // 只在执行层身份不够时补缺,绝不为工作台层动作放行。
    const EXTENSION_ACTIONS:[&str;7]=["next","claim","reconcile","bind_tab","begin_rebind","intent","finish"];
    let action_field=v["action"].as_str().unwrap_or("");
    if EXTENSION_ACTIONS.contains(&action_field){
        host_or_paired(&app,&h)?;
    }else{
        same_host(&app,&h)?;
    }
    if !crate::daily_database(&app.db){return Err(invalid(StatusCode::FORBIDDEN,"正式短帖只能从原日常工作台办理"));}
    let mut c=connection(&app.db)?; let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db)?;
    let action=field(&v,"action")?; let now=Utc::now(); let at=now.to_rfc3339();
    let response=if action=="pair"{
        // 配对只发给本机同源页面,绝不接受令牌自举——令牌只为既有调用放行,
        // 不能用来获取或轮换令牌本身。每次配对轮换令牌并留审计记录。
        same_host(&app,&h).map_err(|_|invalid(StatusCode::FORBIDDEN,"配对只能在本机工作台页面办理"))?;
        let agent=v["agent"].as_str().unwrap_or("unknown");
        let agent=&agent[..agent.len().min(64)];
        let token:String=tx.query_row("SELECT lower(hex(randomblob(24)))",[],|r|r.get(0)).map_err(db)?;
        tx.execute("INSERT INTO browser_extension_pairing(id,token,paired_at) VALUES(1,?1,?2)
            ON CONFLICT(id) DO UPDATE SET token=excluded.token,paired_at=excluded.paired_at",
            params![token,at]).map_err(db)?;
        tx.execute("INSERT INTO browser_extension_pairing_events(at,agent,note) VALUES(?1,?2,'paired')",
            params![at,agent]).map_err(db)?;
        json!({"paired":true,"token":token})
    }else if action=="maintenance_status"{
        let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM browser_extension_jobs WHERE
            (state='preparing' AND julianday(deadline)>julianday('now'))
            OR (state='unknown' AND receipt IS NULL AND julianday(intent_at)>julianday('now','-2 minutes')))",
            [],|r|r.get(0)).map_err(db)?;
        json!({"may_reload":!active})
    }else if action=="readonly_package"{
        // 已入队原版的只读稿件内容入口:标题、正文、有序媒体、revision,
        // 全部来自入队时冻结的包——老稿已排、新稿改版后,读到的仍是排队
        // 的那一版,不是当前稿。没有任何操作或 lease。
        let id=v["id"].as_i64().ok_or_else(||no("缺编号"))?;
        let row=tx.query_row("SELECT day,task,rev,package FROM browser_extension_jobs WHERE id=?1",
            [id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?))).optional().map_err(db)?
            .ok_or_else(||no("没有这张办理单"))?;
        let (day,task,rev,package)=row;
        let p:Value=serde_json::from_str(&package).map_err(anyhow::Error::from)?;
        let title:String=tx.query_row("SELECT title FROM role_work WHERE day=?1 AND id=?2",
            params![day,task],|r|r.get(0)).unwrap_or_default();
        json!({"readonly":true,"id":id,"day":day,"task":task,"rev":rev,
            "title":title,"fact":p["fact"],"revision":p["revision"],"body":p["body"],
            "media":p["media"],"images":p["images"].clone(),"schema":p["schema"].clone(),
            "fingerprint":p["fingerprint"]})
    }else if action=="next"{
        // 服务端是唯一业务时钟:扩展心跳来问「现在给我哪一张」,由这里按
        // 到点/截止挑单,扩展本机不下载队列表、不排序、不挑稿、不挑重试。
        // 一次只给一张,其余单等下一次心跳。没有可办的就如实返回 null。
        // 短帖投递开关暂停时不派发任何单:排队单原样保留,既不投递也不销毁;
        // 暂停期间过窗的由业务时钟照常结算,重新开启不会补发过窗稿。
        if crate::task_admin::dispatch_enabled(&tx,"x")?{
            // 能力门:有序多图(v2)单只派给声明了 ordered_media 能力的扩展;
            // 它排第一也不能阻塞旧客户端领后面的纯文/单图单,所以按顺序
            // 逐张看形状,跳过当前客户端办不了的——跳过不是终态,单保持
            // queued 等能力足够的扩展或人工办理。
            let capable=v["ordered_media"].as_bool()==Some(true);
            let article_first=crate::article_transport::article_precedes_short(&tx,now)?;
            let mut q=tx.prepare("SELECT id,package FROM browser_extension_jobs
                WHERE state='queued' AND intent_at IS NULL AND claimed_at IS NULL AND lease IS NULL AND receipt IS NULL
                AND (due_at IS NULL OR julianday(due_at)<=julianday(?1)) AND julianday(deadline)>julianday(?1)
                AND (?2=0 OR purpose<>'publish')
                ORDER BY COALESCE(due_at,granted_at),id").map_err(db)?;
            let rows=q.query_map(params![at,article_first],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))
                .map_err(db)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?;
            let picked=rows.iter().find(|(_,package)|{
                let p:Value=serde_json::from_str(package).unwrap_or_default();
                capable||media_shape(&p)!=MediaShape::OrderedV2
            });
            match picked{
                Some((id,_))=>json!({"job":{"id":id}}),
                None if article_first=>json!({"job":null,"wait_reason":"article_dispatch_precedes"}),
                None=>json!({"job":null}),
            }
        }else{
            json!({"job":null,"channel_enabled":false})
        }
    }else if action=="grant"{
        let purpose=field(&v,"purpose")?;
        if purpose!="publish"&&purpose!="prepare_only"{return Err(no("业务稿用途须为发布或预填"))}
        let (day,task)=(field(&v,"day")?,v["task"].as_i64().ok_or_else(||no("缺任务"))?);
        crate::valid_day(day)?;
        let actor=current_assignee(&tx,day,task)?.ok_or_else(||no("原发布单尚无已领取的办理人"))?;
        if browser_work::held_for(&tx,ACCOUNT,"x-short")?.is_some(){return Err(no("短帖有访问停点"))}
        let p=frozen_short_package(&tx,day,task,&actor)?;
        // 进队时刻与执行窗分离：可提前多天登记,到点才领单执行。发布单的到点
        // 时刻只能来自本版放行授权的目标时间,不取办理人输入,也绝不默认 now——
        // 否则一张目标时间已过的放行(如旧 19:00 单)会被登记后立即投递。
        // 未来目标没有队列侧上限:排期本身经人工授权,原放行就是有效边界。
        let due=if purpose=="publish"{
            let target:String=tx.query_row("SELECT target_at FROM short_schedule_authorizations
                WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND state='authorized' AND platform_evidence IS NULL",
                params![day,p["fact"].as_str().unwrap_or(""),p["revision"].as_i64(),p["fingerprint"].as_str().unwrap_or("")],
                |r|r.get(0)).optional().map_err(db)?
                .ok_or_else(||no("本版没有有效放行;请先在工作台对本版授权排期"))?;
            let target_at=time(&target)?;
            if target_at<=now{
                return Err(no("本版放行的目标时间已过;请人工重新授权新的目标时间,不会自动补发"))
            }
            target_at
        }else{
            v["due_at"].as_str().and_then(|s|(!s.is_empty()).then(||time(s))).transpose()?.unwrap_or(now)
        };
        // 执行窗从到点开始计,默认 1 小时、上限 2 小时;这是领单后必须完成
        // 提交意图的短窗口,与可提前登记多久无关。
        let until=if let Some(raw)=v["deadline"].as_str().filter(|s|!s.is_empty()){
            time(raw)?
        }else{due+chrono::Duration::hours(1)};
        if until<=due || until>due+chrono::Duration::hours(2){return Err(no("执行窗须在到点后两小时内"))}
        if until<=now{return Err(no("本次执行窗已经过期"))}
        if v["confirmed"]!=true{return Err(no("本次办理需明确确认"))}
        if purpose=="publish"{
            // Publishing consumes the schedule authorization for this exact approved
            // revision, mirroring the retired local lane: one authorization, one dispatch.
            let consumed=tx.execute("UPDATE short_schedule_authorizations SET state='extension_dispatch'
                WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND state='authorized' AND platform_evidence IS NULL",
                params![day,p["fact"].as_str().unwrap_or(""),p["revision"].as_i64(),p["fingerprint"].as_str().unwrap_or("")]).map_err(db)?;
            if consumed!=1{return Err(no("本版没有有效放行；请先在工作台对本版授权排期"))}
            let elsewhere:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM manual_x_handoffs WHERE day=?1 AND fact=?2 AND channel='x'
                AND (planned_at IS NOT NULL OR post_id IS NOT NULL))
                OR EXISTS(SELECT 1 FROM x_local_dispatch WHERE day=?1 AND fact=?2 AND channel='x' AND (state='queued' OR intent IS NOT NULL))",
                params![day,p["fact"].as_str().unwrap_or("")],|r|r.get(0)).map_err(db)?;
            if elsewhere{return Err(no("本稿已在其他通道排期或有原帖；不能重复办理"))}
        }
        let engine=browser_routing::effective_desktop(&tx,"x-short")?.0;
        if engine!="chrome" && engine!="edge"{return Err(no("当前扩展仅接 Chrome / Edge；没有切换浏览器"))}
        enqueue_publish(&tx,day,task,&actor,&p,&engine,purpose,due,until,&at)?;
        summary(&tx,None)?
    }else if action=="claim"{
        let engine=field(&v,"engine")?;
        if v["protocol"]!=ACCOUNT_PROTOCOL{return Err(no("请先重新加载支持同标签账号核验的扩展"));}
        // 投递开关暂停时不发放任何单——不论自动还是人工点办。排队单原样
        // 保留,暂停结束后仍在窗内的可正常办理,过窗的由业务时钟结算,
        // 不会补发。
        if !crate::task_admin::dispatch_enabled(&tx,"x")?{return Err(no("短帖投递开关已暂停，未领取"))}
        // 窗口已过且从未产生提交意图的单:稿件不可能已投出,把消费掉的放行
        // 授权退回 authorized,否则这篇稿的授权会永远卡在 extension_dispatch
        // 而无法重新入队。授权退回只发生在确认没有任何提交意图的前提上;
        // 一旦有 intent 就只能走对账,绝不释放授权。
        settle_expired(&tx,&at)?;
        let id=v["id"].as_i64().ok_or_else(||no("请从工作台明确选择一张单"))?;
        let article_first=crate::article_transport::article_precedes_short(&tx,now)?;
        let row=tx.query_row("SELECT id,package,purpose,day,task,actor,deadline FROM browser_extension_jobs
            WHERE state='queued' AND engine=?1 AND id=?2 AND claimed_at IS NULL AND lease IS NULL AND intent_at IS NULL
            AND receipt IS NULL AND julianday(deadline)>julianday(?3)
            AND (due_at IS NULL OR julianday(due_at)<=julianday(?3))
            AND (?4=0 OR purpose<>'publish')",params![engine,id,at,article_first],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,
                r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,String>(5)?,r.get::<_,String>(6)?))).optional().map_err(db)?;
        if let Some((id,package,purpose,day,task,actor,deadline))=row{
            let p:Value=serde_json::from_str(&package).map_err(anyhow::Error::from)?;
            let hold=browser_work::held_for(&tx,ACCOUNT,"x-short")?;
            // 能力门在 claim 再守一次:即使 next 已经挑过,人工点办或
            // 并发窗口也可能让能力不足的旧客户端直接撞上有序多图单。
            // 有序多图在领取前被能力拦下时单原样保持 queued——它不是
            // 「不能办理」的终态,只是这个客户端办不了。
            let shape_blocked=media_shape(&p)==MediaShape::OrderedV2&&v["ordered_media"].as_bool()!=Some(true);
            if !shape_blocked&&(hold.is_some() || !active_role(&tx,&day,task,&actor)? || browser_routing::effective_desktop(&tx,"x-short")?.0!=engine || current_short_fingerprint(&tx,&day,task,&actor).as_ref()!=Some(&p["fingerprint"])){
                let state=if hold.is_some(){"access_stop"}else{"not_submitted"};
                tx.execute("UPDATE browser_extension_jobs SET state=?2,receipt=?3 WHERE id=?1",params![id,state,json!({"reason":"当前配置、审定版本或平台停点已变","hold":hold}).to_string()]).map_err(db)?;
                // 领取即中和的单从未投出且永不会有提交意图:授权退回,与
                // finish 无意图终态同一原则。
                if purpose=="publish"{
                    tx.execute("UPDATE short_schedule_authorizations SET state='authorized'
                        WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND state='extension_dispatch' AND platform_evidence IS NULL",
                        params![day,p["fact"].as_str().unwrap_or(""),p["revision"].as_i64(),p["fingerprint"].as_str().unwrap_or("")]).map_err(db)?;
                }
                json!({"job":null})
            }else if shape_blocked{
                json!({"job":null,"upgrade_required":"ordered_media"})
            }else{
                let lease:String=tx.query_row("SELECT lower(hex(randomblob(24)))",[],|r|r.get(0)).map_err(db)?;
                let reuse=resume_target(&tx,id)?;
                if !reuse.is_null()&&v["prepared_image_resume"]!=true{return Err(no("请用支持原标签接续的扩展版本"));}
                tx.execute("UPDATE browser_extension_jobs SET state='preparing',claimed_at=?2,lease=?3 WHERE id=?1",params![id,at,lease]).map_err(db)?;
                json!({"job":{"id":id,"lease":lease,"purpose":purpose,"browser":browser_params("compose"),"package":p,"reuse_tab":reuse,
                    "deadline":deadline}})
            }
        }else{json!({"job":null})}
    }else if action=="writeoff"{
        // 人工销账:只对结果未决(unknown)的已提交意图单开放。办理人在原账号
        // 平台侧核实未发出后,把单结转为未投出终态、退回授权供重排。
        // 防重不削弱:提交意图与冻结包原样保留,已发出的单永远走对账,
        // 销账只是「平台侧实证不存在」的结转,不是删除或重置。
        same_host(&app,&h).map_err(|_|invalid(StatusCode::FORBIDDEN,"销账只能在本机工作台页面办理"))?;
        let id=v["id"].as_i64().ok_or_else(||no("缺编号"))?;
        let actor=field(&v,"actor")?.trim().to_string();
        let confirmation=field(&v,"confirmation")?;
        if actor.is_empty(){return Err(no("请由原办理人本人销账"))}
        if confirmation!="已在平台核实未发出"{return Err(no("销账必须明确录入已在平台核实未发出"))}
        let note=v["note"].as_str().unwrap_or("").trim();
        if note.len()>200{return Err(no("核实说明过长"))}
        let (state,purpose,package,task,job_actor,intent,day):(String,String,String,i64,String,Option<String>,String)=tx.query_row(
            "SELECT state,purpose,package,task,actor,intent_at,day FROM browser_extension_jobs WHERE id=?1",[id],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional().map_err(db)?
            .ok_or_else(||no("没有这张办理单"))?;
        if purpose!="publish"{return Err(no("销账只适用于正常发布单"))}
        if state!="unknown"{return Err(no("只有结果未决的单可以销账；排队与办理中的单不受影响"))}
        if intent.is_none(){return Err(no("没有提交意图的单按原终态结算，不属于销账"))}
        if job_actor!=actor{return Err(no("请由这张单的原办理人销账"))}
        let p:Value=serde_json::from_str(&package).map_err(anyhow::Error::from)?;
        if !active_role(&tx,&day,task,&actor)?{return Err(no("原办理人与这张单的岗位关系已失效，未销账"))}
        // 平台证据已落账的单说明对账已有结论,不能再用销账改写。
        let evidence_exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM short_schedule_authorizations
            WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND platform_evidence IS NOT NULL)",
            params![day,p["fact"].as_str().unwrap_or(""),p["revision"].as_i64(),p["fingerprint"].as_str().unwrap_or("")],
            |r|r.get(0)).map_err(db)?;
        if evidence_exists{return Err(no("该稿已有平台证据落账，请按对账结论办理"))}
        let prior_receipt:Option<String>=tx.query_row("SELECT receipt FROM browser_extension_jobs WHERE id=?1",[id],|r|r.get(0)).map_err(db)?;
        // 原子结转:退回授权与落终态必须在同一事务——授权退回只发生在
        // extension_dispatch 且尚无平台证据的行上,防重条件与 finish 一致。
        tx.execute("UPDATE short_schedule_authorizations SET state='authorized'
            WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND state='extension_dispatch' AND platform_evidence IS NULL",
            params![day,p["fact"].as_str().unwrap_or(""),p["revision"].as_i64(),p["fingerprint"].as_str().unwrap_or("")]).map_err(db)?;
        let receipt=json!({"reason":"writeoff_not_on_platform","prior_reason":prior_receipt.as_deref()
                .and_then(|s|serde_json::from_str::<Value>(s).ok()).and_then(|r|r["reason"].as_str().map(str::to_owned)),
            "writeoff_at":at,"actor":actor,"confirmation":confirmation,"note":note,
            "prior_intent_at":intent});
        tx.execute("UPDATE browser_extension_jobs SET state='not_submitted',receipt=?2 WHERE id=?1",
            params![id,receipt.to_string()]).map_err(db)?;
        tx.execute("INSERT INTO browser_extension_preparation_events(job,kind,claimed_at,at,body) VALUES(?1,'writeoff','',?2,?3)",
            params![id,at,json!({"actor":actor,"confirmation":confirmation,"note":note,"prior_receipt":prior_receipt,
                "prior_intent_at":intent}).to_string()]).map_err(db)?;
        json!({"id":id,"state":"not_submitted","writeoff":true})
    }else if action=="reconcile"{
        let id=v["id"].as_i64().ok_or_else(||no("缺编号"))?;
        let url=field(&v,"permalink")?;
        if !status_url(url){return Err(no("只能回读该账号原帖永久链接"));}
        // 对账回读一律尊重访问停点:平台给的 retry-after/reset 是最早可人工
        // 核验的时刻,不是自动重试的排程。停点核销后由人工发起回读。
        if browser_work::held_for(&tx,ACCOUNT,"x-short")?.is_some(){return Err(no("仍有访问停点，未发出回读请求"));}
        let (p,intent)=tx.query_row("SELECT package,intent_at FROM browser_extension_jobs WHERE id=?1 AND engine=?2
            AND state='unknown' AND intent_at IS NOT NULL AND julianday(intent_at)<=julianday('now','-60 seconds')",
            params![id,field(&v,"engine")?],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional().map_err(db)?
            .ok_or_else(||no("原单不在待对账状态，或提交回读仍在进行"))?;
        let package:Value=serde_json::from_str(&p).map_err(anyhow::Error::from)?;
        // 有序多图的对账回读:唯一可用的顺序证据是该单提交意图落账时
        // 记入 attachment 事件的逐位连续性媒体 ID。服务端在这里把同一份
        // 历史记录交给回读端做对照提示——它不是客户端可伪造的输入,finish
        // 落账时服务端仍用库里的原始记录独立复核,两边对不上就不确认。
        // 整份历史链不齐就不给顺序提示，原单仍待核，不重新取得提交凭证。
        let ordered_proven_ids=if media_shape(&package)==MediaShape::OrderedV2{
            // 能力门同样守住对账:旧客户端不认识逐位证据形状,误领多图
            // 对账只会产出垃圾回执。人工对账是单次动作,明确拒绝比沉默
            // 跳过更能让人看见原因。
            if v["ordered_media"].as_bool()!=Some(true){
                return Err(no("请用声明有序多图能力的扩展回读该单"))
            }
            let stored=tx.query_row("SELECT body FROM browser_extension_preparation_events
                WHERE job=?1 AND kind='attachment' ORDER BY id DESC LIMIT 1",[id],|r|r.get::<_,String>(0))
                .optional().map_err(db)?.and_then(|s|serde_json::from_str::<Value>(&s).ok());
            stored.as_ref().and_then(|s|ordered_intent_ids(&ordered_positions(&package),s))
                .map(|ids|ids.into_iter().map(|id|json!(id)).collect::<Vec<_>>())
                .unwrap_or_default()
        }else{Vec::new()};
        let lease:String=tx.query_row("SELECT lower(hex(randomblob(24)))",[],|r|r.get(0)).map_err(db)?;
        tx.execute("UPDATE browser_extension_jobs SET lease=?2 WHERE id=?1",params![id,lease]).map_err(db)?;
        json!({"job":{"id":id,"lease":lease,"purpose":"reconcile","browser":browser_params("reconcile"),"package":package,"permalink":url,"intent_at":intent,
            "ordered_proven_ids":ordered_proven_ids}})
    }else{
        let id=v["id"].as_i64().ok_or_else(||no("缺编号"))?; let lease=field(&v,"lease")?;
        let (state,purpose,package,deadline,day,task,actor,intent,receipt_stored):(String,String,String,String,String,i64,String,Option<String>,Option<String>)=tx.query_row(
            "SELECT state,purpose,package,deadline,day,task,actor,intent_at,receipt FROM browser_extension_jobs WHERE id=?1 AND lease=?2",params![id,lease],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?))).optional().map_err(db)?.ok_or_else(||no("该扩展未领取此任务"))?;
        let p:Value=serde_json::from_str(&package).map_err(anyhow::Error::from)?;
        if action=="bind_tab"{
            let tab=v["tab_id"].as_i64().filter(|n|*n>0).ok_or_else(||no("缺本次业务标签"))?;
            let version=field(&v,"version")?;
            if !valid_extension_version(version){return Err(no("扩展版本格式无效，未绑定业务标签"));}
            if state!="preparing"||intent.is_some()||time(&deadline)?<=now{return Err(no("不能绑定过期或已提交的单"));}
            let claimed:String=tx.query_row("SELECT claimed_at FROM browser_extension_jobs WHERE id=?1",[id],|r|r.get(0)).map_err(db)?;
            if job_tab(&tx,id,&claimed)?.is_some(){return Err(no("本次已有业务标签"));}
            tx.execute("INSERT INTO browser_extension_preparation_events(job,kind,claimed_at,at,body) VALUES(?1,'tab',?2,?3,?4)",
                params![id,claimed,at,json!({"tab_id":tab,"version":version}).to_string()]).map_err(db)?;
        }else if action=="begin_rebind"{
            let reuse=resume_target(&tx,id)?;
            let claimed:String=tx.query_row("SELECT claimed_at FROM browser_extension_jobs WHERE id=?1",[id],|r|r.get(0)).map_err(db)?;
            if state!="preparing"||intent.is_some()||time(&deadline)?<=now||reuse["media_mode"]!="replace_once"||
                v["tab_id"]!=reuse["tab_id"]||v["document_id"]!=reuse["document_id"]||
                job_tab(&tx,id,&claimed)?.map(|t|t.0)!=v["tab_id"].as_i64()||
                !active_role(&tx,&day,task,&actor)?||browser_work::held_for(&tx,ACCOUNT,"x-short")?.is_some()||
                current_short_fingerprint(&tx,&day,task,&actor).as_ref()!=Some(&p["fingerprint"]){
                return Err(no("不能在其他标签或已有停点时重绑配图"));
            }
            let begun:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM browser_extension_preparation_events
                WHERE job=?1 AND kind='rebind')",[id],|r|r.get(0)).map_err(db)?;
            if begun{return Err(no("此原单已登记重新绑定，不重复修改附件"));}
            tx.execute("INSERT INTO browser_extension_preparation_events(job,kind,claimed_at,at,body) VALUES(?1,'rebind',?2,?3,?4)",
                params![id,claimed,at,reuse.to_string()]).map_err(db)?;
        }else if action=="intent"{
            let reuse=resume_target(&tx,id)?;
            let binding=if reuse.is_null(){"same_document_home_to_composer"}else{"retained_owned_prepared_tab"};
            let evidence=&v["attachment_evidence"];
            let claimed:String=tx.query_row("SELECT claimed_at FROM browser_extension_jobs WHERE id=?1",[id],|r|r.get(0)).map_err(db)?;
            // 真正提交前的最后一道开关:短帖投递暂停时拒绝落提交意图。
            // 校验在写入之前,意图确定未落盘——扩展如实按 not_submitted 交回,
            // 授权退回,这篇稿从未投出。已有意图的单不经过这里,只对账。
            if purpose=="publish"&&!crate::task_admin::dispatch_enabled(&tx,"x")?{
                return Err(no("短帖投递开关已暂停；不允许点击"))
            }
            // 附件核验按原稿已审媒体数:有图稿必须是一次成功的原图上传;
            // 纯文字稿必须声明零附件且无上传错误。证据形状随媒体数分流,
            // 不允许把单图证据套用到纯文,也不允许纯文携带假上传证据。
            let uploaded=if p["media"]["id"].is_string(){
                evidence["kind"]=="single_original_upload"&&evidence["source_sha256"]==p["media"]["id"]&&
                evidence["empty_before_upload"]==true&&evidence["upload_count"]==1&&evidence["loaded_count"]==1&&
                evidence["upload_error"]==false&& (reuse.is_null()|| (reuse["media_mode"]=="replace_once"&&
                    tx.query_row("SELECT EXISTS(SELECT 1 FROM browser_extension_preparation_events WHERE job=?1 AND claimed_at=?2 AND kind='rebind')",
                    params![id,claimed],|r|r.get::<_,bool>(0)).map_err(db)?))
            }else if media_shape(&p)==MediaShape::OrderedV2{
                ordered_intent_ids(&ordered_positions(&p),evidence).is_some()
            }else{
                evidence["kind"]=="text_only"&&evidence["attachment_count"]==0&&evidence["upload_error"]==false
            };
            let target_ok=reuse.is_null()||(v["tab_id"]==reuse["tab_id"]&&v["document_id"]==reuse["document_id"]);
            if state!="preparing"||intent.is_some()||purpose!="publish"||time(&deadline)?<=now||
                !active_role(&tx,&day,task,&actor)?||browser_work::held_for(&tx,ACCOUNT,"x-short")?.is_some()||
                current_short_fingerprint(&tx,&day,task,&actor).as_ref()!=Some(&p["fingerprint"])||
                v["account"]!=ACCOUNT||v["account_binding"]!=binding||
                v["body"]!=p["body"]||
                (if media_shape(&p)==MediaShape::OrderedV2{
                    // 有序多图没有单一 media_sha256;逐位指纹在证据链里核。
                    v["media_sha256"]!=Value::Null
                }else{
                    v["media_sha256"]!=p["media"]["id"]
                })||!target_ok||!uploaded{
                return Err(no("已提交过、已过窗、稿件、页面或停点已变；不允许点击"))
            }
            if crate::article_transport::article_precedes_short(&tx,now)?{
                tx.commit().map_err(db)?;
                return Ok(Json(json!({"id":id,"budget_wait":true,"reasons":["article_dispatch_precedes"]})));
            }
            // 短帖预算:在稿件、账号、标签、停点全部校验之后,与写 intent_at
            // 用同一个 now、同一个 IMMEDIATE 事务——两者一起落盘或一起回滚。
            // 预算节奏由服务端独占:预算未到时,装版证据先落库(这就是扩展
            // 上报的「已装版」),意图不落,扩展转去轮询 budget_go;准发后扩展
            // 重发同一 intent 请求,全部校验重跑,一次落账。绝不扣第二次。
            let budget_check=crate::task_parameters::short_post_budget::for_claim(&tx,now,Some(time(&claimed)?),time(&deadline)?)
                .map_err(|_|no("短帖预算读取失败"))?;
            if budget_check["can_fit_window"]!=true{
                return Err(no("本单执行窗口内装不下短帖预算间隔;请人工改期,不会补发"))
            }
            if budget_check["allowed"]!=true{
                // 装版证据只记一次:扩展等待期间会重发同一 intent 轮询,
                // 重复记录没有新信息。
                let reported:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM browser_extension_preparation_events
                    WHERE job=?1 AND claimed_at=?2 AND kind='prepared')",params![id,claimed],|r|r.get(0)).map_err(db)?;
                if !reported{
                    tx.execute("INSERT INTO browser_extension_preparation_events(job,kind,claimed_at,at,body) VALUES(?1,'prepared',?2,?3,?4)",
                        params![id,claimed,at,json!({"evidence":evidence,"next_allowed_at":budget_check["next_allowed_at"],
                            "reasons":budget_check["reasons"]}).to_string()]).map_err(db)?;
                }
                tx.commit().map_err(db)?;
                return Ok(Json(json!({"id":id,"budget_wait":true,"reasons":budget_check["reasons"]})));
            }
            crate::task_parameters::short_post_budget::admit_intent(&tx,id,now)?;
            tx.execute("INSERT INTO browser_extension_preparation_events(job,kind,claimed_at,at,body) VALUES(?1,'attachment',?2,?3,?4)",
                params![id,claimed,at,evidence.to_string()]).map_err(db)?;
            tx.execute("UPDATE browser_extension_jobs SET state='unknown',intent_at=?2 WHERE id=?1",params![id,at]).map_err(db)?;
        }else if action=="finish"{
            let result=field(&v,"state")?; let r=&v["receipt"];
            if !r.is_object()||r.to_string().len()>12000{return Err(no("回执格式错误"))}
            if !matches!(state.as_str(),"preparing"|"unknown"){return Err(no("已有终态"))}
            // 迁移单只结它自己:回读链接必须与原已存 receipt 里的 permalink 一致,
            // 不能用同账号的其他 URL 代替。publish 单不受此限——它的链接首次在对账
            // 时由办理人明确指定,本处核验作者与正文。
            let stored_permalink=receipt_stored.as_deref()
                .and_then(|s|serde_json::from_str::<Value>(s).ok())
                .and_then(|r0|r0["permalink"].as_str().map(str::to_owned));
            match result{
                // 落账按原稿已审媒体数核验:有图稿要求回读一图且完整加载,
                // 纯文字稿要求回读零图——硬编码一图会让 49/57 的纯文字旧队列
                // 永远到不了 confirmed。目的覆盖 publish 与一次性迁移单:
                // 迁移单(intent 已存、permalink 已记)只允许走到只读对账落账,
                // 且回读链接必须是原已存的那条,不能用同账号其他 URL 代替;
                // claim/intent 对它依旧封闭,不领取、不重开。
                "confirmed" if intent.is_some() && (purpose=="publish"||purpose=="migration_short") &&
                    (purpose!="migration_short" || stored_permalink.as_deref()==r["permalink"].as_str()) &&
                    r["body"]==p["body"] && r["account"]==ACCOUNT &&
                    (match media_shape(&p){
                        MediaShape::SingleV1=>r["image_count"]==1&&r["image_loaded"]==true,
                        MediaShape::PureText=>r["image_count"]==0,
                        MediaShape::OrderedV2=>{
                            // 有序多图的公开回读核验不是「读到了预期字段」:
                            // 它必须与提交意图时落库的装版证据(attachment 事件)
                            // 逐位交叉一致——同一位置的稳定媒体 ID 吻合,计数
                            // 等于冻结数。两边都是平台实读;对不上就是 unknown
                            // 待核,绝不按预期字段冒充。宽高比只辅助识别裁切,
                            // 单独不构成顺序证明(两张同比例图对调也会通过):
                            // 必须有提交前经节点连续性证明的媒体 ID 链,客户端
                            // 的 order_proof 分级如实上报,服务端只认 stable_media_ids。
                            let positions=ordered_positions(&p);
                            let readback=r["media_items"].as_array();
                            let stored=tx.query_row("SELECT body FROM browser_extension_preparation_events
                                WHERE job=?1 AND kind='attachment' ORDER BY id DESC LIMIT 1",[id],|r|r.get::<_,String>(0))
                                .optional().map_err(db)?.and_then(|s|serde_json::from_str::<Value>(&s).ok());
                            let ids=stored.as_ref().and_then(|s|ordered_intent_ids(&positions,s));
                            r["image_count"].as_u64()==Some(positions.len() as u64)
                                && r["media_order_proof"]=="stable_media_ids"
                                && readback.zip(ids).is_some_and(|(items,ids)| items.len()==ids.len()
                                    && items.iter().zip(ids).enumerate().all(|(i,(item,id))|
                                        item["position"].as_u64()==Some((i+1) as u64)
                                            && item["loaded"]==true && item["media_id"]==id))
                        },
                    }) &&
                    status_url(r["permalink"].as_str().unwrap_or("")) &&
                    time(field(r,"published_at")?)?>=time(intent.as_deref().unwrap())?-chrono::Duration::seconds(5) && time(field(r,"published_at")?)?<=now+chrono::Duration::seconds(5)=>{
                    // A confirmed readback closes the consumed schedule authorization with
                    // platform evidence, mirroring the manual lane's confirmed transition.
                    // Only a publish job writes back: role_task is the writer source task
                    // recorded in this job's package at grant time, so the row closed is the
                    // exact one this lane consumed. migration_short jobs share source_task
                    // with the real authorization of the same draft, so even with every
                    // other condition true they must never run this UPDATE — their
                    // settlement writes only to their own browser_extension_jobs row.
                    if purpose=="publish"{
                        tx.execute("UPDATE short_schedule_authorizations SET state='confirmed',platform_evidence=?4
                            WHERE day=?1 AND fact=?2 AND rev=?3 AND state='extension_dispatch' AND role_task=?5",
                            params![day,p["fact"].as_str().unwrap_or(""),p["revision"].as_i64(),r["permalink"].as_str().unwrap_or(""),p["source_task"].as_i64()]).map_err(db)?;
                    }
                },
                "not_submitted" if intent.is_none()=>{
                    // 未提交即终态的单从未投出,消费掉的放行授权必须退回
                    // authorized,否则这篇稿永远卡在 extension_dispatch 无法
                    // 重排。退回只发生在没有任何提交意图的前提上;一旦有
                    // intent 就只能走对账,绝不释放授权。
                    if purpose=="publish"{
                        tx.execute("UPDATE short_schedule_authorizations SET state='authorized'
                            WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND state='extension_dispatch' AND platform_evidence IS NULL",
                            params![day,p["fact"].as_str().unwrap_or(""),p["revision"].as_i64(),p["fingerprint"].as_str().unwrap_or("")]).map_err(db)?;
                    }
                }, "unknown" if intent.is_some()=>{},
                "prepared" if purpose=="prepare_only" && intent.is_none()=>{},
                "access_stop"=>{
                    let reason=field(r,"reason")?;
                    if !matches!(reason,"login"|"challenge"|"forbidden"|"rate_limit"){return Err(no("不是可记录的平台停点"));}
                    browser_work::record_observed_stop(&tx,ACCOUNT,task,reason,"x-short","short_publish","浏览器扩展",r)?;
                    // 停点发生在提交意图之前时,稿件同样从未投出:授权退回,
                    // 与 not_submitted 同一原则。有 intent 的停点落 unknown,
                    // 只能对账,不走到这里。
                    if intent.is_none()&&purpose=="publish"{
                        tx.execute("UPDATE short_schedule_authorizations SET state='authorized'
                            WHERE day=?1 AND fact=?2 AND rev=?3 AND digest=?4 AND state='extension_dispatch' AND platform_evidence IS NULL",
                            params![day,p["fact"].as_str().unwrap_or(""),p["revision"].as_i64(),p["fingerprint"].as_str().unwrap_or("")]).map_err(db)?;
                    }
                },
                _=>return Err(no("回执与已存意图或原稿不符"))
            }
            let stored=if result=="access_stop" && intent.is_some(){"unknown"}else{result};
            tx.execute("UPDATE browser_extension_jobs SET state=?2,receipt=?3 WHERE id=?1",params![id,stored,r.to_string()]).map_err(db)?;
            tx.commit().map_err(db)?;
            return Ok(Json(json!({"id":id,"state":stored,"recorded":true})));
        }else{return Err(no("未知动作"))}
        if action=="intent"{json!({"id":id,"recorded":true,"intent_at":at})}else{json!({"id":id,"recorded":true})}
    };
    tx.commit().map_err(db)?;Ok(Json(response))
}
