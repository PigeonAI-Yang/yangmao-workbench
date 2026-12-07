import type {FrameProps} from "../ui/main";
import type {TLEvent} from "../ui/timeline";
import {route} from "./controls";

type Day=NonNullable<FrameProps["day"]>;
type Detail={label:string;status?:string;href?:string;original?:boolean};
export type AxisEvent=Pick<TLEvent,"ms"|"dateOnly"|"title"|"stateLabel"|"lane"|"timePrefix">&
 Partial<Pick<TLEvent,"platform"|"isSchedule"|"url"|"subLabel"|"excerpt">>&{details?:Detail[]};

const dayEvidence=(date:string,id:string|null|undefined)=>id?"/api/days/"+date+"/evidence/"+encodeURIComponent(id):undefined;

export function collectionDiagnostics(day:Day){
 return [
  ...day.pools.map(p=>({kind:"材料池",label:p.id,status:p.status==="loaded"?"已载入":p.status,href:dayEvidence(day.date,p.evidence)})),
  ...day.stages.map(s=>({kind:"采集阶段",label:s.name||s.id,status:s.reason||s.status,href:dayEvidence(day.date,s.evidence)})),
 ];
}

export function processEvents(day:Day):AxisEvent[]{
 const out:AxisEvent[]=[],date=day.date;
 function add(at:string|undefined|null,stateLabel:string,title:string,opts:Partial<AxisEvent>={}){
  if(!at)return;
  const dateOnly=/^\d{4}-\d{2}-\d{2}$/.test(at),ms=Date.parse(dateOnly?at+"T00:00:00+08:00":at);
  if(Number.isFinite(ms))out.push({ms,dateOnly,title,stateLabel,lane:"工作过程",timePrefix:"",...opts});
 }
 const started=day.started||day.morning_job?.started;
 if(day.revision>0){
  add(day.planned,"计划","晨班计划开始",{isSchedule:true,subLabel:started?"计划时间，实际启动另见记录。":"未见本业务日的启动回执。"});
  add(started,"启动","晨班实际启动",{details:day.start_evidence?[{label:"启动原件",href:dayEvidence(date,day.start_evidence),original:true}]:[]});
 }
 for(const d of day.drafts||[]){
  if(d.revision>0)add(d.saved_at,"草稿保存",d.title||"未命名草稿",{subLabel:"本地保存 · r"+d.revision,details:[{label:"查看稿件",href:route("write",date,{[/^C-/.test(d.fact)?"candidate":"fact"]:d.fact,channel:d.channel})}]});
 }
 for(const j of day.video_metrics?.jobs||[]){
  if(j.state==="archive_replayed"||/archiv/i.test(j.result?.scope||""))continue;
  const platforms=[...new Set((j.result?.platforms||[]).map(p=>({x:"X",bilibili:"B 站",youtube:"YouTube",wechat:"微信视频号"} as Record<string,string>)[p.platform]||p.platform))];
  const status=({partial:"部分完成",completed:"已完成",failed:"失败",running:"运行中"} as Record<string,string>)[j.state]||j.state;
  add(j.finished_at||j.started_at,j.finished_at?"回收班次结束":"回收班次启动",[platforms.join("、"),"数据回收"].filter(Boolean).join(" ")+" · "+status,{subLabel:"班次："+j.slot,details:[{label:"查看班次记录",href:route("insights",date)}]});
 }
 return out;
}
