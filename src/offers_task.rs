use super::*;
use anyhow::ensure;
use rusqlite::OpenFlags;
use serde::Serialize;
use std::collections::{BTreeMap,BTreeSet};

#[path="offers_sources.rs"]
mod source;
use source::{SOURCES,Row};

pub(super) const ID:&str="offers";
const CATALOG:&str="data/free-ai/catalog.sqlite3";
const OWNER:&str="权益岗（Swe2-执行-中转站收录）";
const MANUAL:&str="权益岗核第一方条款、价格、领取资格与中转站情况；目录观察不自动核价、改卡或发布";

#[derive(Deserialize,Serialize)]
struct Ownership {owner:String,effective_day:NaiveDate,actor:String,reason:String}

fn ownership(c:&Connection,day:Option<NaiveDate>)->Result<Option<Ownership>>{
    let raw:Option<String>=c.query_row("SELECT json_extract(body,'$.offers_ownership') FROM task_config_events
        WHERE task='offers' AND json_type(body,'$.offers_ownership')='object'
        AND (?1 IS NULL OR json_extract(body,'$.offers_ownership.effective_day')<=?1)
        ORDER BY json_extract(body,'$.offers_ownership.effective_day') DESC,version DESC LIMIT 1",
        [day.map(|d|d.to_string())],|r|r.get(0)).optional()?;
    raw.map(|s|->Result<_>{let v:Ownership=serde_json::from_str(&s)?;
        ensure!(matches!(v.owner.as_str(),"legacy"|"workbench")&&!v.actor.is_empty()&&!v.reason.is_empty(),"权益班归属记录不完整");
        Ok(v)
    }).transpose()
}

pub(super) fn owns(c:&Connection,day:NaiveDate)->Result<bool>{Ok(ownership(c,Some(day))?.is_some_and(|v|v.owner=="workbench"))}

fn site_for_db(db:&Path)->Result<std::path::PathBuf>{
    let app=db.canonicalize()?.parent().and_then(Path::parent).context("缺正式工作台根目录")?.to_path_buf();
    Ok(app.parent().context("缺项目根目录")?.join("yangmao-web").canonicalize()?)
}
fn no_redirect(path:&Path)->Result<()> {
    let info=std::fs::symlink_metadata(path)?;
    #[cfg(windows)] {use std::os::windows::fs::MetadataExt;ensure!(info.file_attributes()&0x400==0,"权益库路径不能重定向");}
    #[cfg(not(windows))] ensure!(!info.file_type().is_symlink(),"权益库路径不能重定向");
    Ok(())
}
fn catalog_path(site:&Path)->Result<std::path::PathBuf>{
    let path=site.join(CATALOG);
    ensure!(path.canonicalize()?==path&&path.is_file(),"缺原权益目录库或实际位置与登记不同");
    no_redirect(&path)?;
    Ok(path)
}
fn catalog(path:&Path,write:bool)->Result<Connection>{
    let c=Connection::open_with_flags(path,if write{OpenFlags::SQLITE_OPEN_READ_WRITE}else{OpenFlags::SQLITE_OPEN_READ_ONLY})?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    // Reuse the four original tables. A missing or replaced catalogue must stop before any request.
    c.prepare("SELECT source,id,name,url,signature,last_seen,present FROM refs LIMIT 1")?;
    c.prepare("SELECT at,source,id,kind,signature FROM changes LIMIT 1")?;
    c.prepare("SELECT at,source,result FROM scans LIMIT 1")?;
    c.prepare("SELECT source,id,fields FROM source_fields LIMIT 1")?;
    Ok(c)
}
fn lease(path:&Path)->Result<Option<File>>{
    let lock=path.with_file_name(".offers-scan.lock");
    if lock.try_exists()?{no_redirect(&lock)?;}
    let f=OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock)?;
    match f.try_lock(){Ok(())=>Ok(Some(f)),Err(std::fs::TryLockError::WouldBlock)=>Ok(None),Err(e)=>Err(e.into())}
}

fn holds(c:&Connection)->Result<BTreeMap<String,Value>>{
    let mut q=c.prepare("SELECT run,body FROM task_run_events WHERE run IN(SELECT id FROM task_runs WHERE task='offers') AND phase='access_stop' ORDER BY seq DESC")?;
    let mut result=BTreeMap::new();
    for data in q.query_map([],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?{
        let (run,raw)=data?;
        let mut hold:Value=serde_json::from_str(&raw)?;
        let origin=hold["origin"].as_str().context("权益来源停点缺域名")?.to_owned();
        let observed=hold["observed_at"].as_str().context("权益来源停点缺时间")?;
        let recovered:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM task_config_events WHERE task='offers'
            AND json_extract(body,'$.offers_recovery.origin')=?1 AND julianday(json_extract(body,'$.offers_recovery.observed_at'))>=julianday(?2))",
            params![origin,observed],|r|r.get(0))?;
        if !recovered {hold["run_id"]=run.into();result.entry(origin).or_insert(hold);}
    }
    Ok(result)
}

pub(super) fn describe(c:&Connection,app:&App,t:&Task,now:DateTime<Utc>)->Result<Value>{
    let today=now.with_timezone(&beijing()).date_naive();
    let owner=ownership(c,Some(today))?.map_or_else(||"legacy".into(),|o|o.owner);
    let pending=ownership(c,None)?.filter(|p|p.effective_day>today);
    let active=t.active(app)&&app.daily;
    let can_enable=active&&(owner=="workbench"||pending.as_ref().is_some_and(|o|o.owner=="workbench"));
    let configurable=app.daily&&crate::daily_database(&app.db);
    let mut row=super::describe(c,t,active,now)?;
    if owner=="legacy" {
        row["integration"]=READONLY.into();
        row["reason"]="原权益岗仍持今天的采集执行权；工作台只读原回执".into();
        row["enabled"]=if can_enable {json!(config(c,t)?.enabled)}else{Value::Null};
    }
    row["controllable"]=can_enable.into();
    row["schedule"]["editable"]=configurable.into();
    row["offers"]=json!({"owner":owner,"pending_ownership":pending,"configurable":configurable,"automated_source_count":SOURCES.len(),
        "manual":{"owner":OWNER,"summary":MANUAL,"automatic":false},"online_holds":holds(c)?.into_values().collect::<Vec<_>>()});
    if row["last_actual_run"]["result"]["scanned_sources"].as_u64().is_some_and(|n|n>0){
        let id=row["last_actual_run"]["run_id"].as_str().unwrap_or_default();
        row["last_artifact"]=json!({"label":"查看工作台目录扫描回执","date":row["last_actual_run"]["date"],
            "href":format!("/api/task-admin/runs/{id}"),"source":"权益专项工作台记录","execution_verified":true});
    }
    Ok(row)
}

pub(super) fn apply(app:&App,t:&Task,action:Action)->ApiResult<Json<Value>>{
    if !app.daily||!crate::daily_database(&app.db){return Err(invalid(StatusCode::FORBIDDEN,"权益班配置只写正式工作台"));}
    let mut c=connection(&app.db)?;
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(anyhow::Error::from)?;
    let prev=config(&tx,t)?;
    let mut next=prev.clone();
    let now=Utc::now();
    let today=now.with_timezone(&beijing()).date_naive();
    let mut detail=json!({});
    let (expected,source)=match action{
        Action::SetEnabled{enabled,expected_version:Some(v),..}=>{
            if enabled&&(!t.active(app)||!(owns(&tx,today)?||ownership(&tx,None)?.is_some_and(|o|o.owner=="workbench"))){
                return Err(invalid(StatusCode::CONFLICT,"确认原权益班移交和工作台时钟后才能启用"));
            }
            next.enabled=enabled;(v,"offers_enabled")
        }
        Action::SetSchedule{at,weekday:None,expected_version}=>{
            clock(&at).map_err(|e|invalid(StatusCode::BAD_REQUEST,&e.to_string()))?;
            next.at=at;(expected_version,"offers_schedule")
        }
        Action::SetOffersOwnership{owner,confirmed_handoff:true,actor,reason,effective_day,expected_version}=>{
            let day=NaiveDate::parse_from_str(&effective_day,"%Y-%m-%d").map_err(|_|invalid(StatusCode::BAD_REQUEST,"填写业务日期"))?;
            if day<=today||day.to_string()!=effective_day||actor.trim().is_empty()||reason.trim().is_empty()||actor.chars().count()>80||reason.chars().count()>500
                ||!matches!(owner.as_str(),"legacy"|"workbench")||ownership(&tx,None)?.is_some_and(|o|o.effective_day>day){
                return Err(invalid(StatusCode::CONFLICT,"改归属须由原权益岗交还后登记未来业务日，保留真实原因"));
            }
            if owner=="workbench" {
                if !t.active(app){return Err(invalid(StatusCode::CONFLICT,"现役工作台时钟未启"));}
                let path=catalog_path(&site_for_db(&app.db)?)?;
                catalog(&path,false)?;
                if lease(&path)?.is_none(){return Err(invalid(StatusCode::CONFLICT,"原权益扫描还在运行，暂不能交接"));}
            }
            detail["offers_ownership"]=json!(Ownership {owner,effective_day:day,actor,reason});
            (expected_version,"offers_ownership")
        }
        Action::RecordOffersRecovery{origin,observed_at,actor,evidence,expected_version}=>{
            let source=holds(&tx)?.remove(&origin).ok_or_else(||invalid(StatusCode::CONFLICT,"这个入口没有未解停点"))?;
            let seen=parse(&observed_at).map_err(|_|invalid(StatusCode::BAD_REQUEST,"实际核验时间须带时区"))?;
            let stopped=parse(source["observed_at"].as_str().context("来源停点缺时间")?)?;
            if seen<=stopped||seen>now||actor.trim().is_empty()||evidence.trim().is_empty()||actor.chars().count()>80||evidence.chars().count()>500{
                return Err(invalid(StatusCode::BAD_REQUEST,"需停点之后实际观察的恢复证据、责任人及时间"));
            }
            detail["offers_recovery"]=json!({"origin":origin,"observed_at":seen.to_rfc3339(),"actor":actor,"evidence":evidence,"hold_run_id":source["run_id"]});
            (expected_version,"offers_recovery")
        }
        _=>return Err(invalid(StatusCode::BAD_REQUEST,"权益班设置须带配置版本；交接须明确确认")),
    };
    if prev.version!=expected{return Err(invalid(StatusCode::CONFLICT,"权益班配置已更新，请刷新后再改"));}
    if next.enabled!=prev.enabled||next.at!=prev.at||detail.as_object().is_some_and(|o|!o.is_empty()){
        next.version+=1;next.effective=stamp(now);
        set_with_detail(&tx,t,&prev,&next,&next.effective,source,detail)?;
    }
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(Json(describe(&c,app,t,now)?))
}

fn apply_source(c:&Connection,src:&str,at:&str,rows:BTreeMap<String,Row>)->Result<Value>{
    let mut q=c.prepare("SELECT id,signature,present FROM refs WHERE source=?1")?;
    let mut old=BTreeMap::new();
    for row in q.query_map([src],|r|Ok((r.get::<_,String>(0)?,(r.get::<_,String>(1)?,r.get::<_,bool>(2)?))))?{
        let (id,val)=row?;old.insert(id,val);
    }
    ensure!(rows.len()*100>=old.values().filter(|(_,on)|*on).count()*65,"上游条目降幅异常，保留原目录和退出状态");
    let mut changes=BTreeMap::from([("new",0u64),("changed",0),("removed",0),("returned",0)]);
    let mut change=|id:&str,kind:&str,signature:&str|->Result<()> {
        *changes.get_mut(kind).context("未知目录变化类别")?+=1;
        c.execute("INSERT INTO changes(at,source,id,kind,signature) VALUES(?1,?2,?3,?4,?5)",params![at,src,id,kind,signature])?;
        Ok(())
    };
    for (id,row) in &rows {
        match old.remove(id){
            None=>change(id,"new",&row.signature)?,
            Some((_,false))=>change(id,"returned",&row.signature)?,
            Some((sig,true)) if sig!=row.signature=>change(id,"changed",&row.signature)?,
            _=>{},
        }
        c.execute("INSERT INTO refs(source,id,name,url,signature,last_seen,present) VALUES(?1,?2,?3,?4,?5,?6,1)
            ON CONFLICT(source,id) DO UPDATE SET name=excluded.name,url=excluded.url,signature=excluded.signature,last_seen=excluded.last_seen,present=1",
            params![src,id,row.name,row.url,row.signature,at])?;
        c.execute("INSERT OR REPLACE INTO source_fields(source,id,fields) VALUES(?1,?2,?3)",params![src,id,row.fields.to_string()])?;
    }
    for (id,(signature,on)) in old {
        if on {
            change(&id,"removed",&signature)?;
            c.execute("UPDATE refs SET present=0 WHERE source=?1 AND id=?2",params![src,id])?;
        }
    }
    Ok(json!({"count":rows.len(),"new":changes["new"],"changed":changes["changed"],"removed":changes["removed"],"returned":changes["returned"]}))
}

fn event_live(db:&Path,id:i64,phase:&str,body:Value)->Result<()> {
    let c=connection(db)?;
    event(&c,id,&stamp(Utc::now()),phase,body)
}

fn summary(day:&str,id:i64,sources:Vec<Value>,recovered:bool)->Value {
    let n=sources.iter().filter(|s|s["status"]=="scanned").count();
    json!({"summary":format!("八路目录已采得 {n}/{}；权益与中转站仍由原岗复核",SOURCES.len()),
        "scanned_sources":n,"source_count":SOURCES.len(),"sources":sources,"date":day,"manual_review":"required",
        "manual_owner":OWNER,"manual_scope":MANUAL,"reconciled_after_restart":recovered,
        "evidence":[{"label":"各入口及权益岗交接","url":format!("/api/task-admin/runs/{id}")} ]})
}

fn job(db:&Path,site:&Path,id:i64,day:&str,due:DateTime<FixedOffset>,started:&str)->Result<(&'static str,&'static str,Value)>{
    let now=Utc::now();
    ensure!(now>=due&&now<=due+Duration::minutes(TICK_WINDOW)&&now.with_timezone(&beijing()).date_naive().to_string()==day,
        "不在已登记计划的领取窗口；未发任何请求");
    let c=connection(db)?;
    ensure!(owns(&c,NaiveDate::parse_from_str(day,"%Y-%m-%d")?)?,"原权益岗未交班；未发任何请求");
    let mut held=holds(&c)?;
    drop(c);
    let path=catalog_path(site)?;
    let Some(_lease)=lease(&path)? else{return Ok(("skipped","original_lane_busy",json!({"summary":"原目录采集仍在执行，未开始第二轮","requests_sent":0})));};
    let mut cat=catalog(&path,true)?;
    let prior:usize=cat.query_row("SELECT count(DISTINCT source) FROM scans WHERE substr(at,1,10)=?1 AND source IN
        ('freeegg-offers','freeegg-plans','freeegg-models','github-providers','github-models','github-readme','github-coding','github-compatible')",[day],|r|r.get(0))?;
    if prior>0 {return Ok(("skipped","legacy_scan_exists",json!({"summary":format!("原目录今天已有 {prior} 路扫描记录；本班未重复请求，请权益岗认领原件"),
        "existing_source_records":prior,"requests_sent":0,"manual_review":"required","manual_owner":OWNER})));}
    let mut seen=BTreeSet::new();
    let mut results=Vec::new();
    for src in &SOURCES {
        ensure!(seen.insert(src.id),"计划来源重复");
        let mut outcome=json!({"id":src.id,"url":src.url,"origin":src.origin,"counts":null});
        let mut saved=false;
        if Utc::now().with_timezone(&beijing()).date_naive().to_string()!=day {
            outcome["status"]="business_day_ended".into();outcome["request_sent"]=false.into();
        }else if let Some(hold)=held.get(src.origin){
            outcome["status"]="origin_held".into();outcome["request_sent"]=false.into();outcome["hold"]=hold.clone();
        }else{
            event_live(db,id,"request_intent",json!({"source":src.id,"origin":src.origin,"url":src.url,"replayed":false}))?;
            let (obs,raw,stop)=crate::public_read::official_one(src.url,&[src.marker.to_owned()],false)?;
            for key in ["outcome","http_status","reason","request_sent","started_at","observed_at"] {outcome[key]=obs[key].clone();}
            outcome["status"]=obs["outcome"].clone();
            if stop {
                let hold=json!({"origin":src.origin,"source":src.id,"observed_at":obs["observed_at"],"reason":obs["reason"],"http_status":obs["http_status"]});
                event_live(db,id,"access_stop",hold.clone())?;
                held.insert(src.origin.to_owned(),hold);
            }
            if obs["outcome"]=="read" {
                let data=raw.context("表面成功但无来源正文")?;
                let digest=format!("{:x}",sha2::Sha256::digest(&data));
                match source::parse(src,&data,Utc::now().with_timezone(&beijing())) {
                    Ok(rows)=>{
                        let tx=cat.transaction_with_behavior(TransactionBehavior::Immediate)?;
                        match apply_source(&tx,src.id,started,rows) {
                            Ok(counts)=>{
                                outcome["status"]="scanned".into();outcome["counts"]=counts.clone();outcome["response_sha256"]=digest.into();
                                let mut legacy=counts;legacy["workbench"]=outcome.clone();
                                tx.execute("INSERT INTO scans(at,source,result) VALUES(?1,?2,?3)",params![started,src.id,legacy.to_string()])?;
                                tx.commit()?;saved=true;
                            }
                            Err(e)=>{outcome["status"]="catalogue_not_updated".into();outcome["reason"]=e.to_string().into();}
                        }
                    }
                    Err(e)=>{outcome["status"]="parse_failed".into();outcome["reason"]=e.to_string().into();}
                }
            }
        }
        if !saved {
            let old=json!({"error":outcome["reason"].as_str().unwrap_or_else(||outcome["status"].as_str().unwrap_or("未读")),"workbench":outcome});
            cat.execute("INSERT INTO scans(at,source,result) VALUES(?1,?2,?3)",params![started,src.id,old.to_string()])?;
        }
        event_live(db,id,"source_receipt",outcome.clone())?;
        results.push(outcome);
    }
    let result=summary(day,id,results,false);
    let n=result["scanned_sources"].as_u64().unwrap_or(0) as usize;
    Ok((if n==SOURCES.len(){"success"}else if n>0{"partial"}else{"failed"},if n==SOURCES.len(){"inventory_capture"}else{"inventory_capture_gaps"},result))
}

use sha2::Digest;

fn settle(c:&Connection,id:i64,at:&str,status:&str,reason:&str,mut body:Value)->Result<()> {
    body["manual_review"]="required".into();
    body["manual_owner"]=OWNER.into();
    finish(c,id,at,status,reason,body)
}

pub(super) fn launch(app:&App,id:i64,day:String,due:DateTime<FixedOffset>)->Result<()>{
    let db=app.db.clone();
    let c=connection(&db)?;
    let started:String=c.query_row("SELECT started FROM task_runs WHERE id=?1 AND task='offers'",[id],|r|r.get(0))?;
    let site=site_for_db(&db)?;
    if app.docs.parent().and_then(Path::parent).and_then(|s|s.canonicalize().ok()).as_ref()!=Some(&site){
        return settle(&c,id,&stamp(Utc::now()),"failed","site_mismatch",json!({"summary":"原权益目录所属项目不符；未发请求"}));
    }
    if let Err(e)=std::thread::Builder::new().name("yangmao-offers-worker".into()).spawn(move||{
        let (status,reason,value)=job(&db,&site,id,&day,due,&started).unwrap_or_else(|e|("failed","offers_stopped",json!({
            "summary":"权益扫描未完成；已落盘来源留在原目录，不重试本班","reason":format!("{e:#}")})));
        if let Err(e)=connection(&db).and_then(|c|settle(&c,id,&stamp(Utc::now()),status,reason,value)){
            eprintln!("权益扫描 #{id} 留待原件对账：{e:#}");
        }
    }){settle(&c,id,&stamp(Utc::now()),"failed","worker_start_failed",json!({"summary":"权益执行器未启动；未发请求","reason":e.to_string()}))?;}
    Ok(())
}

pub(super) fn reconcile(c:&Connection,db:&Path,id:i64,day:&str,at:&str)->Result<()>{
    let started:String=c.query_row("SELECT started FROM task_runs WHERE id=?1",[id],|r|r.get(0))?;
    let readback=(||->Result<Vec<Value>>{
        let cat=catalog(&catalog_path(&site_for_db(db)?)?,false)?;
        let mut q=cat.prepare("SELECT source,result FROM scans WHERE at=?1")?;
        let mut results=BTreeMap::new();
        for r in q.query_map([started],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))? {
            let (source,raw)=r?;
            let data:Value=serde_json::from_str(&raw)?;
            let row=&data["workbench"];
            if row["id"]==source&&SOURCES.iter().any(|s|s.id==source) {
                ensure!(results.insert(source,row.clone()).is_none(),"同入口存在多份待核结果");
            }
        }
        Ok(results.into_values().collect())
    })();
    let (status,mut body)=match readback {
        Ok(s)=>{
            let n=s.iter().filter(|x|x["status"]=="scanned").count();let total=s.len();
            (if total!=SOURCES.len(){"interrupted"}else if n==SOURCES.len(){"success"}else if n>0{"partial"}else{"failed"},summary(day,id,s,true))
        }
        Err(e)=>("interrupted",json!({"summary":"权益班结果不明，未重复请求","reason":e.to_string()})),
    };
    body["replayed"]=false.into();
    settle(c,id,at,status,"read_old_catalogue_only",body)
}
