import React,{useState} from "react";
import {jsonRequest} from "./operations";

const permanentLink=/^https:\/\/x\.com\/example_workbench_account\/status\/[1-9]\d{14,19}$/;
type Reply={state?:string;recorded?:boolean;error?:string;reason?:string};

function askBrowser(type:string,payload:Record<string,unknown>) {
  return new Promise<Reply>((resolve,reject)=>{
    const requestId=crypto.randomUUID();
    const receive=(event:MessageEvent)=>{
      if(event.source!==window||event.origin!==location.origin||
        event.data?.type!==type+"-result"||event.data.requestId!==requestId)return;
      clearTimeout(timer);window.removeEventListener("message",receive);
      const result=event.data.result as Reply|undefined;
      if(result?.error)reject(Error(result.error));
      else resolve(result||{});
    };
    const timer=window.setTimeout(()=>{
      window.removeEventListener("message",receive);
      reject(Error("未收到浏览器扩展回执，请查看原单状态。"));
    },30_000);
    window.addEventListener("message",receive);
    window.postMessage({type,requestId,...payload},location.origin);
  });
}

export function ShortReconcile({id,knownUrl,onSettled}:{id:number;knownUrl?:string;onSettled:()=>void}) {
  const [url,setUrl]=useState(knownUrl&&permanentLink.test(knownUrl)?knownUrl:"");
  const [busy,setBusy]=useState(false);
  const [note,setNote]=useState("");
  async function reconcile() {
    const permalink=url.trim();
    if(busy||!permanentLink.test(permalink))return;
    setBusy(true);setNote("");
    try {
      const reply=await askBrowser("ym-short-reconcile",{id,permalink});
      setNote(reply.state==="confirmed"&&reply.recorded?"原帖已核实，回执已入账。":
        "本单仍待对账。可查看原单回执；不会重发。");
    }catch(error){setNote((error as Error).message);}
    finally{setBusy(false);onSettled();}
  }
  return <details>
    <summary>核对原帖</summary>
    <form className="ops-form" onSubmit={event=>{event.preventDefault();void reconcile();}}>
      <label>原帖永久链接<input type="url" required maxLength={96} placeholder="https://x.com/example_workbench_account/status/…"
        value={url} onChange={event=>setUrl(event.target.value)}/></label>
      <button type="submit" disabled={busy||!permanentLink.test(url.trim())}>{busy?"正在读原帖…":"只读核对"}</button>
    </form>
    {note&&<p role="status">{note}</p>}
  </details>;
}

export function RelatedOriginalReadback({path,onSettled}:{path:string;onSettled:()=>Promise<void>}) {
  const [busy,setBusy]=useState(false);
  const [note,setNote]=useState("");
  async function reconcile(){
    if(busy)return;
    setBusy(true);setNote("");
    try{
      const reply=await askBrowser("ym-related-original",{path});
      setNote(reply.state==="verified"?"原帖和引用或回复对象已核实。":
        reply.state==="text_verified_media_pending"?"正文、时间及引用或回复对象已核实，配图身份仍待核。":
        reply.state==="access_stop"?"浏览器遇到平台访问停点，本次回读已停止。":
        "尚未从原帖读到同一正文、配图及引用或回复对象，继续保留待核。");
      if(reply.state==="verified"||reply.state==="text_verified_media_pending"||reply.state==="access_stop")await onSettled();
    }catch(error){setNote((error as Error).message);}
    finally{setBusy(false);}
  }
  return <div className="tabs">
    <button type="button" disabled={busy} onClick={()=>void reconcile()}>{busy?"正在读原帖…":"用 Chrome 核对原帖"}</button>
    {note&&<p role="status">{note}</p>}
  </div>;
}

/* 人工销账:只对「已提交、回读未证实」(unknown)的单开放。办理人在原账号
 * 平台侧核实未发出后录入固定确认语,服务端在同一事务把单结转为未投出
 * 终态并退回授权——冻结包、提交意图与原回执全部保留可查,已发出的单
 * 永远走对账,销账入口对它们不产生任何效果。 */
export function ShortWriteoff({id,onSettled}:{id:number;onSettled:()=>void}) {
  const [actor,setActor]=useState("统筹");
  const [confirmation,setConfirmation]=useState("");
  const [note,setNote]=useState("");
  const [busy,setBusy]=useState(false);
  const [result,setResult]=useState("");
  const required="已在平台核实未发出";
  async function writeoff() {
    if(busy||confirmation.trim()!==required||!actor.trim())return;
    setBusy(true);setResult("");
    try {
      const reply=await jsonRequest<{state?:string;writeoff?:boolean}>("/api/browser-extension/jobs","POST",{
        action:"writeoff",id,actor:actor.trim(),confirmation:confirmation.trim(),note:note.trim().slice(0,200),
      });
      setResult(reply.state==="not_submitted"&&reply.writeoff?"本单已销账：结转为未投出，授权已退回，可按原流程重新排期。":
        "销账回执异常，请核对原单状态。");
      onSettled();
    }catch(error){setResult((error as Error).message);}
    finally{setBusy(false);}
  }
  return <details>
    <summary>销账（核实未发出）</summary>
    <form className="ops-form" onSubmit={event=>{event.preventDefault();void writeoff();}}>
      <p><small>仅当本人已在 @example_workbench_account 账号平台侧核实此稿<strong>未发出</strong>时使用。原提交意图与冻结包完整保留，防重不变；销账后授权退回，可重新排期。已发出的单请用上方「核对原帖」。</small></p>
      <label>办理人（须为原单办理人）<input type="text" required maxLength={12}
        value={actor} onChange={event=>setActor(event.target.value)}/></label>
      <label>确认语（照录）<input type="text" required maxLength={16} placeholder={required}
        value={confirmation} onChange={event=>setConfirmation(event.target.value)}/></label>
      <label>核实说明（可空）<input type="text" maxLength={200} placeholder="例如：重载主页后第一屏无此帖，早于与晚于它的帖子都在"
        value={note} onChange={event=>setNote(event.target.value)}/></label>
      <button type="submit" disabled={busy||confirmation.trim()!==required}>{busy?"正在销账…":"确认销账"}</button>
    </form>
    {result&&<p role="status">{result}</p>}
  </details>;
}
