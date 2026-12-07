use super::*;
use crate::{browser_work,firefox_observer::IntakeTab,App};
use chrono::{FixedOffset,NaiveDate};
use rusqlite::TransactionBehavior;
use std::sync::{atomic::Ordering,Arc};

const NAME:&str="native-forum-w2-release.json";
const POLICY:&str="scripts/yangmao-forum-policy.json";

fn branch(s:&Source)->bool {matches!(s.1,"forum"|"reddit"|"hn"|"routine")}
fn host(s:&Source)->&str {s.2.strip_prefix("https://").and_then(|v|v.split('/').next()).unwrap_or("")}
fn clock()->DateTime<FixedOffset>{Utc::now().with_timezone(&FixedOffset::east_opt(28800).unwrap())}

fn root(app:&App,day:&str)->PathBuf {app.docs.join("runs").join(day).join("first-pass/morning")}

fn authority(app:&App,day:&str)->Result<Option<(String,Value)>>{
    let path=root(app,day).join(NAME);
    ensure!(!path.is_symlink(),"晨班让出原件不得是符号链接");
    if !path.try_exists()?{return Ok(None);}
    ensure!(path.canonicalize()?.starts_with(app.docs.canonicalize()?),"晨班让出原件越界");
    let raw=read(&path,128*1024)?;
    let v=value(&raw)?;
    let opening=DateTime::parse_from_rfc3339(&format!("{day}T07:30:00+08:00"))?;
    let ids=v["source_ids"].as_array().context("晨班让出缺来源编号")?;
    let mut seen=BTreeSet::new();
    ensure!(v["date"]==day && v["workflow"]=="information-morning" && v["previous_owner"]=="legacy-intake"
        && v["next_owner"]=="yangmao-ops" && v["role"]=="采集" && v["legacy_stopped_for_sources"]==true
        && v["no_requests_in_flight"]==true && v["released_by"].as_str().is_some_and(|s|!s.trim().is_empty())
        && v["released_at"].as_str().and_then(stamp).is_some_and(|t|t<opening && t<=Utc::now())
        && !ids.is_empty() && ids.iter().all(|id|id.as_str().is_some_and(|id|seen.insert(id)&&
            QUEUE.iter().any(|s|branch(s)&&s.0==id))),"晨班论坛/W2 让出不完整或超范围");
    Ok(Some((digest(&raw),v)))
}

pub(crate) fn release_status(c:&Connection,app:&App,day:&str)->Result<Value>{
    let mut q=c.prepare("SELECT DISTINCT grant_sha FROM native_round_source_grants WHERE day=?1")?;
    let known=q.query_map([day],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(match authority(app,day){
        Ok(Some((sha,doc))) if known.iter().all(|v|v==&sha)=>
            json!({"state":"released","sha256":sha,"source_ids":doc["source_ids"],"accepted":!known.is_empty()}),
        Ok(None) if known.is_empty()=>json!({"state":"legacy_owner"}),
        Ok(_)=>json!({"state":"authority_error","reason":"让出原件缺失或与冻结记录不一致；不得换方重跑"}),
        Err(e)=>json!({"state":"authority_error","reason":format!("{e:#}")}),
    })
}

pub(crate) fn available(c:&Connection,day:&str)->Result<bool>{
    Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM native_round_source_grants WHERE day=?1)",[day],|r|r.get(0))?)
}


pub(crate) fn inbox(c:&Connection,day:&str,v:&mut Value)->Result<()>{
    if !available(c,day)? {return Ok(());}
    let href=format!("/api/days/{day}/morning-round");
    let mut q=c.prepare("SELECT g.source,s.state FROM native_round_source_grants g
        LEFT JOIN native_round_stages s ON s.day=g.day AND s.source=g.source
        WHERE g.day=?1 ORDER BY COALESCE(s.ordinal,99),g.source")?;
    let rows=q.query_map([day],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?)))?;
    if let Some(items)=v["inbox"].as_array_mut(){
        for row in rows{
            let (id,status)=row?;
            let label=match status.as_deref() {
                None=>"已让出，尚未读取",Some("in_flight")=>"正在读首批",Some("receiving")=>"已有首批，继续读",
                Some("access_stop")=>"来源访问暂停",Some("interrupted")=>"请求结果未明，仅对账",
                Some("sampled")=>"已采样，待核",Some("local_evidence")=>"原件待核",Some("partial")=>"部分读到，待核",
                _=>"未读，缺项待核",
            };
            items.push(json!({"id":format!("morning-source-{id}"),"role":"采集","title":id,
                "summary":label,"status":label,"kind":"morning_source","fact_ids":[],"evidence":null,"source_href":href}));
        }
    }
    Ok(())
}

fn from_same_day(raw:&Value,field:&str,day:&str)->bool {
    raw[field].as_str().and_then(stamp).is_some_and(|t|t<=Utc::now() &&
        t.with_timezone(clock().offset()).date_naive().to_string()==day)
}

fn w1_disposition(c:&Connection,app:&App,day:&str)->Result<bool>{
    let pending:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM w1_groups WHERE day=?1 AND
        state IN ('claimed','released','in_flight'))",[day],|r|r.get(0))?;
    if pending{return Ok(false);}
    let taken:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM w1_release_head WHERE day=?1) AND NOT EXISTS
        (SELECT 1 FROM w1_groups WHERE day=?1 AND queued_ids<>'[]' AND state<>'settled')",[day],|r|r.get(0))?;
    if taken{return Ok(true);}
    let p=app.docs.join("sources/official/raw").join(format!("{day}-morning/index.json"));
    if !p.try_exists()?{return Ok(false);}
    let (_,v)=archived(&app.docs.canonicalize()?,&p)?;
    Ok(from_same_day(&v,"as_of_beijing",day) && from_same_day(&v,"completed_at",day) &&
        v["by_source"].as_array().is_some_and(|r|!r.is_empty()))
}

fn legacy_hold(app:&App,s:&Source,day:&str)->Result<Option<Value>>{
    let base=app.docs.join("runs");
    let base=base.canonicalize()?;
    let mut last_stop=None::<(DateTime<FixedOffset>,Value)>;
    let mut recovered=None;
    let mut files=vec![];
    for entry in fs::read_dir(&base)?{
        let entry=entry?;
        let name=entry.file_name();
        let Some(d)=name.to_str() else{continue;};
        if d>day||NaiveDate::parse_from_str(d,"%Y-%m-%d").is_err()||!entry.file_type()?.is_dir(){continue;}
        if s.1=="forum" {
            let mut dirs=vec![entry.path()];
            while let Some(dir)=dirs.pop(){
                for ch in fs::read_dir(dir)?{
                    let ch=ch?;
                    let kind=ch.file_type()?;
                    if kind.is_dir(){dirs.push(ch.path());}
                    else if kind.is_file() && ch.file_name().to_str().is_some_and(|n|
                        (n.starts_with("forum-page-")||n=="linux-do-welfare.json")&&n.ends_with(".json")){files.push(ch.path());}
                }
            }
        }else if s.1=="reddit" {
            for name in ["reddit-morning.json","first-pass/morning/reddit-fresh.json"]{
                let p=entry.path().join(name);
                if p.is_file(){files.push(p);}
            }
        }
    }
    for path in files {
        let (_,raw)=archived(&base,&path)?;
        let rows=raw.as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(&raw));
        for row in rows {
            let url=row["requested_url"].as_str().or_else(||row["url"].as_str())
                .or_else(||row["final_url"].as_str()).unwrap_or("");
            if !url.strip_prefix(&format!("https://{}",host(s))).is_some_and(|v|v.starts_with('/')){continue;}
            let Some(at)=row["observed_at"].as_str().and_then(stamp).filter(|t|*t<=Utc::now()) else{continue;};
            if row["outcome"]=="read" && !row["owner_recovery_evidence"].is_null() {
                if recovered.is_none_or(|t|t<at){recovered=Some(at);}
            }
            if matches!(row["http_status"].as_u64(),Some(401|403|407|429))||matches!(row["outcome"].as_str(),
                Some("access_stop"|"denied"|"forbidden"|"challenge"|"rate_limit"|"login")) {
                if last_stop.as_ref().is_none_or(|(t,_)|*t<at) {
                    last_stop=Some((at,json!({"source":"legacy_original","file":path,"observed_at":row["observed_at"],
                        "http_status":row["http_status"],
                        "reason":row["reason"].as_str().or_else(||row["denial"].as_str()).or_else(||row["outcome"].as_str())})));
                }
            }
        }
    }
    Ok(last_stop.filter(|(t,_)|recovered.is_none_or(|r|r<=*t)).map(|(_,v)|v))
}

fn tab(c:&Connection,app:&App,s:&Source)->Result<(IntakeTab,fs::File)>{
    let lane=if s.1=="forum"{"forum"}else{"reddit"};
    ensure!(crate::browser_routing::shared_profile(c,lane)?.is_none(),"来源未有专用 Firefox profile；不能借用别处的标签");
    let (path,account):(String,String)=c.query_row("SELECT profile,account FROM firefox_profiles WHERE lane=?1",[lane],
        |r|Ok((r.get(0)?,r.get(1)?))).optional()?.context("该来源尚未登记采集岗专用 Firefox")?;
    ensure!(browser_work::held_for(c,&account,lane).map_err(|e|anyhow::anyhow!("{}",e.1))?.is_none(),
        "原采集浏览器已登记有效访问停点");
    let profile=Path::new(&path).canonicalize()?;
    let roots=app.db.parent().context("工作台库目录无法确认")?.join("runtime").canonicalize()?;
    ensure!(profile.starts_with(&roots)&&profile!=roots,"采集只允许原运行目录下独立登记的 profile");
    let mut q=c.prepare("SELECT profile FROM firefox_profiles WHERE lane<>?1")?;
    for other in q.query_map([lane],|r|r.get::<_,String>(0))? {
        ensure!(Path::new(&other?).canonicalize().ok().as_ref()!=Some(&profile),"采集 profile 与其他业务重叠");
    }
    let busy:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM firefox_slots WHERE lane=?1
        AND state IN ('reserved','attached','human','reconcile'))",[lane],|r|r.get(0))?;
    ensure!(!busy,"原采集专窗当前有人持有");
    let lease=fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(profile.join("ops-native-intake.lock"))?;
    lease.try_lock().context("原采集专窗正在使用")?;
    let cfg=app.firefox_observer.as_ref().context("未启用受管 Firefox")?;
    let cfg=if let Some(exe)=crate::browser_routing::exclusive_executable(c,lane)?{
        cfg.with_executable(&exe,&app.db)?
    }else{cfg.clone()};
    Ok((IntakeTab::native(cfg,profile,&format!("https://{}",host(s)))?,lease))
}

fn request(c:&mut Connection,app:&App,day:&str,idx:usize,s:&Source,g:&str,tab:&mut IntakeTab,
           url:&str,kind:&str,refs:&mut Vec<String>,interval:u64)->Result<Value>{
    let last:Option<String>=c.query_row("SELECT at FROM native_round_requests WHERE day=?1 AND url LIKE ?2
        ORDER BY at DESC LIMIT 1",params![day,format!("https://{}/%",host(s))],|r|r.get(0)).optional()?;
    if let Some(at)=last.as_deref().and_then(stamp){
        let wait=(at+chrono::Duration::seconds(interval as i64)).signed_duration_since(Utc::now());
        if let Ok(wait)=wait.to_std(){thread::sleep(wait.min(Duration::from_secs(interval)));}
    }
    ensure!(clock().date_naive().to_string()==day && authority(app,day)?.is_some_and(|(sha,_)|sha==g),
        "跨业务日或原授权已变化；未发送请求");
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n=tx.execute("INSERT OR IGNORE INTO native_round_requests VALUES(?1,?2,?3,'in_flight',?4,NULL)",
        params![day,s.0,url,Utc::now().to_rfc3339()])?;
    ensure!(n==1,"该来源地址已访问或结果未决，不能重发");
    tx.commit()?;
    tab.open_native(url)?;
    let mut raw=read_page(tab,url,kind)?;
    raw["expected_url"]=url.into();
    raw["observed_at"]=Utc::now().to_rfc3339().into();
    let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id=save(&tx,day,s,"native",url,&serde_json::to_vec(&raw)?)?;
    tx.execute("UPDATE native_round_requests SET state='observed',raw=?4 WHERE day=?1 AND source=?2 AND url=?3",
        params![day,s.0,url,id])?;
    refs.push(id);
    if raw["stop"].is_string() {
        tx.execute("INSERT INTO native_round_site_holds VALUES(?1,?2,?3) ON CONFLICT(origin) DO UPDATE
            SET at=excluded.at,body=excluded.body",params![host(s),Utc::now().to_rfc3339(),raw.to_string()])?;
    }
    write_stage(&tx,day,idx,s,"receiving",&json!({"state":"receiving","mode":"native","raw":refs,
        "last_batch":if refs.len()==1{"first"}else{"incremental"},"new_request":true}))?;
    tx.commit()?;
    Ok(raw)
}

fn topic(s:&Source,url:&str)->bool{
    let Some(path)=url.strip_prefix(&format!("https://{}/",host(s))) else{return false;};
    let digit=|v:&str|!v.is_empty()&&v.bytes().all(|x|x.is_ascii_digit());
    if host(s)=="www.v2ex.com" {return path.strip_prefix("t/").is_some_and(digit);}
    if host(s)=="linux.do" {
        return path.strip_prefix("t/").is_some_and(|v|v.rsplit_once('/').is_some_and(|(slug,id)|!slug.is_empty()&&!slug.contains('/')&&digit(id)));
    }
    let mut parts=path.split('/');
    parts.next()==Some("r")&&parts.next().is_some_and(|r|r.eq_ignore_ascii_case(s.0))&&
        parts.next()==Some("comments")&&parts.next().is_some_and(|id|!id.is_empty()&&id.bytes().all(|b|b.is_ascii_alphanumeric()))
        && !url.contains(['?','#'])
}

fn stage(c:&mut Connection,app:&App,day:&str,idx:usize,s:&Source,g:&str,refs:&mut Vec<String>,
         settings:&crate::task_parameters::ForumW2)->Result<Value>{
    if s.1=="routine" {
        let run=app.docs.join("runs").join(day);
        let p=root(app,day).join("w2-checks.json");
        if p.is_file() {
            let (_,v)=archived(&run.canonicalize()?,&p)?;
            let lane=&v[s.0];
            if lane["outcome"]=="read"&&from_same_day(lane,"observed_at",day) &&
                lane["scope"].as_str().is_some_and(|v|!v.trim().is_empty()) {
                if let Some(link)=lane["receipt"].as_str() {
                    let target=run.join(link);
                    ensure!(!Path::new(link).is_absolute()&&target.canonicalize()?!=p.canonicalize()?,
                        "常规搜索须有独立的当日原件");
                    let (raw,_)=archived(&run.canonicalize()?,&target)?;
                    refs.push(save(c,day,s,"native_local_evidence",s.2,&raw)?);
                    return Ok(json!({"state":"local_evidence","scope":lane["scope"],"new_request":false}));
                }
            }
        }
        return Ok(json!({"state":"not_read","reason":"缺当天核准搜索原件，搜索供应方尚未接到新台","new_request":false}));
    }
    let held:Option<String>=c.query_row("SELECT body FROM native_round_site_holds WHERE origin=?1",[host(s)],|r|r.get(0)).optional()?;
    if let Some(hold)=held {return Ok(json!({"state":"access_stop","hold":value(hold.as_bytes())?,"new_request":false}));}
    if let Some(hold)=legacy_hold(app,s,day)? {return Ok(json!({"state":"access_stop","hold":hold,"new_request":false}));}
    let unresolved:Option<(String,String,String)>=c.query_row(
        "SELECT day,source,at FROM native_round_requests
        WHERE url LIKE ?1 AND state='in_flight' ORDER BY at DESC LIMIT 1",
        [format!("https://{}/%",host(s))],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    if let Some((previous,source,at))=unresolved{
        return Ok(json!({"state":"not_read","reason":"同站上一请求未对账，不发新请求",
            "awaiting_reconciliation":{"day":previous,"source":source,"at":at},"new_request":false}));
    }
    let forum_limits=if s.1=="forum"{
        let site=app.docs.parent().and_then(Path::parent).context("缺原采集项目")?;
        let policy_path=site.join(POLICY).canonicalize()?;
        ensure!(policy_path.starts_with(site.canonicalize()?),"论坛预算原件越界");
        let policy=value(&read(&policy_path,64*1024)?)?;
        let node=&policy["nodes"][s.2];
        let pick=|key:&str,max|node[key].as_u64().filter(|n|(1..=max).contains(n));
        let (pages,topics):(u64,u64)=c.query_row("SELECT
            count(*) FILTER(WHERE instr(url,'/t/')=0),count(*) FILTER(WHERE instr(url,'/t/')>0)
            FROM native_round_requests WHERE day=?1 AND (source='linux-do-welfare' OR source LIKE 'v2ex-%')",[day],
            |r|Ok((r.get(0)?,r.get(1)?)))?;
        let pages=settings.forum_page_limit.saturating_sub(pages);
        let topics=settings.forum_topic_limit.saturating_sub(topics);
        if pages==0{return Ok(json!({"state":"not_read","reason":"forum_round_listing_budget","new_request":false}));}
        Some((pick("listing_pages",100).context("论坛节点缺有效列表预算")?.min(pages),
            pick("topic_visits",100).context("论坛节点缺有效详情预算")?.min(topics),
            pick("seconds",1800).context("论坛节点缺有效时限")?))
    }else{None};
    let (mut tab,_lease)=tab(c,app,s)?;
    let get=|c:&mut Connection,tab:&mut IntakeTab,url:&str,kind:&str,refs:&mut Vec<String>|
        request(c,app,day,idx,s,g,tab,url,kind,refs,settings.request_interval_seconds);
    let kind=match s.1 {"forum"=>"native:forum","reddit"=>"reddit",_=>"native:hn"};
    let mut page=get(c,&mut tab,s.2,kind,refs)?;
    if page["stop"].is_string(){return Ok(json!({"state":"access_stop","stop":page["stop"]}));}
    if s.1=="hn" {
        let n=page["stories"].as_array().map_or(0,Vec::len);
        return Ok(json!({"state":if n>0{"sampled"}else{"partial"},"stories":n,
            "coverage_scope":"HN newest listing sample; no brand search claim"}));
    }
    if s.1=="reddit" {
        let posts=page["posts"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let mut detailed=0;
        for link in posts.iter().filter_map(|v|v["url"].as_str()).filter(|u|topic(s,u))
            .collect::<BTreeSet<_>>().into_iter().take(settings.reddit_topic_limit as usize) {
            let raw=get(c,&mut tab,link,"reddit_topic",refs)?;
            if raw["stop"].is_string(){return Ok(json!({"state":"access_stop","stop":raw["stop"],"bodies":detailed}));}
            if raw["body"].as_str().is_some_and(|text|!text.trim().is_empty()){detailed+=1;}
        }
        return Ok(json!({"state":if detailed>0&&detailed==posts.len(){"sampled"}else{"partial"},
            "listed":posts.len(),"bodies":detailed,"coverage_scope":"registered /new/ page and visible topic sample; no full comment or window claim"}));
    }
    let (page_limit,visits,seconds)=forum_limits.context("未冻结论坛预算")?;
    let start=Instant::now();
    let (lower,upper)=x_source::bounds(day)?;
    let mut items=BTreeMap::new();
    let mut pages=0;
    let mut unknown=0;
    let mut seen=BTreeSet::new();
    let mut reason="listing_budget";
    while pages<page_limit && start.elapsed().as_secs()<seconds {
        let Some(rows)=page["items"].as_array().filter(|x|!x.is_empty())else{reason="listing_unconfirmed";break;};
        let key=rows.iter().filter_map(|r|r["url"].as_str()).collect::<BTreeSet<_>>();
        if key.is_empty()||!seen.insert(key.iter().map(|s|s.to_string()).collect::<Vec<_>>()){reason="repeated_listing";break;}
        pages+=1;
        for row in rows {
            let url=row["url"].as_str().filter(|u|topic(s,u));
            match (url,row["active_at"].as_str().and_then(stamp)) {
                (Some(url),Some(at)) if at>lower&&at<=upper=>{items.insert(url.to_owned(),row.clone());},
                (Some(_),Some(_))=>{},
                _=>unknown+=1,
            }
        }
        let next = page["next"].as_str().filter(|u|u.strip_prefix(s.2).and_then(|x|x.strip_prefix("?p="))
            .and_then(|n|n.parse::<u64>().ok())==Some(pages+1));
        let Some(next)=next else{reason=if page["tail"]==true{"visible_listing_tail"}else{"continuity_not_proven"};break;};
        if pages==page_limit || start.elapsed().as_secs()>=seconds{break;}
        page=get(c,&mut tab,next,"native:forum",refs)?;
        if page["stop"].is_string(){return Ok(json!({"state":"access_stop","stop":page["stop"],"listing_pages":pages}));}
        if page["page"].as_u64()!=Some(pages+1){reason="page_marker_mismatch";break;}
    }
    let mut read=0;
    for (link,listing) in items.iter().take(visits as usize) {
        if start.elapsed().as_secs()>=seconds{break;}
        let raw=get(c,&mut tab,link,"native:topic",refs)?;
        if raw["stop"].is_string(){return Ok(json!({"state":"access_stop","stop":raw["stop"],"topic_bodies":read}));}
        let count=listing["reported_replies"].as_str().and_then(|s|s.trim().parse::<usize>().ok());
        if raw["body"].as_str().is_some_and(|v|!v.trim().is_empty()) && raw["body_truncated"]!=true &&
            count.is_some_and(|n|n==0 || raw["replies"].as_array().is_some_and(|v|!v.is_empty())){read+=1;}
    }
    Ok(json!({"state":"partial","reason":reason,"listing_pages":pages,"window_topics":items.len(),
        "topic_bodies":read,"missing_time_or_identity":unknown,"window_proven":false}))
}

pub(crate) fn tick(app:&Arc<App>)->Result<()> {
    if !app.forum_w2_native||app.round_source_busy.load(Ordering::Acquire)||app.w1_busy.load(Ordering::Acquire){return Ok(());}
    let now=clock();
    let day=now.date_naive().to_string();
    let cutoff=chrono::NaiveTime::from_hms_opt(7,30,0).unwrap();
    let mut c=crate::connection(&app.db)?;
    c.execute("UPDATE native_round_stages AS s SET state='interrupted',body=json_set(body,'$.state','interrupted',
        '$.reason','上一步可能已发送；原件保留，只对账不重发','$.request_outcome_unknown',json('true'))
        WHERE s.state IN ('receiving','in_flight') AND EXISTS(SELECT 1 FROM native_round_requests r
        WHERE r.day=s.day AND r.source=s.source AND r.state='in_flight')",[])?;
    c.execute("UPDATE native_round_stages AS s SET
        state=CASE WHEN s.state='receiving' THEN 'partial' ELSE 'not_read' END,
        body=json_set(body,'$.state',CASE WHEN s.state='receiving' THEN 'partial' ELSE 'not_read' END,
        '$.reason','服务中断；无未决请求，保留已读原件', '$.request_outcome_unknown',json('false'))
        WHERE s.state IN ('receiving','in_flight') AND EXISTS(SELECT 1 FROM native_round_source_grants g
        WHERE g.day=s.day AND g.source=s.source)",[])?;
    if now.time()<cutoff{return Ok(());}
    let Some((sha,doc))=authority(app,&day)? else{return Ok(());};
    if now.time()<cutoff+chrono::Duration::minutes(15) {
        let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let conflict:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM native_round_source_grants WHERE day=?1 AND grant_sha<>?2)",
            params![day,sha],|r|r.get(0))?;
        if conflict{return Ok(());}
        crate::task_parameters::freeze_forum_w2(&tx,&day)?;
        for id in doc["source_ids"].as_array().unwrap() {
            tx.execute("INSERT OR IGNORE INTO native_round_source_grants VALUES(?1,?2,?3,?4)",
                params![day,id.as_str(),sha,doc.to_string()])?;
        }
        tx.commit()?;
    }
    for (idx,s) in QUEUE.iter().enumerate().filter(|(_,s)|branch(s)) {
        let eligible:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM native_round_source_grants g
            LEFT JOIN native_round_stages s ON s.day=g.day AND s.source=g.source
            WHERE g.day=?1 AND g.source=?2 AND g.grant_sha=?3 AND s.state IS NULL)",params![day,s.0,sha],|r|r.get(0))?;
        if !eligible{continue;}
        if s.1!="forum"&&!w1_disposition(&c,app,&day)?{return Ok(());}
        let (parameter_version,settings)=crate::task_parameters::for_day(&c,&day)?;
        write_stage(&c,&day,idx,s,"in_flight",&json!({"state":"in_flight","mode":"native","authorization_sha256":sha,
            "parameter_version":parameter_version,"source_id":s.0,"started_at":Utc::now().to_rfc3339()}))?;
        app.round_source_busy.store(true,Ordering::Release);
        let owner=app.clone();
        thread::Builder::new().name("morning-source".into()).spawn(move||{
            let app=owner;
            let result=(||->Result<()> {
                let mut c=crate::connection(&app.db)?;
                let mut refs=vec![];
                let mut body=match stage(&mut c,&app,&day,idx,s,&sha,&mut refs,&settings) {
                    Ok(body)=>body,
                    Err(e)=>{
                        let unknown:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM native_round_requests
                            WHERE day=?1 AND source=?2 AND state='in_flight')",params![day,s.0],|r|r.get(0))?;
                        json!({"state":if unknown{"interrupted"}else if refs.is_empty(){"not_read"}else{"partial"},
                            "reason":format!("{e:#}"),"request_outcome_unknown":unknown,
                            "new_request":if unknown{Value::Null}else{json!(!refs.is_empty())}})
                    }
                };
                body["mode"]=Value::String(if body["state"]=="local_evidence"{"local_reuse"}else{"native"}.into());
                body["raw"]=json!(refs);
                body["first_batch_count"]=json!(usize::from(!refs.is_empty()));
                body["incremental_count"]=json!(refs.len().saturating_sub(1));
                body["authorization_sha256"]=json!(sha);
                body["parameter_version"]=json!(parameter_version);
                body["finished_at"]=Utc::now().to_rfc3339().into();
                write_stage(&c,&day,idx,s,body["state"].as_str().unwrap_or("partial"),&body)
            })();
            if let Err(e)=result{eprintln!("论坛/W2 原班回执未落：{e:#}");}
            app.round_source_busy.store(false,Ordering::Release);
        }).inspect_err(|_|app.round_source_busy.store(false,Ordering::Release))?;
        break;
    }
    Ok(())
}

pub(crate) fn x_inputs()->Value{
    json!({"planned_list_ids":QUEUE.iter().filter(|s|s.1=="x").map(|s|s.0).collect::<Vec<_>>(),
        "native_worker":"single-list observation only","required_for_six":"real per-list leases, same-window checkpoints and raw coverage; never archives or fixtures"})
}

pub(crate) async fn route(axum::extract::State(app):axum::extract::State<Arc<App>>,
    axum::extract::Path(day):axum::extract::Path<String>,h:axum::http::HeaderMap)
    ->crate::ApiResult<axum::Json<Value>>{
    crate::same_host(&app,&h)?;
    crate::valid_day(&day)?;
    let c=crate::connection(&app.db)?;
    let mut v=view(&c,&day)?;
    let mut q=c.prepare("SELECT source,url,state,at,raw FROM native_round_requests
        WHERE day=?1 ORDER BY at,source,url").map_err(anyhow::Error::from)?;
    let events=q.query_map([&day],|r|Ok(json!({"source":r.get::<_,String>(0)?,"url":r.get::<_,String>(1)?,
        "state":r.get::<_,String>(2)?,"at":r.get::<_,String>(3)?,
        "receipt":r.get::<_,Option<String>>(4)?.map(|id|format!("/api/days/{day}/native-material/{id}"))})))
        .map_err(anyhow::Error::from)?;
    v["request_ledger"]=json!(events.collect::<rusqlite::Result<Vec<_>>>().map_err(anyhow::Error::from)?);
    v["engine_enabled"]=json!(app.forum_w2_native);
    v["release_state"]=release_status(&c,&app,&day)?;
    v["w1_disposition_checked"]=json!(w1_disposition(&c,&app,&day)?);
    if available(&c,&day)?{
        let (version,parameters)=crate::task_parameters::for_day(&c,&day)?;
        v["frozen_parameters"]=json!({"version":version,"parameters":parameters});
    }
    Ok(axum::Json(v))
}
