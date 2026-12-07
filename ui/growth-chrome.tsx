import React,{useEffect,useState} from "react";
import {jsonRequest} from "./operations";

type Sample = {
  id:number; source_url:string; phase:string;
  receipt?:{reason?:string;reply_count?:number;profile_count?:number;sha256?:string;unverified_reply_context?:number;
    profile_report?:{planned:number;read:number;gaps:{author:string;state:string;samples:number;reason?:string|null}[]}};
  same_round?:{state:string;assigned?:number};
};
type View = {business_day:string;run_id?:number|null;online_hold?:{reason?:string}|null;samples:Sample[]};
type Reply = {status:string;error?:string;id?:number;reason?:string};

function businessDay() {
  const parts=new Intl.DateTimeFormat("en-CA",{timeZone:"Asia/Shanghai",year:"numeric",month:"2-digit",day:"2-digit"})
    .formatToParts(new Date());
  return ["year","month","day"].map(key=>parts.find(part=>part.type===key)?.value).join("-");
}

const labels:Record<string,string>={
  authorized:"已登记获准原帖，等待已配对的 Chrome 自动领取",
  thread_pending:"已领取，正在核对原帖与最新排序",
  profiles_pending:"原帖和回复已核，正在读取作者活动",
  captured:"已交原关注班筛选",
  stopped:"已结束，原记录保留",
  access_stop:"遇到访问停点，已停止",
  latest_sort_unconfirmed:"未能确认「最新」排序",
  account_unconfirmed:"未能确认本班账号",
  wrong_account:"与本班账号不符",
  wrong_page:"页面与本单对象不符",
  page_unconfirmed:"未读到可确认的页面结构",
  profile_unconfirmed:"未能核对作者身份",
  uid_unconfirmed:"未能核对作者 UID",
  thread_not_ready:"在读取时限内未能确认原帖",
  thread_unconfirmed:"页面未能确认原帖正文和身份",
  original_tab_unconfirmed:"未能确认原标签，未重新打开",
  sample_insufficient:"实际活动样本不足",
  activity_incomplete:"活动未读全，保留已读条目",
  response_incomplete:"读取时限内未取得可核资料",
  browser_tab_error:"浏览器未返回可核读结果",
  loading:"读取时限内仍未加载完毕",
  round_closed:"原班已结束或关闭",
  topic_unconfirmed:"未通过原帖话题或资料核对",
  existing_access_stop:"已有访问停点",
  login:"平台要求登录",
  challenge:"平台要求验证",
  forbidden:"平台拒绝访问",
  rate_limit:"平台返回访问频率限制",
  not_read:"本次未读",
  deadline:"已到读取时限",
  document_changed:"原页面或对象已变化",
  interrupted:"采样中止",
  scroll_unconfirmed:"未能确认活动列表继续加载",
  no_new_posts:"连续滚动没有新活动",
  scroll_limit:"已达到本轮滚动上限",
};
export function GrowthChrome() {
  const [day]=useState(businessDay);
  const [view,setView]=useState<View|null>(null);
  const [url,setUrl]=useState("");
  const [proof,setProof]=useState("");
  const [busy,setBusy]=useState(false);
  const [note,setNote]=useState("");
  const endpoint=`/api/days/${day}/growth-observation/next`;
  const call=<T,>(chrome:object)=>jsonRequest<T>(endpoint,"POST",{actor:"采集",chrome});
  async function read() {
    try {setView(await call<View>({action:"status"}));}
    catch(error){setNote((error as Error).message);}
  }
  useEffect(()=>{
    void read();
    const timer=window.setInterval(()=>void read(),5000);
    return ()=>window.clearInterval(timer);
  },[day]);
  async function operate(action:()=>Promise<Reply>) {
    setBusy(true);setNote("");
    try{
      const r=await action();
      setNote(labels[r.status]||r.reason||"未确认回执，请查看原单状态。");
    }catch(error){setNote((error as Error).message);}
    finally{await read();setBusy(false);}
  }
  return <div className="ta-growth-handoff" aria-label="Chrome 关注素材采样">
    <span className="ta-field__label">采样 · 采集岗</span>
    <p className="dim">{view?.online_hold?"关注在线采样暂停，保留原单。":
      view?.run_id?`原班 #${view.run_id} · ${day} · 只读原帖和最多 3 位符合初筛的作者。`:
      view?"今日原关注班未完成开班或已关闭。":"正在读原关注班状态。"}</p>
    {view?.run_id&&!view.online_hold&&
      <form className="ops-form" onSubmit={event=>{
        event.preventDefault();
        void operate(async()=>{
          const allowed=await call<Reply>({action:"authorize",source_url:url,approval_reference:proof});
          if(!allowed.id)return allowed;
          setUrl("");setProof("");
          return allowed;
        });
      }}>
        <label>已获准 AI 原帖<input type="url" required maxLength={128} value={url} onChange={event=>setUrl(event.target.value)}/></label>
        <label>来源或放行依据<input required maxLength={200} value={proof} onChange={event=>setProof(event.target.value)}/></label>
        <button type="submit" disabled={busy}>登记原帖，交给工作台采样</button>
      </form>}
    <div>
      <button type="button" disabled={busy} onClick={()=>void read()}>刷新回执</button>
    </div>
    {note&&<p role="status">{note}</p>}
    {view?.samples.map(row=><div key={row.id}>
      <p>#{row.id} · {labels[row.phase]||row.phase} · <span className="dim">{row.source_url}</span></p>
      {row.phase==="authorized"&&<button type="button" disabled={busy} onClick={()=>
        void operate(()=>call<Reply>({action:"close",id:row.id}))}>撤回此条待采来源</button>}
      {row.receipt?.reason&&<p className="dim">原因：{labels[row.receipt.reason]||row.receipt.reason}</p>}
      {row.receipt?.sha256&&<p className="dim">回复 {row.receipt.reply_count} · 作者页已核 {row.receipt.profile_count}
        {(row.receipt.unverified_reply_context||0)>0?` · ${row.receipt.unverified_reply_context} 条关系未核`:""}
        {row.same_round?` · 原班已读 · 派单 ${row.same_round.assigned??"未记录"}`:" · 待原班读回"}</p>}
      {row.receipt?.profile_report?.gaps.map(gap=><p className="dim" key={gap.author}>
        @{gap.author} · {labels[gap.state]||gap.state} · 留存 {gap.samples} 条活动
        {gap.reason&&labels[gap.reason]?` · ${labels[gap.reason]}`:""}
      </p>)}
    </div>)}
  </div>;
}
