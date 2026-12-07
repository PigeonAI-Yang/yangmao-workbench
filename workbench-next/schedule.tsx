import React,{useEffect,useState} from "react";
import type {FrameProps} from "../ui/main";
import type {DaySlice} from "../ui/timeline";
import {composeShortQueue,statusLabel,statusDetail,type QueueRow,type QueueDraft} from "../ui/short-queue";
import {shortDeliveryProgress} from "../ui/short-delivery";
import type {Task} from "../ui/role-work";
import {Pager,Sheet,bjDay,bjTime,route,useRead} from "./controls";
import {Icon} from "./icons";

type Row={id:string;time?:string|null;channel:string;title:string;state:string;tab:string;source:string;identity?:string;
 binding?:string;next?:string;note?:string;links:{title:string;url:string}[]};

function queueProgress(row:QueueRow,date:string,current:boolean,tasks?:Task[]){
 const onlyReconcile=["awaiting_reconciliation","reconcile_manual_schedule","queue_unverified","unknown"].includes(row.status)||row.job?.state==="unknown";
 const progress=current&&tasks?shortDeliveryProgress(tasks,row.fact,row.revision):undefined;
 const binding=progress?.binding || (current&&!tasks?"交付包：岗位单未读到，绑定待核":undefined);
 if(row.handoffError)return {binding,onlyReconcile:true,next:row.taskHref?"请沿岗位原单核对本版交接回执。":"交接回执待核；当前没有可确认的岗位原单链接。"};
 if(onlyReconcile)return {binding,onlyReconcile,next:row.taskHref?"下一步：发布负责人沿岗位原单对账，勿重排或重发。":"下一步：先核对原单；当前没有可确认的岗位原单链接。"};
 if(!current)return {onlyReconcile};
 const actor=progress?.actor||row.grantable?.actor||"排期负责人";
 if(row.job||!["draft_only","prepared"].includes(row.status))return {binding,onlyReconcile};
 if(progress?.blocker)return {binding,onlyReconcile,next:progress.blocker};
 if(progress&&progress.next<6)return {binding,onlyReconcile,next:`下一步：${actor} · ${progress.step}。请在稿件审核中办理；未审核通过先审核。`,
   deliveryHref:progress.delivery?"/"+route("work",date,{task:String(progress.delivery.id)}):undefined};
 if(row.handoff?.receipt?.state==="prepared")return {binding,onlyReconcile,next:`下一步：${actor} · 放行并加入队列。`};
 return {binding,onlyReconcile,next:progress&&row.handoff?.receipt===null?`下一步：${actor} · 登记本版交接。`:"下一步：先核对岗位单与稿版。"};
}
export function Schedule({day,date}:Pick<FrameProps,"date"|"day">){
 const [filter,set]=useState("全部"),[n,go]=useState(0),[selected,show]=useState<Row>(),[tick,refresh]=useState(0),[queue,load]=useState<Awaited<ReturnType<typeof composeShortQueue>>>(),[error,problem]=useState("");
 const timeline=useRead<DaySlice[]>("/api/timeline",tick);
 const signature=JSON.stringify((day?.drafts||[]).filter(d=>d.channel==="x"&&d.revision>0).map(d=>({fact:d.fact,title:d.title,revision:d.revision})));
 useEffect(()=>{let live=true;problem("");composeShortQueue(date,JSON.parse(signature) as QueueDraft[]).then(v=>{if(live)load(v)}).catch(e=>{if(live)problem(e.message)});return ()=>{live=false}},[date,signature,tick]);
 const rows:Row[]=[];
 for(const q of queue?.rows||[]){
   if(q.job&&q.job.day!==date)continue;
   const h=q.handoff?.receipt,tab=["published","manual_published"].includes(q.status)?"已发布":["queued_scheduled","manual_scheduled","queued_due","preparing","intent"].includes(q.status)&&(!q.job||q.job.purpose==="publish")?"已排期":["draft_only","prepared"].includes(q.status)&&!q.job?"待放行":"其他";
   const actual=tab==="已发布"?h?.published_at||String(q.job?.receipt?.published_at||""):null;
   const time=actual || (tab==="已发布"?null:(q.job?.due_at||h?.planned_at||h?.schedule_authorization?.target_at));
   const current=Boolean(day?.drafts.some(d=>d.fact===q.fact&&d.channel==="x"&&d.revision===q.revision));
   const {binding,next,onlyReconcile,deliveryHref}=queueProgress(q,date,current,queue?.tasks);
   const state=q.handoffError?"交接回执待核":q.status==="prepared"&&!q.job?(h?.state==="prepared"?"已准备，待放行":"待准备"):(q.status==="queued_scheduled"?"已入队，已定时":statusLabel[q.status]);
   const identity=`${date} · ${q.fact||"稿号待核"} · X 短帖 · ${q.revision?`第 ${q.revision} 版`:"稿版待核"}`;
   const permalink=h?.url||(q.status==="published"&&typeof q.job?.receipt?.permalink==="string"?q.job.receipt.permalink:undefined);
   rows.push({id:q.key,time,channel:"X 短帖",title:q.title||q.fact||("任务 #"+q.job?.task),identity,state,tab,
     source:q.job?"队列原单":"稿件交接",binding,next,note:statusDetail(q),links:[
       ...(q.taskHref?[{title:"岗位原单",url:q.taskHref}]:[]),
       ...(!onlyReconcile&&deliveryHref?[{title:"交付原单",url:deliveryHref}]:[]),
       ...(!onlyReconcile&&q.handoffHref?[{title:"稿版交接",url:q.handoffHref}]:[]),
       ...(!onlyReconcile&&permalink?[{title:"原帖",url:permalink}]:[])]})
 }
 for(const p of timeline.data?.find(d=>d.date===date)?.publications||[]){
   if(p.url&&rows.some(r=>r.tab==="已发布"&&r.links.some(l=>l.url===p.url)))continue;
   rows.push({id:"pub:"+(p.url||p.title),time:p.date_only?null:p.published_at,channel:p.platform==="bilibili"?"B 站":p.platform==="x"?p.kind==="article"?"X 长文":"X 帖文":p.platform,title:p.title,state:"已发布",tab:"已发布",source:"实发回执",links:p.url?[{title:"查看原帖",url:p.url}]:[]})
 }
 const items=rows.filter(r=>filter==="全部"||r.tab===filter).sort((a,b)=>(Date.parse(a.time||"")||Infinity)-(Date.parse(b.time||"")||Infinity));
 const count=Math.ceil(items.length/6),pg=Math.min(n,Math.max(0,count-1)),page=items.slice(pg*6,pg*6+6);
 const [archive,openArchive]=useState(false);
 const band=(title:string,data:Row[])=><section className="group"><h2 className="pane-heading">{title}</h2><table className="tbl"><thead><tr>{["时间","渠道","标题","状态","回执"].map(x=><th key={x}>{x}</th>)}</tr></thead><tbody>{data.map(r=><tr key={r.id}><td title={r.time||""}>{r.time?(bjDay(r.time)===date?"":bjDay(r.time).slice(5)+" ")+bjTime(r.time):"—"}</td><td>{r.channel}</td><td title={r.title}>{r.title}{r.identity&&<div className="dim">{r.identity}</div>}</td><td>{r.state}</td><td><button className="link-button" aria-label={r.identity?`${r.source} · ${r.identity}`:undefined} onClick={()=>show(r)}>{r.source} ›</button></td></tr>)}</tbody></table></section>;
 return <div className="view" data-view="schedule"><div className="bar"><h1 className="view-title">发布排期</h1><div className="controls"><button className="button" onClick={()=>openArchive(true)}>旧排期</button><button className="button" onClick={()=>refresh(t=>t+1)}><Icon name="refresh"/>刷新</button></div></div><div className="schedule-tools"><span className="date"><Icon name="calendar"/>{date}</span><div className="tabs">{["全部","已排期","待放行","已发布","其他"].map(t=><button className="tab" key={t} aria-pressed={t===filter} onClick={()=>{set(t);go(0)}}>{t}</button>)}</div></div>
 {page.some(r=>r.time)&&band("有时间记录",page.filter(r=>r.time))}{page.some(r=>!r.time)&&band("未记录时刻",page.filter(r=>!r.time))}
 {!page.length&&<p className="panel dim">{!queue&&!error||!timeline.data&&!timeline.error?"正在读取…":"没有符合条件的记录。"}</p>}<Pager n={pg} count={count} go={go} label="排期"/>
 {(error||timeline.error||queue?.warnings.length)?<details><summary>部分记录未读到</summary>{[error,timeline.error,...queue?.warnings||[]].filter(Boolean).map((x,i)=><p key={i}>{x}</p>)}</details>:null}
 {selected&&<Sheet title={selected.title} close={()=>show(undefined)}><p>{selected.identity||selected.channel}</p><p>{selected.state} · {selected.time||"时刻未记录"}</p>{selected.binding&&<p>{selected.binding}</p>}{selected.next&&<p>{selected.next}</p>}{selected.note&&<p>{selected.note}</p>}{selected.links.filter(l=>l.url.startsWith("/")||/^https?:\/\//.test(l.url)).map(l=><a key={l.title} href={l.url} target={l.url.startsWith("/")?undefined:"_blank"} rel="noreferrer">{l.title} ↗</a>)}</Sheet>}
 {archive&&<Sheet title="旧系统排期" close={()=>openArchive(false)}><p>{day?.schedule.status==="archived"?"原库暂不可读，目前显示已保存的快照。":"旧系统的排期记录保留在台账中。"} </p><a href={route("ledger",date)}>打开旧排期台账 ›</a></Sheet>}</div>
}
