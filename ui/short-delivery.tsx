import React,{useEffect,useState} from "react";
import {jsonRequest} from "./operations";
import type {Task} from "./role-work";

const steps=["派短帖交付单","领取交付单","交付并绑定当前稿版","签收交付","派发布单","领取发布单"];
type Ledger={tasks:Task[]};

export function shortDeliveryProgress(tasks:Task[],fact:string,revision:number,owner=""){
  const deliveries=tasks.filter(t=>t.kind==="short"&&(t.fact===fact||t.packages.some(p=>p.fact===fact&&p.channel==="x")));
  const publishes=tasks.filter(t=>t.kind==="publish"&&t.fact===fact);
  const delivery=deliveries.length===1?deliveries[0]:undefined;
  const publish=publishes.length===1?publishes[0]:undefined;
  const pkg=delivery?.packages[0];
  const ownerRole=delivery?.recipient||publish?.assignee||owner.trim();
  const writer=delivery?.assignee||"写手";
  const sameDraft=Boolean(pkg&&pkg.fact===fact&&pkg.channel==="x");
  const current=Boolean(pkg?.current&&sameDraft&&pkg.revision===revision);
  const signed=current&&delivery?.state==="received"&&pkg?.received_by===ownerRole&&Boolean(pkg.received_at);
  const blocker=deliveries.length>1||publishes.length>1?"这份稿关联了多张原单，请先在岗位任务核对。"
    :publish&&delivery&&publish.assignee!==delivery.recipient?"发布单负责人和交付签收人不同，请核对原岗位单。"
    :pkg&&!sameDraft?"原交付单已绑定其他稿件，请核对原单。"
    :delivery?.state==="delivered"&&!pkg?"原交付尚未绑定稿版，请在原单确认。"
    :publish&&publish.state!=="assigned"&&publish.state!=="claimed"?"发布单已进入后续办理，请查看原单回执。"
    :"";
  const next=!delivery?0:delivery.state==="assigned"?1:!current?2:!signed?3:
    !publish?4:publish.state==="assigned"?5:6;
  const binding=deliveries.length>1?"交付包：有多张原单，绑定待核"
    :current?`交付包：已绑定第 ${revision} 版 · ${signed?"本版已签收":"本版待签收"}`
    :sameDraft&&pkg?`交付包：有第 ${pkg.revision} 版记录 · 当前第 ${revision} 版未签收`
    :"交付包：本版未绑定";
  const actor=next===1||next===2?writer:ownerRole||"排期负责人";
  return {delivery,publish,pkg,ownerRole,writer,blocker,next,binding,actor,step:steps[next]};
}

export function ShortDelivery({day,fact,revision,onReady}:{day:string;fact:string;revision:number;
  onReady:(actor:string)=>void}){
  const url=`/api/days/${day}/role-work`;
  const workUrl=`/?date=${day}&view=work`;
  const [ledger,setLedger]=useState<Ledger>();
  const [refresh,setRefresh]=useState(0);
  const [owner,setOwner]=useState("CEO");
  const [error,setError]=useState("");
  const [busy,setBusy]=useState(false);
  useEffect(()=>{
    let live=true;
    setLedger(undefined);setError("");
    jsonRequest<Ledger>(url).then(v=>{if(live)setLedger(v)}).catch(e=>{if(live)setError(e.message)});
    return ()=>{live=false};
  },[url,refresh]);

  const {delivery,publish,pkg,ownerRole,writer,blocker,next,binding}=shortDeliveryProgress(ledger?.tasks||[],fact,revision,owner);
  const ready=ledger&&!blocker&&next===6?ownerRole:"";
  useEffect(()=>onReady(ready),[onReady,ready]);

  async function run(){
    if(busy||!ledger||blocker||!ownerRole||next===6)return;
    const binding={fact,channel:"x",revision};
    const actions=[
      {action:"assign",request_key:`short:${fact}:delivery`,kind:"short",title:`${fact}｜已审短帖交付`,
        brief:"交付工作台已审核的 X 短帖稿版",actor:ownerRole,assignee:writer,recipient:ownerRole,fact},
      {action:"claim",id:delivery?.id,actor:writer},
      {action:"deliver",id:delivery?.id,actor:writer,result:`交付已审稿 ${fact} / X 短帖 / r${revision}`,binding},
      {action:"receive",id:delivery?.id,actor:ownerRole,package:pkg?.sequence},
      {action:"assign",request_key:`publish:${fact}:schedule`,kind:"publish",title:`${fact}｜工作台定时投递`,
        brief:"沿已签收稿版办理工作台排期",actor:ownerRole,assignee:ownerRole,recipient:"采集",fact},
      {action:"claim",id:publish?.id,actor:ownerRole},
    ];
    setBusy(true);setError("");
    try{setLedger(await jsonRequest<Ledger>(url,"POST",actions[next]))}
    catch(e){setError((e as Error).message)}
    finally{setBusy(false)}
  }

  return <section className="previous-review" aria-label="短帖交付进度">
    <h4>短帖交付 · {fact} · 第 {revision} 版</h4>
    {ledger&&<>
      <p>{binding}</p>
      <ol>{steps.map((label,i)=><li key={label} aria-current={!blocker&&i===next?"step":undefined}>
        {i<next?"已完成 · ":""}{label} · {i===1||i===2?writer:ownerRole||"排期负责人"}
      </li>)}</ol>
      {!delivery&&!publish&&<label>排期负责人 <input value={owner} maxLength={100} onChange={e=>setOwner(e.target.value)}/></label>}
      {blocker?<p role="alert">{blocker}</p>:next<6
        ?<button type="button" disabled={busy||!ownerRole} onClick={()=>void run()}>{steps[next]}</button>
        :<p role="status">交付已签收，发布单 #{publish?.id} 已领取。可以登记本版交接并放行排期。</p>}
      {delivery&&<a href={`${workUrl}&task=${delivery.id}`}>交付原单 #{delivery.id} ↗</a>}{" "}
      {publish&&<a href={`${workUrl}&task=${publish.id}`}>发布原单 #{publish.id} ↗</a>}
    </>}
    {!ledger&&!error&&<p role="status">正在读取岗位单…</p>}
    {error&&<><p role="alert">{error}</p><p>请先刷新交付进度，确认这一步是否已办理；涉及稿版变化时回到写稿页核对最新版。</p></>}
    <div className="tabs"><button type="button" disabled={busy} onClick={()=>setRefresh(n=>n+1)}>刷新交付进度</button>
      <a href={workUrl}>查看岗位任务 ↗</a></div>
  </section>;
}
