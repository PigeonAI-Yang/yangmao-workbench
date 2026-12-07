use super::{archived, digest, save, window, QUEUE};
use crate::{invalid,ApiResult,App};
use axum::{extract::{Path,State},http::{HeaderMap,StatusCode},Json};
use rusqlite::{params,Connection,OptionalExtension};
use serde::Deserialize;
use serde_json::{json,Value};
use std::{collections::BTreeSet,fs,sync::Arc,time::{Instant,SystemTime}};

// ===== X 六名单只读采集：已配对日常 Chrome 的单张工作指令通道 =====
// 本通道只读时间线，不发帖、不写平台、没有意图和预算概念。
// 服务端是唯一业务时钟：授单、到点、串行节奏、过窗结算都在这里；
// 扩展只按单张工作指令读一份名单并把原件交回。第二列已由旧 Edge
// 班在途覆盖，授单只应落在未达边界的名单上（plan_lists 按 ledger 判定）。
pub(crate) const INTAKE_TASK:&str="x_list_intake";
const INTAKE_ACCOUNT:&str="@example_workbench_account";
// 相邻两次采集之间的最短间隔只复用真实限制：旧班脚本 yangmao-x.ps1 拿到
// 全局互斥后有 30 秒启动缓冲，这是唯一有文献出处的时间常量。名单之间的
// 主要间隔从来是采集时长本身自然形成的（11/28 实测相邻完成间隔 5–35 分钟，
// 即每次采集本身的耗时），不存在"十分钟间隔"的文献依据，故不编造。
// 注意该间隔从 finish 交回起算（旧班从拿到互斥起算），两者都把串行压力下
// 的连续滚动隔开；真正的时间消耗始终是采集本身。
const INTAKE_GAP_SECONDS:i64=30;

// 名单晨班的业务日结构：采集窗口是业务日截止（当天 07:30 北京）向前 24 小时,
// 执行窗从截止开始到下一个业务日边界（次日 07:30）为止。这个地平线来自
// 班结构本身（收据窗 end 是当天 07:30、projection 按同一截止判定）,不是
// 运营规则；旧班没有任何时限常量（collect_list_posts 边界扫描模式连批次
// 上限都没有,死单靠人工监督发现）,所以本通道不编造"十二小时"之类的
// 运营截止。代价如实记录：领单后浏览器死掉的单,最坏要到业务日结束才自动
// 结算释放串行位；其间由操作岗用 revoke 人工判定放行——这与旧班的人工
// 监督同构,是判断不是规则。
fn business_day(now:&chrono::DateTime<chrono::Utc>)->String{
    // 北京时间减去七个半小时落到自然日,就是当前业务日:
    // 07:30 之前属于昨天的班,07:30 起属于今天的班。
    let shifted=*now-chrono::Duration::minutes(450);
    shifted.with_timezone(&chrono::FixedOffset::east_opt(28800).unwrap())
        .date_naive().to_string()
}

pub(crate) fn intake_schema(c:&Connection)->anyhow::Result<()>{
    c.execute_batch("CREATE TABLE IF NOT EXISTS x_list_intake_jobs(
      id INTEGER PRIMARY KEY,day TEXT NOT NULL,list_id TEXT NOT NULL,actor TEXT NOT NULL,
      package TEXT NOT NULL,state TEXT NOT NULL,granted_at TEXT NOT NULL,due_at TEXT NOT NULL,
      deadline TEXT NOT NULL,claimed_at TEXT,lease TEXT,receipt TEXT,
      UNIQUE(day,list_id));")?;
    let mut existing=std::collections::BTreeSet::new();
    {
        let mut pragma=c.prepare("PRAGMA table_info(x_list_intake_jobs)")?;
        for name in pragma.query_map([],|r|r.get::<_,String>(1))?{existing.insert(name?);}
    }
    if !existing.contains("file_name"){
        c.execute_batch("ALTER TABLE x_list_intake_jobs ADD COLUMN file_name TEXT")?;
    }
    if !existing.contains("finished_at"){
        c.execute_batch("ALTER TABLE x_list_intake_jobs ADD COLUMN finished_at TEXT")?;
    }
    if !existing.contains("handover"){
        c.execute_batch("ALTER TABLE x_list_intake_jobs ADD COLUMN handover TEXT")?;
    }
    if !existing.contains("visibility_wait"){
        c.execute_batch("ALTER TABLE x_list_intake_jobs ADD COLUMN visibility_wait TEXT")?;
    }
    c.execute_batch("CREATE TABLE IF NOT EXISTS x_list_intake_lane(
      day TEXT PRIMARY KEY,hold_until TEXT NOT NULL,reason TEXT NOT NULL,
      job_id INTEGER,set_at TEXT NOT NULL,cleared TEXT)")?;
    c.execute_batch("CREATE TABLE IF NOT EXISTS x_list_intake_prior_attempts(
      job_id INTEGER NOT NULL,attempt INTEGER NOT NULL,due_at TEXT NOT NULL,
      claimed_at TEXT,finished_at TEXT NOT NULL,file_name TEXT NOT NULL,receipt TEXT NOT NULL,
      requeued_at TEXT NOT NULL,actor TEXT NOT NULL,reason TEXT NOT NULL,
      PRIMARY KEY(job_id,attempt),FOREIGN KEY(job_id) REFERENCES x_list_intake_jobs(id))")?;
    c.execute_batch("CREATE TABLE IF NOT EXISTS x_list_intake_reservations(
      day TEXT NOT NULL,list_id TEXT NOT NULL,actor TEXT NOT NULL,reason TEXT NOT NULL,recorded_at TEXT NOT NULL,
      PRIMARY KEY(day,list_id))")?;
    Ok(())
}

fn no(m:&str)->crate::ApiError{invalid(StatusCode::CONFLICT,m)}

fn handed_over_lists(v:&Value)->ApiResult<BTreeSet<String>>{
    let mut selected=BTreeSet::new();
    for item in v["lists"].as_array().ok_or_else(||no("必须明确指定交给 Chrome 的名单编号"))?{
        let id=item.as_str().ok_or_else(||no("名单编号必须是字符串"))?;
        if !QUEUE.iter().any(|s|s.1=="x"&&s.0==id){return Err(no("包含名单队列之外的编号"));}
        selected.insert(id.to_owned());
    }
    if selected.is_empty(){return Err(no("交出清单为空"));}
    Ok(selected)
}

fn beijing()->chrono::FixedOffset{chrono::FixedOffset::east_opt(28800).unwrap()}

fn technical_partial(receipt:&Value)->bool{
    receipt["boundary_reached"]==false && receipt["stop_scope"]=="job" &&
        matches!(receipt["stop"].as_str(),Some("scroll_stalled"|"scroll_failed"|"scroll_limit"|"timeline_gap"))
}

fn recent_delivery(c:&Connection,at:&str)->anyhow::Result<bool>{
    Ok(c.query_row("SELECT EXISTS(
      SELECT 1 FROM x_list_intake_jobs WHERE state IN ('received','failed') AND julianday(finished_at)>julianday(?1,?2)
      UNION ALL SELECT 1 FROM x_list_intake_prior_attempts WHERE julianday(finished_at)>julianday(?1,?2))",
      rusqlite::params![at,format!("-{INTAKE_GAP_SECONDS} seconds")],|r|r.get(0))?)
}

fn next_queue_entry(c:&Connection,at:&str)->anyhow::Result<Option<i64>>{
    Ok(c.query_row("SELECT id FROM x_list_intake_jobs WHERE state='queued'
        AND julianday(due_at)<=julianday(?1) AND julianday(deadline)>julianday(?1)
        ORDER BY julianday(due_at),due_at,id LIMIT 1",[at],|r|r.get(0)).optional()?)
}

fn prior_attempts(c:&Connection,id:i64)->anyhow::Result<Vec<Value>>{
    let mut stmt=c.prepare("SELECT attempt,due_at,claimed_at,finished_at,file_name,receipt,requeued_at,actor,reason
        FROM x_list_intake_prior_attempts WHERE job_id=?1 ORDER BY attempt")?;
    let rows=stmt.query_map([id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,
        r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,String>(6)?,
        r.get::<_,String>(7)?,r.get::<_,String>(8)?)))?;
    let mut out=Vec::new();
    for row in rows{
        let (attempt,due,claimed,finished,file,receipt,requeued,actor,reason)=row?;
        out.push(json!({"attempt":attempt,"due_at":due,"claimed_at":claimed,"finished_at":finished,"file":file,
            "receipt":serde_json::from_str::<Value>(&receipt)?,"continued_at":requeued,"continued_by":actor,"reason":reason}));
    }
    Ok(out)
}

// 停点分级：针对本名单的请求拒绝只结本单（job），已实见的登录墙、页面挑战、
// 访问拒绝是同一 Chrome 账户级问题（account）——后者派下一列只会撞同一堵墙,
// 所以车道持有到业务日结束,由服务端在 next/claim/grant 一体执行。
// 429 不预设升级:有网络证据时主文档级才算账户级,分页等子请求 429 只是本单
// 的停止理由;没有证据按瞬时分页对待,绝不把瞬时 429 升到全账号。
fn stop_scope(reason:&str,network_evidence:&Value)->&'static str{
    match reason{
        // 已实见的登录墙、页面挑战、访问拒绝、账号不符都是同一 Chrome 账户级
        // 问题：名单页直接看见登录身份与本单账号不同时,派下一列读出来的也是
        // 错误账户的时间线,所以同样持有车道。账号字段只比对,不发登录不重试。
        "x_login_required"|"x_captcha_required"|"x_forbidden"|"x_account_mismatch"=>"account",
        "x_safety_cooldown"=>{
            if network_evidence["request_type"].as_str()==Some("document"){"account"}else{"job"}
        },
        _=>"job",
    }
}

fn lane_hold(tx:&Connection,at:&str)->anyhow::Result<Option<Value>>{
    let row=tx.query_row("SELECT day,hold_until,reason,job_id,set_at FROM x_list_intake_lane
        WHERE cleared IS NULL AND julianday(hold_until)>julianday(?1) ORDER BY set_at DESC LIMIT 1",
        [at],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
            r.get::<_,Option<i64>>(3)?,r.get::<_,String>(4)?))).optional()?;
    Ok(row.map(|(day,until,reason,job,set)|json!({"day":day,"hold_until":until,"reason":reason,"job_id":job,"set_at":set})))
}

// 账户级停点入账：持有到该业务日结束（次日 07:30）为止,届时自然过期,
// 不跨日传染;操作岗可用 clear_hold 显式解除。
fn record_account_hold(tx:&Connection,day:&str,job:i64,reason:&str,at:&str)->anyhow::Result<()>{
    let end=chrono::NaiveDate::parse_from_str(day,"%Y-%m-%d")
        .map_err(|e|anyhow::anyhow!("业务日格式错误:{e}"))?+chrono::Duration::days(1);
    let until=format!("{end}T07:30:00+08:00");
    tx.execute("INSERT INTO x_list_intake_lane VALUES(?1,?2,?3,?4,?5,NULL)
        ON CONFLICT(day) DO UPDATE SET hold_until=excluded.hold_until,reason=excluded.reason,
        job_id=excluded.job_id,set_at=excluded.set_at,cleared=NULL",
        rusqlite::params![day,until,reason,job,at])?;
    Ok(())
}

// 届满结算：领单后超过 deadline 仍无交回（浏览器休眠、系统挂起、扩展断线），
// 本单明确转为 undelivered——收据写明清算时刻、原租约与领取时刻，lease 列
// 原样保留供对账，原单(package/窗口)一律不动。结算后它不再占用全局串行位，
// 其他名单照常放行；同一天 UNIQUE(day,list_id) 依然阻止重授，恢复只能靠
// 人工撤销后重新授单，绝不自动补采。本函数在每个读写事务开头惰性执行，
// 不依赖浏览器在线或任何人打开页面。
fn settle_expired(tx:&Connection,at:&str)->anyhow::Result<u64>{
    let mut st=tx.prepare("SELECT id,state,lease,claimed_at,visibility_wait FROM x_list_intake_jobs
        WHERE state IN ('queued','claimed','capturing') AND julianday(deadline)<=julianday(?1)")?;
    let rows=st.query_map([at],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,
        r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut settled=0;
    for (id,state,lease,claimed,wait) in rows{
        let wait=wait.and_then(|value|serde_json::from_str::<Value>(&value).ok());
        let reason=if state=="queued"{"window_closed_before_claim"}
            else if wait.as_ref().is_some_and(|v|v["status"]=="waiting"){"window_closed_while_waiting_for_visibility"}
            else{"claim_expired_without_receipt"};
        let receipt=serde_json::json!({"outcome":"undelivered","reason":reason,"visibility_wait":wait,
            "settled_at":at,"claimed_at":claimed,
            "lease_evidence":lease.map(|s|format!("{s:.8}")),
            "note":"业务窗口已关闭；原派单、领取记录及租约原样保留，不重授"});
        settled+=tx.execute("UPDATE x_list_intake_jobs SET state='undelivered',receipt=?2,finished_at=?3
            WHERE id=?1 AND state IN ('queued','claimed','capturing')",
            rusqlite::params![id,receipt.to_string(),at])?;
    }
    Ok(settled as u64)
}

// From the oldest verified window in this horizon, extend coverage only through touching or overlapping proof.
fn intake_ledger(_c:&Connection,app:&App,day:&str,list:&str)->anyhow::Result<(Option<String>,Option<String>)>{
    let root=app.docs.join("sources/x/raw");
    let dir=match root.canonicalize(){Ok(p)=>p,Err(_)=>return Ok((None,None))};
    let today=chrono::NaiveDate::parse_from_str(day,"%Y-%m-%d")
        .map_err(|_|anyhow::anyhow!("业务日格式错误"))?;
    let oldest=today.checked_sub_signed(chrono::Duration::days(7)).unwrap_or(today);
    let suffix=format!("-list-{list}-morning-");
    let mut intervals=Vec::new();
    for entry in fs::read_dir(&dir)?.flatten(){
        let name=entry.file_name().to_string_lossy().into_owned();
        if !name.get(10..).is_some_and(|s|s.starts_with(&suffix)&&s.ends_with(".json"))
            || !entry.file_type().is_ok_and(|t|t.is_file()){continue}
        let Some(file_day)=name.get(..10)else{continue};
        let Ok(date)=chrono::NaiveDate::parse_from_str(file_day,"%Y-%m-%d")else{continue};
        if date<oldest || date>today{continue}
        let cutoff=format!("{file_day}T07:30:00+08:00");
        let Ok((_bytes,v))=archived(&dir,&entry.path())else{continue};
        let Some((_,Some(from)))=window::inspect_x_window(&v,file_day,&cutoff,list)else{continue};
        let end=chrono::DateTime::parse_from_rfc3339(&cutoff)?;
        intervals.push((from,end,name));
    }
    intervals.sort_unstable();
    let mut coverage=None;
    for (from,end,name) in intervals{
        match coverage.as_ref(){
            None=>coverage=Some((end,name)),
            Some((prior,_)) if from>*prior=>break,
            Some((prior,_)) if end>*prior=>coverage=Some((end,name)),
            _=>{}
        }
    }
    Ok(coverage.map_or((None,None),|(end,name)|(Some(end.to_rfc3339()),Some(name))))
}

// 今日已到账的名单原件证据快照：只列事实（文件、停点原因、边界是否完整），
// 不做任何判定。部分原件不构成覆盖，也不构成交出——它们只是操作岗指定
// 交出范围时应当看到的东西。
fn shift_evidence(app:&App,day:&str,list:&str)->Value{
    let root=app.docs.join("sources/x/raw");
    let Ok(dir)=root.canonicalize() else{return json!([])};
    let prefix=format!("{day}-list-{list}-morning-");
    let cutoff=format!("{day}T07:30:00+08:00");
    let mut out=Vec::new();
    if let Ok(entries)=fs::read_dir(&dir){
        for entry in entries.flatten(){
            let name=entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(&prefix)||!name.ends_with(".json"){continue}
            let Ok((_bytes,v))=archived(&dir,&entry.path())else{
                out.push(json!({"file":name,"state":"unreadable"}));continue;
            };
            let complete=window::inspect_x(&v,day,&cutoff,list).map(|(_,done)|done).unwrap_or(false);
            out.push(json!({"file":name,"stop":v["boundary"]["stop_reason"],
                "complete":complete,"collected_at":v["collected_at"]}));
        }
    }
    json!(out)
}

// 单张工作指令的包：服务端把窗口、名单、文件命名和完成条件一次算清，
// 扩展只负责读页面并按原格式回交。窗口规则沿用旧班：until 是最早未达
// 边界，daily_start 比它晚一天，end 是当天 07:30；漏采日回补的阶梯由
// 服务端在授单时写进 history_gaps_before_read，扩展不参与推断。
fn intake_packet(day:&str,list:&super::Source,start:&str,end:&str,receipt:Option<&str>)->Value{
    let start_day=&start[..10];
    let end_day=&end[..10];
    let daily_start=if start_day==end_day{
        start.to_string()
    }else{
        let day_before_end=chrono::NaiveDate::parse_from_str(end_day,"%Y-%m-%d").ok()
            .and_then(|d|d.checked_sub_signed(chrono::Duration::days(1)))
            .map(|d|format!("{d}T07:30:00+08:00"));
        match day_before_end{
            Some(candidate) if candidate.as_str()>start=>candidate,
            _=>start.to_string(),
        }
    };
    // 缺口阶梯：从 start 所在的边界日起，逐日列到 end 前一天为止的未补窗口。
    let mut gaps=Vec::new();
    if let (Ok(mut cursor),Ok(last))=(chrono::NaiveDate::parse_from_str(start_day,"%Y-%m-%d"),
        chrono::NaiveDate::parse_from_str(end_day,"%Y-%m-%d")){
        while cursor<last{
            let next=cursor+chrono::Duration::days(1);
            gaps.push(json!([format!("{cursor}T07:30:00+08:00"),format!("{next}T07:30:00+08:00")]));
            cursor=next;
        }
    }
    json!({"list_id":list.0,"list_url":list.2,"account":INTAKE_ACCOUNT,
        "readonly":true,"window":{"date":day,"start":start,"daily_start":daily_start,"end":end,
            "previous_receipt":receipt,"history_gaps_before_read":gaps},
        "collect":{"max_gap_seconds":480,"note":"engagement numbers are as rendered; treat as approximate"}})
}

fn reservation(c:&Connection,day:&str,list:&str)->anyhow::Result<Option<Value>>{
    Ok(c.query_row("SELECT actor,reason,recorded_at FROM x_list_intake_reservations WHERE day=?1 AND list_id=?2",
        params![day,list],|r|Ok(json!({"list_id":list,"actor":r.get::<_,String>(0)?,"reason":r.get::<_,String>(1)?,
            "recorded_at":r.get::<_,String>(2)?}))).optional()?)
}

fn intake_lists(app:&App,c:&Connection,day:&str)->ApiResult<Value>{
    let now=chrono::Utc::now();
    let enabled=crate::task_admin::dispatch_enabled(c,"x-intake")?;
    let hold=lane_hold(c,&now.to_rfc3339())?;
    let mut lists=Vec::new();
    for list in QUEUE.iter().filter(|s|s.1=="x"){
        let (proven,receipt)=intake_ledger(c,app,day,list.0)?;
        let reservation=reservation(c,day,list.0)?;
        let job:Option<(i64,String,Option<String>,Option<String>,String,String,Option<String>,Option<String>,Option<String>)>=c.query_row(
            "SELECT id,state,claimed_at,receipt,due_at,deadline,finished_at,handover,visibility_wait FROM x_list_intake_jobs WHERE day=?1 AND list_id=?2",
            rusqlite::params![day,list.0],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?)))
            .optional().map_err(|e|anyhow::Error::from(e))?;
        let job=if let Some((id,state,claimed,receipt,due,deadline,finished,handover,visibility_wait))=job{
            let attempts=prior_attempts(c,id)?;
            let receipt=receipt.and_then(|s|serde_json::from_str::<Value>(&s).ok());
            let continuation_eligible=enabled && hold.is_none() && day==business_day(&now) && state=="received"
                && chrono::DateTime::parse_from_rfc3339(&deadline).is_ok_and(|cutoff|cutoff>now)
                && receipt.as_ref().is_some_and(technical_partial);
            Some(json!({"id":id,"state":state,"claimed_at":claimed,"due_at":due,"deadline":deadline,"finished_at":finished,
                "handover":handover.and_then(|s|serde_json::from_str::<Value>(&s).ok()),
                "visibility_wait":visibility_wait.and_then(|s|serde_json::from_str::<Value>(&s).ok()),
                "continuation_eligible":continuation_eligible,
                "receipt":receipt,"attempt":attempts.len()+1,"prior_attempts":attempts}))
        }else{None};
        let owner=if reservation.is_some()||job.is_some(){"workbench"}else{"legacy"};
        lists.push(json!({"list_id":list.0,"url":list.2,
            "proven_until":proven,"receipt_file":receipt,"execution_owner":owner,"reservation":reservation,"job":job}));
    }
    Ok(json!({"day":day,"lane":INTAKE_TASK,"lists":lists,
        "channel_enabled":enabled,"lane_hold":hold}))
}

pub(crate) async fn intake_apply(State(app):State<Arc<App>>,h:HeaderMap,Json(v):Json<Value>)->ApiResult<Json<Value>>{
    // 动作分两层与短帖同构：授单/授予/维护只在工作台页面；领取、交回原件
    // 与只读查询允许已配对扩展。本通道永远只读时间线，没有任何写平台动作。
    const EXTENSION_ACTIONS:[&str;4]=["next","claim","visibility","finish"];
    let action_field=v["action"].as_str().unwrap_or("");
    if EXTENSION_ACTIONS.contains(&action_field){
        crate::extension_jobs::host_or_paired(&app,&h)?;
    }else{
        crate::same_host(&app,&h)?;
    }
    let mut c=crate::connection(&app.db)?;
    let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|anyhow::Error::from(e))?;
    let now=chrono::Utc::now();let at=now.to_rfc3339();
    // 先结算届满在办单：任何后续串行判定看到的世界都必须已经释放掉
    // 休眠或断线留下的死单。结算只依赖服务端时钟，不依赖浏览器在线。
    settle_expired(&tx,&at)?;
    let action=v["action"].as_str().unwrap_or("");
    let response=match action{
        "reserve"=>{
            let day=v["day"].as_str().unwrap_or("");
            crate::valid_day(day)?;
            let current=chrono::NaiveDate::parse_from_str(&business_day(&now),"%Y-%m-%d").map_err(anyhow::Error::from)?;
            let next=current.succ_opt().ok_or_else(||no("无法确定下一班业务日"))?.to_string();
            if day!=next{return Err(no("班前交接仅限下一业务日，已开班请用当日授单"));}
            let actor=v["actor"].as_str().unwrap_or("").trim();
            let reason=v["reason"].as_str().unwrap_or("").trim();
            if v["legacy_stopped"]!=true || actor.is_empty() || actor.chars().count()>64 || reason.is_empty() || reason.chars().count()>300{
                return Err(no("请记录原采集岗已停领本批名单、无在途请求的确认依据及实际办理人"));
            }
            let mut reserved=Vec::new();
            for list in handed_over_lists(&v)?{
                tx.execute("INSERT OR IGNORE INTO x_list_intake_reservations(day,list_id,actor,reason,recorded_at) VALUES(?1,?2,?3,?4,?5)",
                    params![day,list,actor,reason,at]).map_err(anyhow::Error::from)?;
                let record=reservation(&tx,day,&list)?.ok_or_else(||no("未读回本单班前交接"))?;
                reserved.push(record);
            }
            json!({"day":day,"reserved":reserved,"dispatch_created":false})
        },
        "grant" | "grant_reserved"=>{
            let day=v["day"].as_str().filter(|s|s.len()==10).unwrap_or("");
            crate::valid_day(day)?;
            let actor=v["actor"].as_str().unwrap_or("").trim().to_string();
            if actor.is_empty(){return Err(no("授单需要办理人"))}
            // 只接受当前业务日的授单：昨天的缺口由今天的回补阶梯
            // (history_gaps_before_read)覆盖,明天的班还没开始——跨业务日的
            // 授单在结构上就不是这张班,一体拒绝。
            let current=business_day(&now);
            if day!=current{return Err(no(&format!("授单只接受当前业务日（{current}），跨业务日的缺口由当日回补阶梯覆盖")))}
            // 车道开关：原班可停。采集授权照任务卡规则,关闭即拒绝新授单;
            // 在途单照旧完成交回,过窗由服务端结算,绝不补采。
            if !crate::task_admin::dispatch_enabled(&tx,"x-intake").map_err(|e|anyhow::Error::from(e))?{
                return Err(no("名单采集车道已暂停，未授单"));
            }
            if let Some(hold)=lane_hold(&tx,&at)?{
                return Err(no(&format!("账户级停点未解除（{}，持有到 {}），本业务日不再授单",
                    hold["reason"].as_str().unwrap_or("unknown"),hold["hold_until"].as_str().unwrap_or(""))))
            }
            let end=format!("{day}T07:30:00+08:00");
            let end_dt=chrono::DateTime::parse_from_rfc3339(&end).map_err(|_|no("窗口格式错误"))?
                .with_timezone(&chrono::Utc);
            // 执行窗到业务日结束（次日 07:30）为止；授单时执行窗已过的
            // 一体拒绝。 Beijing 00:00–07:30 之间当前业务日仍是昨天,
            // 其执行窗已在上一个 07:30 关闭——这正是跨业务日拒绝兜住的情形,
            // 这里的检查是双保险。
            let deadline_dt=end_dt+chrono::Duration::hours(24);
            if now>=deadline_dt{return Err(no("该业务日的执行窗已结束，不再授单"))}
            // 交出清单：授单只落在原岗本批明确指定交给 Chrome 的名单上。
            // 没有全集默认——当天原 first-pass 班的所有权划分只有原岗知道,
            // 未指定的列一律不授，绝不用一个布尔或固定名单替代业务日级的
            // 交出范围；次日各班的所有权以实际签交为准，重新指定。已达边界
            // 的名单即使指定也会依实读自动排除。授单时把此刻已到账的原件
            // 证据快照进回执，让交出是知情决定而不是空白勾选。
            let handover=if action=="grant_reserved" {
                if v.get("lists").is_some(){
                    return Err(no("按已登记交接授单不接受另填名单"));
                }
                let mut selected=BTreeSet::new();
                for list in QUEUE.iter().filter(|s|s.1=="x"){
                    if reservation(&tx,day,list.0)?.is_some(){selected.insert(list.0.to_owned());}
                }
                if selected.is_empty(){return Err(no("本班没有已登记交接的名单，未授单"));}
                selected
            }else{handed_over_lists(&v)?};
            let mut granted=Vec::new();
            let mut skipped=Vec::new();
            for list in QUEUE.iter().filter(|s|s.1=="x"){
                let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM x_list_intake_jobs WHERE day=?1 AND list_id=?2)",
                    rusqlite::params![day,list.0],|r|r.get(0)).map_err(|e|anyhow::Error::from(e))?;
                if exists{skipped.push(json!({"list_id":list.0,"reason":"already_granted"}));continue}
                if !handover.contains(list.0){
                    skipped.push(json!({"list_id":list.0,"reason":"not_handed_over",
                        "note":"本批授单未指定此名单，不自动授"}));
                    continue
                }
                let (proven,receipt)=intake_ledger(&tx,&app,day,list.0)?;
                if proven.as_deref()==Some(end.as_str()){
                    skipped.push(json!({"list_id":list.0,"reason":"boundary_reached"}));continue
                }
                let start=proven.clone().unwrap_or_else(||{
                    // 七天都找不到证明时从最老可核边界起读，绝不凭空缩短窗口。
                    chrono::NaiveDate::parse_from_str(day,"%Y-%m-%d").ok()
                        .and_then(|d|d.checked_sub_signed(chrono::Duration::days(7)))
                        .map(|d|format!("{d}T07:30:00+08:00")).unwrap_or_else(||end.clone())
                });
                let packet=intake_packet(day,list,&start,&end,receipt.as_deref());
                let deadline=deadline_dt.to_rfc3339();
                let due=if now>end_dt{now.to_rfc3339()}else{end_dt.to_rfc3339()};
                // 交出依据持久化进原单：谁、何时、按什么已到账证据把这份名单
                // 交给 Chrome 班——不能只活在当场响应 JSON 里。
                let handover_record=json!({"specified_by":actor,"at":at,
                    "arrived_evidence":shift_evidence(&app,day,list.0),"reservation":reservation(&tx,day,list.0)?});
                tx.execute("INSERT INTO x_list_intake_jobs(day,list_id,actor,package,state,granted_at,due_at,deadline,handover)
                    VALUES(?1,?2,?3,?4,'queued',?5,?6,?7,?8)",
                    rusqlite::params![day,list.0,actor,packet.to_string(),at,due,deadline,handover_record.to_string()])
                    .map_err(|e|anyhow::Error::from(e))?;
                let mut entry=json!({"job_id":tx.last_insert_rowid(),"list_id":list.0,
                    "start":start,"end":end,"due_at":due});
                entry["handover"]=handover_record;
                granted.push(entry);
            }
            json!({"granted":granted,"skipped":skipped})
        },
        "continue"=>{
            let id=v["id"].as_i64().ok_or_else(||no("缺采集单编号"))?;
            let actor=v["actor"].as_str().unwrap_or("").trim();
            let reason=v["reason"].as_str().unwrap_or("").trim();
            let expected=v["expected_source_sha256"].as_str().unwrap_or("");
            if actor.is_empty() || actor.chars().count()>64 || reason.is_empty() || reason.chars().count()>300 || expected.len()!=64{
                return Err(no("补缺需要办理人、具体原因和上次原件指纹"));
            }
            if !crate::task_admin::dispatch_enabled(&tx,"x-intake")? || lane_hold(&tx,&at)?.is_some(){
                return Err(no("名单采集已暂停或账号有停点，未登记补缺"));
            }
            let row=tx.query_row("SELECT day,list_id,due_at,deadline,claimed_at,finished_at,file_name,receipt
                FROM x_list_intake_jobs WHERE id=?1 AND state='received' AND julianday(deadline)>julianday(?2)",
                rusqlite::params![id,at],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
                    r.get::<_,String>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,Option<String>>(5)?,
                    r.get::<_,Option<String>>(6)?,r.get::<_,Option<String>>(7)?)))
                .optional().map_err(anyhow::Error::from)?;
            let Some((day,list,due,deadline,claimed,Some(finished),Some(file),Some(receipt)))=row else{
                return Err(no("只有当班已收原件且仍在窗口内的采集单可以补缺"));
            };
            if day!=business_day(&now){return Err(no("已跨业务日，原单不补采"));}
            let previous:Value=serde_json::from_str(&receipt).map_err(anyhow::Error::from)?;
            if !technical_partial(&previous) || previous["source_sha256"]!=expected || previous["file"]!=file{
                return Err(no("上次原件已变、已到界或属于访问停点，未登记补缺"));
            }
            let docs=app.docs.canonicalize().map_err(anyhow::Error::from)?;
            let root=docs.join("sources/x/raw").canonicalize().map_err(anyhow::Error::from)?;
            if !root.starts_with(&docs) || !file.starts_with(&format!("{day}-list-{list}-morning-")) || file.contains(['/','\\']){
                return Err(no("上次采集原件不在本单目录"));
            }
            let (bytes,raw)=archived(&root,&root.join(&file))?;
            let cutoff=format!("{day}T07:30:00+08:00");
            if digest(&bytes)!=expected || raw["boundary"]["stop_reason"]!=previous["stop"]
                || raw["boundary"]["timeline_url_verified"]!=true || !raw["boundary"]["network_stop_evidence"].is_null()
                || !matches!(window::inspect_x(&raw,&day,&cutoff,&list),Some((_,false))){
                return Err(no("上次原件不能证明是同名单的技术中断，未登记补缺"));
            }
            if shift_evidence(&app,&day,&list).as_array().is_some_and(|entries|entries.iter().any(|e|e["complete"]==true)){
                return Err(no("同名单已有到界原件，未登记补缺"));
            }
            let attempt:i64=tx.query_row("SELECT coalesce(max(attempt),0)+1 FROM x_list_intake_prior_attempts WHERE job_id=?1",
                [id],|r|r.get(0)).map_err(anyhow::Error::from)?;
            tx.execute("INSERT INTO x_list_intake_prior_attempts(job_id,attempt,due_at,claimed_at,finished_at,file_name,receipt,requeued_at,actor,reason)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                rusqlite::params![id,attempt,due,claimed,finished,file,receipt,at,actor,reason]).map_err(anyhow::Error::from)?;
            tx.execute("UPDATE x_list_intake_jobs SET state='queued',due_at=?2,claimed_at=NULL,finished_at=NULL,
                lease=NULL,file_name=NULL,receipt=NULL,visibility_wait=NULL WHERE id=?1",rusqlite::params![id,at]).map_err(anyhow::Error::from)?;
            json!({"id":id,"list_id":list,"state":"queued","attempt":attempt+1,"due_at":at,"deadline":deadline,
                "previous_receipt":previous})
        },
        "next"=>{
            if !crate::task_admin::dispatch_enabled(&tx,"x-intake").map_err(|e|anyhow::Error::from(e))?{
                json!({"job":null,"channel_enabled":false})
            }else if let Some(hold)=lane_hold(&tx,&at)?{
                json!({"job":null,"channel_enabled":true,"lane_hold":hold})
            }else if recent_delivery(&tx,&at)?{
                json!({"job":null})
            }else{
                // 服务端串行节奏,三个条件缺一不可:没有其他在办单(任何业务日,
                // 漏采回补也是正式在办;届满死单已在事务开头结算为 undelivered,
                // 不占用这里的位置);最近完成/失败的采集交回后已隔
                // INTAKE_GAP_SECONDS 秒;单子本身到点未过窗。扩展本地不做
                // 任何排队、挑单或补采,答 null 就是现在没有可办的。
                let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM x_list_intake_jobs
                    WHERE state IN ('claimed','capturing') AND julianday(deadline)>julianday(?1))",
                    [at.as_str()],|r|r.get(0)).map_err(anyhow::Error::from)?;
                let id=if busy{None}else{next_queue_entry(&tx,&at)?};
                match id{
                    Some(id)=>json!({"job":{"id":id}}),
                    None=>json!({"job":null}),
                }
            }
        },
        "claim"=>{
            let id=v["id"].as_i64().ok_or_else(||no("缺编号"))?;
            // 领取时必须与派发同事务重守全部条件：车道开关、到点、交回间隔。
            // next 答出的只是"那一刻可办"，扩展拿到再 claim 之间世界可以变——
            // 暂停车道、时钟跨过间隔边界、另一单抢先领取——少了这里的复核,
            // 暂停后或陈旧 next 的单照样能被领走。
            if !crate::task_admin::dispatch_enabled(&tx,"x-intake").map_err(|e|anyhow::Error::from(e))?{
                return Err(no("名单采集车道已暂停，不能领取"));
            }
            if let Some(hold)=lane_hold(&tx,&at)?{
                return Err(no(&format!("账户级停点未解除（{}），不能领取",
                    hold["reason"].as_str().unwrap_or("unknown"))))
            }
            let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM x_list_intake_jobs
                WHERE state IN ('claimed','capturing') AND id<>?1 AND julianday(deadline)>julianday(?2))",
                rusqlite::params![id,at],|r|r.get(0)).map_err(|e|anyhow::Error::from(e))?;
            if busy{return Err(no("另一份名单正在采集，等它交回"))}
            if recent_delivery(&tx,&at)?{return Err(no("上一份采集刚交回，间隔未满，稍后再领"))}
            if next_queue_entry(&tx,&at)?!=Some(id){return Err(no("这份采集单尚未轮到，未领取"));}
            let lease:String=tx.query_row("SELECT lower(hex(randomblob(16)))",[],|r|r.get(0)).map_err(|e|anyhow::Error::from(e))?;
            let changed=tx.execute("UPDATE x_list_intake_jobs SET state='claimed',claimed_at=?2,lease=?3
                WHERE id=?1 AND state='queued' AND julianday(deadline)>julianday(?2)
                AND julianday(due_at)<=julianday(?2)",
                rusqlite::params![id,at,lease]).map_err(|e|anyhow::Error::from(e))?;
            if changed!=1{return Err(no("这份采集单不在可领取状态"))}
            let (package,due_at,deadline):(String,String,String)=tx.query_row(
                "SELECT package,due_at,deadline FROM x_list_intake_jobs WHERE id=?1",
                [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(|e|anyhow::Error::from(e))?;
            let packet:Value=serde_json::from_str(&package).map_err(anyhow::Error::from)?;
            json!({"job":{"id":id,"lease":lease,"packet":packet,"due_at":due_at,"deadline":deadline}})
        },
        "visibility"=>{
            let id=v["id"].as_i64().ok_or_else(||no("缺采集单编号"))?;
            let lease=v["lease"].as_str().filter(|value|value.len()==32).ok_or_else(||no("缺原单租约"))?;
            let phase=v["phase"].as_str().filter(|value|matches!(*value,"before_navigation"|"during_capture"))
                .ok_or_else(||no("未知的可见性检查阶段"))?;
            let status=v["status"].as_str().filter(|value|matches!(*value,"waiting"|"resumed"))
                .ok_or_else(||no("未知的可见性结果"))?;
            let old=tx.query_row("SELECT visibility_wait FROM x_list_intake_jobs
                WHERE id=?1 AND lease=?2 AND state IN ('claimed','capturing') AND julianday(deadline)>julianday(?3)",
                params![id,lease,at],|r|r.get::<_,Option<String>>(0)).optional().map_err(anyhow::Error::from)?
                .ok_or_else(||no("采集单未在办理，不能更新可见性结果"))?;
            let old=old.and_then(|value|serde_json::from_str::<Value>(&value).ok());
            let same_wait=old.as_ref().is_some_and(|v|v["phase"]==phase&&v["status"]=="waiting");
            if status=="resumed"&&!same_wait{return Err(no("没有对应阶段的等待记录"));}
            let since=if same_wait{old.as_ref().and_then(|v|v["since"].as_str()).unwrap_or(&at)}else{&at};
            let evidence=json!({"phase":phase,"status":status,"since":since,"observed_at":at});
            tx.execute("UPDATE x_list_intake_jobs SET visibility_wait=?2 WHERE id=?1",params![id,evidence.to_string()])
                .map_err(anyhow::Error::from)?;
            json!({"id":id,"visibility_wait":evidence})
        },
        "finish"=>{
            let id=v["id"].as_i64().ok_or_else(||no("缺编号"))?;
            let lease=v["lease"].as_str().unwrap_or("");
            let row:Option<(String,String,String,String,Option<String>)>=tx.query_row("SELECT day,list_id,state,package,visibility_wait
                FROM x_list_intake_jobs WHERE id=?1 AND lease=?2",rusqlite::params![id,lease],
                |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|e|anyhow::Error::from(e))?;
            let Some((day,list_id,state,package,visibility_wait))=row else{return Err(no("采集单或租约不符"))};
            let visibility_wait=visibility_wait.and_then(|value|serde_json::from_str::<Value>(&value).ok());
            if state=="received"{
                // 幂等重交：原件已落账的同一结果直接回回执，不重复写文件。
                let receipt:Option<String>=tx.query_row("SELECT receipt FROM x_list_intake_jobs WHERE id=?1",
                    [id],|r|r.get(0)).optional().map_err(|e|anyhow::Error::from(e))?.flatten();
                return Ok(Json(json!({"ok":true,"idempotent":true,
                    "receipt":receipt.and_then(|s|serde_json::from_str::<Value>(&s).ok())})));
            }
            if state=="undelivered"||state=="failed"{
                // 终态后的迟到交回：不改单、不落账、不重授,但把"浏览器确实
                // 回来过"这个事实记进回执证据。settle_expired 已在本事务开头
                // 把届满的 claimed/capturing 转成 undelivered,所以期限检查
                // 不需要在每个分支重复——走到这里的就是迟到或重复交回。
                let outcome=v["outcome"].as_str().unwrap_or("unknown");
                let late=json!({"at":at,"outcome":format!("{outcome}_arrived_after_settlement"),
                    "reason":v["reason"].clone(),"state_at_arrival":state,"note":"未落账，未改动原单"});
                tx.execute("UPDATE x_list_intake_jobs SET receipt=json_set(COALESCE(receipt,'{}'),'$.late_delivery',json(?2)) WHERE id=?1",
                    rusqlite::params![id,late.to_string()]).map_err(|e|anyhow::Error::from(e))?;
                tx.commit().map_err(|e|anyhow::Error::from(e))?;
                return Ok(Json(json!({"ok":false,"late":true,
                    "note":"这份采集单已终结（届满结算或失败），交回未落账；交回事实已记入回执证据"})));
            }
            if state!="claimed"&&state!="capturing"{return Err(no("这份采集单不在交回状态"))}
            let outcome=v["outcome"].as_str().unwrap_or("");
            match outcome{
                "capture"=>{
                    let capture=&v["capture"];
                    if capture.is_null()||capture["posts"].as_array().is_none(){
                        return Err(no("原件格式不符"))
                    }
                    // 落盘前先验捕获账的身份：名单、业务日、冻结窗口必须与本单
                    // 的冻结包逐字一致。验不过的不落文件——错误名单或错误窗口
                    // 的原件一旦落进 raw/,就可能被投影规则当作别的班的材料;
                    // 但边界未达、滚动停滞、中途停点这些真实的局部结果照旧
                    // 保留,它们是对的材料,只是不完整。
                    let packet:Value=serde_json::from_str(&package).map_err(anyhow::Error::from)?;
                    let pwin=&packet["window"];
                    let want_url=format!("https://x.com/i/lists/{list_id}");
                    let mut mismatches=Vec::new();
                    if capture["list_url"].as_str()!=Some(want_url.as_str()){
                        mismatches.push(format!("list_url: 单={want_url} 件={}",capture["list_url"].as_str().unwrap_or("缺")));
                    }
                    if capture["morning"]["date"].as_str()!=Some(day.as_str()){
                        mismatches.push(format!("morning.date: 单={day} 件={}",capture["morning"]["date"].as_str().unwrap_or("缺")));
                    }
                    for (key,label) in [("start","morning.start"),("daily_start","morning.daily_start"),("end","morning.end")]{
                        let want=pwin[key].as_str().unwrap_or("");
                        if capture["morning"][key].as_str()!=Some(want){
                            mismatches.push(format!("{label}: 单={want} 件={}",capture["morning"][key].as_str().unwrap_or("缺")));
                        }
                    }
                    if capture["boundary"]["until"].as_str()!=pwin["start"].as_str(){
                        mismatches.push(format!("boundary.until: 单={} 件={}",
                            pwin["start"].as_str().unwrap_or("缺"),capture["boundary"]["until"].as_str().unwrap_or("缺")));
                    }
                    if !mismatches.is_empty(){
                        return Err(no(&format!("捕获账与本单冻结身份不符，未落盘：{}",mismatches.join("；"))))
                    }
                    let pretty=serde_json::to_vec_pretty(capture).map_err(anyhow::Error::from)?;
                    if pretty.len()>16*1024*1024{return Err(no("原件超过 16 MiB，未落盘"))}
                    // 用落盘后的同一批字节做校验:文件名 hash8 与实际内容一致,
                    // 谁都不能拿一份改过的内容冒称已接收的原件。
                    let sha_full=super::digest(&pretty);
                    let sha=&sha_full[..8];
                    let name=format!("{day}-list-{list_id}-morning-{}-{sha}.json",
                        now.format("%H%M%S"));
                    let root=app.docs.join("sources/x/raw");
                    fs::create_dir_all(&root).map_err(anyhow::Error::from)?;
                    let canon_root=root.canonicalize().map_err(anyhow::Error::from)?;
                    if !canon_root.starts_with(app.docs.canonicalize().map_err(anyhow::Error::from)?){
                        return Err(no("名单材料目录不在已登记来源内"))
                    }
                    let path=canon_root.join(&name);
                    let tmp=canon_root.join(format!(".{name}.tmp"));
                    if path.try_exists().map_err(anyhow::Error::from)?{
                        let (existing,_)=archived(&canon_root,&path)?;
                        if existing!=pretty{return Err(no("同名名单原件已存在，保留原件，未覆盖"));}
                    }else{
                        fs::write(&tmp,&pretty).map_err(anyhow::Error::from)?;
                        fs::rename(&tmp,&path).map_err(anyhow::Error::from)?;
                    }
                    // 校验与投影同一套规则：解析、窗口、名单 URL、边界证词。
                    let cutoff=format!("{day}T07:30:00+08:00");
                    let parsed:Value=serde_json::from_slice(&pretty).map_err(anyhow::Error::from)?;
                    let inspected=window::inspect_x(&parsed,&day,&cutoff,&list_id);
                    let (window_count,complete)=inspected
                        .map(|(posts,done)|(posts.len(),done)).unwrap_or((0,false));
                    // capture 同样分级:挑战/限流中断的采集带着真实的局部结果落账,
                    // 账户级停点照样持有车道——局部材料不因为车道持有而丢弃。
                    let cap_reason=parsed["boundary"]["stop_reason"].as_str().unwrap_or("unknown");
                    let cap_scope=stop_scope(cap_reason,&parsed["boundary"]["network_stop_evidence"]);
                    let receipt=json!({"file":name,"source_sha256":sha_full,
                        "window_count":window_count,"boundary_reached":complete,
                        "stop":parsed["boundary"]["stop_reason"].clone(),
                        "stop_scope":cap_scope,"received_at":at,"visibility_wait":visibility_wait});
                    tx.execute("UPDATE x_list_intake_jobs SET state='received',receipt=?2,file_name=?3,finished_at=?4
                        WHERE id=?1",rusqlite::params![id,receipt.to_string(),name,at])
                        .map_err(|e|anyhow::Error::from(e))?;
                    if cap_scope=="account"{
                        record_account_hold(&tx,&day,id,cap_reason,&at)?;
                    }
                    json!({"ok":true,"receipt":receipt})
                },
                "failed"|"stop"=>{
                    let reason=v["reason"].as_str().unwrap_or("unknown");
                    let detail=&v["detail"];
                    let scope=stop_scope(reason,&detail["network_evidence"]);
                    let receipt=json!({"outcome":outcome,"reason":reason,"detail":detail.clone(),"at":at,"stop_scope":scope,
                        "visibility_wait":visibility_wait});
                    // 挑战/拒绝/限流诚实终结,绝不自动重试；授权保留给人工,
                    // 同名单当天(UNIQUE)不会再授第二次,重开只能由人工撤销后重新授单。
                    tx.execute("UPDATE x_list_intake_jobs SET state='failed',receipt=?2,finished_at=?3 WHERE id=?1",
                        rusqlite::params![id,receipt.to_string(),at]).map_err(|e|anyhow::Error::from(e))?;
                    // 账户级停点(已实见登录墙/页面挑战/访问拒绝/主文档限流)持有本车道
                    // 到业务日结束——同一 Chrome 账户派下一列只会撞同一堵墙;
                    // 单请求级 429 只结本单,车道其余名单照常。
                    if scope=="account"{
                        record_account_hold(&tx,&day,id,reason,&at)?;
                    }
                    json!({"ok":true,"receipt":receipt})
                },
                _=>return Err(no("交回结果必须是 capture、failed 或 stop")),
            }
        },
        "summary"=>intake_lists(&app,&tx,&v["day"].as_str().filter(|s|s.len()==10).unwrap_or(
            &chrono::Utc::now().with_timezone(&beijing()).date_naive().to_string()))?,
        "revoke"=>{
            // 操作岗的人工判定出口：领单后浏览器死掉、串行位被占,自动结算
            // 最坏要到业务日结束才发生。这与旧班的人工监督同构——撤销是判断
            // 不是规则,所以必须由原岗在工作台显式办理并留痕,绝不自动触发。
            // 撤销只影响 queued/claimed/capturing 的在办单:未开始的作废,
            // 在途的按 claim_expired 同族结算;已终结的单不接受撤销。
            // 撤销不构成补缺依据；只允许沿已验原件办理补缺。
            let actor=v["actor"].as_str().unwrap_or("").trim().to_string();
            if actor.is_empty(){return Err(no("撤销需要办理人"))}
            let id=v["id"].as_i64().ok_or_else(||no("缺编号"))?;
            let row:Option<(String,Option<String>)>=tx.query_row("SELECT state,claimed_at FROM x_list_intake_jobs WHERE id=?1",
                [id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|anyhow::Error::from(e))?;
            let Some((state,claimed))=row else{return Err(no("采集单不存在"))};
            if !matches!(state.as_str(),"queued"|"claimed"|"capturing"){
                return Err(no("这份采集单已终结，不接受撤销"))
            }
            let reason=v["reason"].as_str().unwrap_or("").trim().to_string();
            if reason.is_empty(){return Err(no("撤销需要写明原因"))}
            let receipt=json!({"outcome":"undelivered","reason":"operator_revoked",
                "detail":reason,"revoked_by":actor,"revoked_at":at,"prior_state":state,"claimed_at":claimed});
            tx.execute("UPDATE x_list_intake_jobs SET state='undelivered',receipt=?2 WHERE id=?1",
                rusqlite::params![id,receipt.to_string()]).map_err(|e|anyhow::Error::from(e))?;
            json!({"ok":true,"id":id,"receipt":receipt})
        },
        "clear_hold"=>{
            // 操作岗显式解除账户级持有：原班核实账号恢复后的同构动作,
            // 解除的是今天的持有记录,不追溯不改单。新的账户级停点会重新持有。
            let actor=v["actor"].as_str().unwrap_or("").trim().to_string();
            if actor.is_empty(){return Err(no("解除持有需要办理人"))}
            let hold=lane_hold(&tx,&at)?;
            let Some(hold)=hold else{return Err(no("当前没有生效的账户级持有"))};
            tx.execute("UPDATE x_list_intake_lane SET cleared=?2 WHERE day=?1 AND cleared IS NULL",
                rusqlite::params![hold["day"].as_str().unwrap_or(""),format!("{actor}@{at}")])
                .map_err(|e|anyhow::Error::from(e))?;
            json!({"ok":true,"cleared":hold})
        },
        _=>return Err(no("未知动作")),
    };
    tx.commit().map_err(|e|anyhow::Error::from(e))?;
    Ok(Json(response))
}

pub(crate) async fn intake_read(State(app):State<Arc<App>>,Path(day):Path<String>,h:HeaderMap)->ApiResult<Json<Value>>{
    crate::same_host(&app,&h)?;crate::valid_day(&day)?;
    // 读侧同样先结算届满在办单：工作台随时打开看到的就是真实世界,
    // 不依赖浏览器在线或任何人触发写动作。
    let mut c=crate::connection(&app.db)?;
    {
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|anyhow::Error::from(e))?;
        settle_expired(&tx,&chrono::Utc::now().to_rfc3339())?;
        tx.commit().map_err(|e|anyhow::Error::from(e))?;
    }
    Ok(Json(intake_lists(&app,&c,&day)?))
}

// The original operator owns these files. Never navigate to a list from this handoff.
fn project(c:&Connection,app:&App,day:&str,receive:bool)->anyhow::Result<Value>{
    let root=app.docs.join("sources/x/raw");
    let dir=match root.canonicalize(){
        Ok(p)=>{anyhow::ensure!(p.starts_with(app.docs.canonicalize()?),"名单材料目录不在已登记来源内");Some(p)}
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>None,
        Err(e)=>return Err(e.into()),
    };
    let mut files=Vec::new();
    if let Some(d)=&dir{
        for entry in fs::read_dir(d)?{
            let entry=entry?;
            let name=entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(day)&&name.ends_with(".json")&&entry.file_type()?.is_file(){
                files.push((name,entry.path()));
            }
        }
    }
    files.sort_by(|a,b|a.0.cmp(&b.0));
    let cutoff=format!("{day}T07:30:00+08:00");
    let summary=archived(&app.docs.canonicalize()?,&app.docs.join("runs").join(day).join("first-pass/morning/receipt.json")).ok()
        .map(|(_,v)|v).filter(|v|v["date"]==day&&v["round"]=="morning"&&v["cutoff"]==cutoff);
    let mut lists=Vec::new();
    let mut added=0;
    for list in QUEUE.iter().filter(|s|s.1=="x"){
        let prefix=format!("{day}-list-{}-morning-",list.0);
        let mut originals=Vec::new();
        let mut ids=BTreeSet::new();
        let mut reached=false;
        let mut accepted=0;
        for (name,path) in files.iter().filter(|(n,_)|n.starts_with(&prefix)){
            let (bytes,v)=match archived(dir.as_ref().unwrap(),path){
                Ok(data)=>data,
                Err(e)=>{originals.push(json!({"file":name,"state":"unreadable","reason":e.to_string()}));continue;}
            };
            let Some((posts,complete))=window::inspect_x(&v,day,&cutoff,list.0) else{
                originals.push(json!({"file":name,"state":"window_or_list_unconfirmed"}));continue;
            };
            let sha=digest(&[list.0.as_bytes(),b"\0",&bytes].concat());
            let existed:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM native_round_materials WHERE day=?1 AND id=?2)",
                rusqlite::params![day,sha],|r|r.get(0))?;
            if receive&&!existed{
                save(c,day,list,"native_local_evidence",list.2,&bytes)?;
                added+=c.changes();
            }
            originals.push(json!({"file":name,"source_sha256":digest(&bytes),"observed_at":v["collected_at"],
                "stop":v["boundary"]["stop_reason"],"window_count":posts.len(),"boundary_reached":complete,
                "receipt":(existed||receive).then(||format!("/api/days/{day}/native-material/{sha}"))}));
            ids.extend(posts);reached|=complete;accepted+=1;
        }
        let old_hold=summary.as_ref().and_then(|v|super::source_record(v,list).ok())
            .and_then(|row|super::inherited_x_hold(row,chrono::DateTime::parse_from_rfc3339(&cutoff).ok()?));
        lists.push(json!({"list_id":list.0,"url":list.2,"original_shift_hold":old_hold,
            "state":if reached{"boundary_reached"}else if accepted>0{"partial"}else if old_hold.is_some(){"original_shift_held"}else if originals.is_empty(){"no_source_receipt"}else{"source_unconfirmed"},
            "window_count":(accepted>0).then_some(ids.len()),"originals":originals}));
    }
    Ok(json!({"date":day,"cutoff":cutoff,"source":"existing_operator_receipts","new_online_requests":0,
        "new_materials":added,"lists":lists}))
}

#[derive(Default)]
pub(crate) struct LocalInbox {
    checked:Option<Instant>, signature:Option<(String,Vec<(String,u64,SystemTime)>)>
}
impl LocalInbox {
    pub(crate) fn tick(&mut self,app:&App)->anyhow::Result<()> {
        if self.checked.is_some_and(|when|when.elapsed().as_secs()<60){return Ok(());}
        self.checked=Some(Instant::now());
        let local=chrono::Utc::now().with_timezone(&chrono::FixedOffset::east_opt(28800).unwrap());
        if local.time()<chrono::NaiveTime::from_hms_opt(7,30,0).unwrap(){return Ok(());}
        let day=local.date_naive().to_string();
        let root=app.docs.join("sources/x/raw");
        if !root.try_exists()?{return Ok(());}
        let mut signature=Vec::new();
        let prefixes=QUEUE.iter().filter(|s|s.1=="x").map(|s|format!("{day}-list-{}-morning-",s.0)).collect::<Vec<_>>();
        for entry in fs::read_dir(root)?{
            let e=entry?;
            let name=e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json")||!prefixes.iter().any(|p|name.starts_with(p))||!e.file_type()?.is_file(){continue;}
            let m=e.metadata()?;signature.push((name,m.len(),m.modified()?));
        }
        signature.sort();
        let current=(day.clone(),signature);
        if self.signature.as_ref()==Some(&current){return Ok(());}
        if !current.1.is_empty(){project(&crate::connection(&app.db)?,app,&day,true)?;}
        self.signature=Some(current);Ok(())
    }
}

pub(crate) async fn read(State(app):State<Arc<App>>,Path(day):Path<String>,h:HeaderMap)->ApiResult<Json<Value>>{
    crate::same_host(&app,&h)?; crate::valid_day(&day)?;
    let v=tokio::task::spawn_blocking(move||project(&crate::connection(&app.db)?,&app,&day,false)).await
        .map_err(anyhow::Error::from)??;
    Ok(Json(v))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {actor:String}
pub(crate) async fn receive(State(app):State<Arc<App>>,Path(day):Path<String>,h:HeaderMap,Json(req):Json<Request>)->ApiResult<Json<Value>>{
    crate::same_host(&app,&h)?;crate::valid_day(&day)?;
    if req.actor!="采集"{return Err(crate::invalid(StatusCode::FORBIDDEN,"由原采集岗签收名单材料"));}
    let v=tokio::task::spawn_blocking(move||->anyhow::Result<Value>{
        project(&crate::connection(&app.db)?,&app,&day,true)
    }).await.map_err(anyhow::Error::from)??;
    Ok(Json(v))
}
