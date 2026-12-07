use anyhow::{bail,ensure,Context,Result};
use chrono::{DateTime,FixedOffset,NaiveDate,NaiveDateTime};
use serde_json::{json,Map,Value};
use sha2::{Digest,Sha256};
use std::collections::BTreeMap;

const GH:&str="https://github.com/DaBinBinah/free-LLM";
const BASE:&str="https://freeegg.top/";
pub(super) struct Source {pub id:&'static str,pub origin:&'static str,pub url:&'static str,pub marker:&'static str}
pub(super) const SOURCES:[Source;8]=[
    Source{id:"freeegg-offers",origin:"freeegg.top",url:"https://freeegg.top/data/eggs.json",marker:"\"eggs\""},
    Source{id:"freeegg-plans",origin:"freeegg.top",url:"https://freeegg.top/data/plans.json",marker:"\"vendors\""},
    Source{id:"freeegg-models",origin:"freeegg.top",url:"https://freeegg.top/data/models.json",marker:"\"models\""},
    Source{id:"github-providers",origin:"raw.githubusercontent.com",url:"https://raw.githubusercontent.com/DaBinBinah/free-LLM/main/data/providers.json",marker:"\"providers\""},
    Source{id:"github-models",origin:"raw.githubusercontent.com",url:"https://raw.githubusercontent.com/DaBinBinah/free-LLM/main/data/models.json",marker:"\"models\""},
    Source{id:"github-readme",origin:"github.com",url:GH,marker:"<article"},
    Source{id:"github-coding",origin:"raw.githubusercontent.com",url:"https://raw.githubusercontent.com/DaBinBinah/free-LLM/main/docs/coding-tools.md",marker:"# "},
    Source{id:"github-compatible",origin:"raw.githubusercontent.com",url:"https://raw.githubusercontent.com/DaBinBinah/free-LLM/main/docs/openai-compatible.md",marker:"# "},
];

pub(super) struct Row {pub name:String,pub url:String,pub signature:String,pub fields:Value}

fn python_number(n:&serde_json::Number)->String{
    if !n.is_f64(){return n.to_string();}
    let orig=n.to_string();
    let (negative,raw)=orig.strip_prefix('-').map_or(("",orig.as_str()),|v|("-",v));
    let (mantissa,exponent)=raw.split_once(['e','E']).map_or((raw,0),|(m,e)|(m,e.parse::<i32>().unwrap_or(0)));
    let dot=mantissa.find('.').unwrap_or(mantissa.len());
    let joined=mantissa.replace('.',"");
    let Some(first)=joined.find(|c|c!='0') else{return format!("{negative}0.0");};
    let digits=joined[first..].trim_end_matches('0');
    let position=dot as i32-first as i32+exponent;
    let exp=position-1;
    if !(-4..16).contains(&exp){
        let fraction=if digits.len()>1{format!(".{}",&digits[1..])}else{String::new()};
        return format!("{negative}{}{fraction}e{}{:02}",&digits[..1],if exp<0{"-"}else{"+"},exp.abs());
    }
    if position<=0 {return format!("{negative}0.{}{digits}","0".repeat((-position) as usize));}
    let i=position as usize;
    if i>=digits.len(){return format!("{negative}{digits}{}.0","0".repeat(i-digits.len()));}
    format!("{negative}{}.{}",&digits[..i],&digits[i..])
}

// Keep the old `json.dumps(ensure_ascii=False, sort_keys=True)` signatures.
fn old_json(value:&Value,out:&mut String)->Result<()>{
    match value {
        Value::Array(values)=>{out.push('[');for (i,v) in values.iter().enumerate(){if i>0{out.push_str(", ");}old_json(v,out)?;}out.push(']');}
        Value::Object(values)=>{out.push('{');let mut fields=values.keys().collect::<Vec<_>>();fields.sort_unstable();
            for (i,key) in fields.into_iter().enumerate(){if i>0{out.push_str(", ");}out.push_str(&serde_json::to_string(key)?);out.push_str(": ");old_json(&values[key],out)?;}out.push('}');}
        Value::Number(n)=>out.push_str(&python_number(n)),
        _=>out.push_str(&serde_json::to_string(value)?),
    }
    Ok(())
}
fn add(rows:&mut BTreeMap<String,Row>,key:&str,name:String,url:String,facts:&Value,fields:Value)->Result<()>{
    let key=key.trim();
    ensure!(!key.is_empty()&&!name.trim().is_empty()&&!rows.contains_key(key),"上游条目缺少身份或重复：{key}");
    let mut raw=String::new();old_json(facts,&mut raw)?;
    let sig=format!("{:x}",Sha256::digest(raw.as_bytes()));
    rows.insert(key.into(),Row{name,url,signature:sig,fields});
    Ok(())
}
fn field<'a>(v:&'a Value,k:&str)->Result<&'a str>{v[k].as_str().filter(|s|!s.is_empty()).with_context(||format!("上游字段 {k} 缺失"))}
fn copy(v:&Value,keys:&str)->Value{
    Value::Object(keys.split_ascii_whitespace().filter_map(|k|v.get(k).map(|x|(k.to_owned(),x.clone()))).collect())
}
fn link(v:&Value,k:&str,fallback:&str)->String {
    v[k].as_str().filter(|s|!s.is_empty()).unwrap_or(fallback).into()
}
fn ended(value:&str,at:DateTime<FixedOffset>)->Result<bool>{
    if let Ok(x)=DateTime::parse_from_rfc3339(value){return Ok(x<=at);}
    if let Ok(x)=NaiveDate::parse_from_str(value,"%Y-%m-%d"){return Ok(x<=at.date_naive());}
    let local=NaiveDateTime::parse_from_str(value,"%Y-%m-%dT%H:%M:%S%.f")?;
    Ok(local<=at.naive_local())
}
fn link_host(s:&str)->Option<String> {
    let (_,rest)=s.split_once("://")?;
    let host=rest.split(['/','?','#']).next()?.rsplit('@').next()?;
    let host=host.split(':').next()?;
    (!host.is_empty()).then(||host.to_ascii_lowercase())
}

pub(super) fn parse(s:&Source,raw:&[u8],at:DateTime<FixedOffset>)->Result<BTreeMap<String,Row>> {
    let raw=raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    let mut rows=BTreeMap::new();
    if s.id=="github-readme" {
        rows=readme(std::str::from_utf8(raw)?)?;
    } else if matches!(s.id,"github-coding"|"github-compatible") {
        let doc=std::str::from_utf8(raw)?;
        ensure!(doc.lines().any(|l|l.strip_prefix("# ").is_some_and(|t|!t.trim().is_empty())),"上游指引正文缺标题");
        let name=doc.lines().next().unwrap_or_default().trim_start_matches(['#',' ']);
        add(&mut rows,s.id,name.into(),s.url.into(),&json!(doc),json!({}))?;
    } else {
        let doc:Value=serde_json::from_slice(raw)?;
        let section=match s.id {"freeegg-offers"=>"eggs","freeegg-plans"=>"vendors","github-providers"=>"providers",_=>"models"};
        for x in doc[section].as_array().context("上游清单缺预期数组")? {
            match s.id {
                "github-providers"=>add(&mut rows,field(x,"id")?,field(x,"name")?.into(),link(x,"website",s.url),x,
                    copy(x,"company website api_doc_url console_url openai_compatible free_tier_type last_verified"))?,
                "github-models"=>{
                    let key=format!("{}:{}",field(x,"provider_id")?,field(x,"model_id")?);
                    add(&mut rows,&key,field(x,"model_name")?.into(),link(x,"doc_url",s.url),x,
                        copy(x,"provider_id model_id status context_window modalities rpm rpd real_name phone recharge openai_compatible last_verified"))?;
                }
                "freeegg-offers"=>{
                    let key=field(x,"id")?;
                    let expired=x["expired"].as_bool().context("权益缺有效的已过期标记")? ||
                        x["expiryDate"].as_str().filter(|v|!v.is_empty()).map(|v|ended(v,at)).transpose()?.unwrap_or(false);
                    let name=format!("{}{} · {}",if expired{"[source archived] "}else{""},field(x,"vendor")?,field(x,"title")?);
                    let mut fields=copy(x,"vendor category expired expiryDate publishedAt updatedAt");
                    fields["destination_host"]=json!(x["link"].as_str().and_then(link_host));
                    let facts=json!([name,x["summary"],x["expiryDate"],x["content"],x["link"]]);
                    add(&mut rows,key,name,format!("{BASE}#/egg/{key}"),&facts,fields)?;
                }
                "freeegg-plans"=>{
                    let key=field(x,"id")?;
                    let mut fields=copy(x,"product models status entryPrice entryPriceCny updatedAt");
                    fields["tiers"]=json!(x["plans"].as_array().context("上游套餐缺档位")?.iter().map(|t|copy(t,"name price")).collect::<Vec<_>>());
                    add(&mut rows,key,format!("{} · {}",field(x,"name")?,field(x,"product")?),format!("{BASE}plans#/plan/{key}"),x,fields)?;
                }
                "freeegg-models"=>{let name=field(x,"name")?;add(&mut rows,name,name.into(),format!("{BASE}models"),x,copy(x,"id vendor releasedAt inputCost outputCost"))?;}
                _=>bail!("未登记的权益来源"),
            }
        }
    }
    ensure!(!rows.is_empty(),"上游没有可用条目，保留原目录内容");
    Ok(rows)
}

fn unescape(text:&str)->Result<String>{
    let mut out=String::new();let mut left=text;
    while let Some((first,rest))=left.split_once('&'){
        out.push_str(first);
        let Some((name,tail))=rest.split_once(';').filter(|(k,_)|k.len()<=32&&k.bytes().all(|c|c.is_ascii_alphanumeric()||c==b'#')) else{
            out.push('&');left=rest;continue;
        };
        let decoded=match name {
            "amp"=>'&',"lt"=>'<',"gt"=>'>',"quot"=>'"',"apos"=>'\'',"nbsp"=>'\u{a0}',"ndash"=>'–',"mdash"=>'—',"hellip"=>'…',"middot"=>'·',
            "copy"=>'©',"reg"=>'®',"trade"=>'™',"rsquo"=>'’',"lsquo"=>'‘',"rdquo"=>'”',"ldquo"=>'“',
            v if v.starts_with("#x")||v.starts_with("#X")=>char::from_u32(u32::from_str_radix(&v[2..],16)?).context("README 无效字符实体")?,
            v if v.starts_with('#')=>char::from_u32(v[1..].parse()?).context("README 无效字符实体")?,
            _=>bail!("README 出现未能可靠解码的字符实体"),
        };out.push(decoded);left=tail;
    }
    out.push_str(left);Ok(out)
}

#[derive(Default)]
struct Cell {text:Vec<String>,links:Vec<String>}
#[derive(Default)]
struct Table {group:String,has_header:bool,two_columns:bool,rows:Vec<Vec<Cell>>}

fn attribute<'a>(mut text:&'a str,key:&str)->Option<&'a str>{
    while !text.trim_start().is_empty(){
        text=text.trim_start();
        let end=text.find(|c:char|c.is_ascii_whitespace()||c=='=').unwrap_or(text.len());
        if end==0{return None;}
        let (name,r)=text.split_at(end);text=r.trim_start();
        let Some(r)=text.strip_prefix('=') else{continue;};
        let r=r.trim_start();
        let Some(first)=r.chars().next() else{return None;};
        let (value,tail)=if matches!(first,'\''|'"'){r[1..].split_once(first)?}else{
            r.split_at(r.find(char::is_whitespace).unwrap_or(r.len()))
        };
        if name.eq_ignore_ascii_case(key){return Some(value);}
        text=tail;
    }
    None
}
fn resolve(href:&str)->String{
    if href.split('/').next().is_some_and(|s|s.contains(':')){return href.to_owned();}
    if href.starts_with("//"){return format!("https:{href}");}
    if href.starts_with(['?','#'])||href.is_empty(){return format!("{GH}{href}");}
    let relative=if href.starts_with('/'){href.to_owned()}else{format!("/DaBinBinah/{href}")};
    let (path,suffix)=relative.split_at(relative.find(['?','#']).unwrap_or(relative.len()));
    let mut parts=Vec::new();for piece in path.split('/') {match piece{""|"."=>{},".."=>{parts.pop();},v=>parts.push(v)}}
    format!("https://github.com/{}{}{suffix}",parts.join("/"),if path.ends_with('/')&&!parts.is_empty(){"/"}else{""})
}
fn html_end(s:&str)->Option<usize>{
    let mut quote=0;for (i,b) in s.bytes().enumerate(){match (quote,b){(0,b'>')=>return Some(i),(0,b'\''|b'"')=>quote=b,(q,v) if q==v=>quote=0,_=>{}}}None
}

fn readme(mut doc:&str)->Result<BTreeMap<String,Row>>{
    let mut preferred=None;let mut fallback=None;
    let mut open=false;let mut wanted=false;
    let mut group="README".to_owned();let mut heading:Option<String>=None;
    let (mut table,mut row,mut cell):(Option<Table>,Option<Vec<Cell>>,Option<(bool,Cell)>)=(None,None,None);
    let mut tables=Vec::new();
    while !doc.is_empty(){
        if let Some(rest)=doc.strip_prefix("<!--"){doc=rest.split_once("-->").context("README 截断在注释内")?.1;continue;}
        if let Some(rest)=doc.strip_prefix('<') {
            let end=html_end(rest).context("README 截断在 HTML 标签内")?;
            let tag=&rest[..end];doc=&rest[end+1..];
            let (close,tag)=tag.strip_prefix('/').map_or((false,tag),|t|(true,t));
            let pos=tag.find(|c:char|c.is_ascii_whitespace()||c=='/').unwrap_or(tag.len());
            let (name,attrs)=tag.split_at(pos);
            if !close&&matches!(name,"script"|"style"){
                let end=if name=="script"{"</script>"}else{"</style>"};doc=doc.split_once(end).context("README HTML 未结束")?.1;continue;
            }
            match (name,close){
                ("article",false)=>{ensure!(!open,"README 包含嵌套文章，无法识别目录");open=true;
                    wanted=attribute(attrs,"class").is_some_and(|v|v.split_ascii_whitespace().any(|k|k=="markdown-body"));
                    tables.clear();group="README".into();}
                ("article",true) if open=>{ensure!(table.is_none(),"README 表格未完整闭合");open=false;
                    if wanted{ensure!(preferred.is_none(),"README 有多个候选正文");preferred=Some(std::mem::take(&mut tables));}
                    else if fallback.is_none(){fallback=Some(std::mem::take(&mut tables));}}
                ("h2"|"h3",false) if open=>heading=Some(String::new()),
                ("h2"|"h3",true) if open=>if let Some(v)=heading.take(){group=v;},
                ("table",false) if open=>{ensure!(table.is_none(),"README 出现嵌套表格");table=Some(Table{group:group.clone(),..Table::default()});}
                ("table",true) if open=>{ensure!(row.is_none()&&cell.is_none(),"README 表格存在未写完的行");tables.push(table.take().context("README 表格结构无效")?);}
                ("tr",false) if table.is_some()=>{ensure!(row.is_none(),"README 表格出现嵌套行");row=Some(Vec::new());}
                ("tr",true) if table.is_some()=>{
                    ensure!(cell.is_none(),"README 表格存在未写完的单元格");
                    let r=row.take().context("README 表格缺行起点")?;
                    let t=table.as_mut().unwrap();t.rows.push(r);
                }
                ("td"|"th",false) if row.is_some()=>{ensure!(cell.is_none(),"README 表格出现嵌套单元格");cell=Some((name=="th",Cell::default()));}
                ("td"|"th",true) if row.is_some()=>{
                    let (header,c)=cell.take().context("README 表格缺单元格起点")?;
                    let t=table.as_mut().unwrap();
                    if header&&t.rows.is_empty(){t.has_header=true;t.two_columns|=c.text.concat().contains("模型名称");}
                    else if !header{row.as_mut().unwrap().push(c);}
                }
                ("a",false) if cell.is_some()=>if let Some(href)=attribute(attrs,"href"){cell.as_mut().unwrap().1.links.push(resolve(&unescape(href)?));},
                _=>{},
            }
        } else {
            let end=doc.find('<').unwrap_or(doc.len());let part=&doc[..end];doc=&doc[end..];
            if heading.is_some()||cell.is_some(){
                let literal=unescape(part)?;let literal=literal.trim();
                if !literal.is_empty(){if let Some(h)=heading.as_mut(){h.push_str(literal);}if let Some((_,c))=cell.as_mut(){c.text.push(literal.to_owned());}}
            }
        }
    }
    ensure!(!open,"README 文章不完整");
    let mut out=BTreeMap::new();
    for t in preferred.or(fallback).context("GitHub 尚未呈现 README 正文")? {
        let two=t.two_columns||t.group.contains("限时")||!t.has_header&&t.rows.first().is_some_and(|r|r.iter().any(|c|c.text.concat().contains("模型名称")));
        for row in t.rows.into_iter().filter(|r|!r.is_empty()){
            let cols=row.iter().map(|c|c.text.join(" ")).collect::<Vec<_>>();
            let links=row.into_iter().flat_map(|c|c.links).collect::<Vec<_>>();
            let first=cols[..if two{cols.len().min(2)}else{1}].join(" / ");
            let key=format!("{}:{first}",t.group);
            let url=links.first().filter(|x|x.starts_with("https://")||x.starts_with("http://")).map_or_else(||GH.to_owned(),Clone::clone);
            add(&mut out,&key,first,url,&json!([cols,links]),Value::Object(Map::new()))?;
        }
    }
    Ok(out)
}
