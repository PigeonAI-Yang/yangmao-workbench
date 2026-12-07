import React,{useState} from "react";
import type {FrameProps} from "../ui/main";
import {Insights} from "../ui/operations";
import {VideoWorkRegistry} from "../ui/video-registry";
import {VideoStats,videoRunLabels} from "../ui/video-stats";
import {Pager,Sheet,bjTime} from "./controls";
import {Icon} from "./icons";

export function Business({date,day,error}:Pick<FrameProps,"date"|"day"|"error">){
 const [range,days]=useState(7),[jobsPage,jump]=useState(0),[workPage,go]=useState(0),[sheet,open]=useState("");
 const metrics=day?.video_metrics,jobs=metrics?.jobs||[],end=Date.parse(date+"T00:00:00+08:00")+864e5,start=end-range*864e5;
 const latest=new Map<string,NonNullable<typeof metrics>["samples"][number]>();
 for(const s of metrics?.samples||[]){const stamp=Date.parse(s.observed_at||"");
   if(s.platform!=="bilibili"||s.metric!=="bilibili_creator_plays"||s.precision!=="creator_exact"||!(stamp>=start&&stamp<end))continue;
   const key=JSON.stringify([s.account,s.work_id]);
   if(!latest.has(key)||stamp>Date.parse(latest.get(key)!.observed_at!))latest.set(key,s)
 }
 const works=[...latest.values()].sort((a,b)=>b.value-a.value),jc=Math.ceil(jobs.length/4),wc=Math.ceil(works.length/3),jp=Math.min(jobsPage,Math.max(0,jc-1)),wp=Math.min(workPage,Math.max(0,wc-1)),max=Math.max(1,...works.map(s=>s.value));
 const report=day?.insights?.weekly;
 return <div className="view" data-view="business"><h1 className="view-title">经营</h1>
 <section className="group business-shifts"><div className="head"><h2><Icon name="play"/>视频班次</h2><div className="controls"><small>{date} · 北京</small><button className="link-button" onClick={()=>open("指标明细")}>指标明细 ›</button></div></div>
 <table className="tbl"><thead><tr>{["班次","计划时刻","最近回收","回执"].map(k=><th key={k}>{k}</th>)}</tr></thead><tbody>{jobs.slice(jp*4,jp*4+4).map(j=><tr key={j.slot}><td title={j.slot}>{j.slot.includes("bili")?"B 站":j.slot.includes("youtube")?"YouTube":j.slot.includes("wechat")?"视频号":j.slot.includes("-x-")?"X":j.slot} · {j.slot.startsWith("manual")?"手动":j.slot.endsWith("late")?"夜班":"晚班"}</td><td>{bjTime(j.scheduled_for)}</td><td>{bjTime(j.finished_at)}</td><td><button className="link-button" onClick={()=>open(j.slot)}>{videoRunLabels[j.state]||j.state} ›</button></td></tr>)}</tbody></table>
 {!jobs.length&&<p className="panel dim">{error||(!day?"正在读取业务日…":"当日没有登记视频班次。")}</p>}<Pager n={jp} count={jc} go={jump} label="视频班次"/></section>
 <div className="columns two"><section className="panel video-hbars"><div className="head"><h2><Icon name="layers"/>作品表现</h2><button className="link-button" onClick={()=>open("作品登记")}>作品登记 ›</button></div>
 <div className="bar"><div className="tabs">{[7,30].map(k=><button className="tab" key={k} aria-pressed={range===k} onClick={()=>{days(k);go(0)}}>近 {k} 天</button>)}</div><small>B 站 · 最近播放量</small></div>
 <div className="hbars">{works.slice(wp*3,wp*3+3).map(s=><div className="hbar" key={s.work_id}><a className="ellipsis" href={s.url} target="_blank" rel="noreferrer" title={s.work_id}>{s.episode} · {s.work_id}</a><span className="track" aria-hidden="true"><span className="fill" style={{width:(100*s.value/max)+"%"}}/></span><strong>{s.value.toLocaleString("zh-CN")}</strong></div>)}</div>{!works.length&&<p className="dim">{day?"所选时段没有已核实的作品播放读数。":"正在读取作品数据…"}</p>}
 <Pager n={wp} count={wc} go={go} label="作品"/></section>
 <section className="panel insights-pane"><div className="head"><h2><Icon name="bulb"/>洞察与后续</h2></div>{report?<><small>{report.date} 周报</small>{[...(report.summary||[]).slice(0,1),...(report.actions||[]).slice(0,1)].map((x,i)=><p className="clipped" key={i}>{x}</p>)}</>:<p className="dim">暂无周报。</p>}<button className="link-button" onClick={()=>open("经营报告")}>查看报告与后续 ›</button></section></div>
 {sheet&&<Sheet title={jobs.some(j=>j.slot===sheet)?"班次回执":sheet} close={()=>open("")}>{sheet==="作品登记"?<VideoWorkRegistry date={date} metrics={metrics}/>:sheet==="指标明细"?<VideoStats data={metrics}/>:sheet==="经营报告"?<Insights date={date} data={day?.insights} followups={day?.followups}/>:metrics?<VideoStats data={{...metrics,jobs:jobs.filter(j=>j.slot===sheet),samples:[],platforms:[]}}/>:null}</Sheet>}</div>
}
