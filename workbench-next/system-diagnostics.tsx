import React,{useState} from "react";
import type {FrameProps} from "../ui/main";
import {DiagnosticView,statusLabel,type RunDetail,type TaskAdminIndex,type TaskRun} from "../ui/task-admin";
import {bjTime,Pager,Sheet,useRead} from "./controls";
import {collectionDiagnostics} from "./process-events";
import "./system-diagnostics.css";

type Props=Pick<FrameProps,"date"|"day"|"error">;
export const diagnosticsLink=(date:string,extra:Record<string,string>={})=>"?"+new URLSearchParams({view:"settings",tab:"diagnostics",...(date&&{date}),...extra});

function Collection({date,day,error}:Props){
 const rows=day?.date===date?collectionDiagnostics(day):[];
 const [n,setPage]=useState(0),count=Math.ceil(rows.length/8),page=Math.min(n,Math.max(0,count-1));
 return <section className="group diag-list" aria-label="采集来源与缺口">
 <div className="diag-toolbar"><h2>采集来源与缺口</h2><small className="dim">{date||"业务日未选定"}</small></div>
 <table className="diag-table" aria-label="采集来源与缺口"><colgroup><col style={{width:"16%"}}/><col style={{width:"25%"}}/><col/><col style={{width:"14%"}}/></colgroup>
 <thead><tr>{["类型","来源","状态或缺口","证据"].map(h=><th scope="col" key={h}>{h}</th>)}</tr></thead>
 <tbody>{rows.slice(page*8,page*8+8).map((row,i)=><tr key={i}><td>{row.kind}</td><th scope="row">{row.label}</th><td>{row.status||"—"}</td><td>{row.href?<a className="link-button" href={row.href} target="_blank" rel="noreferrer">查看原件 ↗</a>:"—"}</td></tr>)}
 {!rows.length&&<tr><td colSpan={4} role="status">{error||(!day?"正在读取业务日…":"该业务日没有登记采集来源或缺口。")}</td></tr>}</tbody></table>
 <Pager n={page} count={count} go={setPage} label="采集来源"/>
 </section>
}

function RunHistory({date}:Pick<Props,"date">){
 const params=new URLSearchParams(location.search);
 const [task,setTask]=useState(params.get("task")||""),[status,setStatus]=useState(""),[currentDay,setCurrentDay]=useState(false);
 const [picked,setPicked]=useState(params.get("run")||""),[n,setPage]=useState(0),[refresh,setRefresh]=useState(0);
 const index=useRead<TaskAdminIndex>("/api/task-admin",refresh);
 const tasks=index.data?.tasks||[];
 const chosen=tasks.find(t=>t.id===task)?.id||tasks.find(t=>t.last_actual_run||t.last_run)?.id||tasks[0]?.id;
 const query=new URLSearchParams({limit:"30",...(status&&{status}),...(currentDay&&date&&{date})});
 const history=useRead<TaskRun[]>(chosen?"/api/task-admin/"+encodeURIComponent(chosen)+"/runs?"+query:"",refresh);
 const detail=useRead<RunDetail>(picked?"/api/task-admin/runs/"+encodeURIComponent(picked):"",refresh);
 const rows=history.data||[],count=Math.ceil(rows.length/8),page=Math.min(n,Math.max(0,count-1));
 const fail=index.error||history.error;
 const close=()=>{setPicked("");if(params.has("run")){const url=new URL(location.href);url.searchParams.delete("run");window.history.replaceState(null,"",url)}};
 return <section className="group diag-list" aria-label="任务诊断记录">
 <div className="diag-toolbar">
 <label>任务<select value={chosen||""} disabled={!tasks.length} onChange={e=>{setTask(e.target.value);setPage(0)}}>{!tasks.length&&<option value="">等待任务</option>}{tasks.map(t=><option key={t.id} value={t.id}>{t.name}</option>)}</select></label>
 <label>状态<select value={status} onChange={e=>{setStatus(e.target.value);setPage(0)}}><option value="">全部</option>{Object.entries(statusLabel).map(([k,v])=><option key={k} value={k}>{v}</option>)}</select></label>
 <label><input type="checkbox" checked={currentDay} disabled={!date} onChange={e=>{setCurrentDay(e.target.checked);setPage(0)}}/>仅 {date||"当前业务日"}</label>
 <button className="link-button" onClick={()=>setRefresh(v=>v+1)}>刷新记录</button>
 </div>
 <table className="diag-table" aria-label="任务诊断记录"><colgroup><col style={{width:"23%"}}/><col style={{width:"15%"}}/><col/><col style={{width:"14%"}}/></colgroup>
 <thead><tr>{["业务日与时间","状态","班次摘要","详情"].map(h=><th scope="col" key={h}>{h}</th>)}</tr></thead>
 <tbody>{rows.slice(page*8,page*8+8).map(run=><tr key={run.run_id}><td>{run.date} {bjTime(run.finished_at||run.started_at||undefined)}</td><td>{statusLabel[run.status]||run.status}</td><td>{run.summary||"—"}</td><td><button type="button" className="link-button" onClick={()=>setPicked(run.run_id)}>查看诊断 ›</button></td></tr>)}
 {!rows.length&&<tr><td colSpan={4} role={fail?"alert":"status"}>{fail||(!index.data||chosen&&!history.data?"正在读取班次记录…":"没有符合条件的班次记录。")}</td></tr>}</tbody></table>
 <Pager n={page} count={count} go={setPage} label="诊断记录"/>
 {picked&&<Sheet title="班次诊断" close={close}><div className="diag-detail"><DiagnosticView detail={detail.data} loading={!detail.data&&!detail.error} error={detail.error||""}/></div></Sheet>}
 </section>
}

export function SystemDiagnostics(props:Props){
 const [section,select]=useState(new URLSearchParams(location.search).get("section")==="collection"?"collection":"tasks");
 function change(value:string){
  select(value);const url=new URL(location.href);url.searchParams.set("section",value);url.searchParams.delete("run");window.history.replaceState(null,"",url);
 }
 return <div className="diagnostics">
  <div className="tabs" role="group" aria-label="诊断类型">{[["tasks","任务班次"],["collection","采集来源与缺口"]].map(([key,label])=><button className="tab" key={key} aria-pressed={section===key} onClick={()=>change(key)}>{label}</button>)}</div>
  {section==="collection"?<Collection key={props.date} {...props}/>:<RunHistory date={props.date}/>}
 </div>
}
