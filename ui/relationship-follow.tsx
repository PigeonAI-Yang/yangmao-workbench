import React,{useState} from "react";
import {jsonRequest} from "./operations";

type FollowResult = {
  status?:string; error?:string; uid?:string; observation_id?:string; viewer_relationship?:string;
  stop?:{reason?:string};followback?:string;evidence?:string;
};
export type FollowSchedule={state:string;due_at:string;deadline:string;reason?:string|null};
type FollowProps = {
  date:string; id:number; actor:string; target:string; held?:boolean; phase?:string;
  schedule?:FollowSchedule|null;
  lane?:{enabled:boolean;local_spacing_until?:string|null}; refresh:()=>Promise<void>;
};

function chromeCommand(scope:Pick<FollowProps,"date"|"id"|"actor">,command:"observe"|"execute"|"night_review") {
  return new Promise<FollowResult>((resolve,reject)=>{
    const requestId=crypto.randomUUID();
    const eventType=command==="night_review"?"ym-night-review":"ym-relation-follow";
    const receive=(event:MessageEvent)=>{
      if(event.source!==window||event.origin!==location.origin||
         event.data?.type!==eventType+"-result"||event.data.requestId!==requestId)return;
      clearTimeout(timer);window.removeEventListener("message",receive);
      if(event.data.result?.error)reject(Error(event.data.result.error));
      else resolve(event.data.result||{});
    };
    const timer=window.setTimeout(()=>{
      window.removeEventListener("message",receive);
      reject(Error("日常 Chrome 没有回执。请确认使用已配对的新扩展；若已确认办理，原单只对账。"));
    },25000);
    window.addEventListener("message",receive);
    window.postMessage({type:eventType,requestId,command,day:scope.date,
      id:scope.id,actor:scope.actor},location.origin);
  });
}

export async function readNightReview(date:string,id:number,actor:string){
  const r=await chromeCommand({date,id,actor},"night_review");
  if(r.status==="observed")return r.evidence||"已核对同一 UID 的关系并登记观察。";
  if(r.status==="confirmed")return "已核实同一 UID 的取关结果。";
  if(r.status==="pending_reconciliation")return "仍未读到取关结果，保留待核，不再次操作。";
  if(r.status==="platform_stop_recorded"||r.status==="access_stop"||r.stop)return "已遇取关车道访问停点，保留原单。";
  return "没有取得可核对的同账号、同 UID 关系，未登记证据。";
}

const labels:Record<string,string>={
  target_opened:"已打开本单的 Chrome 标签。页面就绪后可读取。",
  loading:"标签正在加载，可以再读取；不会重新打开页面。",
  wrong_page:"原标签不在本单对象主页，未登记操作。",
  wrong_account:"当前 Chrome 的 X 登录账号与本单不符，未登记操作。",
  account_unconfirmed:"未从页面读到唯一的当前登录账号，未登记操作。",
  wrong_uid:"页面 UID 与本单原证据不同，未登记操作。",
  uid_unconfirmed:"未读到目标 UID 和当前关系，未登记操作。",
  profile_unconfirmed:"本单对象主页控件尚未核清，未登记操作。",
  confirmed:"已读回同账号同 UID 已关注。",
  already_following:"页面已有关注关系，本单没有再点击。",
  follow_not_authorized:"当前浏览器前态没有有效放行，请回原单核对。",
  pending_reconciliation:"尚未读回已关注；只继续对账，不再点击关注。",
  reconciliation_only:"已登记本单意图，只能回原单读回结果。",
  access_stop:"关注业务有访问停点，保留原单。",
  platform_stop_recorded:"已登记关注业务的页面停点。",
  disabled:"关注车道已关闭。",
  manual_action_tab_focused:"已定位本单标签。请在 X 亲自点击一次关注，然后回本单读回。",
};

export function RelationshipFollow(props:FollowProps) {
  const [busy,setBusy]=useState(false);
  const [before,setBefore]=useState<FollowResult|null>(null);
  const [note,setNote]=useState("");
  const [when,setWhen]=useState("");
  const pending=props.phase==="pending_reconciliation";
  if(props.phase==="confirmed")return <p role="status">{labels.confirmed}</p>;
  if(props.held)return <p>关注业务有访问停点。原单仍可留档，暂不打开 X。</p>;
  const describe=(result:FollowResult)=>result.status==="observed"?
    result.viewer_relationship==="not_following"?"已核对账号和 UID：当前未关注。":"已核对账号和 UID：当前已经关注，本单不再操作。":
    labels[result.status||""]||"尚未读到可办理的状态，保留原单。";
  async function read() {
    setBusy(true);setNote("");setBefore(null);
    try{
      const result=await chromeCommand(props,"observe");
      setNote(describe(result));
      if(result.status==="observed"&&result.uid&&result.observation_id&&result.viewer_relationship==="not_following")setBefore(result);
      await props.refresh();
    }catch(error){setNote((error as Error).message)}
    finally{setBusy(false)}
  }
  async function authorize() {
    if(!before?.uid||!before.observation_id||pending)return;
    setBusy(true);setNote("");
    try {
      const result=await jsonRequest<FollowResult>(`/api/days/${props.date}/role-work/${props.id}/browser/relationship`,
        "POST",{actor:props.actor,action:"authorize_chrome_follow",confirmed_uid:before.uid,observation_id:before.observation_id});
      setBefore(null);
      if(result.status==="chrome_follow_authorized") {
        setNote(describe(await chromeCommand(props,"execute")));
      } else setNote(describe(result));
    }catch(error){setNote((error as Error).message)}
    finally{
      try{await props.refresh();}finally{setBusy(false);}
    }
  }
  async function schedule(action:"schedule_chrome_follow"|"cancel_schedule_chrome_follow"){
    setBusy(true);setNote("");
    try{
      await jsonRequest<FollowResult>(`/api/days/${props.date}/role-work/${props.id}/browser/relationship`,
        "POST",{actor:props.actor,action,...(action==="schedule_chrome_follow"?{
          confirmed_uid:before?.uid,follow_at:when+":00+08:00"}:{})});
      setBefore(null);
      await props.refresh();
    }catch(error){setNote((error as Error).message)}
    finally{setBusy(false);}
  }
  const scheduled=props.schedule;
  const scheduledActive=scheduled?.state==="queued"||scheduled?.state==="leased";
  const canSchedule=!pending&&(!scheduled||scheduled.state==="cancelled")&&!!before?.uid;
  const scheduleStatus:Record<string,string>={queued:"已排期",leased:"Chrome 已领取",cancelled:"已撤销",
    not_submitted:"未提交",confirmed:"已核实",unknown:"结果待核",access_stop:"遇到平台访问停点"};
  return <div aria-label="Chrome 关注办理">
    {scheduled&&<p>关注排期 · {new Date(scheduled.due_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false})} · {scheduleStatus[scheduled.state]||"状态待核"}</p>}
    {scheduled?.state==="queued"&&<button type="button" disabled={busy} onClick={()=>void schedule("cancel_schedule_chrome_follow")}>撤销未领取排期</button>}
    <button type="button" disabled={busy||scheduledActive||(!pending&&props.lane?.enabled===false)} onClick={()=>void read()}>
      {pending?"从原标签读回结果":"在日常 Chrome 核对对象"}
    </button>
    {!pending&&before&&!scheduledActive&&<button type="button" disabled={busy} onClick={()=>void authorize()}>
      确认由 Chrome 关注 @{props.target}
    </button>}
    {canSchedule&&<form className="ops-form" onSubmit={event=>{event.preventDefault();void schedule("schedule_chrome_follow");}}>
      <label>到点关注时间（北京）<input type="datetime-local" required value={when} onChange={event=>setWhen(event.target.value)}/></label>
      <button type="submit" disabled={busy||!when}>放行本单定时关注</button>
    </form>}
    {!pending&&props.lane?.local_spacing_until&&new Date(props.lane.local_spacing_until).getTime()>Date.now()&&
      <p>本地间隔须等到 {new Date(props.lane.local_spacing_until).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false})}。</p>}
    {pending&&<p>已登记办理意图。若没有收到操作结果，只读取当前关系。</p>}
    {note&&<p role="status">{note}</p>}
  </div>;
}
