import React,{useEffect,useMemo,useState} from "react";
import {useOverview,seriesKeyOf,type Platform,type MetricPoint} from "../ui/social-overview";
import {Pager} from "./controls";
import {CREATOR_GROUPS,fillStudio} from "../ui/platform-detail";
import {Trend,type Point} from "./trend";
import {Icon} from "./icons";
import "./social.css";

const marks:Record<string,string>={x:"x",bilibili:"bili",youtube:"ytbrand",wechat:"channels",douyin:"douyin",xiaohongshu:"redbook",wechat_official:"wxpub"};
const brands:Record<string,[string,string]>={x:["#000000","#1D9BF0"],bilibili:["#00AEEC","#00AEEC"],youtube:["#FF0033","#FF0033"],wechat:["#FA9D3B","#F08A00"],douyin:["#111111","#FE2C55"],xiaohongshu:["#FF2442","#FF2442"],wechat_official:["#07C160","#07C160"]};
const brandVars=(id:string)=>({"--tile":brands[id]?.[0]||"#8a8f98","--brand":brands[id]?.[1]||""}) as React.CSSProperties;
function Tile({id}:{id:string}){return <span className="brand-tile" data-brand={id} style={brandVars(id)}><Icon name={marks[id]}/></span>}
const tone:Record<string,string>={已记录:"ok",完成:"ok",成功:"ok",部分完成:"warn",执行中:"info",需登录:"warn",失败:"bad"};
const states:Record<string,string>={partial:"部分完成",complete:"完成",completed:"完成",login_required:"需登录",failed:"失败",success:"成功",observed:"已记录",running:"执行中"};
const fmt=new Intl.DateTimeFormat("zh-CN",{timeZone:"Asia/Shanghai",month:"2-digit",day:"2-digit",hour:"2-digit",minute:"2-digit",hour12:false});
const stamp=(at?:string|null,day?:string)=>at?Date.parse(at):day?Date.parse(day+"T00:00:00+08:00"):NaN;
const when=(at?:string|null,day?:string)=>at&&Number.isFinite(stamp(at))?fmt.format(stamp(at)):day||"—";
function reads(p:Platform){
  const accounts=Array.isArray(p.account_metrics)?p.account_metrics:p.account_metrics?[p.account_metrics]:[];
  return {accounts,observations:p.work_metrics?.observations||[]}
}
function summarize(p:Platform){
  const {accounts,observations}=reads(p);
  const records=[...observations,...accounts.flatMap(a=>a.points||[])].sort((a,b)=>stamp(b.observed_at,b.day)-stamp(a.observed_at,a.day));
  return {number:records.length,latest:when(records[0]?.observed_at,records[0]?.day),state:records.length?"已入库":p.integration==="not_integrated"?"未接入":"暂无读数"}
}
function chartGroups(p:Platform){
  const {accounts,observations}=reads(p);
  const pool=new Map<string,{label:string;metric:string;work?:string;unit?:string;points:Point[]}>();
  function add(key:string,label:string,r:Pick<MetricPoint,"observed_at"|"day">,v:number,work?:string,unit?:string){
    const t=stamp(r.observed_at,r.day);if(!Number.isFinite(t)||!Number.isFinite(v))return;
    if(!pool.has(key))pool.set(key,{label:label+(unit?"（"+unit+"）":"")+(work?" · "+work:""),metric:label,work,unit,points:[]});pool.get(key)!.points.push({time:t,label:when(r.observed_at,r.day),value:v})
  }
  for(const a of accounts)for(const r of a.points||[])add("account:"+a.id,a.label||"账号读数",r,r.value);
  for(const o of observations){
    if(!o.work_id || o.value==null || String(o.value).trim()==="")continue;
    const raw=String(o.value).trim().replaceAll(",",""),v=Number(raw);
    add(o.work_id+"|"+seriesKeyOf(o),o.label||o.metric,o,v,o.work_id,o.unit||undefined)
  }
  return Array.from(pool,([key,s])=>({key,...s,points:s.points.sort((a,b)=>a.time-b.time).slice(-3)}))
}
function Details({p,theme,days,setDays}:{p:Platform;theme:string;days:number;setDays:(d:number)=>void}){
  const [full,open]=useState(false);
  const groups=useMemo(()=>chartGroups(p),[p]),[key,select]=useState("");
  const series=groups.find(s=>s.key===key)||groups[0],sum=summarize(p);
  const [n,setPage]=useState(0);
  const runs=[...(p.runs||[])].sort((a,b)=>stamp(b.finished_at||b.started_at,b.day)-stamp(a.finished_at||a.started_at,a.day)),pages=Math.ceil(runs.length/3),page=Math.max(0,Math.min(n,pages-1));
  const last=series?.points.at(-1);
  const graph=series&&series.points.length>1?<Trend name={series.label} points={series.points} theme={theme}/>:null;
  const previous=series?.points.at(-2);
  const formatValue=(v:number)=>v.toLocaleString("zh-CN",{maximumFractionDigits:6});
  const accountUrl=p.account?.url;
  useEffect(()=>{if(!full)return;const k=(e:KeyboardEvent)=>{if(e.key==="Escape")open(false)};addEventListener("keydown",k);return ()=>removeEventListener("keydown",k)},[full]);
  if(full)return <FullView p={p} sum={sum} days={days} setDays={setDays} close={()=>open(false)} groups={groups} series={series} select={select} graph={graph} last={last} previous={previous} formatValue={formatValue} accountUrl={accountUrl}/>;
  return <section className="group platform-inspector" style={brandVars(p.id)} aria-label={p.name+" 检查详情"}>
    <header className="platform-heading">
      <Tile id={p.id}/><h2>{p.name}</h2>
      <button className="link-button" aria-expanded={false} onClick={()=>open(true)}>平台数据 <Icon name="right"/></button>
      <p className="stamp">{sum.number?<><span>平台最近采样</span><time>{sum.latest}</time></>:sum.state}</p>
    </header>
    <section className="metric-block" aria-label="指标与趋势">
      {series&&last?<>
        <div className="metric-head">
          <select className="metric-picker" aria-label="查看指标" title={series.label} value={series.key} onChange={e=>select(e.target.value)}>
            {groups.map(g=><option key={g.key} value={g.key}>{g.work?"作品":"账号"} · {g.label}</option>)}
          </select>
          {series.work&&<small className="metric-work">作品 {series.work}</small>}
        </div>
        <dl className="metric-stats">
          <div className="stat-main"><dt className="sr-only">当前值</dt><dd className="current-value"><strong>{formatValue(last.value)}</strong>{series.unit&&<span>{series.unit}</span>}</dd></div>
          {previous&&<div title={"上次采样 "+previous.label}><dt>较上次</dt><dd><span className="delta" data-dir={last.value>previous.value?"up":last.value<previous.value?"down":"flat"}>{last.value>previous.value?"▲ ":last.value<previous.value?"▼ ":""}{(last.value>=previous.value?"+":"−")+formatValue(Math.abs(last.value-previous.value))}</span><small>上次 {formatValue(previous.value)}{series.unit&&" "+series.unit}</small></dd></div>}
          <div><dt>本指标采样</dt><dd><time>{last.label}</time></dd></div>
        </dl>
        <div className="metric-trend">{graph||<p className="social-empty">所选时段仅一次采样，暂无趋势。</p>}</div>
      </>:<p className="social-empty">{sum.state==="未接入"?"平台尚未接入，暂无指标。":"所选时段暂无指标读数。"}</p>}
    </section>
    <section className="run-block" aria-label="工作记录">
      <header><h3>工作记录</h3>{accountUrl&&/^https?:\/\//i.test(accountUrl)&&<a href={accountUrl} target="_blank" rel="noreferrer">查看账号 ↗</a>}</header>
      {runs.length?<><ul>{runs.slice(page*3,(page+1)*3).map(r=><li key={r.id}><time>{when(r.finished_at||r.started_at,r.day)}</time><span className="run-id" title={r.id}>{r.work_id||r.id}</span>{(()=>{const s=states[r.result||""]||states[r.state||""]||r.result||r.state||"—";return <span className="run-state" data-tone={tone[s]||"none"}>{s}</span>})()}</li>)}</ul>
        <Pager n={page} count={pages} go={setPage} label="工作记录"/></>:<p className="social-empty">本时段没有班次记录。</p>}
    </section>
  </section>
}
const creatorText:Record<string,[string,string]>={observed:["后台有样本","ok"],no_samples:["后台无样本","warn"],not_integrated:["后台未接入","warn"]};
function FullView({p,sum,days,setDays,close,groups,series,select,graph,last,previous,formatValue,accountUrl}:any){
  const [tab,setTab]=useState(0);
  const sets:Array<[string,string]>=CREATOR_GROUPS[p.id]||CREATOR_GROUPS.x,group=sets[Math.min(tab,sets.length-1)];
  const integrated=p.integration!=="not_integrated";
  const readings=group[1].split("|").map((name:string)=>({name,value:integrated?fillStudio(p,name):"—"}));
  const filled=readings.filter((r:any)=>r.value!=="—").length;
  const cs=p.work_metrics?.creator_state,badge=cs?creatorText[cs]||[cs,"none"]:null;
  const dir=last&&previous?(last.value>previous.value?"up":last.value<previous.value?"down":"flat"):null;
  return <section className="group platform-inspector is-full" style={brandVars(p.id)} aria-label={p.name+" 平台数据"}>
    <header className="platform-heading full-heading">
      <button className="back-button" onClick={close}><Icon name="left"/>返回</button>
      <Tile id={p.id}/><h2>{p.name} 平台数据</h2>
      <div className="tabs" role="group" aria-label="统计时段">{[7,30,90].map(d=><button className="tab" key={d} aria-pressed={days===d} onClick={()=>setDays(d)}>{d} 天</button>)}</div>
      <p className="stamp">{sum.number?<><span>平台最近采样</span><time>{sum.latest}</time></>:sum.state}</p>
    </header>
    <div className="full-body">
      <section className="full-trend" aria-label="趋势">
        {series&&last?<>
          <header>
            <div>
              <select className="metric-picker" aria-label="查看指标" title={series.label} value={series.key} onChange={e=>select(e.target.value)}>
                {groups.map((g:any)=><option key={g.key} value={g.key}>{g.work?"作品":"账号"} · {g.label}</option>)}
              </select>
              <p className="current-value"><strong>{formatValue(last.value)}</strong>{series.unit&&<span>{series.unit}</span>}{dir&&<span className="delta" data-dir={dir}>{dir==="up"?"▲ ":dir==="down"?"▼ ":""}{(last.value>=previous.value?"+":"−")+formatValue(Math.abs(last.value-previous.value))}</span>}</p>
            </div>
            <p className="stamp"><Icon name="clock"/><span>本指标采样</span><time>{last.label}</time></p>
          </header>
          <div className="metric-trend">{graph||<p className="social-empty">所选时段仅一次采样，暂无趋势。</p>}</div>
        </>:<p className="social-empty">所选时段暂无指标读数。</p>}
      </section>
      <aside className="full-facts" aria-label="账号概况">
        <h3>账号概况</h3>
        <dl>
          <div><dt>平台接入</dt><dd><span className="run-state" data-tone={integrated?"ok":"warn"}>{integrated?"已接入":"未接入"}</span></dd></div>
          {badge&&<div><dt>创作者后台</dt><dd><span className="run-state" data-tone={badge[1]}>{badge[0]}</span></dd></div>}
          <div><dt>平台最近采样</dt><dd><time>{sum.number?sum.latest:"—"}</time></dd></div>
          <div><dt>本指标采样</dt><dd><time>{last?.label||"—"}</time></dd></div>
          {previous&&<div><dt>上次读数</dt><dd>{formatValue(previous.value)}<small>{previous.label}</small></dd></div>}
          <div><dt>读数条数</dt><dd>{sum.number}</dd></div>
        </dl>
        {accountUrl&&/^https?:\/\//i.test(accountUrl)&&<a className="link-button account-link" href={accountUrl} target="_blank" rel="noreferrer">查看账号 ↗</a>}
      </aside>
      <section className="full-studio" aria-label={p.name+" 创作者数据"}>
        <header>
          <div><h3>{p.name} 创作者数据</h3><p>{group[0]} · {filled} / {readings.length} 项有读数</p></div>
          <div className="tabs" role="group" aria-label="创作者数据分类">{sets.map(([label],i)=><button className="tab" key={label} aria-pressed={i===tab} onClick={()=>setTab(i)}>{label}</button>)}</div>
        </header>
        <ul className="studio-tiles">{readings.map((r:any)=><li key={r.name} data-empty={r.value==="—"||undefined}><small>{r.name}</small><strong>{r.value==="—"?"—":r.value}</strong>{r.value==="—"&&<em>{integrated?"暂无读数":"平台未接入"}</em>}</li>)}</ul>
        <p className="footnote"><Icon name="info"/>{!integrated?"该平台未接入，暂无创作者数据。":"单帖读数不代表账号总量；“暂无读数”表示暂无该字段数据或未核对账号权限。"}</p>
      </section>
    </div>
  </section>;
}
export function Social({date,theme}:{date:string;theme:string}){
  const [refresh,reload]=useState(0),[days,setDays]=useState(7),{data,error,loading}=useOverview(date,days,refresh);
  const [selected,setSelected]=useState(location.hash.replace(/^#platform-/,""));
  const [short,compact]=useState(()=>matchMedia("(max-height:700px)").matches),[n,go]=useState<number|null>(null);
  useEffect(()=>{const mq=matchMedia("(max-height:700px)"),sync=()=>compact(mq.matches);mq.addEventListener("change",sync);return ()=>mq.removeEventListener("change",sync)},[]);
  const list=data?.platforms||[],size=short?5:7,count=Math.ceil(list.length/size),pg=Math.min(n??Math.max(0,Math.floor(list.findIndex(p=>p.id===selected)/size)),Math.max(0,count-1)),rows=list.slice(pg*size,pg*size+size),active=rows.find(p=>p.id===selected)||rows[0];
  return <div className="view" data-view="social"><header className="social-toolbar"><div><h1 className="view-title">社媒总览</h1><p>{data?.range?data.range.from+" 至 "+data.range.to:"截至 "+date+" · 近 "+days+" 天"}</p></div><button className="button" disabled={loading} onClick={()=>reload(n=>n+1)}><Icon name="refresh"/>{loading?"读取中…":"刷新数据"}</button></header>
    {error?<p role="alert">{error}</p>:!data?<p role="status">正在读取平台记录…</p>:<div className="platform-split">
      <section className="group platform-directory" aria-label="平台列表"><header><h2>平台</h2><span>{list.length} 个</span></header>
        <ul>{rows.map(p=>{const s=summarize(p);return <li key={p.id}><button type="button" className="platform-row" aria-pressed={p===active} aria-label={"查看"+p.name+"详情"} onClick={()=>setSelected(p.id)}>
          <Tile id={p.id}/><span className="platform-label"><strong>{p.name}</strong>{!!s.number&&<small>{s.latest} · {s.number} 条读数</small>}</span><span className="platform-state">{s.state}</span></button></li>})}</ul>
        {!list.length&&<p className="social-empty">所选时段没有平台记录。</p>}
        <Pager n={pg} count={count} go={go} label="平台"/></section>
      {active&&<Details key={active.id} p={active} theme={theme} days={days} setDays={setDays}/>}</div>}</div>
}
