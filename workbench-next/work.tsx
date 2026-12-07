import {RelationshipInboxLinks} from "./handoff-records";
import React,{useEffect,useState} from "react";
import {RoleWork,type Task} from "../ui/role-work";
import type {FrameProps} from "../ui/main";
import {Pager,Sheet,bjTime,route,useRead} from "./controls";
import {Icon} from "./icons";

const names:Record<string,string>={assigned:"待领取",claimed:"处理中",delivered:"待签收",received:"已签收"};
const actions:Record<string,string>={assign:"派发",claim:"领取",deliver:"交付",receive:"签收"};
export function Work({date,day}:Pick<FrameProps,"date"|"day">){
 const params=new URLSearchParams(location.search),requested=Number(params.get("task")),intent=params.get("relationship");
 const [tick,refresh]=useState(0),{data,error}=useRead<{tasks:Task[]}>("/api/days/"+date+"/role-work",tick);
 const [state,filter]=useState("all"),[n,go]=useState<number|null>(null),[id,pick]=useState(requested),[drawer,inspect]=useState(true),[sheet,open]=useState<null|number|"assign"|"receipts">(null);
 useEffect(()=>{const t=setInterval(()=>refresh(v=>v+1),15000);return ()=>clearInterval(t)},[]);
 const tasks=(data?.tasks||[]).filter(t=>!["follow_candidate","unfollow_review"].includes(intent||"")||t.relationship?.intent===intent),filtered=tasks.filter(t=>state==="all"||t.state===state),size=5,count=Math.ceil(filtered.length/size);
 const idx=Math.min(n??Math.max(0,Math.floor(filtered.findIndex(t=>t.id===id)/size)),Math.max(0,count-1)),rows=filtered.slice(idx*size,idx*size+size),cur=rows.find(t=>t.id===id)||rows[0];
 const close=()=>{open(null);refresh(x=>x+1)};
 return <div className="view" data-view="work"><div className="bar"><h1 className="view-title">岗位任务</h1><div className="controls"><button type="button" className="button" onClick={()=>open("receipts")}>派单回执</button><a className="button" href={route("queue",date)}>短帖队列</a></div></div>
 <RelationshipInboxLinks day={day} date={date}/>
 <div className={drawer?"columns two work-columns":"columns"}><section className="group work-list"><div className="work-tools"><div className="tabs">{["all","assigned","claimed","delivered","received"].map(k=><button className="tab" key={k} aria-pressed={state===k} onClick={()=>{filter(k);go(0);inspect(true)}}>{names[k]||"全部"}</button>)}</div><button className="button" onClick={()=>open("assign")}>新建派单</button></div>
 <div className="list">{rows.map(t=><button key={t.id} type="button" className="item item-button work-row" aria-pressed={drawer&&cur?.id===t.id} onClick={()=>{pick(t.id);inspect(true)}}><Icon name="file"/><span className="work-title"><strong className="ellipsis" title={t.title}>{t.title}</strong><small>#{t.id}</small></span><span className="work-role">{t.assignee}</span><span className="chip">{names[t.state]||t.state}</span><Icon name="right"/></button>)}{!rows.length&&<p className="panel dim">{error||(!data?"正在读取任务…":"没有符合条件的任务。")}</p>}</div><Pager n={idx} count={count} go={go} label="任务"/></section>
 {drawer&&cur&&<section className="panel work-inspector"><div className="head"><h2>岗位卡 #{cur.id}</h2><button className="icon-button plain" aria-label="关闭详情" onClick={()=>inspect(false)}>×</button></div><div className="compact-detail"><dl className="inspect-fields">{[["负责",cur.assignee],["接收",cur.recipient],["稿版",cur.packages?.[0]?"r"+cur.packages[0].revision:"—"],["状态",names[cur.state]||cur.state]].map(([k,v])=><div key={k}><dt>{k}</dt><dd>{v||"—"}</dd></div>)}</dl><p className="clipped" title={cur.brief}>{cur.brief}</p><ol className="audit-trail">{cur.events.slice(-3).map((e,i)=><li key={i}><time>{bjTime(e.at)}</time>{e.actor} · {actions[e.action]||e.action}</li>)}</ol><div className="inspector-foot"><span>{names[cur.state]||cur.state}</span><button className="link-button" onClick={()=>open(cur.id)}>打开原单 ›</button></div></div></section>}</div>
 {sheet!==null&&<Sheet title={typeof sheet==="number"?"岗位原单 #"+sheet:sheet==="assign"?"新建派单":"派单回执"} close={close}>{<RoleWork date={date} onAssigned={close} focus={sheet} facts={day?.facts||[]} drafts={day?.drafts||[]}/>}</Sheet>}</div>
}
