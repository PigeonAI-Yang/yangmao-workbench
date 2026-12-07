use crate::{browser_routing, browser_work, connection, invalid, same_host, valid_day, video_metrics, ApiResult, App};
use anyhow::{ensure, Context, Result};
use axum::{extract::{Path as Route, State}, http::{HeaderMap, StatusCode}, Json};
use chrono::{DateTime, FixedOffset, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs::OpenOptions, path::Path, sync::Arc};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all="lowercase")]
pub(crate) enum Platform { Youtube, Wechat }

pub(crate) const PLATFORMS:[Platform;2]=[Platform::Youtube,Platform::Wechat];

impl Platform {
    pub(crate) fn id(self)->&'static str { match self {Self::Youtube=>"youtube",Self::Wechat=>"wechat"} }
    pub(crate) fn lane(self)->&'static str { match self {Self::Youtube=>"youtube-metrics",Self::Wechat=>"wechat-video-metrics"} }
    pub(crate) fn origin(self)->&'static str { match self {Self::Youtube=>"https://studio.youtube.com",Self::Wechat=>"https://channels.weixin.qq.com"} }
    pub(crate) fn list(self, origin:&str, account:&str)->String {
        match self {
            Self::Youtube=>format!("{origin}/channel/{account}/videos/upload"),
            Self::Wechat=>format!("{origin}/platform/post/list"),
        }
    }
    fn scope(self,fixture:bool)->String {format!("{}_creator_{}",self.id(),if fixture {"fixture_storage"}else{"capture"})}
    fn slot(self, name:&str)->String {format!("scheduled-{}-{name}",self.id())}
    fn account_valid(self, s:&str)->bool {
        match self {
            Self::Youtube=>s.len()==24 && s.starts_with("UC") && safe_id(s),
            Self::Wechat=>(6..=80).contains(&s.len()) && safe_id(s),
        }
    }
    fn work_valid(self,s:&str)->bool {
        match self {
            Self::Youtube=>s.len()==11 && safe_id(s),
            Self::Wechat=>(6..=100).contains(&s.len()) && safe_id(s),
        }
    }
}

fn safe_id(s:&str)->bool {s.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_'||b==b'-')}
fn instant(s:&str)->Option<DateTime<FixedOffset>> {DateTime::parse_from_rfc3339(s).ok()}
fn now()->String {Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap()).to_rfc3339()}
fn error(e:anyhow::Error)->crate::ApiError {invalid(StatusCode::CONFLICT,&format!("{e:#}"))}

pub(crate) fn schema(c:&Connection)->Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS video_creator_targets(
        platform TEXT NOT NULL,episode TEXT NOT NULL,account TEXT NOT NULL,work_id TEXT NOT NULL,
        published TEXT NOT NULL,fixture INTEGER NOT NULL,body TEXT NOT NULL,PRIMARY KEY(platform,episode),
        UNIQUE(platform,work_id));
      CREATE TABLE IF NOT EXISTS video_creator_runs(
        day TEXT NOT NULL,slot TEXT NOT NULL,fingerprint TEXT NOT NULL,PRIMARY KEY(day,slot),
        FOREIGN KEY(day,slot) REFERENCES video_collection_jobs(day,slot));
      CREATE TABLE IF NOT EXISTS video_creator_sample_labels(
        platform TEXT NOT NULL,work_id TEXT NOT NULL,metric TEXT NOT NULL,observed_key TEXT NOT NULL,
        label TEXT NOT NULL,unit TEXT NOT NULL,raw TEXT NOT NULL,period TEXT NOT NULL,
        PRIMARY KEY(platform,work_id,metric,observed_key));")?;
    Ok(())
}

#[derive(Deserialize,Serialize,PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    account: String,
    work_id: String,
    published_at: String,
    title: String,
    studio_reference: String,
    evidence: String,
    actor: String,
    confirmed: bool,
}

fn check_binding(p:Platform, episode:&str, b:&Binding)->Result<()> {
    let expected=match p {
        Platform::Youtube=>format!("{}/video/{}/edit",p.origin(),b.work_id),
        Platform::Wechat=>p.list(p.origin(),&b.account),
    };
    ensure!(p.account_valid(&b.account) && p.work_valid(&b.work_id) && b.studio_reference==expected,
        "需核对统计账号与唯一作品 ID；不接受标题匹配");
    ensure!(b.confirmed && matches!(b.actor.as_str(),"统筹"|"发布岗")
        && !b.title.trim().is_empty() && b.title.chars().count()<=200
        && !b.evidence.trim().is_empty() && b.evidence.chars().count()<=500,
        "由发布岗或统筹核对实际发布证据、作品及账号后登记");
    let at=instant(&b.published_at).context("缺带时区的实际发布时间")?;
    let local=at.with_timezone(&FixedOffset::east_opt(28800).unwrap()).date_naive().to_string();
    ensure!(at<=Utc::now() && local.as_str()>=episode,"实际发布时间不能早于交付期次或晚于当前时间");
    Ok(())
}

fn fixture(app:&App)->bool {app.firefox_observer.as_ref().and_then(|c|c.fixture_origin()).is_some()}

fn load(c:&Connection,p:Platform,episode:&str,fixture:bool)->Result<Option<Binding>> {
    let v=c.query_row("SELECT body FROM video_creator_targets WHERE platform=?1 AND episode=?2 AND fixture=?3",
        params![p.id(),episode,fixture],|r|r.get::<_,String>(0)).optional()?;
    Ok(v.as_deref().map(serde_json::from_str).transpose()?)
}

pub(crate) async fn get_target(State(app):State<Arc<App>>,Route((episode,p)):Route<(String,Platform)>,h:HeaderMap)->ApiResult<Json<Value>> {
    same_host(&app,&h)?;
    valid_day(&episode)?;
    let c=connection(&app.db)?;
    Ok(Json(json!({"episode":episode,"platform":p.id(),"target":load(&c,p,&episode,fixture(&app)).map_err(error)?})))
}

pub(crate) async fn bind(State(app):State<Arc<App>>,Route((episode,p)):Route<(String,Platform)>,
    h:HeaderMap,Json(b):Json<Binding>)->ApiResult<Json<Value>>
{
    same_host(&app,&h)?;
    valid_day(&episode)?;
    if fixture(&app) && crate::daily_database(&app.db) {
        return Err(invalid(StatusCode::CONFLICT,"正式库不接收隔离样件"));
    }
    check_binding(p,&episode,&b).map_err(error)?;
    let mut c=connection(&app.db)?;
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(anyhow::Error::from)?;
    if let Some(old)=load(&tx,p,&episode,fixture(&app)).map_err(error)? {
        if old!=b {return Err(invalid(StatusCode::CONFLICT,"期次已绑定另一份作品证据，不能覆盖原件"));}
    } else {
        let raw=serde_json::to_string(&b).map_err(anyhow::Error::from)?;
        tx.execute("INSERT INTO video_creator_targets VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![p.id(),episode,b.account,b.work_id,b.published_at,fixture(&app),raw]).map_err(anyhow::Error::from)?;
    }
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(Json(json!({"episode":episode,"platform":p.id(),"target":b})))
}

#[derive(Clone)]
pub(crate) struct Read {
    pub(crate) platform: Platform,
    pub(crate) account: String,
    pub(crate) work_id: String,
}

impl Read {
    pub(crate) fn stop(&self,db:&Path)->Result<Option<Value>> {
        let c=Connection::open_with_flags(db,OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(browser_work::held_for(&c,&self.account,self.platform.lane()).map_err(|e|anyhow::anyhow!("{}",e.1))?
            .map(|stop|json!({"status":"account_stop","navigation_sent":false,"stop":stop})))
    }
}

fn configured_account(c:&Connection,p:Platform,is_fixture:bool)->Result<Option<String>> {
    if let Some(a)=c.query_row("SELECT account FROM firefox_profiles WHERE lane=?1",[p.lane()],
        |r|r.get::<_,String>(0)).optional()? {return Ok(Some(a));}
    // A shared Firefox can serve several platforms; its owner's Bilibili UID cannot identify the others.
    let shared:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM browser_route_policy WHERE lane=?1 AND strategy='shared')",
        [p.lane()],|r|r.get(0))?;
    if !shared {return Ok(None);}
    let (count,account):(usize,Option<String>)=c.query_row("SELECT COUNT(DISTINCT account),MIN(account)
        FROM video_creator_targets WHERE platform=?1 AND fixture=?2",params![p.id(),is_fixture],|r|Ok((r.get(0)?,r.get(1)?)))?;
    ensure!(count<=1,"该平台有多个已登记账号，请由发布岗在统计业务配置中明确本班账号");
    Ok(account)
}

fn observe(app:&App,p:Platform,b:&Binding)->Result<Value> {
    let request=Read {platform:p,account:b.account.clone(),work_id:b.work_id.clone()};
    if let Some(stop)=request.stop(&app.db)? {return Ok(stop);}
    let c=connection(&app.db)?;
    let Some(account)=configured_account(&c,p,fixture(app))? else {return Ok(json!({"status":"account_unconfigured","navigation_sent":false}));};
    if account!=b.account {return Ok(json!({"status":"profile_account_mismatch","navigation_sent":false}));}
    let busy:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM firefox_slots WHERE lane=?1 AND state IN ('reserved','attached','human','reconcile'))",
        [p.lane()],|r|r.get(0))?;
    if busy {return Ok(json!({"status":"profile_reserved","navigation_sent":false}));}
    let Some((group,path,exe))=browser_routing::shared_profile(&c,p.lane())? else {
        return Ok(json!({"status":"shared_profile_unconfigured","navigation_sent":false}));
    };
    let base=app.firefox_observer.as_ref().context("没有受管 Firefox")?;
    let cfg=base.with_executable(&exe,&app.db)?;
    cfg.check_profile(&path,&app.db)?;
    let lock=OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(path.join(format!("yangmao-{}-metrics.lock",p.id())))?;
    if lock.try_lock().is_err() {return Ok(json!({"status":"profile_reserved","navigation_sent":false}));}
    let mut windows=app.shared_metrics.try_lock().map_err(|_|anyhow::anyhow!("共享统计窗口正在办理其他平台"))?;
    if windows.get(&group).map(|w|w.ended()).transpose()?.unwrap_or(false) { windows.remove(&group); }
    if let Some(stop)=request.stop(&app.db)? {return Ok(stop);}
    if !windows.contains_key(&group) {
        windows.insert(group.clone(),crate::firefox_observer::SharedMetricsObserver::start(cfg,path.clone())?);
    }
    let window=&windows[&group];
    ensure!(window.profile==path,"共享统计窗口的配置已变化");
    let result=window.creator(&app.db,request)?;
    if matches!(result["status"].as_str(),Some("login"|"login_required"|"challenge"|"verification_required"|"forbidden"|"rate_limit")) {
        c.execute("INSERT INTO firefox_account_stops(account,task,reason,evidence,at) VALUES(?1,0,?2,?3,?4)",
            params![b.account,result["status"].as_str(),format!("{} 创作后台访问停止{}",p.id(),
                result["http_status"].as_u64().map(|n|format!(" HTTP {n}")).unwrap_or_default()),now()])?;
    }
    Ok(result)
}

fn count(raw:&str)->Option<u64> {
    let raw=raw.trim();
    if raw.split(',').enumerate().any(|(i,s)|s.is_empty() || !s.bytes().all(|b|b.is_ascii_digit())
        || raw.contains(',') && (i==0 && s.len()>3 || i>0 && s.len()!=3)) {return None;}
    raw.replace(',',"").parse().ok()
}

fn finish(c:&mut Connection,p:Platform,day:&str,slot:&str,episode:&str,b:&Binding,fixture:bool,result:Value)->Result<Value> {
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let at=now();
    let scope=p.scope(fixture);
    let mut samples=vec![];
    let mut gaps=vec![];
    let mut original=Value::Null;
    if result["status"]=="observed" && result["account"]==b.account && result["work_id"]==b.work_id && result["period"]=="since_published" {
        let precision=if fixture {"creator_fixture_exact"} else {"creator_exact"};
        let evidence=serde_json::to_vec(&json!({"scope":scope,"business_day":day,"slot":slot,
            "episode":episode,"published_at":b.published_at,"observed_at":at,"observation":result}))?;
        let sha=format!("{:x}",Sha256::digest(&evidence));
        let age=(instant(&at).unwrap()-instant(&b.published_at).context("缺有效实发时间")?).num_minutes();
        let mut seen=BTreeSet::new();
        for metric in result["metrics"].as_array().into_iter().flatten() {
            let key=metric["metric"].as_str().unwrap_or_default();
            let label=metric["label"].as_str().unwrap_or_default();
            let raw=metric["raw"].as_str().unwrap_or_default();
            if !matches!(key,"video_views"|"thumbnail_impressions"|"unique_viewers"|"likes"|"comments")
                || label.is_empty() || !seen.insert(key) {continue;}
            let Some(value)=count(raw) else {gaps.push(json!({"metric":key,"reason":"not_an_exact_count"}));continue;};
            if samples.is_empty() {
                tx.execute("INSERT OR IGNORE INTO video_originals VALUES(?1,?2,?3,?4)",
                    params![sha,day,format!("{}-creator-visible.json",p.id()),evidence])?;
                let url=if p==Platform::Youtube {format!("https://youtu.be/{}",b.work_id)}else{String::new()};
                video_metrics::work(&tx,p.id(),&b.work_id,episode,&b.account,&url,&b.title,Some(&b.published_at))?;
                original=format!("/api/video-originals/{sha}").into();
            }
            let once=format!("{}|{}",at,slot);
            video_metrics::sample(&tx,p.id(),&b.work_id,key,&once,Some(&at),Some(age),precision,value,&sha)?;
            let unit=match key {"video_views"|"thumbnail_impressions"|"likes"=>"次","unique_viewers"=>"人",_=>"条"};
            tx.execute("INSERT INTO video_creator_sample_labels VALUES(?1,?2,?3,?4,?5,?6,?7,'since_published')",
                params![p.id(),b.work_id,key,once,label,unit,raw])?;
            samples.push(json!({"metric":key,"label":label,"raw":raw,"value":value,"unit":unit,
                "period":"since_published","observed_at":at,"precision":precision,"original_url":original}));
        }
        for key in if p==Platform::Youtube {
            &["video_views","thumbnail_impressions","unique_viewers"][..]
        } else {
            &["video_views","unique_viewers","likes","comments"][..]
        } {
            if !seen.contains(*key) {gaps.push(json!({"metric":key,"reason":"not_visible_on_this_surface"}));}
        }
    }
    let state=if samples.is_empty() {"partial"}else if fixture {"creator_fixture_observed"}else{"creator_observed"};
    let proof=json!({"scope":scope,"business_day":day,"slot":slot,"state":state,"target":{
        "episode":episode,"account":b.account,"work_id":b.work_id,"published_at":b.published_at},
        "result":{"status":result["status"],"navigation_sent":result["navigation_sent"],"navigations":result["navigations"],"managed_tab":result["managed_tab"],
            "stop":result["stop"],"http_status":result["http_status"],"reason":result["reason"]},
        "platforms":[{"platform":p.id(),"work_id":b.work_id,"status":if samples.is_empty() {
            result["status"].as_str().filter(|s|*s!="observed").unwrap_or("metrics_unconfirmed")}else{"sampled"},
            "samples":samples,"original_url":original,"missing_metrics":gaps}]});
    tx.execute("UPDATE video_collection_jobs SET state=?3,finished_at=?4,detail=?5 WHERE day=?1 AND slot=?2",
        params![day,slot,state,at,proof.to_string()])?;
    tx.commit()?;
    Ok(proof)
}

fn capture(app:&App,p:Platform,day:&str,slot:&str,episode:&str,b:&Binding,planned:Option<&str>)->Result<Value> {
    check_binding(p,episode,b)?;
    ensure!(fixture(app) || now().starts_with(day),"后台样本必须归实际北京时间业务日");
    let mut c=connection(&app.db)?;
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let fingerprint=format!("{:x}",Sha256::digest(serde_json::to_vec(b)?));
    if let Some((key,state,raw))=tx.query_row("SELECT r.fingerprint,j.state,j.detail FROM video_creator_runs r
        JOIN video_collection_jobs j USING(day,slot) WHERE r.day=?1 AND r.slot=?2",
        params![day,slot],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).optional()? {
        ensure!(key==fingerprint,"本班已冻结另一份作品证据");
        return Ok(json!({"deduplicated":true,"state":state,"receipt":raw.as_deref().map(serde_json::from_str::<Value>).transpose()?}));
    }
    let started=now();
    tx.execute("INSERT INTO video_collection_jobs(day,slot,due,scheduled_for,source_day,site,state,started_at)
        VALUES(?1,?2,?3,?3,?4,?5,'running',?6)",
        params![day,slot,planned.unwrap_or(&started),episode,format!("{}-creator",p.id()),started])?;
    tx.execute("INSERT INTO video_creator_runs VALUES(?1,?2,?3)",params![day,slot,fingerprint])?;
    tx.commit()?;
    let result=observe(app,p,b).unwrap_or_else(|e|json!({"status":"observer_error","reason":e.to_string()}));
    let receipt=finish(&mut c,p,day,slot,episode,b,fixture(app),result).or_else(|e|finish(&mut c,p,day,slot,episode,b,
        fixture(app),json!({"status":"sample_conflict","reason":e.to_string()})))?;
    Ok(json!({"deduplicated":false,"receipt":receipt}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capture {episode:String,run_key:String}

fn missing(status:&str)->Value {json!({"no_target":true,"status":status,"navigation_sent":false})}

fn preflight(c:&Connection,p:Platform,is_fixture:bool)->Result<Option<Value>> {
    let Some(account)=configured_account(c,p,is_fixture)? else {return Ok(Some(missing("account_unconfigured")));};
    if !p.account_valid(&account) {return Ok(Some(missing("account_identity_unconfirmed")));}
    if let Some(stop)=browser_work::held_for(c,&account,p.lane()).map_err(|e|anyhow::anyhow!("{}",e.1))? {
        let mut held=missing("account_stop");
        held["hold"]=stop;
        return Ok(Some(held));
    }
    Ok(None)
}

pub(crate) fn readiness(c:&Connection,p:Platform,app:&App)->Result<Value> {
    if let Some(status)=preflight(c,p,fixture(app))? {return Ok(status);}
    let target:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM video_creator_targets WHERE platform=?1 AND fixture=?2)",
        params![p.id(),fixture(app)],|r|r.get(0))?;
    if !target {return Ok(missing("no_bound_work"));}
    if browser_routing::shared_profile(c,p.lane())?.is_none() {return Ok(missing("shared_profile_unconfigured"));}
    Ok(json!({"status":"bound","navigation_sent":false}))
}

pub(crate) async fn capture_api(State(app):State<Arc<App>>,Route((day,p)):Route<(String,Platform)>,h:HeaderMap,
    Json(request):Json<Capture>)->ApiResult<Json<Value>> {
    same_host(&app,&h)?;
    valid_day(&day)?;
    valid_day(&request.episode)?;
    if !(1..=48).contains(&request.run_key.len()) || !safe_id(&request.run_key) {
        return Err(invalid(StatusCode::BAD_REQUEST,"手动采样键仅接受英数、短横线或下划线"));
    }
    let result=tokio::task::spawn_blocking(move||->Result<Value>{
        if !app.video_creator_live {return Ok(missing("not_enabled"));}
        let c=connection(&app.db)?;
        let Some(b)=load(&c,p,&request.episode,fixture(&app))? else {
            return Ok(preflight(&c,p,fixture(&app))?.unwrap_or_else(||missing("no_bound_work")));
        };
        capture(&app,p,&day,&format!("manual-{}-{}",p.id(),request.run_key),&request.episode,&b,None)
    }).await.map_err(anyhow::Error::from)?.map_err(error)?;
    Ok(Json(result))
}

pub(crate) fn scheduled(app:&App,p:Platform,day:&str,name:&str,planned:&str)->Result<Option<Value>> {
    if !app.video_creator_live {return Ok(None);}
    let c=connection(&app.db)?;
    if let Some(block)=preflight(&c,p,fixture(app))? {return Ok(Some(block));}
    let target=c.query_row("SELECT episode,body FROM video_creator_targets
        WHERE platform=?1 AND episode<=?2 AND fixture=?3 AND julianday(published)<=julianday(?4)
        ORDER BY episode DESC,julianday(published) DESC LIMIT 1",
        params![p.id(),day,fixture(app),planned],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
    let Some((episode,raw))=target else {return Ok(Some(missing("no_bound_work")));};
    Ok(Some(capture(app,p,day,&p.slot(name),&episode,&serde_json::from_str(&raw)?,Some(planned))?))
}

pub(crate) fn reconcile(c:&Connection,p:Platform,day:&str,name:&str,at:&str)->Result<Option<Value>> {
    let slot=p.slot(name);
    let prior=c.query_row("SELECT j.state,j.detail FROM video_collection_jobs j JOIN video_creator_runs r USING(day,slot)
        WHERE j.day=?1 AND j.slot=?2",params![day,slot],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).optional()?;
    let Some((state,raw))=prior else {return Ok(None);};
    if state=="running" {
        let receipt=json!({"scope":"reconciliation_only","slot":slot,"business_day":day,
            "result":{"status":"interrupted","reason":"上次采样结果待核，同班不再发起请求"}});
        c.execute("UPDATE video_collection_jobs SET state='interrupted',finished_at=?3,detail=?4 WHERE day=?1 AND slot=?2",
            params![day,slot,at,receipt.to_string()])?;
        return Ok(Some(json!({"state":"interrupted","receipt":receipt})));
    }
    Ok(Some(json!({"state":state,"receipt":raw.as_deref().map(serde_json::from_str::<Value>).transpose()?})))
}
