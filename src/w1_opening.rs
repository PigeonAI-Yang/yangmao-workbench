use anyhow::{ensure, Context, Result};
use chrono::{DateTime, FixedOffset, NaiveDate};
use serde_json::{json, Value};
use std::{collections::{BTreeMap, BTreeSet}, fs, path::Path};

pub(crate) fn key(url: &str) -> Result<String> {
    let rest=url.strip_prefix("https://").context("W1 来源不是 HTTPS")?;
    let rest=rest.split('#').next().unwrap_or_default();
    let (path,query)=rest.split_once('?').unwrap_or((rest,""));
    let (host, tail)=path.split_once('/').unwrap_or((path,""));
    ensure!(!host.is_empty() && !host.contains(['@','\\']) &&
        !host.chars().any(char::is_whitespace), "W1 来源域名无效");
    let mut pairs=form_urlencoded::parse(query.as_bytes())
        .filter(|(name,_)|!name.to_ascii_lowercase().starts_with("utm_")).collect::<Vec<_>>();
    pairs.sort_unstable();
    let query=form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish();
    Ok(format!("https://{}/{}{}",host.to_ascii_lowercase(),tail.trim_end_matches('/'),
        if query.is_empty(){String::new()}else{format!("?{query}")}))
}

fn local(root:&Path,path:&Path,max:u64)->Result<Vec<u8>> {
    let path=path.canonicalize()?;
    let meta=path.metadata()?;
    ensure!(path.starts_with(root)&&meta.is_file()&&meta.len()<=max,"W1 输入超出登记目录或大小");
    Ok(fs::read(path)?)
}

fn read_json(root:&Path,path:&Path)->Result<(Value,String)> {
    let bytes=local(root,path,5*1024*1024)?;
    Ok((serde_json::from_str(std::str::from_utf8(&bytes)?.trim_start_matches('\u{feff}'))?,super::morning_w1::sha(&bytes)))
}

fn timestamp(v:&Value)->Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok()
}

fn date(v:&Value)->Result<NaiveDate> {
    Ok(NaiveDate::parse_from_str(v.as_str().context("缺目录日期")?,"%Y-%m-%d")?)
}

fn optional_end(row:&Value,field:&str,path:&str,id:&str)->Result<Option<NaiveDate>> {
    row.get(field)
        .filter(|v|!v.is_null() && v.as_str()!=Some(""))
        .map(|v|date(v).with_context(||format!("W1 目录 {path} 的 {id}.{field} 不是有效日期")))
        .transpose()
}

fn input_json(site:&Path,config:&Value,field:&str,inputs:&mut BTreeMap<String,String>)->Result<(Value,String)> {
    let loc=config[field].as_str().with_context(||format!("W1 注册表缺 {field}"))?;
    let (value,sha)=read_json(site,&site.join(loc))?;
    inputs.insert(loc.into(),sha);
    Ok((value,loc.into()))
}

fn source_type(config:&Value,url:&str)->&'static str {
    let rest=url.trim_start_matches("https://");
    let host=rest.split(['/', '?', '#']).next().unwrap_or_default();
    if config["third_party_hosts"].as_array().is_some_and(|hosts|hosts.iter().any(|v|v==host)) {
        "third_party"
    }else if matches!(host,"x.com"|"twitter.com"){"social_evidence"}
    else if [".jpg",".jpeg",".png",".webp",".gif",".mp4"].iter().any(|x|url.split(['?','#']).next().unwrap_or_default()
        .to_ascii_lowercase().ends_with(x)){"media_evidence"}
    else{"catalog_evidence"}
}

fn card_sources(config:&Value,section:&str,card:&Value,path:&str,day:NaiveDate)->Result<Vec<Value>> {
    let id=card["id"].as_str().context("目录卡缺编号")?;
    let state=if section!="free-ai" {"current"} else if card["status"]=="archived" ||
        optional_end(card,"end",path,id)?.is_some_and(|d|day>=d) {"archived"}
    else if card["status"]!="verified" || card.get("reviewed").map(date).transpose()?.is_some_and(|d|d>day) {"lead"}
    else if !present(&card["roundGuide"]) && card.get("recheck").map(date).transpose()?.is_none_or(|d|day>=d) {"recheck_due"}
    else {"current"};
    let guidance=["action","region"].into_iter().flat_map(|k|card[k].as_array().into_iter().flatten())
        .filter_map(Value::as_str).collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    let access=config["entry_access"][id].as_str().unwrap_or_else(||{
        if ["客户端","桌面端","desktop app","mobile app","pc app"].iter().any(|x|guidance.contains(x)){"client"}
        else if ["登录","实名","绑卡","领用","sign in","log in","account","console"].iter().any(|x|guidance.contains(x)){"account"}
        else{"public_or_unspecified"}
    });
    let mut out=vec![];
    for (field,kind) in [("source","evidence"),("entry","entry")] {
        if let Some(url)=card[field].as_str().filter(|u|u.starts_with("https://")) {
            let mut v=json!({"id":format!("{section}:{id}:{kind}"),"directory":section,"kind":kind,
                "url":url,"catalog":path,"card_state":state});
            if kind=="evidence" {
                v["source_type"]=source_type(config,url).into();
                v["claim_access"]=access.into();
                v["last_catalog_review"]=card.get("reviewed").unwrap_or(&card["checked"]).clone();
            } else {v["access"]=access.into();}
            out.push(v);
        }
    }
    Ok(out)
}

fn present(v:&Value)->bool {
    match v {Value::Null=>false,Value::Bool(b)=>*b,Value::String(s)=>!s.is_empty(),
        Value::Array(a)=>!a.is_empty(),Value::Object(o)=>!o.is_empty(),Value::Number(_)=>true}
}

fn at_or_before(v:&Value,as_of:DateTime<FixedOffset>)->bool {
    timestamp(v).is_some_and(|t|t<=as_of && t.with_timezone(as_of.offset()).date_naive()==as_of.date_naive())
}

fn locator(site:&Path,path:&Path)->String {
    path.strip_prefix(site).unwrap_or(path).to_string_lossy().replace('\\',"/")
}

fn directory_snapshots(site:&Path,run:&Path,as_of:DateTime<FixedOffset>)->Result<Vec<Value>> {
    let mut files=vec![];
    if !run.try_exists()? {return Ok(vec![]);}
    for folder in fs::read_dir(run)? {
        let folder=folder?;
        let name=folder.file_name();
        let name=name.to_string_lossy();
        let ext=if matches!(&*name,"directory-source-snapshots"|"workbuddy-credits"){"json"}
            else if name=="plans-fetch" || name.starts_with("free-ai-fetch") {"txt"} else {continue};
        let dir=folder.path().canonicalize()?;
        ensure!(dir.starts_with(site),"W1 目录快照路径超出原项目");
        if !dir.is_dir(){continue;}
        for item in fs::read_dir(dir)?{
            let p=item?.path();
            if p.extension().is_some_and(|s|s==ext){files.push(p);}
        }
    }
    files.sort_unstable();
    let mut results=vec![];
    for path in files {
        let loc=locator(site,&path);
        if path.extension().is_some_and(|s|s=="json") {
            let (v,digest)=read_json(site,&path)?;
            let Some(url)=v["url"].as_str().or_else(||v["source"].as_str()).filter(|u|u.starts_with("https://")) else{continue;};
            if !at_or_before(&v["observed_at"],as_of){continue;}
            let code=v.get("http_status").filter(|v|!v.is_null()).unwrap_or(&v["status"]);
            let code=code.as_u64().or_else(||code.as_str()?.parse().ok());
            let blocked=matches!(code,Some(401|403|407|429)) ||
                matches!(v["outcome"].as_str(),Some("auth_required"|"challenge"|"denied"|"access_denied"|"rate_limited"|"rate_limit"));
            if !blocked && (code!=Some(200)||!["body","snippets","activity_terms"].iter().any(|field|present(&v[*field]))){continue;}
            results.push(json!({"url":url,"final_url":v.get("final_url").unwrap_or(&v["resolved"]),
                "http_status":code,"path":loc,"sha256":digest,"observed_at":v["observed_at"],
                "status":if blocked{"owner_blocked"}else if v["outcome"]=="partial"||v["truncated"]==true{"partial"}else{"body_available"}}));
        } else {
            let bytes=local(site,&path,5*1024*1024)?;
            let input=String::from_utf8_lossy(&bytes);
            let seen=input.lines().find_map(|line|line.strip_prefix("host=")?.split_once(" fetched=")
                .map(|(_,v)|v.split_whitespace().next().unwrap_or_default()));
            let Some(seen)=seen else {continue;};
            if !at_or_before(&json!(seen),as_of){continue;}
            let receipt=super::morning_w1::sha(&bytes);
            let lines=input.lines().collect::<Vec<_>>();
            let header=|line:&str|->Option<(String,u64,String)>{
                let p=line.strip_prefix("=== ")?;
                let mut p=p.split_whitespace();
                Some((p.next()?.strip_prefix("https://").map(|u|format!("https://{u}"))?,
                    p.next()?.strip_prefix("status=")?.parse().ok()?,p.next()?.strip_prefix("final=")?.into()))
            };
            for (i,line) in lines.iter().enumerate(){
                let Some((url,code,final_url))=header(line) else{continue;};
                let blocked=matches!(code,401|403|407|429);
                if !blocked && (code!=200 || !lines[i+1..].iter().take_while(|s|!s.starts_with("=== ")).any(|l|!l.trim().is_empty())){continue;}
                results.push(json!({"url":url,"final_url":final_url,"http_status":code,"path":loc,"sha256":receipt,
                    "line":i+1,"observed_at":seen,"status":if blocked{"owner_blocked"}else{"body_available"}}));
            }
        }
    }
    Ok(results)
}

pub(crate) fn observed_snapshots(root:&Path,day:&str)->Result<Vec<Value>> {
    let site=root.parent().and_then(Path::parent).context("缺 W1 原项目根目录")?.canonicalize()?;
    let offset=FixedOffset::east_opt(28800).unwrap();
    let now=chrono::Utc::now().with_timezone(&offset);
    let expected=NaiveDate::parse_from_str(day,"%Y-%m-%d")?;
    let end=expected.and_hms_opt(23,59,59).unwrap().and_local_timezone(offset).single().unwrap();
    let at=now.min(end);
    if at.date_naive()!=expected{return Ok(vec![]);}
    directory_snapshots(&site,&root.join("runs").join(day),at)
}

fn saved_plans(site:&Path,config:&Value,run:&Path,as_of:DateTime<FixedOffset>,sources:&mut Vec<Value>)->Result<Option<Value>> {
    let path=run.join("plans-public.html");
    let Ok(meta)=path.metadata() else{return Ok(None);};
    let modified=DateTime::<chrono::Utc>::from(meta.modified()?);
    if modified>as_of || modified.with_timezone(as_of.offset()).date_naive()!=as_of.date_naive(){return Ok(None);}
    let raw=local(site,&path,5*1024*1024)?;
    let html=std::str::from_utf8(&raw)?;
    let loc=locator(site,&path);
    // Only the registered site's saved supplemental table has this route and marker.
    if let Some(section)=html.split_once("<section class=\"ym-planextra\">").and_then(|(_,s)|s.split_once("</section>").map(|(s,_)|s)){
        for row in section.split("<tr>").skip(1) {
            let Some((_,links))=row.split_once("href=\"/plans/") else{continue;};
            let Some((slug,tail))=links.split_once('"') else{continue;};
            if slug.is_empty() || !slug.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_'){continue;}
            let Some((_,start))=tail.split_once("href=\"https://") else{continue;};
            let Some((external,_))=start.split_once('"') else{continue;};
            let url=format!("https://{}",external.replace("&amp;","&").replace("&#x27;","'"));
            sources.push(json!({"id":format!("plans:{slug}:d1-evidence"),"directory":"plans","kind":"d1-evidence",
                "url":url,"catalog":loc,"card_state":"current","source_type":source_type(config,&url)}));
        }
    }
    Ok((html.contains("<article class=\"ym-plan\"")||html.contains("<section class=\"ym-planextra\">")).then(||
        json!({"path":loc,"status":"body_available","observed_at":modified.to_rfc3339(),
            "observed_at_basis":"saved_file_mtime","sha256":super::morning_w1::sha(&raw)})))
}

fn choose(row:&Value,at:DateTime<FixedOffset>)->Result<&'static str> {
    let day=at.date_naive();
    if row["directory"].is_string(){
        if row["card_state"]=="archived"{return Ok("archived");}
        if row["card_state"]=="lead"{return Ok("lead");}
        if row["kind"]=="entry"{return Ok(match row["access"].as_str(){
            Some("account")=>"account_required",Some("client")=>"client_required",_=>"entry_reference"});}
        if matches!(row["source_type"].as_str(),Some("third_party"|"social_evidence"|"media_evidence")){return Ok("evidence_reference");}
    }
    let mut state="selected";
    if row["kind"]=="campaign" {
        let time=|k:&str|->Result<Option<DateTime<FixedOffset>>>{
            row.get(k).map(|v|timestamp(v).with_context(||format!("来源 {} 的 {k} 缺有效时区时间",row["id"]))).transpose()
        };
        if row["status"]=="lead"{return Ok("lead");}
        if row["status"]=="closed"{return Ok("closed");}
        if time("starts_at")?.is_some_and(|t|at<t){return Ok("upcoming");}
        if time("ends_at")?.is_some_and(|t|at>=t){return Ok("expired");}
        if row.get("scan_through").map(date).transpose()?.is_some_and(|d|day>d){return Ok("published_window_passed");}
        if row.get("review_on").map(date).transpose()?.is_some_and(|d|day>=d){state="deadline_review_due";}
        else {ensure!(["ends_at","scan_through","review_on"].iter().any(|k|row.get(*k).is_some()),"活动缺截止或复核日期");}
    }
    Ok(if row["access"]=="account"{"account_required"}else{state})
}

pub(crate) fn select(root:&Path,at:DateTime<FixedOffset>)->Result<Value> {
    let site=root.parent().and_then(Path::parent).context("缺 W1 原项目根目录")?.canonicalize()?;
    let day=at.date_naive();
    let run=root.join("runs").join(day.to_string());
    let register_path="docs/operations/sources/official/register.json";
    let (register,digest)=read_json(&site,&site.join(register_path))?;
    let mut inputs=BTreeMap::from([(register_path.to_owned(),digest)]);
    let mut sources=register["sources"].as_array().context("W1 来源注册表缺 sources")?.clone();
    let config=&register["directories"];
    ensure!(config.is_object(),"W1 来源注册表缺目录配置");
    let mut aliases=BTreeMap::new();
    let mut variants=BTreeMap::<String,BTreeSet<String>>::new();
    for s in &sources {
        let canonical=key(s["url"].as_str().context("W1 注册源缺网址")?)?;
        for url in s["aliases"].as_array().into_iter().flatten(){
            let raw=url.as_str().context("无效来源别名")?;
            ensure!(aliases.insert(key(raw)?,canonical.clone()).is_none_or(|p|p==canonical),"网址别名指向不同来源");
            variants.entry(canonical.clone()).or_default().insert(raw.to_owned());
        }
    }
    let canonical=|u:&str|->Result<String>{let k=key(u)?;Ok(aliases.get(&k).cloned().unwrap_or(k))};
    for (section,field) in [("free-ai","free_ai_catalog"),("plans","plans_catalog")] {
        let (cards,path)=input_json(&site,config,field,&mut inputs)?;
        for card in cards.as_array().context("W1 目录配置不是卡片列表")?{
            sources.extend(card_sources(config,section,card,&path,day)?);
        }
    }
    let (follow,path)=input_json(&site,config,"free_ai_followup",&mut inputs)?;
    for (id,item) in follow.as_object().context("免费领复核登记无效")? {
        let Some(url)=item["source"].as_str().filter(|u|u.starts_with("https://")) else{continue;};
        let state=item["status"].as_str().unwrap_or_default();
        let state=if state.starts_with("archived")||optional_end(item,"offer_end",&path,id)?.is_some_and(|d|day>=d)
            {"archived"}else if matches!(state,"verified"|"verified-terms"|"verified-round"){"current"}else{"lead"};
        sources.push(json!({"id":format!("free-ai:{id}:followup"),"directory":"free-ai","kind":"followup","url":url,
            "catalog":path,"source_type":source_type(config,url),"card_state":state}));
    }
    let plans=saved_plans(&site,config,&run,at,&mut sources)?;
    let index_url=config["public_plans"].as_str().context("注册表缺比价公开索引")?;
    sources.push(json!({"id":"plans:public-index:page","directory":"plans","kind":"page","url":index_url,
        "catalog":config["plans_catalog"],"snapshot":plans}));
    let mut snapshots=BTreeMap::<String,Value>::new();
    for row in directory_snapshots(&site,&run,at)?{
        let k=canonical(row["url"].as_str().unwrap_or_default())?;
        if snapshots.get(&k).is_none_or(|p|p["status"]!="owner_blocked" &&
            (row["status"]=="owner_blocked"||timestamp(&row["observed_at"])>timestamp(&p["observed_at"]))) {
            snapshots.insert(k,row);
        }
    }
    let mut seen=BTreeSet::new();
    let mut groups=BTreeMap::<String,(String,Vec<String>)>::new();
    let mut results=vec![];
    for mut row in sources{
        let id=row["id"].as_str().context("缺来源编号")?.to_owned();
        ensure!(seen.insert(id.clone()),"W1 开班来源编号重复：{id}");
        let url=row["url"].as_str().context("缺来源网址")?.to_owned();
        let k=canonical(&url)?;
        variants.entry(k.clone()).or_default().insert(url.clone());
        let mut status=choose(&row,at)?;
        if matches!(status,"selected"|"deadline_review_due") {
            if let Some(snapshot)=snapshots.get(&k).or_else(||row.get("snapshot").filter(|v|at_or_before(&v["observed_at"],at))){
                status=if snapshot["status"]=="owner_blocked" {"source_blocked"}else{"reuse_snapshot"};
                row["snapshot"]=snapshot.clone();
            }
        }
        let public=matches!(status,"selected"|"deadline_review_due");
        row["selection"]=status.into();
        row["public_read"]=public.into();
        if public {
            groups.entry(k).or_insert_with(||(url,vec![])).1.push(id);
        }
        results.push(row);
    }
    let url_aliases=groups.iter().map(|(k,(url,_))|(url,variants.get(k))).collect::<BTreeMap<_,_>>();
    let public_reads=groups.values().map(|(url,ids)|json!({"url":url,"source_ids":ids})).collect::<Vec<_>>();
    Ok(json!({"as_of_beijing":at.to_rfc3339(),"kind":"native_opening","results":results,"public_reads":public_reads,
        "url_aliases":url_aliases,"input_sha256":inputs,
        "directory_owner_discovery":{"selection":"separate_owner","source":config["free_ai_discovery"]}}))
}
