import React,{useState} from "react";
import {useRead} from "./controls";

const endpoint="/api/task-admin/relationship_follow/parameters";
type Field=readonly [key:string,label:string];
type ParameterRow=readonly [label:string,unit:string,...fields:Field[]];
const groups:readonly {label:string;nested?:boolean;rows:readonly ParameterRow[]}[]=[
 {label:"关注额度",rows:[
  ["每日上限","次",["daily_limit","每日关注上限"]],
  ["滚动一小时上限","次",["rolling_hour_limit","滚动一小时关注上限"]]]},
 {label:"动作节奏",nested:true,rows:[
  ["每组关注数","次",["group_min","每组最少动作数"],["group_max","每组最多动作数"]],
  ["组内动作间隔","秒",["between_actions_min_seconds","动作最小间隔（秒）"],["between_actions_max_seconds","动作最大间隔（秒）"]],
  ["组间等待时间","秒",["between_groups_min_seconds","组间最短等待（秒）"],["between_groups_max_seconds","组间最长等待（秒）"]]]},
 {label:"采样请求",rows:[
  ["空队列等待","秒",["empty_discovery_min_seconds","空队列最短等待（秒）"],["empty_discovery_max_seconds","空队列最长等待（秒）"]],
  ["请求最小间隔","秒",["request_min_interval_seconds","请求最小间隔（秒）"]],
  ["请求随机延迟上限","秒",["request_jitter_max_seconds","请求随机延迟上限（秒）"]],
  ["主页最小间隔","秒",["profile_min_gap_seconds","主页最小间隔（秒）"]],
  ["每小时请求上限","次",["hourly_x_request_budget","每小时请求预算"]]]}
];
type Params<T>=Record<string,T|Record<string,T>> & {action_pacing:Record<string,T>};
type Config={latest:{parameters:Params<number>;version:number};limits:Params<[number,number]>};
export function FollowParameters(){
 const [rev,refresh]=useState(0),{data,error}=useRead<Config>(endpoint,rev);
 const [editing,edit]=useState(false);
 const [message,say]=useState(""),[busy,wait]=useState(false);
 async function submit(e:React.FormEvent<HTMLFormElement>){
  e.preventDefault();if(!data||busy)return;
  const form=new FormData(e.currentTarget),restore=((e.nativeEvent as SubmitEvent).submitter as HTMLButtonElement)?.value==="restore_defaults";
  if(restore&&!window.confirm("恢复关注运行参数的默认值？已开始的批次保持原参数。"))return;
  const parameters:Params<number>={...data.latest.parameters,action_pacing:{...data.latest.parameters.action_pacing}};
  for(const group of groups)for(const [,,...fields] of group.rows)for(const [key] of fields)
   (group.nested?parameters.action_pacing:parameters)[key]=Number(form.get(key));
  wait(true);say("");
  try{
   const res=await fetch(endpoint,{method:"PUT",headers:{"Content-Type":"application/json"},body:JSON.stringify({
    action:restore?"restore_defaults":"save",expected_version:data.latest.version,actor:String(form.get("actor")).trim(),reason:String(form.get("reason")).trim(),...(!restore&&{parameters})
   })});
   if(!res.ok)throw Error((await res.json().catch(()=>null))?.error||"保存失败："+res.status);
   edit(false);refresh(v=>v+1);say(restore?"已恢复默认值。":"已保存，下一批关注生效。");
  }catch(err){say((err as Error).message)}finally{wait(false)}
 }
 return <section className="rel-config"><div className="head rel-config-head"><div className="rel-title"><h2>关注运行参数</h2>{data&&<small className="dim">版本 {data.latest.version}</small>}</div>
 {data&&!editing&&<button type="button" className="link-button" onClick={()=>{say("");edit(true)}}>编辑参数</button>}</div>
 {error&&<p role="alert">{error} <button type="button" className="link-button" onClick={()=>refresh(v=>v+1)}>重新读取</button></p>}{!data&&!error&&<p role="status">正在读取参数…</p>}
 {data&&<form key={data.latest.version+"-"+rev} onSubmit={submit}><fieldset disabled={busy}>
 <table className="rel-grid rel-param-table" aria-label="关注运行参数"><colgroup><col/><col/><col/></colgroup>
 <thead><tr>{["类别","参数",editing?"修改值":"当前设置"].map(t=><th key={t} scope="col">{t}</th>)}</tr></thead>
 {groups.map(group=><tbody key={group.label}>{group.rows.map(([label,unit,...fields],i)=>{
  const values=group.nested?data.latest.parameters.action_pacing:data.latest.parameters;
  return <tr key={label}>{!i&&<th scope="rowgroup" rowSpan={group.rows.length}>{group.label}</th>}<th scope="row">{label}</th><td><div className="rel-values">
  {editing?fields.map(([key,fullLabel],j)=>{const range=(group.nested?data.limits.action_pacing:data.limits)[key] as [number,number];
   return <React.Fragment key={key}>{j>0&&<span aria-hidden="true">–</span>}<input aria-label={fullLabel} title={fullLabel} type="number" name={key} defaultValue={values[key] as number} min={range[0]} max={range[1]} required/></React.Fragment>}):
   <span className="rel-number">{fields.map(([key])=>String(values[key])).join("–")}</span>}<span className="rel-unit">{unit}</span>
  </div></td></tr>})}</tbody>)}</table>
 {editing&&<>
 <div className="rel-audit"><label>办理人<input name="actor" required maxLength={80}/></label><label>变更原因<input name="reason" required maxLength={400}/></label></div>
 <div className="controls"><button className="button" type="submit">保存关注参数</button><button className="button" type="button" onClick={()=>{edit(false);say("");refresh(v=>v+1)}}>取消</button><button className="link-button rel-restore" type="submit" value="restore_defaults">恢复默认值</button></div></>}
 </fieldset></form>}
 {message&&<p role="status">{message}</p>}</section>
}
