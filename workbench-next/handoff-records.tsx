import React from "react";
import {DailyScriptPanel,type FrameProps} from "../ui/main";
import {route} from "./controls";

type Day=NonNullable<FrameProps["day"]>;

export function EvidenceLink({href,label="打开原件"}:{href?:string|null;label?:string}){
  return href?.startsWith("/api/")?<a href={href} target="_blank" rel="noreferrer">{label} ↗</a>:null;
}

export const evidenceHref=(date:string,id?:string|null)=>id?`/api/days/${date}/evidence/${encodeURIComponent(id)}`:undefined;
export const writerRecords=(date:string)=>route("write",date,{tab:"handoffs"});
export const dailyScriptLink=(date:string)=>route("write",date,{tab:"daily-script"});
export const morningLink=(date:string)=>route("task-admin",date,{tab:"morning"});
export const productionRecords=(date:string)=>route("ledger",date,{tab:"production"});
export const relationshipsLink=(date:string)=>route("task-admin",date,{tab:"relationships"});

export function WriterRecords({day,date,error,tab}:{day:Day|null|undefined;date:string;error?:string;tab:string|null}){
  const daily=tab==="daily-script";
  const rows=day?.inbox.filter(r=>daily?r.kind==="daily_script":
    r.kind!=="daily_script"&&r.kind!=="morning_source"&&!r.evidence_url?.endsWith("/morning-w1"))||[];
  return <div className="view" data-view="write-records">
    <header className="bar"><h1>{daily?"日报审定与留存稿":"写手交接与事实版本"}</h1><p>业务日 {date}</p></header>
    <nav className="tabs" aria-label="写稿入口">
      <a href={route("write",date)}>写稿</a>
      <a aria-current={!daily?"page":undefined} href={writerRecords(date)}>写手交接与事实版本</a>
      <a aria-current={daily?"page":undefined} href={dailyScriptLink(date)}>日报审定与留存稿</a>
    </nav>
    {error&&<p role="alert">{error}</p>}
    {rows.length===0&&!error&&<p>{!day?"正在读取业务日…":daily?"本业务日没有可查的日报审定记录。":"本业务日没有可查的写手交接。"}</p>}
    {rows.map(r=><article className="panel" key={r.id} aria-label={r.title}>
      <h2>{r.title}</h2><p>{r.status}</p><p>{r.summary}</p>
      {r.daily_script?<><p>当前版本：{r.daily_script.current_revision} · {r.daily_script.versions.length} 条审定记录</p>
        <DailyScriptPanel ds={r.daily_script}/></>:<EvidenceLink href={r.source_href||r.evidence_url||evidenceHref(date,r.evidence)}/>}
      <div className="tabs">{r.fact_ids.map(id=><a key={id} href={route("write",date,{fact:id})}>{id}</a>)}
        {r.candidate_ids?.map(id=><a key={id} href={route("write",date,{candidate:id})}>{id}</a>)}</div>
    </article>)}
    {!daily&&<section className="panel" aria-label="工作台收到的事实版本"><h2>工作台收到的事实版本</h2>
      {(day?.material_handoff||[]).map(r=><article key={r.fact+":"+r.digest}>
        <h3>{r.title}</h3><p>{r.fact} · {r.status} · 快照 {r.snapshot_revision} · <time dateTime={r.first_seen_at}>{r.first_seen_at}</time></p>
        {r.summary&&<p>{r.summary}</p>}<p>SHA-256 <code>{r.digest}</code></p>
        {day?.facts.some(f=>f.id===r.fact)&&<a href={route("write",date,{fact:r.fact})}>打开事实卡 {r.fact} ↗</a>}
      </article>)}</section>}
    {!daily&&Boolean(day?.drafts.length)&&<section className="panel" aria-label="本地草稿"><h2>本地草稿</h2>
      <ul>{day?.drafts.map(r=><li key={r.fact+":"+r.channel}>
        <a href={route("write",date,{[/^C-/.test(r.fact)?"candidate":"fact"]:r.fact,channel:r.channel})}>{r.title||"未写首版"} · {r.fact}</a>
        {" · "}{r.channel} · {r.revision?`第 ${r.revision} 版`:"空槽"}{r.owner&&` · ${r.owner}`}
      </li>)}</ul></section>}
  </div>;
}

export function ProductionRecords({day}:{day:Day}){
  return <section className="panel" aria-label="历史制作记录">
    <h2>历史制作记录</h2><p>业务日 {day.date}。历史送达记录只供查证，不作为制作授权。</p>
    {day.work.length===0&&<p>本业务日没有制作记录。</p>}
    {day.work.map((r,i)=><article key={i}><h3>{r.role}</h3><p>{r.summary}</p><EvidenceLink href={evidenceHref(day.date,r.evidence)}/></article>)}
  </section>;
}

export function RelationshipInboxLinks({day,date}:{day?:Day|null;date:string}){
  if(!day)return null;
  const rows=day.relationship_inbox||[];
  return <section className="panel" aria-label="关系待办"><h2>关系待办</h2>
    <p>业务日 {date} · 领取、交付或签收在「派单与交接」的原单办理。</p>
    {rows.length===0?<p>本日没有关系待办投影。</p>:<ul>{rows.map(r=><li key={r.id}><a href={route("work",date,{task:String(r.id)})}>打开关系原单 #{r.id}</a> · {r.title} · {r.assignee}</li>)}</ul>}
  </section>;
}

export function LegacyInboxNotice({date}:{date:string}){
  return <aside className="panel" role="status">旧收件箱入口已迁移，业务日 {date} 保留。
    <ul><li>口播稿：<a href={dailyScriptLink(date)}>写稿 → 日报审定与留存稿</a></li>
      <li>采集原件：<a href={morningLink(date)}>任务管理 → 资讯晨采</a></li>
      <li><a href={writerRecords(date)}>写手交接与事实版本</a> · <a href={relationshipsLink(date)}>关系待办</a> · <a href={productionRecords(date)}>历史制作记录</a></li></ul>
  </aside>;
}
