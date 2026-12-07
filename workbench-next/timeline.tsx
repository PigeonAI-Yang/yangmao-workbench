import React,{useEffect,useLayoutEffect,useMemo,useRef,useState} from "react";
import {collectAllEvents,collectRelationshipEvents,type DaySlice,type RlTask} from "../ui/timeline";
import {mountAxis} from "./axis";
import type {FrameProps} from "../ui/main";
import {processEvents,type AxisEvent} from "./process-events";
import {Icon} from "./icons";

const dayAt=(ms:number)=>new Date(ms+28800000).toISOString().slice(0,10);
const clock=(ms:number)=>new Date(ms+28800000).toISOString().slice(11,16);
const glyph=(e:AxisEvent)=>e.isSchedule?"schedcal":e.lane==="互动"?"people":e.platform==="bilibili"?"bili":e.platform==="x"?"x":"file";
function Popup({items,close}:{items:AxisEvent[];close:()=>void}){
  const [n,set]=useState(0),dialog=useRef<HTMLDialogElement>(null);useEffect(()=>{dialog.current?.showModal()},[]);
  const e=items[n];
  return <dialog ref={dialog} onClose={close}><header className="dialog-title"><h2>{e.stateLabel}</h2><form method="dialog"><button className="icon-button plain" aria-label="关闭">×</button></form></header><div className="dialog-content">
    <h3>{e.title}</h3><p>{dayAt(e.ms)} · {e.dateOnly?"当日记录，时刻未记录":e.timePrefix+" "+clock(e.ms)} · {e.lane}</p>{e.subLabel&&<p>{e.subLabel}</p>}{e.excerpt&&<p>{e.excerpt}</p>}{e.url&&/^https?:\/\//i.test(e.url)&&<a target="_blank" rel="noreferrer" href={e.url}>打开原址 ↗</a>}
    {e.details?.length? <ul className="axis-evidence">{e.details.map((d,i)=><li key={i}>{d.href?<a href={d.href} target={d.original?"_blank":undefined} rel={d.original?"noreferrer":undefined}>{d.label}{d.original?" ↗":" ›"}</a>:d.label}{d.status&&<span className="dim"> · {d.status}</span>}</li>)}</ul>:null}
    {items.length>1&&<nav className="pager"><button className="icon-button" disabled={!n} onClick={()=>set(n-1)} aria-label="上一条">‹</button>{n+1} / {items.length}<button className="icon-button" disabled={n===items.length-1} onClick={()=>set(n+1)} aria-label="下一条">›</button></nav>}</div></dialog>
}
async function get<T>(url:string,signal:AbortSignal):Promise<T>{const r=await fetch(url,{signal});if(!r.ok)throw Error("读取失败："+r.status);return r.json()}
export function AxisPage({date,dates}:{date:string;dates:string[]}){
  const [range,setRange]=useState("日"),[base,setBase]=useState<AxisEvent[]>(),[relations,setRelations]=useState<AxisEvent[]>([]),[error,setError]=useState(""),[missing,setMissing]=useState<string[]>([]),[show,setShow]=useState<AxisEvent[]>();
  const root=useRef<HTMLDivElement>(null),weekly=range==="周",endDay=Date.parse(date+"T00:00:00Z")/60000+1440,startDate=new Date((endDay-(weekly?7:1)*1440)*60000).toISOString().slice(0,10);
  const requested=dates.filter(d=>d>=startDate&&d<=date).sort().join(",");
  useEffect(()=>{const a=new AbortController();get<DaySlice[]>("/api/timeline",a.signal).then(d=>setBase(collectAllEvents(d))).catch(e=>{if(!a.signal.aborted)setError(e.message)});return ()=>a.abort()},[]);
  useEffect(()=>{const a=new AbortController();setRelations([]);setMissing([]);
    const days=requested?requested.split(","):[];
    Promise.allSettled(days.map(async date=>({date,tasks:(await get<{tasks:RlTask[]}>("/api/days/"+date+"/role-work",a.signal)).tasks}))).then(rs=>{if(!a.signal.aborted){
      setRelations(collectRelationshipEvents(rs.flatMap(r=>r.status==="fulfilled"?[r.value]:[])));setMissing(days.filter((_,i)=>rs[i].status==="rejected"))
    }});return ()=>a.abort()},[requested]);
  const [process,setProcess]=useState<AxisEvent[]>([]),[unread,setUnread]=useState<string[]>([]);
  useEffect(()=>{const controller=new AbortController(),days=requested?requested.split(","):[];
    setProcess([]);setUnread([]);setShow(undefined);
    Promise.allSettled(days.map(async d=>processEvents(await get<NonNullable<FrameProps["day"]>>("/api/days/"+d,controller.signal)))).then(results=>{
      if(controller.signal.aborted)return;
      setProcess(results.flatMap(result=>result.status==="fulfilled"?result.value:[]));
      setUnread(days.filter((_,i)=>results[i].status==="rejected"));
    });return ()=>controller.abort()
  },[requested]);
  const groups=useMemo(()=>{
    const dated=new Map<number,AxisEvent[]>(),undated:AxisEvent[]=[];
    for(const e of [...base||[],...relations,...process].sort((a,b)=>a.ms-b.ms)){
      const d=dayAt(e.ms);if(d<startDate||d>date)continue;if(e.dateOnly&&!weekly){undated.push(e);continue}
      const t=weekly?Date.parse(d+"T00:00:00Z")/60000:Math.floor((e.ms+28800000)/60000)%1440;
      if(!dated.has(t))dated.set(t,[]);dated.get(t)!.push(e)
    }
    return {stops:Array.from(dated).sort(([a],[b])=>a-b),undated}
  },[base,relations,process,date,startDate,weekly]);
  useLayoutEffect(()=>{if(root.current)return mountAxis(root.current,range,endDay)},[range,groups,endDay]);
  return <div className="view" data-view="timeline" ref={root}><h1 className="view-title">时间线</h1><div className="bar timeframe"><div className="controls"><span className="date"><Icon name="calendar"/>{date}</span><div className="tabs">{["日","周"].map(r=><button key={r} className="tab" aria-pressed={range===r} onClick={()=>{setShow(undefined);setRange(r)}}>{r}</button>)}</div></div>
    <div className="chrono-scale" role="group" aria-label="时间刻度"><button className="tab fit-scale" disabled={!groups.stops.length}>适应高度</button><span>−</span><input type="range" min="0" max="100" step="1" aria-label="时间轴缩放" disabled={!groups.stops.length}/><span>+</span><output/></div></div>
    {error&&<p role="alert">{error}</p>}{missing.length>0&&<p role="status">以下日期的互动记录未读到：{missing.join("、")}</p>}
    {unread.length>0&&<p role="status">以下业务日的过程记录未读到：{unread.join("、")}</p>}
    {groups.undated.length>0&&<button className="button axis-undated" onClick={()=>setShow(groups.undated)}>{groups.undated.length===1?groups.undated[0].title:"当日记录（"+groups.undated.length+" 条）"} · 时刻未记录 ›</button>}
    <section className="chrono-viewport" tabIndex={0} aria-label="时间轴事件" key={range+date}>{groups.stops.length?<div className="chrono-paper"><div className="chrono-plot"><div className="chrono-ruler" aria-hidden="true"/><ol className={"chronicle"+(weekly?" by-day":"")} aria-label="按时间排列的事件">{groups.stops.map(([minute,items],i)=><li key={minute} className="chrono-stop" data-minute={minute}><span className="chrono-dot" aria-hidden="true"/>{[items.slice(0,1),items.slice(1)].filter(a=>a.length).map((batch,j)=>{const e=batch[0];return <button key={j} className={"chrono-entry "+((i+j)%2?"right":"left")} onClick={()=>setShow(batch)}><span className="chrono-meta"><time>{weekly?dayAt(e.ms).slice(5):clock(e.ms)}</time> · <Icon name={glyph(e)}/>{weekly?"当日记录":e.stateLabel}</span><span className="chrono-name">{e.title}{batch.length>1?" 等 "+batch.length+" 条":""}</span></button>})}</li>)}</ol></div></div>:<p className="axis-empty">{base?"本时段没有已记录时刻的事件。":"正在读取时间线…"}</p>}</section>
    {show&&<Popup items={show} close={()=>setShow(undefined)}/>}</div>
}
