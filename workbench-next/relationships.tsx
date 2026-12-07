import React,{createContext,useContext,useState} from "react";
import type {FrameProps} from "../ui/main";
import type {Task} from "../ui/role-work";
import {useOverview} from "../ui/social-overview";
import {TaskAdmin,ScheduleControl,taskResult,type TaskLayoutProps} from "../ui/task-admin";
import {GrowthPolicyPanel} from "../ui/growth-policy";
import {FollowParameters} from "./follow-parameters";
import {Pager,Sheet,bjDay,bjTime,route,useRead} from "./controls";
import "./relationships.css";

const names:Record<string,string>={follow_candidate:"关注候选",unfollow_review:"取关复核",nightly_audit:"夜审复核",assigned:"待领取",claimed:"处理中",delivered:"待签收",received:"已签收",
 followed_manually:"已关注",unfollowed_manually:"已取关",followback_confirmed:"已确认回关",no_followback_observed:"已核未回关",observation_unknown:"回关待核",no_action:"决定不操作",action_unknown:"动作待对账",followed:"已关注",unfollowed:"已取关"};
function LaneStatus({tasks,error,message,loading,busy,toggle,saveSchedule,reload,editingParams}:TaskLayoutProps & {editingParams:boolean}){
 return <section className="section"><div className="head"><h2>运行状态</h2><button className="link-button" disabled={loading||busy} onClick={reload}>刷新状态</button></div>
 <div className="group rel-status">{["relationship_follow","relationship_review"].map((id,i)=>{
  const task=tasks.find(t=>t.id===id),label=i?"取关 · 到期复核":"X 关注";
  if(!task)return <p key={id}>{label}：{loading?"正在读取…":"未取得班次状态"}</p>;
  return <div className="rel-lane" key={id}><div><strong>{label}</strong><small>{task.schedule?.text?.replace(/^全天持续[；， ]*/,"")||""}</small></div>
  <div><small>最近班次</small><span>{taskResult(task)}</span>{task.online_hold&&<small role="status">在线动作暂停：{task.online_hold.reason||"待复核"}</small>}</div>
  <div>{i&&!editingParams?<ScheduleControl task={task} busy={busy} onSave={saveSchedule}/>:<span>{i?task.schedule?.at||"—":"全天持续"}</span>}</div>
  <div className="rel-switch"><span>{task.enabled===true?"已开启":task.enabled===false?"已关闭":"状态未知"}</span>
  {typeof task.enabled==="boolean"&&<button type="button" role="switch" className="switch" aria-label={label+"开关"} aria-checked={task.enabled} disabled={busy||loading||!!error||!task.controllable||task.integration==="not_integrated"} onClick={()=>toggle(task,!task.enabled)}/>}</div></div>
 })}</div>{error&&<p role="alert">{error}</p>}{message&&<p role="status">{message}</p>}</section>
}
type Row={id:string;kind:string;target:string;state:string;at?:string;href?:string;evidence?:string};
type PageData=Pick<FrameProps,"date"|"day"|"error">;
const PageContext=createContext<PageData|null>(null);
export function Relationships(props:PageData){
 const catalog=useOverview(props.date,7);
 const [platform,selectPlatform]=useState(()=>new URLSearchParams(location.search).get("platform")||"x");
 const platforms=catalog.data?.platforms||[],active=platforms.find(p=>p.id===platform);
 const isX=platform==="x",name=active?.name||(isX?"X":"");
 function select(id:string){
  const url=new URL(location.href);url.searchParams.set("platform",id);
  history.pushState(null,"",url);selectPlatform(id);
 }
 return <div className="view" data-view="relationships"><header className="rel-platform">
  <div><h2>{isX?"X · 关注与取关":name?name+" · 账号互动":"账号互动"}</h2>{active?.account?.id&&<small className="dim">{active.account.id}</small>}</div>
  <label>平台<select aria-label="社媒平台" value={platform} onChange={e=>select(e.target.value)}>
   {!platforms.some(p=>p.id==="x")&&<option value="x">X</option>}
   {!isX&&!active&&<option value={platform}>{catalog.loading?"读取中…":"未知平台"}</option>}
   {platforms.map(p=><option value={p.id} key={p.id}>{p.name}</option>)}
  </select></label></header>
  {catalog.error&&<p role="alert">平台列表读取失败：{catalog.error}</p>}
  {isX?<PageContext.Provider value={props}><TaskAdmin Layout={RelationshipLayout}/></PageContext.Provider>:
   <section className="group rel-config"><p role="status">{active?name+"尚未接入账号互动。":catalog.loading?"正在读取平台…":catalog.error?"暂时无法确认这个平台。":"未找到这个平台，请重新选择。"}</p></section>}
 </div>
}
function RelationshipLayout(control:TaskLayoutProps){
 const {date,day,error}=useContext(PageContext)!;
 const reviewTask=control.tasks.find(t=>t.id==="relationship_review");
 const [tab,select]=useState("复核单"),[filter,setFilter]=useState("全部"),[history,showHistory]=useState(false),[query,search]=useState(""),[n,go]=useState(0),[revision,refresh]=useState(0),[picked,pick]=useState<Row>();
 const cases=useRead<{tasks:Task[]}>("/api/days/"+date+"/role-work",revision);
 const related=(cases.data?.tasks||[]).filter(t=>t.relationship).sort((a,b)=>b.id-a.id);
 const review=tab==="复核单",legacy=!review&&history;
 const rows:Row[]=review?related.map(t=>({id:String(t.id),kind:names[t.relationship!.intent]||t.relationship!.intent,target:t.relationship!.target,state:names[t.state]||t.state,href:route("work",date,{task:String(t.id)})})):
 legacy?(day?.interaction.items||[]).filter(r=>/关注|取关|follow/i.test(r.kind+" "+r.status)).map(r=>({id:String(r.id),kind:r.kind,target:r.topic||"—",state:names[r.status]||r.status,at:r.at,evidence:r.receipt||undefined})):
 related.flatMap(t=>{const r=t.relationship!,href=route("work",date,{task:String(t.id)});
  const observed=r.observations.map(o=>({id:String(t.id),kind:names[r.intent]||r.intent,target:r.target,state:names[o.outcome]||o.outcome,at:o.at,href,evidence:o.evidence}));
  if(r.manual_action&&!r.manual_action.confirmed_at&&!observed.some(o=>o.state===names.action_unknown))observed.push({id:String(t.id),kind:names[r.intent]||r.intent,target:r.target,state:"动作待对账",at:r.manual_action.prepared_at,href,evidence:"尚无确认回执"});
  return observed;
 }).sort((a,b)=>Date.parse(b.at)-Date.parse(a.at));
 const matches=rows.filter(r=>(!review||filter==="全部"||r.kind===filter)&&[r.id,r.target,r.state,r.kind].join(" ").toLowerCase().includes(query.trim().replace(/^@/,"").toLowerCase()));
 const count=Math.ceil(matches.length/8),idx=Math.min(n,Math.max(0,count-1)),problem=legacy?error:cases.error,loading=legacy?!day:!cases.data;
 return <><LaneStatus {...control} editingParams={tab==="运行参数"}/>
 <section className="section"><div className="bar"><div className="tabs">{["复核单","动作台账","运行参数","增长规则"].map(k=><button className="tab" key={k} aria-pressed={k===tab} onClick={()=>{select(k);go(0);search("")}}>{k}</button>)}</div></div>
 {tab==="运行参数"?<div className="group rel-parameters"><FollowParameters/><section className="rel-config"><div className="head"><h2>取关复核定时</h2>{reviewTask&&<ScheduleControl task={reviewTask} busy={control.busy||!!control.error} onSave={control.saveSchedule}/>}</div></section></div>:
 tab==="增长规则"?<div className="group rel-parameters"><div className="rel-config"><GrowthPolicyPanel collapsible={false}/></div></div>:
 <div className="group rel-list"><div className="rel-tools">{review?<select aria-label="复核类型" value={filter} onChange={e=>{setFilter(e.target.value);go(0)}}>{["全部","关注候选","取关复核","夜审复核"].map(k=><option key={k}>{k}</option>)}</select>:<select aria-label="台账来源" value={history?"history":"cases"} onChange={e=>{showHistory(e.target.value==="history");go(0)}}><option value="cases">当日原单回执</option><option value="history">历史互动流水</option></select>}
 <input aria-label="搜索关系记录" placeholder="账号、状态或单号" value={query} onChange={e=>{search(e.target.value);go(0)}}/>
 {!legacy&&<button className="link-button" onClick={()=>refresh(v=>v+1)}>刷新记录</button>}</div>
 <table className="rel-grid rel-records" aria-label={tab}><colgroup><col/><col/><col/><col/></colgroup><thead><tr>{[review?"复核类型":"记录时间","账号",review?"办理状态":"记录结果","原单"].map(h=><th key={h} scope="col">{h}</th>)}</tr></thead><tbody>{matches.slice(idx*8,idx*8+8).map((r,i)=><tr key={r.id+":"+i}><td>{review?r.kind:r.at?bjDay(r.at)+" "+bjTime(r.at):"—"}</td><td>{r.target==="—"?"—":"@"+r.target.replace(/^@/,"")}</td><td>{r.state}</td><td>{r.href?<a className="link-button" href={r.href}>#{r.id} ›</a>:<button className="link-button" onClick={()=>pick(r)}>#{r.id} ›</button>}</td></tr>)}
 {!matches.length&&<tr><td colSpan={4} className="rel-empty" role="status">{problem|| (loading?"正在读取…":query?"没有匹配的记录":legacy?"没有读到历史关注或取关流水":review?"该业务日没有符合条件的复核单":"该业务日原单暂无关系回执")}</td></tr>}</tbody></table>
 <div className="rel-list-foot">{!loading&&!problem&&<span>共 {matches.length} 条</span>}<Pager n={idx} count={count} go={go} label={tab}/></div></div>}
 </section>{picked&&<Sheet title={"历史流水 #"+picked.id} close={()=>pick(undefined)}><p>{picked.kind} · {picked.target} · {picked.state}</p><p>{picked.at&&bjDay(picked.at)+" "+bjTime(picked.at)}</p><p>{picked.evidence||"这条历史流水没有附加回执。"}</p></Sheet>}</>
}
