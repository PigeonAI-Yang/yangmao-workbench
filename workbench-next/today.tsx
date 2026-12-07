import React,{useState} from "react";
import type {FrameProps} from "../ui/main";
import {useOpenWork} from "../ui/open-work";
import type {DaySlice} from "../ui/timeline";
import {Icon} from "./icons";
import {Pager,bjDay,bjTime,route,useRead} from "./controls";

type Props=Pick<FrameProps,"date"|"day"|"dates"|"notImported"|"error">;
type Task={id:number;title:string;events:{action:string;actor:string;at:string}[]};
export function Today({date,day,notImported,error}:Props){
 const tl=useRead<DaySlice[]>("/api/timeline"),roles=useRead<{tasks:Task[]}>("/api/days/"+date+"/role-work");
 const {tasks,error:openError}=useOpenWork(),[n,go]=useState(0);
 const pubs=tl.data?.find(d=>d.date===date)?.publications?.filter(p=>!!p.url);
 const posts=[...pubs||[]].sort((a,b)=>(b.published_at||"").localeCompare(a.published_at||""));
 const ds=[...day?.drafts||[]].filter(d=>d.revision>0&&bjDay(d.saved_at)===date).sort((a,b)=>b.saved_at.localeCompare(a.saved_at));
 const growth=(day?.interaction?.items||[]).filter(i=>bjDay(i.at)===date).sort((a,b)=>b.at.localeCompare(a.at));
 const handoffs=(roles.data?.tasks||[]).flatMap(t=>t.events.filter(e=>bjDay(e.at)===date).map(e=>({...e,task:t}))).sort((a,b)=>b.at.localeCompare(a.at));
 const jobs=(day?.video_metrics?.jobs||[]).filter(j=>j.state!=="archive_replayed"&&!/archiv/i.test(j.result?.scope||"")&&bjDay(j.finished_at||j.started_at)===date).sort((a,b)=>(b.finished_at||b.started_at||"").localeCompare(a.finished_at||a.started_at||""));
 const pending=(tasks||[]).filter(t=>t.day<=date).sort((a,b)=>b.day.localeCompare(a.day)),count=Math.ceil(pending.length/4),idx=Math.min(n,Math.max(0,count-1));
 const handoff=handoffs[0],job=jobs[0],post=posts[0],draft=ds[0],interaction=growth[0];
 const platforms=[...new Set((job?.result?.platforms||[]).map(p=>({bilibili:"B 站",youtube:"YouTube",wechat:"微信视频号",x:"X"} as Record<string,string>)[p.platform]||p.platform))];
 const dayStatus=!day?(error||"正在读取…"):undefined;
 const postStatus=tl.error||(!tl.data?"正在读取实发回执…":"尚无实发回执");
 const receipt=(time:string,kind:string,record:string,href?:string,action?:string,note?:string)=><tr>
  <td>{time}</td><td>{kind}</td>
  <td><div className="receipt-record"><span title={record}>{record}</span>{note&&<small>{note}</small>}</div></td>
  <td>{href?<a className="link-button" href={href} target={href.startsWith("?")?undefined:"_blank"} rel="noreferrer">{action} ›</a>:"—"}</td>
 </tr>;
 return <div className="view" data-view="today">
 <section className="section"><div className="head"><h2>待办原单</h2>{tasks&&!openError&&<span className="queue-count">{pending.length} 项</span>}</div><div className="group data-group"><table className="tbl"><thead><tr>{["事项","原业务日","负责","下一步","入口"].map(h=><th key={h}>{h}</th>)}</tr></thead><tbody>{pending.slice(idx*4,idx*4+4).map(t=><tr key={t.id}><td><span className="cell-title"><span className="ellipsis" title={t.title}>{t.title}</span></span></td><td><span className="task-origin"><time dateTime={t.day} title={t.day}>{t.day.slice(0,4)===date.slice(0,4)?t.day.slice(5):t.day}</time> · {t.day===date?"本日":"结转"}</span></td><td>{t.next_role||t.assignee||"—"}</td><td>{{claim:"领取",deliver:"交付",receive:"签收",review:"复核"}[t.next_action||""]||t.next_action||"—"}</td><td><a className="link-button" href={route("work",t.day,{task:String(t.id)})}>原单 #{t.id} ›</a></td></tr>)}{!pending.length&&<tr><td colSpan={5}>{openError||(!tasks?"正在读取待办…":"没有读到当前未结原单。")}</td></tr>}</tbody></table><Pager n={idx} count={count} go={go} label="待办"/></div></section>
 <section className="section"><div className="head"><h2>当日回执</h2></div>
 <div className="group"><table className="tbl receipt-table" aria-label="当日回执"><colgroup><col className="receipt-time"/><col className="receipt-kind"/><col/><col className="receipt-action"/></colgroup>
 <thead><tr>{["时间","类别","记录","入口"].map(h=><th key={h} scope="col">{h}</th>)}</tr></thead>
 <tbody>
 {handoff?receipt(bjTime(handoff.at),"岗位交接",handoff.task.title,route("work",date,{task:String(handoff.task.id)}),"原单 #"+handoff.task.id):receipt("—","岗位交接",roles.error||(!roles.data?"正在读取…":"暂无办理记录"))}
 {job?receipt(bjTime(job.finished_at||job.started_at),"数据回收",[platforms.join("、"),"采样班次已记录"].filter(Boolean).join(" "),route("insights",date),"班次记录"):receipt("—","数据回收",dayStatus||"暂无班次回执")}
 {post&&receipt(post.date_only?"当日":bjTime(post.published_at||""),"发帖",post.title,post.url||undefined,"原帖")}
 {draft?receipt("—","发帖",draft.title,route("write",date,{[/^C-/.test(draft.fact)?"candidate":"fact"]:draft.fact,channel:draft.channel}),"写稿","草稿 r"+draft.revision+(!post?"，"+postStatus:"")):!post&&receipt("—","发帖",postStatus)}
 {interaction?receipt(bjTime(interaction.at),"增长",[interaction.kind,interaction.topic].filter(Boolean).join(" · "),route("ledger",date,{tab:"interaction"}),"流水"):receipt("—","增长",dayStatus||"暂无可核记录")}
 </tbody></table>
 <div className="intake"><Icon name="layers"/><strong>采集</strong>{day&&!notImported?<><span>去重帖 <b>{day.counts.x_count_complete||day.counts.x_unique_observed?day.counts.x_unique_observed:"—"}</b></span><span>候选 <b>{day.counts.candidates}</b></span><span>新事实卡 <b>{day.counts.facts}</b></span></>:<span>{notImported?"当日素材尚未入台":error||"正在读取…"}</span>}</div></div></section>

 </div>
}
