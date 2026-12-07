import {dailyScriptLink,writerRecords} from "./handoff-records";
import React,{useEffect,useRef,useState} from "react";
import {AssetLinkView,DraftSlotList,DraftEditor,NewDraftFromSource,RelatedDrafts,WriterTools,type FrameProps} from "../ui/main";
import {Topic,channelName,type Channel} from "../ui/operations";
import {Icon} from "./icons";

const channels:Channel[]=["x","x_article","x_thread","web"];
type Props=Pick<FrameProps,"date"|"day"|"writing"|"error">;
function PanelDialog({title,children,onClose}:{title:string;children:React.ReactNode;onClose:()=>void}){
  const ref=useRef<HTMLDialogElement>(null);useEffect(()=>{ref.current?.showModal()},[]);
  return <dialog ref={ref} aria-label={title} className="writer-dialog" onClose={onClose}><header className="dialog-title"><h2>{title}</h2><button type="button" className="icon-button" aria-label="关闭" onClick={()=>ref.current?.close()}>×</button></header><div className="dialog-content">{children}</div></dialog>
}
export function Writing({day,date,writing:w,error}:Props){
  const [host,setHost]=useState<HTMLDivElement|null>(null),[panel,setPanel]=useState(""),[query,search]=useState(""),[group,setGroup]=useState("事实卡"),[n,setN]=useState(0);
  const src=w.source,srcId=src?.id,detail=w.detail?.id===srcId?w.detail:null;
  const [rows,setRows]=useState(4),list=useRef<HTMLDivElement>(null);
  useEffect(()=>{if(!day||src||!day.date||day.date!==date)return;const q=new URLSearchParams(location.search);
    if(q.has("fact")||q.has("candidate"))return;const first=day.facts[0]||day.candidates[0];if(first)w.open(first.id,w.channel);
  },[day,src,date]);
  useEffect(()=>{if(srcId)setGroup(w.candidate?"候选":"事实卡")},[srcId]);
  useEffect(()=>{if(w.topic&&srcId)setPanel("选题与反馈")},[w.topic,srcId]);
  useEffect(()=>{
    if(!list.current)return;const el=list.current;
    function fit(){const room=el.clientHeight-(el.querySelector(".stack-head")?.clientHeight||90)-50;
      setRows(Math.max(1,Math.min(12,Math.floor(room/60))))}
    fit();const ro=new ResizeObserver(fit);ro.observe(el);return ()=>ro.disconnect()
  },[Boolean(day)]);
  const all=group==="候选"?day?.candidates||[]:day?.facts||[], entries=all.filter(x=>(x.title+" "+x.id).toLowerCase().includes(query.trim().toLowerCase()));
  const pages=Math.max(1,Math.ceil(entries.length/rows)),at=Math.min(n,pages-1);
  const key=w.slot||srcId,canWrite=Boolean(src&&detail&&(w.candidate?detail.writable===true:detail.writable!==false));
  const hf=detail?.historical_fact,assets=detail?.asset_links||[];
  return <div className="view" data-view="write"><h1 className="view-title">写稿</h1><nav className="tabs" aria-label="写稿入口"><a href={writerRecords(date)}>写手交接与事实版本</a><a href={dailyScriptLink(date)}>日报审定与留存稿</a></nav><div className="columns writing">
    <section className="group" ref={list}><div className="stack-head"><div className="tabs">{["候选","事实卡"].map(g=><button className="tab" key={g} aria-pressed={group===g} onClick={()=>{setGroup(g);setN(0)}}>{g}</button>)}</div><label className="search-wrap full"><Icon name="search"/><input type="search" className="full" value={query} onChange={e=>{search(e.target.value);setN(0)}} aria-label="搜素材" placeholder="搜素材"/></label></div>
    <div className="list">{entries.slice(at*rows,(at+1)*rows).map(x=><button type="button" className="item item-button item-two" key={x.id} aria-pressed={srcId===x.id} title={x.title} onClick={()=>w.open(x.id,w.channel)}><Icon name="file"/><span className="entry"><strong className="ellipsis">{x.title}</strong><small className="dim">{x.id}</small></span><Icon name="right"/></button>)}{!entries.length&&<p className="dim">{error||(!day?"正在读取业务日…":query?"没有匹配的素材":"当日暂无"+group)}</p>}</div>
    {pages>1&&<nav className="pager"><button className="icon-button plain" aria-label="上一页素材" disabled={!at} onClick={()=>setN(at-1)}>‹</button>{at+1} / {pages}<button className="icon-button plain" aria-label="下一页素材" disabled={at+1>=pages} onClick={()=>setN(at+1)}>›</button></nav>}</section>
    <section className="group editor"><div className="tabs">{channels.map(c=><button key={c} className="tab" aria-pressed={c===w.channel} disabled={!src} onClick={()=>{if(srcId)w.open(srcId,c)}}>{channelName[c]}</button>)}</div>
    {day&&src&&key&&canWrite?<><DraftSlotList key={[date,src.id,w.channel].join("|")} compact date={date} day={day} channel={w.channel} draftSlot={w.slot} sourceKey={src.id} onPick={slot=>w.open(src.id,w.channel,slot)} onMinted={w.addSlot}/>
    <WriterTools.Provider value={host}><DraftEditor rememberEdits key={[date,key,w.channel].join("|")} day={day} id={key} title={src.title} channel={w.channel} onSaved={w.saved}/></WriterTools.Provider></>:<p className="dim" role="status">{w.problem||(!src?"请选择素材，或从归档素材起稿。":!detail?"正在核对素材来源…":"这张素材当前只读。")}</p>}</section>
    <section className="panel writer-sources"><h3 className="attach-head">素材与附件</h3><div className="compact-detail">{src&&<><div className="inbox-fact attach-fact"><Icon name="file"/>{src.id}</div><div className="inbox-fact attach-fact"><Icon name="calendar"/>{w.sourceDay}</div>
    {(detail?.evidence_url||src.evidence)&&<div className="inbox-fact attach-fact"><Icon name="link"/><a href={detail?.evidence_url||`/api/days/${w.sourceDay}/evidence/${encodeURIComponent(src.evidence!)}`} target="_blank" rel="noreferrer">素材出处 ↗</a></div>}
    <button className="link-button" onClick={()=>setPanel("来源与核据")}>查看核据{assets.length?"与附件（"+assets.length+"）":""} ›</button>{!w.candidate&&<button className="link-button" onClick={()=>setPanel("选题与反馈")}>选题与反馈 ›</button>}</>}
    <div className="writer-tools" ref={setHost}/><button className="link-button" onClick={()=>setPanel("归档素材起稿")}>从归档素材起稿 ›</button></div></section></div>
    {panel&&<PanelDialog title={panel} onClose={()=>setPanel("")}>{panel==="归档素材起稿"?<NewDraftFromSource compact date={date} onOpen={(key,ch,slot_source,slot_index,source)=>{w.addSlot({fact:key,channel:ch,owner:"",title:"",body:"",revision:0,saved_at:"",source,slot_index,slot_source});w.open(slot_source.source_key,ch,key);setPanel("")}}/>:panel==="选题与反馈"&&srcId?<Topic date={w.sourceDay} fact={srcId}/>:src&&<><h3>{src.title}</h3><p>{detail?.body||("summary" in src?src.summary:"")}</p>
    {detail?.links?.map((l,i)=>l.url&&/^https?:\/\//i.test(l.url)?<p key={i}><a href={l.url} target="_blank" rel="noreferrer">{l.label} ↗</a></p>:null)}{assets.map((a,i)=><p key={i}><AssetLinkView asset={a}/></p>)}
    {hf&&<section><h3>{hf.day} · {hf.title}</h3><p>{hf.body}</p>{hf.evidence_url&&<a href={hf.evidence_url} target="_blank" rel="noreferrer">事实卡出处 ↗</a>}{hf.asset_links?.map((a,i)=><p key={i}><AssetLinkView asset={a}/></p>)}</section>}
    {!w.candidate&&day&&<RelatedDrafts day={day} fact={src} onOpenCandidate={id=>{w.open(id,w.channel);setPanel("")}} onOpenDraft={(id,ch)=>{w.open(id,ch);setPanel("")}}/>}</>}</PanelDialog>}
    </div>
}
