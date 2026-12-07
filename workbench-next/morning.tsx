import React,{useState} from "react";
import type {FrameProps} from "../ui/main";
import {Pager,route} from "./controls";
import {EvidenceLink,evidenceHref} from "./handoff-records";

export function Morning({day,date,error}:Pick<FrameProps,"day"|"date"|"error">){
  const [query,search]=useState(""),[n,go]=useState(0);
  const base=`/api/days/${date}`;
  const rows=day?.native_material||[];
  const sources=day?.inbox.filter(r=>r.kind==="morning_source"||r.evidence_url?.endsWith("/morning-w1"))||[];
  const matching=rows.filter(r=>[r.id,r.source,r.kind,r.status].join(" ").toLowerCase().includes(query.trim().toLowerCase()));
  const size=15,count=Math.ceil(matching.length/size),p=Math.min(n,Math.max(0,count-1));
  return <div className="view" data-view="morning">
    <header className="bar"><h1>资讯晨采</h1><p>业务日 {date}</p></header>
    <section className="panel" aria-label="晨班来源回执"><h2>晨班来源回执</h2>
      <div className="tabs"><EvidenceLink href={base+"/morning-round"} label="打开完整晨班来源回执"/>
        <EvidenceLink href={base+"/morning-w1"} label="打开 W1 逐组原单"/>
        <a href={route("task-admin",date)+"#ta-task-morning_w1"}>W1 班次参数与办理</a></div>
      {sources.map(r=><article key={r.id}><h3>{r.title}</h3><p>{r.status} · {r.summary}</p>
        <EvidenceLink href={r.evidence_url||r.source_href||evidenceHref(date,r.evidence)}
          label={r.evidence_url?.endsWith("/morning-w1")?"打开 W1 原单":"打开来源回执"}/></article>)}
    </section>
    <section className="panel" aria-label="采集原件索引"><h2>采集原件索引</h2>
      <label>查找采集原件 <input type="search" value={query} onChange={e=>{search(e.target.value);go(0)}} placeholder="来源、类型、状态或编号"/></label>
      {error?<p role="alert">{error}</p>:!day?<p role="status">正在读取原件索引…</p>:
        <p role="status">共 {rows.length} 项原件{query.trim()?`，匹配 ${matching.length} 项`:""}</p>}
      {matching.length>0&&<table className="tbl" aria-label="采集原件"><thead><tr><th>原件</th><th>状态</th><th>收件时间</th><th>字节</th></tr></thead>
        <tbody>{matching.slice(p*size,p*size+size).map(r=><tr key={r.id}>
          <th scope="row"><EvidenceLink href={`${base}/native-material/${encodeURIComponent(r.id)}`} label={r.source}/><br/><small>{r.id}</small></th>
          <td>{r.status}{r.fixture?" · 回环演练":r.kind?` · ${r.kind}`:""}</td><td><time dateTime={r.received_at}>{r.received_at}</time></td><td>{r.bytes}</td>
        </tr>)}</tbody></table>}
      <Pager n={p} count={count} go={go} label="采集原件"/>
    </section>
  </div>;
}
