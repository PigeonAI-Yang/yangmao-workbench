import {createPortal} from "react-dom";
import React, {useEffect, useRef, useState} from "react";
import {Calendar, Insights, LayoutEditor, Topic, channelName, channels, editChannels, emptyLayout, jsonRequest, type Channel, type Followup, type InsightsData, type Layout, type PostRelation} from "./operations";
import {RoleWork} from "./role-work";
import {ShortDelivery} from "./short-delivery";
import {Timeline} from "./timeline";
import {TaskAdmin} from "./task-admin";
import {TodayProgress} from "./today-progress";
import {BrowserRouting} from "./browser-routing";
import {SocialOverviewPage} from "./social-overview";
import {OpenWorkList} from "./open-work";
import {PageFit} from "./page-fit";
import {Ico, BrandIcon} from "./proto-icons";
import {VideoStats, type VideoMetrics} from "./video-stats";
import {VideoWorkRegistry} from "./video-registry";
import {ShortQueuePanel} from "./short-queue-panel";
import {RelatedOriginalReadback} from "./short-reconcile";
import "./surface.css";
import "./social-overview.css";
import "./task-admin.css";
import "./today-progress.css";
import "./browser-routing.css";
import "./video-registry.css";
import "./short-queue.css";

/* 左侧「平台」导航的图标/品牌色（与社媒总览卡片一致，键用后端平台 id）。 */
const PLATFORM_ICON_KEY: Record<string, {icon: string; color: string}> = {
  x: {icon: "x", color: "#171717"},
  bilibili: {icon: "bili", color: "#0e9fd8"},
  youtube: {icon: "yt", color: "#e43137"},
  wechat: {icon: "wxv", color: "#f08519"},
  douyin: {icon: "dou", color: "#171717"},
  xiaohongshu: {icon: "red", color: "#e43137"},
  wechat_official: {icon: "wx", color: "#20bf53"},
};

type Evidence = string | null;
type Link = {label:string; url?:string; evidence?:string};
type Candidate = {id:string; title:string; status:string; pool:string; summary:string; fact?:string; evidence:Evidence; links:Link[]};
type Fact = {id:string; title:string; evidence:Evidence};
type Draft = {fact:string; channel:Channel; owner:string; title:string; body:string; layout?:Layout; revision:number; saved_at:string; source:Fact; segments?:{body:string;media_ids:string[]}[];
  /* 一卡多稿（后端 81CB 契约）：slot_index 是同素材同渠道下按铸造顺序的第几篇（1 起，
   * 存量旧稿恒为 1）；slot_source 指向原始素材卡（跨日时 source_day 与稿所在日不同）。
   * 铸造的独立稿 fact 是 D-<yyyymmdd>-<seq> 不透明键，写稿/审核/交接/派单全按这个键走。 */
  slot_index?:number; slot_source?:{source_day:string; source_key:string}};
type ReviewStep = {revision:number; layout_reviewed_at:string|null; review:{decision:"approved"|"changes_requested";note:string;at:string}|null;
    fact_check?:{actor:string;note:string;at:string};
  simulation:{job_id:string;state:"awaiting_reconciliation"|"simulated_confirmed";receipt_id:string|null}|null};
type ReviewFlow = {versions:ReviewStep[]};
type ReviewAction = "approve"|"approve_layout"|"request_changes"|"simulate"|"reconcile";
type Prefill = {revision:number;title:string;body:string;channel:"x"|"x_article";cover:{src:string}|null;
  blocks:({kind:"text";paragraph:number;text:string}|{kind:"image";src:string;alt:string;id:string;after:number})[];post_relation?:PostRelation|null};
type XHandoffState = {account:string;editor:string;channel:string;revision:number;online_hold?:unknown;receipt:null|{
  state:"prepared"|"platform_schedule_reported"|"reported"|"verified"|"text_verified_media_pending"|"schedule_authorized"|"schedule_reconciliation_required"|"schedule_withdrawn";url?:string;post_id?:string;
  approved_fingerprint?:string;
  schedule_authorization?:{role_task:number;target_at:string;authorized_at?:string;actor:string;state:string;platform_evidence?:string|null;digest?:string};
  /* 原子放行后的扩展通道队列读回：无队列单时后端给 {state:"not_enqueued"}，
   * 绝不从放行授权反推「已排」。正式旧数据可能没有这个字段，此时沿用旧回执。 */
  dispatch_queue?:{job_id?:number;state:string;target_at?:string|null;deadline?:string;intent_at?:string|null;publish_task?:number;withdrawal?:{actor:string;at:string}|null};
  can_withdraw_schedule?:boolean;
  planned_at?:string;published_at?:string;observed_at?:string;local_target_elapsed_without_platform_receipt?:boolean};
  /* 引用/回复关系稿（post_relation）：editor=null、browser_execution=explicit_relation_required。
   * 专用执行器 begin_related 接入前界面只读，不给普通发帖入口、不触发 begin_schedule。 */
  post_relation?:PostRelation|null;post_relation_verified?:boolean;related_intent?:XRelatedIntent|null;
  related_browser_readback?:boolean;browser_execution?:string};
type XRelatedIntent={actor:string;fingerprint:string;post_relation:PostRelation;target_proof:unknown;started_at:string};
type Stage = {id:string; name?:string; kind:string; status:string; reason?:string; window_unique?:number; evidence:Evidence};
  type DailyScriptFile = {id:string; label:string; name:string; href:string|null; sha256:string; bytes:number; recorded_sha256:string|null; recorded_hash_matches:boolean|null};
  type DailyScriptVersion = {label:string; revision:string; state:string; availability:string; current:boolean; production_allowed:boolean;
    decision:string; decision_status:string; record_id:string; files:DailyScriptFile[]};
  type DailyScript = {current_revision:string; date:string; owner:string; production_allowed:boolean; scope:string; historically_delivered?:boolean;
    receipt:{href:string; label:string; sha256:string; source:string};
    versions:DailyScriptVersion[]};
  type Inbox = {id:string; role:string; title:string; summary:string; fact_ids:string[]; candidate_ids?:string[]; evidence:Evidence; status:string;
    kind?:string; source_href?:string; evidence_url?:string; daily_script?:DailyScript};
// 候选核据素材链接（DFA9E119+）：writer-assets 直链。kind 决定中文标签与打开方式。
type AssetLink = {label:string; href:string; kind:string; content_type:string; bytes:number};
// GET /api/days/:date/topics/:candidateID 的 source：候选当日核据 + 共用历史事实卡。
type CandidateSource = {
  id:string; title:string; body:string; links:Link[]; evidence:string|null; evidence_url:string|null;
  writable:boolean; source_kind:string;
  historical_fact_ref?:{id:string; day:string; status:string}|null;
  historical_fact?:{id:string; day:string; title:string; body:string; evidence:string|null; evidence_url:string|null; links:Link[]; asset_links?:AssetLink[]}|null;
  asset_links?:AssetLink[];
  candidate?:{fact?:string};
};
// html_source 等无明确中文标签的 kind 用清晰缺省文案（站主要求「官价原文」等）。
const assetKindLabel:Record<string,string> = {
  html_source:"官价原文", image:"配图", video:"视频", evidence:"取证",
};
// 单个素材链接。视频用同源页内 <video controls> 播放：直接新页打开 .mp4 会被 Edge
// CSP/安全策略拦下原生播放器（readyState=0），而同源嵌入可立即读到尺寸与时长。
// 图片点开后页内放大预览；html/取证等在新页查看原文（原样展示，不嵌入iframe以免同受CSP）。
export function AssetLinkView({asset}:{asset:AssetLink}){
  const [open,setOpen]=useState(false);
  const label=asset.label || assetKindLabel[asset.kind] || "素材";
  if(asset.kind==="video"){
    return <span className="asset-inline">
      <button type="button" className={`asset asset-${asset.kind}`} onClick={()=>setOpen(o=>!o)}>{open?"收起 ":"▶ "}{label}</button>
      {open && <video controls preload="metadata" className="asset-video" src={asset.href}/>}
    </span>;
  }
  if(asset.kind==="image"){
    return <span className="asset-inline">
      <button type="button" className={`asset asset-${asset.kind}`} onClick={()=>setOpen(o=>!o)}>{open?"收起 ":""}{label}</button>
      {open && <img className="asset-image" src={asset.href} alt={label}/>}
    </span>;
  }
  return <a href={asset.href} target="_blank" rel="noreferrer" className={`asset asset-${asset.kind}`}>{label} ↗</a>;
}
type Ledger = {status:string; source:string; limit?:number; items:{id:string; kind:string; status:string; at:string; topic?:string; url?:string; receipt?:string}[]};
type Day = {date:string; revision:number; planned:string; started?:string; complete?:boolean; selection_allowed?:boolean; collection_owner:string;
  daily?:boolean;
  prefill_preview?:boolean;
  counts:{x_unique_observed:number; x_complete_lists:number; x_expected_lists:number; x_count_complete:boolean; pools_complete:boolean; candidates:number; facts:number};
  pools:{id:string; status:string; count?:number; evidence:Evidence}[]; stages:Stage[]; candidates:Candidate[]; facts:Fact[];
  inbox:Inbox[]; drafts:Draft[]; morning_job?:{state:string; pid?:number; attempt:number; started?:string;
    public_receipt?:{slice:{captured:number;planned:number};unmigrated:string[]};
    x_receipt?:{window_unique:number;list_complete:boolean;viewports:number;status:{reason:string}}};
  native_material?:{id:string;source:string;received_at:string;bytes:number;fixture:boolean;status:string;kind?:string}[];
  relationship_inbox?:{id:number;title:string;assignee:string}[];
  video_metrics?:VideoMetrics;
  material_handoff?:{fact:string;digest:string;title:string;summary?:string;snapshot_revision:number;status:string;first_seen_at:string}[];
  insights?:InsightsData;
  followups?:Followup[];
  work:{role:string; summary:string; evidence:Evidence}[]; schedule:Ledger; interaction:Ledger;
  start_evidence:Evidence; intake_evidence:Evidence; receipt_evidence:Evidence};

const label:Record<string,string> = {
  complete:"完整", sampled:"有样本", partial:"部分", access_stop:"访问已停", evidence_missing:"缺证据", ready:"可用", watch:"待核",
  pending:"未读", not_run:"未读", loaded:"已读入", missing:"缺原件", queued:"待执行", published:"已发布",
  running:"采集中", starting:"启动中", reconcile:"待对账", legacy_observed:"原流程已有记录",
};
const name:Record<string,string> = {
  "linux-do-welfare":"Linux DO 福利羊毛", "v2ex-deals":"V2EX 优惠信息",
  "v2ex-coupon-hunting":"V2EX 薅羊毛", "v2ex-gemini":"V2EX Gemini", "v2ex-create":"V2EX 分享创造",
  W1:"官方必查", W2:"常规社区",
};
function time(value?:string) {
  return value ? new Date(value).toLocaleTimeString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false}) : "未记录";
}
const compact = (text:string) => text.replace(/\[([^\]]+)\]\([^)]+\)/g,"$1").replace(/`/g,"");
const urlOkay = (s:string) => /^https?:\/\//.test(s);
const layoutKey = (v:Layout=emptyLayout) => JSON.stringify([v.cover,v.images.map(img=>[img.media,img.after,img.alt]),
  (v as {post_relation?:PostRelation|null}).post_relation||null]);
async function load<T>(url:string, init?:RequestInit):Promise<T> {
  const r=await fetch(url,init); const result=await r.json();
  if (!r.ok) throw new Error(result.error || "无法读取本地工作台");
  return result as T;
}
export function Source({date,id,children="查看原件"}:{date:string; id?:Evidence; children?:React.ReactNode}) {
  return id ? <a className="source" href={`/api/days/${date}/evidence/${id}`} target="_blank" rel="noreferrer">{children} ↗</a> : null;
}
function Tag({status}:{status:string}) {return <span className={`tag ${status}`}>{label[status] || status}</span>}
  // 事实卡「明确关联稿」列表：同业务日中引用该事实卡的候选，及这些候选已保存的草稿。
  // 只读汇总，不替代事实卡自身原稿；候选稿与事实卡稿、不同渠道稿分列，避免把 Topaz/Filmora 共出处稿合并。
  export function RelatedDrafts({day,fact,onOpenCandidate,onOpenDraft}:{day:Day;fact:Fact;onOpenCandidate:(candidateId:string)=>void;onOpenDraft:(candidateId:string,channel:Channel)=>void}){
    const relatedCandidates=day.candidates.filter(c=>c.fact===fact.id);
    const rows=relatedCandidates.flatMap(c=>{
      // 一卡多稿后铸造稿归组按 slot_source.source_key：素材键原稿与铸造稿都算该候选的关联稿，
      // 但不同篇仍分列，不合并。
      const drafts=day.drafts.filter(d=>d.fact===c.id||d.slot_source?.source_key===c.id);
      if(drafts.length===0)return [{candidate:c,draft:null as Draft|null}];
      return drafts.map(d=>({candidate:c,draft:d}));
    });
    if(rows.length===0)return null;
    return <div className="related-drafts previous-review" aria-label="明确关联稿">
      <h3>明确关联稿</h3>
      <p className="dim">同业务日引用本事实卡的候选及其已存草稿；候选稿与事实卡原稿分列，跨渠道不合并。</p>
      {rows.map(({candidate:c,draft},index)=><div className="related-drafts__row" key={`${c.id}:${draft?draft.channel+":"+draft.revision:"empty"}:${index}`}>
        <strong>{c.title}</strong>
        {" "}<span className="dim">候选 {c.id}</span>
        {draft
          ? <span className="dim"> · {draft.channel==="web"?"网站草稿":draft.channel==="x"?"X 草稿":"X 长文草稿"} 第 {draft.revision} 版 · {draft.owner}</span>
          : <span className="dim"> · 尚无已存草稿</span>}
        <div className="tabs">
          <button type="button" onClick={()=>onOpenCandidate(c.id)}>返回原候选</button>
          {draft&&<button type="button" onClick={()=>onOpenDraft(c.id,draft.channel)}>按原稿渠道续写</button>}
        </div>
      </div>)}
    </div>;
  }
  // 日报口播稿版本管理（kind=daily_script 的收件箱条目）。
  // 只读展示：版本列表、简繁原稿与审看说明直链、sha256 核验。
  // 旧字节缺失（availability 含 unavailable）不挂替代稿；production_allowed=false 不提供送制作按钮。
export function DailyScriptPanel({ds}:{ds:DailyScript}) {
    const stateLabel:Record<string,string>={
      withdrawn_initial:"已撤回", returned:"已退回", awaiting_review:"待审", approved:"已通过",
    };
    const availLabel:Record<string,string>={
      decision_only_previous_bytes_unavailable:"仅保留决定记录，旧字节不可用",
      readable_actual_hash:"可读，按实际 sha256 核验",
      verified_readable:"可读，已核验",
      incomplete:"部分原件缺失或核验不一致",
    };
    return <div className="daily-script-panel">
      <p><a href={ds.receipt.href} target="_blank" rel="noreferrer">{ds.receipt.label} ↗</a>
        <small className="dim"> · sha256 {ds.receipt.sha256.slice(0,12)}…</small></p>
      {ds.versions.map(v=><div key={v.record_id} className={`daily-script-version${v.current?" current":""}`}>
        <div className="daily-script-version__head">
          <strong>{v.label}</strong>
          {v.current&&<span className="tag">当前</span>}
          <span className="dim">{stateLabel[v.state]||v.state}</span>
        </div>
        <p className="dim">{v.decision_status}</p>
        <p className="dim">{availLabel[v.availability]||v.availability}</p>
        {v.files.length>0&&<div className="daily-script-files">
          {v.files.map(f=><p key={f.id}>
            {f.href ? <a href={f.href} target="_blank" rel="noreferrer">{f.label} ↗</a> : <span>{f.label}</span>}
            <small className="dim"> · {f.name} · {f.bytes} 字节 · sha256 {f.sha256.slice(0,12)}…</small>
            {f.recorded_hash_matches===true&&<small className="dim"> · 核验一致</small>}
            {f.recorded_hash_matches===false&&<small className="dim"> · 核验不一致</small>}
          </p>)}
        </div>}
        {v.files.length===0&&v.availability.includes("unavailable")&&
          <p className="dim">旧版字节不可用，仅保留决定记录。</p>}
      </div>)}
      {ds.production_allowed===false&&<p className="dim">{ds.historically_delivered ? "原记录已交剪辑制作；此处仅供查阅。" : "未交制作，仅供查阅。"}</p>}
    </div>;
  }
// 拉取候选的当日核据源（writable/historical_fact/asset_links 只在 topics/:candidateID 接口，
// day.candidates 摘要里没有）。仅当选中候选时取；candidateID 为空或 C- 前缀外不取。
function useCandidateSource(date:string, candidateId:string){
  const [source,setSource]=useState<CandidateSource|null>(null);
  const [problem,setProblem]=useState("");
  useEffect(()=>{
    if(!candidateId){setSource(null);setProblem("");return}
    let cancelled=false;
    setSource(null);setProblem("");
    load<{source:CandidateSource}>(`/api/days/${date}/topics/${encodeURIComponent(candidateId)}`)
      .then(d=>{if(!cancelled)setSource(d.source)})
      .catch(e=>{if(!cancelled)setProblem((e as Error).message)});
    return ()=>{cancelled=true};
  },[date,candidateId]);
  return {source,problem};
}
// 「今天」业务日尚未导入时的降级视图。
// 不伪造空快照/零成果：明确写素材未入台，同时仍读本日真实岗位/班次（role-work 200）
// 与跨日班次（task-admin），并给上一已入台业务日入口。嵌入稿件仍按原业务日。
export function DayNotImported({date,previousDate}:{date:string;previousDate:string|null}){
  const [roleWork,setRoleWork]=useState<{tasks?:unknown[];relationship_rounds?:unknown[]}|null>(null);
  const [roleError,setRoleError]=useState("");
  const [dailyReviewHref,setDailyReviewHref]=useState("");
  const [dailyReviewDate,setDailyReviewDate]=useState("");
  useEffect(()=>{
    let cancelled=false;
    // 岗位/班次只读：role-work 对本日返回 200（即便为空也如实展示空，不编任务）。
    load<{tasks?:unknown[];relationship_rounds?:unknown[]}>(`/api/days/${date}/role-work`)
      .then(d=>{if(!cancelled)setRoleWork(d)})
      .catch(e=>{if(!cancelled)setRoleError(e.message)});
    // 昨日日结：daily_review.last_artifact 的实际 href，有明确前一业务日才显示。
    load<{tasks?:{id:string;last_artifact?:{href?:string;date?:string;label?:string}|null}[]}>("/api/task-admin")
      .then(d=>{
        if(cancelled)return;
        const review=(d.tasks||[]).find(t=>t.id==="daily_review");
        if(review?.last_artifact?.href){setDailyReviewHref(review.last_artifact.href);setDailyReviewDate(review.last_artifact.date||"")}
      })
      .catch(()=>{/* task-admin 未接时不显示日结链接，不伪造 */});
    return ()=>{cancelled=true};
  },[date]);
  const taskCount=roleWork?.tasks?.length??null;
  return <div className="day-empty">
    <section>
      <h2>本日素材尚未入台</h2>
      <p className="dim">{date} 的采集素材还没有导入运营工作台，本页不展示估算或空白占位数据。</p>
      <p className="dim">下面只读接口仍可用于核对本日真实岗位与班次；稿件嵌入和原件按各自原业务日，不受本日未导入影响。</p>
    </section>
    <section>
      <h2>本日岗位与班次</h2>
      {roleError && <p role="alert">岗位回执暂不可读：{roleError}</p>}
      {!roleError && roleWork===null && <p className="dim">正在读取本日岗位回执…</p>}
      {roleWork!==null && (
        taskCount===0
          ? <p className="dim">本日岗位回执可读，当前没有派发任务；切到「新任务」可查看派发口。</p>
          : <p className="dim">本日有 {taskCount} 条岗位任务，切到「新任务」查看与办理。</p>
      )}
      <p className="dim">跨日系统班次在「任务管理」页按真实回执展示（含本日 empty/disabled 等真实状态）。</p>
    </section>
    <section>
      <h2>日结与历史</h2>
      {dailyReviewHref
        ? <p><a href={dailyReviewHref} target="_blank" rel="noreferrer">查看最近日结{dailyReviewDate?`（${dailyReviewDate}）`:""} ↗</a></p>
        : previousDate
          ? <p><a href={`/?date=${previousDate}`}>查看上个已入台业务日（{previousDate}）</a></p>
          : <p className="dim">暂无可回看的已入台业务日。</p>}
      {dailyReviewHref && previousDate && <p><a href={`/?date=${previousDate}`}>查看上个已入台业务日（{previousDate}）</a></p>}
    </section>
  </div>;
}
function XHandoff({url,revision}:{url:string;revision:number}){
  const [info,setInfo]=useState<XHandoffState>();
  const [problem,setProblem]=useState("");
  const [copier,setCopier]=useState("");
  const [checked,setChecked]=useState(false);
  const [busy,setBusy]=useState(false);
  const [post,setPost]=useState("");
  const [schedule,setSchedule]=useState("");
  const [authority,setAuthority]=useState("");
  const [authorization,setAuthorization]=useState("");
  const [platformEvidence,setPlatformEvidence]=useState("");
  const [deliveryActor,setDeliveryActor]=useState("");
  const [, , , workDay, , workFact]=url.split("/");
  const firefox=/Firefox\//.test(navigator.userAgent);
  useEffect(()=>{
    let active=true;
    load<XHandoffState>(url,{cache:"no-store"}).then(v=>{if(active)setInfo(v)})
      .catch(e=>{if(active)setProblem(e.message)});
    return ()=>{active=false};
  },[url]);
  // 改期表单预填原签收负责人：服务端只接受原 actor 就地重排；不覆盖已输入内容。
  useEffect(()=>{
    const actor=info?.receipt?.schedule_authorization?.actor;
    if(actor&&!authority)setAuthority(actor);
  },[info,authority]);
  async function apply(action:Record<string,unknown>){
    if(busy)return;
    setBusy(true);setProblem("");
    try {
      setInfo(await load<XHandoffState>(url,{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify(action)}));
    }catch(e){setProblem((e as Error).message)}
    finally{setBusy(false)}
  }
  async function copy(){
    setCopier("");
    const parts=url.split("/");
    const next=`${location.origin}/?date=${parts[3]}&fact=${parts[5]}&channel=${parts[6]}&view=handoff&revision=${revision}`;
    try{await navigator.clipboard.writeText(next);setCopier("已复制到剪贴板，请在平时用的 Firefox 打开。")}
    catch{setCopier(next)}
  }
  if(!info)return problem?<p role="alert">{problem}</p>:null;
  const receipt=info.receipt;
  const short=info.channel==="x";
  const gate=receipt?.schedule_authorization;
  // 引用/回复关系稿：执行器（begin_related）未接时只读——不给普通发帖入口，
  // 不触发 begin_schedule；放行与对账链路其余部分照常。
  const relation=info.post_relation||null;
  const executorPending=info.browser_execution==="explicit_relation_required"||(!!relation&&!info.editor);
  /* 扩展通道队列：后端 receipt.dispatch_queue 是权威读回。已入队（任何状态）
   * 时本页不再给第二次发帖入口—— Firefox 人工打开与「开始确认排期」都属于
   * 旧链路，已交队列办理的稿走扩展通道，扩展页仅维护。正式旧数据没有
   * dispatch_queue 字段时 queue 为 undefined，沿用旧回执显示。 */
  const queue=receipt?.dispatch_queue;
  const enqueued=!!queue&&queue.state!=="not_enqueued";
  const bjMinute=(value?:string|null)=>value?new Date(value).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",month:"2-digit",day:"2-digit",hour:"2-digit",minute:"2-digit",hour12:false}):"";
  function queueLabel(q:NonNullable<typeof queue>):string{
    switch(q.state){
      case "queued":{
        const due=q.target_at?`到点 ${bjMinute(q.target_at)} `:"";
        const past=q.deadline&&new Date(q.deadline).getTime()<=Date.now();
        return `已入队 · ${due}${past?"已过到点，等待领取结算":"自动办理，无需再操作"}`;
      }
      case "preparing":return "已入队 · 浏览器已领取，正在核对账号与稿件";
      case "unknown":return "已入队 · 提交意图已记录，结果待核 —— 只允许对账，绝不可重发";
      case "confirmed":return "已入队 · 扩展通道已证实发出";
      /* not_submitted 不推断过窗：#3 初次是 typed_body_mismatch，过窗与否
       * 不能从 state 推断；有具体原因证据时再分行细化。 */
      case "not_submitted":return "已入队 · 未投出，不自动补发，需人工重新安排";
      case "access_stop":return "已入队 · 平台停点，停点解除前不再动作";
      default:return `已入队 · 状态 ${q.state}`;
    }
  }
  // 目标已过且从未入队的旧单不再提示开 Firefox：原放行已不可执行，需人工重新安排。
  const elapsedUnqueued=short&&!!receipt?.local_target_elapsed_without_platform_receipt&&!enqueued;
  const canOpen=(short?receipt?.state==="schedule_authorized":receipt?.state==="prepared")&&!executorPending&&!enqueued&&!elapsedUnqueued;
  /* confirmed 的原帖链接：服务端把 permalink 写进 schedule_authorization.platform_evidence，
   * manual receipt.url 未必有值——已核成功直接给「查看原帖」，不让站主再去扩展页抄。
   * unknown（结果待核）绝不标成功，也没有链接。 */
  const permalink=(()=>{const v=gate?.platform_evidence;return typeof v==="string"&&/^https?:\/\//.test(v)?v:null})();
  const postUrl=receipt?.url||permalink;
  /* 改期契约（Swe/后端候选 manual_x.rs 原子放行）：
   * 授权被退回 authorized（服务端结算无意图终态单后）且 platform_evidence 为空、
   * 稿指纹一致、且无在办/有意图的队列单（queued|preparing|unknown）时，
   * 原负责人在本页用同一 authorize_schedule 提交新时刻——就地更新同一授权行并
   * 原子重排入队，不新建第二份授权。覆盖两种来源：
   *   - 从未入队（#12 旧案）：queue 缺失或为 not_enqueued；
   *   - 曾入队未投出（#18 not_submitted 无意图）：授权已退回，同单重排轨迹留台账。
   * 有意图或结果待核（unknown）不出写入口，只能对账。 */
  const terminalUnsubmitted=enqueued&&queue!.state==="not_submitted"&&!queue!.intent_at;
  const queueIdle=!enqueued||queue!.state==="not_enqueued"||terminalUnsubmitted;
  const digestMatches=!gate?.digest||!receipt?.approved_fingerprint||gate.digest===receipt.approved_fingerprint;
  const withdrawn=receipt?.state==="schedule_withdrawn";
  const canReschedule=short&&!!gate&&(withdrawn||(receipt?.state==="schedule_authorized"&&gate.state==="authorized"))
    &&!gate.platform_evidence&&digestMatches&&queueIdle;
  const canWithdraw=short&&receipt?.can_withdraw_schedule&&!!gate?.authorized_at&&!!queue?.job_id&&!!queue.target_at;
  const showDelivery=short&&!gate&&(!receipt||receipt.state==="prepared");
  const canAuthorize=showDelivery&&!!deliveryActor&&receipt?.state==="prepared";
  const activeActor=canReschedule?authority:deliveryActor;
  // X 短帖走工作台排期队列，区域与说明按实际办理方式命名；
  // 长文等确为人工交接的渠道保留各自文案。
  const regionLabel=short?"X 短帖交接与排期":"Firefox 人工交接";
  const identity=draftIdentity(workDay,workFact,info.channel as Channel,revision);
  if(short&&queue?.state==="unknown"){
    const task=queue.publish_task||gate?.role_task;
    return <section aria-label={regionLabel}>
      <h4>交接与排期 · {identity}</h4>
      <p role="alert">已入队 · 结果待核。只能按原单对账，绝不可重发。</p>
      {task?<a href={`/?date=${workDay}&view=work&task=${task}`}>发布原单 #{task} · 对账 ↗</a>:<p>办理单 #{queue.job_id} 未返回发布原单链接。</p>}
    </section>;
  }
  return <section aria-label={regionLabel}>
    <h4>{short?`交接与排期 · ${info.account}`:`交接到 ${info.account}`}</h4>
    <p className="dim">{identity}</p>
    {relation&&<div className="post-relation-read">
      {relation.kind==="quote"?<>
        <p><strong>引用帖</strong> · 引用目标：<a href={relation.target_url} target="_blank" rel="noreferrer">{relation.target_url} ↗</a></p>
      </>:<>
        <p><strong>文章回复</strong> · 回复主帖：<a href={relation.parent_url} target="_blank" rel="noreferrer">{relation.parent_url} ↗</a>
          {" · "}文章链接：<a href={relation.article_url} target="_blank" rel="noreferrer">{relation.article_url} ↗</a></p>
      </>}
      <p className={executorPending?"dim":""}>
        {info.post_relation_verified?"引用或回复对象已在原帖回读中核实。":executorPending
          ?"可在此登记本版放行。专用发布通道未接入，放行后不会自动发出。"
          :"引用/回复关系待原帖回读核实。"}
      </p>
      {info.related_intent&&<p className="dim">已有执行意图：{info.related_intent.actor} · {new Date(info.related_intent.started_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false})}；结果以原帖回执为准。</p>}
      {!!info.online_hold&&info.related_browser_readback&&<p role="status">本渠道有访问停点，暂不能回读原帖。</p>}
    </div>}
    {showDelivery&&<ShortDelivery day={workDay} fact={workFact} revision={revision} onReady={setDeliveryActor}/>}
    <div className="tabs">
      {!receipt&&(!short||deliveryActor)&&<button type="button" disabled={busy} onClick={()=>apply({action:"prepare"})}>登记本版交接</button>}
      <button type="button" onClick={copy}>复制交接链接</button>
    </div>
    {copier&&<p role="status">{copier}</p>}
    {receipt && <>
      {canOpen && (info.online_hold?<p role="status">本渠道有访问停点，请先核实恢复。</p>:firefox?<div className="tabs"><label><input type="checkbox" checked={checked} onChange={e=>setChecked(e.target.checked)}/> 已在 Firefox 确认 {info.account}</label>
        {checked&&<><a href={info.editor} target="_blank" rel="noreferrer">打开 X 编辑器 ↗</a>
          {short&&<button type="button" disabled={busy} onClick={()=>apply({action:"begin_schedule"})}>开始确认排期</button>}</>}</div>
        :<p className="dim">请在平时用的 Firefox 打开交接链接。</p>)}
      <p>{receipt.state==="verified"?"实发已核":receipt.state==="text_verified_media_pending"?"正文和实发时间已核 · 配图待核":receipt.state==="reported"?"已登记原帖 · 待核":receipt.state==="platform_schedule_reported"?"已登记 X 原生排期":
        withdrawn?"排期已撤销 · 未提交":receipt.state==="schedule_reconciliation_required"?"排期结果待对账，不得重排":receipt.state==="schedule_authorized"
          ?relation?"关系稿已放行 · 等待专用发布通道"
            :enqueued?queueLabel(queue!)
            :gate?.state==="extension_dispatch"?"已放行 · 已交工作台队列按目标时间办理"
            :gate?.state==="local_dispatch"?"已放行 · 已交工作台队列按目标时间办理（旧版通道）"
            :receipt.local_target_elapsed_without_platform_receipt?"已放行，未入队，目标时间已过"
            :"已放行 · 待入队办理（人工原生排期照旧）"
          :short?"已准备 · 待负责人放行排期":"待人工提交"}</p>
      {short&&enqueued&&queue&&<p className="dim">
        办理单 #{queue.job_id}{queue.publish_task?` · 发布单 #${queue.publish_task}`:""}
        {queue.target_at?` · 到点 ${bjMinute(queue.target_at)}`:""}
        {queue.intent_at?` · 提交意图 ${bjMinute(queue.intent_at)}`:""}
        {queue.state==="queued"||queue.state==="preparing"?" · 由工作台扩展通道到点自动办理，不需要在扩展页选择或执行":""}
      </p>}
      {canWithdraw&&<div className="tabs"><button type="button" disabled={busy||authority.trim()!==gate!.actor}
        onClick={()=>void apply({action:"withdraw_schedule",job_id:queue!.job_id,previous_at:queue!.target_at,
          authorized_at:gate!.authorized_at,actor:authority.trim()})}>撤销本稿排期</button></div>}
      {withdrawn&&queue?.withdrawal&&<p className="dim">{queue.withdrawal.actor} 于 {bjMinute(queue.withdrawal.at)} 撤销。原时刻不会投递。</p>}
      {short&&!withdrawn&&enqueued&&queue!.state==="not_submitted"&&
        <p role="alert">{queue!.intent_at?"本单仍有提交意图，须沿原单核对结果，不可重发。"
          :`本版未投出${queue!.target_at?`（原定到点 ${bjMinute(queue!.target_at)}）`:""}，不会自动补发；授权退回后可由原负责人登记新的时刻。`}</p>}
      {short&&!relation&&gate&&receipt.local_target_elapsed_without_platform_receipt&&
        (!enqueued||queue!.state==="not_enqueued")&&
        <p role="alert">放行目标时间已过，本篇从未入队，也没有平台排期或原帖；工作台不会自动补发，需人工重新安排。</p>}
      {short&&(canAuthorize||canReschedule)&&<form className="ops-form" onSubmit={e=>{
        e.preventDefault();
        const at=schedule+":00+08:00";
        if(!(Date.parse(at)>Date.now())){setProblem("目标时刻须晚于现在（北京时间）。");return;}
        void apply({action:"authorize_schedule",at,actor:activeActor.trim(),evidence:authorization.trim()});
      }}>
        {canReschedule&&<p className="dim">
          {relation
            ?"更新本版的放行时间，原审核目标不变。专用发布通道尚未接入。"
            :withdrawn
            ?"如需再发，请由原负责人明确放行新的时间。原撤销记录会保留。"
            :terminalUnsubmitted
            ?"原队列单确未提交（无提交意图），授权已退回。改期就地更新同一放行决定并按新时刻重新入队，旧窗轨迹留台账，不会重复发帖。"
            :"原放行从未入队。重新放行会就地更新同一授权记录并排入队列，不新建第二份授权。"}
        </p>}
        <label>目标时刻（北京）<input required type="datetime-local" value={schedule} onChange={e=>setSchedule(e.target.value)}/></label>
        <label>签收负责人<input required readOnly={!canReschedule} value={activeActor} onChange={e=>setAuthority(e.target.value)}/></label>
        <label>本版排期的放行依据<input required maxLength={2000} value={authorization} onChange={e=>setAuthorization(e.target.value)}/></label>
        {canReschedule&&gate?.actor&&authority.trim()!==gate.actor.trim()&&
          <p className="dim">改期须由原签收负责人 {gate.actor} 办理；他人请走原岗交接。</p>}
        <button type="submit" disabled={busy||(canReschedule&&!!gate?.actor&&authority.trim()!==gate.actor.trim())}>
          {relation?(canReschedule?"更新关系稿放行时间":"登记关系稿放行"):(canReschedule?"放行新时刻":"放行并加入队列")}</button>
      </form>}
      {short&&gate&&<p className="dim">#{gate.role_task} · 目标 {new Date(gate.target_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false})}</p>}
      {short&&gate&&receipt.state==="schedule_reconciliation_required"&&
        <p className="dim">{relation?"已有提交意图，只核对原帖及其引用或回复目标。":gate.state==="submitting"?"若还未提交，在已打开的 X 编辑器确认一次；如果已经点过，只核对排期列表或原帖。":"到 X 排期列表或公开原帖核对本版。"}</p>}
      {short&&!relation&&gate&&receipt.state==="schedule_reconciliation_required"&&
        <form className="ops-form" onSubmit={e=>{e.preventDefault();apply({
          action:"schedule",at:gate.target_at,platform_evidence:platformEvidence})}}>
          <label>平台已排证据或未知原因<input required maxLength={2000} value={platformEvidence} onChange={e=>setPlatformEvidence(e.target.value)}/></label>
          <div className="tabs"><button type="submit" disabled={busy}>登记 X 原生排期</button>
            {gate.state==="submitting"&&<button type="button" disabled={busy||!platformEvidence.trim()}
              onClick={()=>apply({action:"schedule_unknown",evidence:platformEvidence})}>结果未知，先对账</button>}</div>
        </form>}
      {receipt.planned_at&&<p className="dim">排期：{new Date(receipt.planned_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false})}</p>}
      {receipt.published_at&&<p className="dim">实发：{new Date(receipt.published_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false})}</p>}
      {postUrl?<p><a href={postUrl} target="_blank" rel="noreferrer">查看原帖 ↗</a>{receipt.post_id?` · ${receipt.post_id}`:receipt.url?"":" · 链接来自扩展通道证实回执"}</p>
        :<>{!short&&<form className="ops-form" onSubmit={e=>{e.preventDefault();apply({action:"schedule",at:schedule+":00+08:00"})}}>
          <label>平台排期（北京）<input required type="datetime-local" value={schedule} onChange={e=>setSchedule(e.target.value)}/></label>
          <button type="submit" disabled={busy}>登记 X 原生排期</button>
        </form>}{(!short||receipt.state==="schedule_reconciliation_required"||receipt.planned_at)&&<form className="ops-form" onSubmit={e=>{e.preventDefault();apply({action:"report",url:post})}}>
          <label>原帖链接<input required type="url" value={post} onChange={e=>setPost(e.target.value)}/></label>
          <button type="submit" disabled={busy}>登记原帖</button>
        </form>}</>}
      {info.related_browser_readback===true&&!info.online_hold&&<RelatedOriginalReadback key={url}
        path={url} onSettled={async()=>setInfo(await load<XHandoffState>(url,{cache:"no-store"}))}/>}
      {receipt.state==="reported"&&<label>加入原帖回读 JSON<input type="file" accept=".json,application/json" disabled={busy}
        onChange={async e=>{
          const file=e.target.files?.[0];if(!file)return;
          try{
            if(file.size>256*1024)throw new Error("回读原件超过 256 KiB");
            await apply({action:"readback",observation:JSON.parse(await file.text())});
          }catch(error){setProblem((error as Error).message)}
        }}/></label>}
    </>}
    {problem&&<div role="alert"><p>{problem}</p>
      {showDelivery&&<p>{receipt?"请刷新交付进度，核对签收人已领取本稿的唯一发布单，并检查目标时刻。":"请先确认当前稿版通过审核，交付已签收、发布单已领取，再登记本版交接。"}</p>}
    </div>}
  </section>;
}
function PrefillPreview({url,handoffUrl,revision}:{url:string;handoffUrl:string;revision:number}) {
  const [pack,setPack]=useState<Prefill>();
  const [message,setMessage]=useState("");
  const [busy,setBusy]=useState(false);
  async function run(op:"open"|"title"|"body") {
    setBusy(true);setMessage("");
    try {
      const data=await load<Prefill>(url,{cache:"no-store"});
      setPack(data);
      if(op!=="open"){
        await navigator.clipboard.writeText(data[op]);
        setMessage(op==="body"?"已复制纯文本正文":"已复制标题");
      }
    } catch(e) {
      if(op==="open" || (e as Error).name!=="NotAllowedError")setPack(undefined);
      setMessage((e as Error).message);
    } finally{setBusy(false)}
  }
  useEffect(()=>{
    const p=new URLSearchParams(location.search);
    if(p.get("view")==="handoff" && p.get("revision")===String(revision)){void run("open");}
  },[url,revision]);
  return <div className="previous-review">
    {!pack?<div className="tabs"><button type="button" disabled={busy} onClick={()=>run("open")}>发稿预览</button>
      {url.includes("/x/prefill/")&&<span className="dim">短帖的交付进度和排期在预览内办理。</span>}</div>
      : <section aria-label="X 发稿预览">
        <h4>{pack.channel==="x_article"?"X 长文":"X 短帖"} · 第 {pack.revision} 版</h4>
        <div className="tabs">
          {pack.channel==="x_article"&&<button type="button" disabled={busy} onClick={()=>run("title")}>复制标题</button>}
          <button type="button" disabled={busy} onClick={()=>run("body")}>复制正文</button>
          <button type="button" disabled={busy} onClick={()=>{setPack(undefined);setMessage("")}}>关闭预览</button>
        </div>
        <p className="dim">{pack.channel==="x"
          ?"放行后排入工作台队列，到点自动发出；复制仅用于核对内容，不需要手工代发。"
          :"可复制到平台草稿，最后由你发布。"}</p>
        {pack.post_relation&&<div className="post-relation-read">
          {pack.post_relation.kind==="quote"
            ?<p><strong>引用帖</strong> · 引用目标：<a href={pack.post_relation.target_url} target="_blank" rel="noreferrer">{pack.post_relation.target_url} ↗</a>。引用/回复稿不走普通发帖入口，由专用执行器接入后办理。</p>
            :<p><strong>文章回复</strong> · 回复主帖：<a href={pack.post_relation.parent_url} target="_blank" rel="noreferrer">{pack.post_relation.parent_url} ↗</a> · 文章链接：<a href={pack.post_relation.article_url} target="_blank" rel="noreferrer">{pack.post_relation.article_url} ↗</a>。引用/回复稿不走普通发帖入口，由专用执行器接入后办理。</p>}
        </div>}
        {pack.cover&&<p><a href={pack.cover.src} target="_blank" rel="noreferrer"><img width="220" alt="封面" src={pack.cover.src}/></a></p>}
        {pack.channel==="x_article"&&<h4>{pack.title}</h4>}
        <div style={{whiteSpace:"pre-wrap"}}>{pack.blocks.map((b,i)=>b.kind==="text"
          ?<p key={i}>{b.text}</p>
          :<p key={i}><a href={b.src} target="_blank" rel="noreferrer"><img width="220" src={b.src} alt={b.alt||`配图 ${i+1}`}/></a></p>)}</div>
        <XHandoff url={handoffUrl} revision={revision}/>
      </section>}
    <span role="status">{message}</span>
  </div>;
}
function ReviewPanel({day,draft,canReview,daily,prefill}:{day:string;draft:Draft;canReview:boolean;daily:boolean;prefill:boolean}) {
  const [flow,setFlow]=useState<ReviewFlow>();
  const [error,setError]=useState("");
  const [note,setNote]=useState("");
  const [busy,setBusy]=useState(false);
  const base=`/api/days/${day}/drafts/${draft.fact}/${draft.channel}`;
  useEffect(()=>{
    let gone=false;
    load<ReviewFlow>(`${base}/workflow`).then(result=>{if(!gone)setFlow(result)})
      .catch(e=>{if(!gone)setError(e.message)});
    return ()=>{gone=true};
  },[base]);
  async function action(action:ReviewAction,revision:number) {
    setBusy(true);setError("");
    try {
      const result=await load<ReviewFlow>(`${base}/workflow`,{
        method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({action,revision,note}),
      });
      setFlow(result);if(action==="approve" || action==="request_changes")setNote("");
    } catch(e) {setError((e as Error).message)}
    finally {setBusy(false)}
  }
  const current=flow?.versions.find(v=>v.revision===draft.revision);
  function simulation(v:ReviewStep) {
    if (!v.simulation) return null;
    return <div className="simulation-result">
      <div><strong>{v.simulation.state==="simulated_confirmed"?"模拟已确认":"待对账"}</strong>
        <small> · {v.simulation.job_id}</small></div>
      {v.simulation.receipt_id
        ? <a href={`${base}/receipts/${v.revision}`} target="_blank" rel="noreferrer">查看模拟回执 ↗</a>
        : !daily && <button type="button" disabled={busy} onClick={()=>action("reconcile",v.revision)}>对账</button>}
    </div>;
  }
  const identity=draftIdentity(day,draft.fact,draft.channel,draft.revision);
  return <div className="review-panel" role="region" aria-label={`审核 · ${identity}`}>
    <h3>{daily?"审核与回执":"审核与模拟发布"} <small>第 {draft.revision} 版</small></h3>
    <p className="dim">{identity}</p>
    <p className="dim">{daily?"本地审核；历史模拟回执保留。":"仅使用本地模拟接收方。"}</p>
    {error && <p role="alert">{error}</p>}
    {!current && !error && <p className="dim">正在读取版本状态…</p>}
    {current && <div>
      <p>{current.review?.decision==="approved"?"审核通过":current.review?.decision==="changes_requested"?"已退回":"待审核"}
        {current.review?.note && ` · ${current.review.note}`}</p>
      {current.fact_check && <p>事实校对意见（{current.fact_check.actor}）：{current.fact_check.note}</p>}
      {!canReview && <p className="dim">请先保存或载入本版草稿。</p>}
      {!current.review && <div>
        <label htmlFor="review-note">审核意见</label>
        <input id="review-note" value={note} maxLength={1000} onChange={e=>setNote(e.target.value)} placeholder="退回时必填"/>
        <div className="tabs">
          <button type="button" disabled={busy || !canReview || !draft.body.trim()} onClick={()=>action("approve",current.revision)}>审核通过</button>
          <button type="button" disabled={busy || !canReview || !note.trim()} onClick={()=>action("request_changes",current.revision)}>退回修改</button>
        </div>
      </div>}
      {current.review?.decision==="approved" && !current.simulation &&
        (draft.channel==="x_thread"
          ? <p className="dim">串帖不经单帖模拟或装版二审；审核通过后由写手任务交接给发布岗，放行与逐段提交在发布任务办理。</p>
          :draft.channel==="x_article" && !current.layout_reviewed_at
          ? <button type="button" disabled={busy || !canReview} onClick={()=>action("approve_layout",current.revision)}>通过本地装版二审</button>
          : !daily && <div className="tabs">
            <button type="button" disabled={busy || !canReview} onClick={()=>action("simulate",current.revision)}>模拟发布（丢失回执）</button>
            <a href={`/?date=${day}&view=calendar`}>模拟排期 ↗</a>
          </div>)}
      {simulation(current)}
      {prefill && canReview && draft.channel!=="web" && draft.channel!=="x_thread" && current.review?.decision==="approved" &&
        (draft.channel==="x" || current.layout_reviewed_at) &&
        <PrefillPreview url={`${base}/prefill/${current.revision}`} handoffUrl={`${base}/x-handoff/${current.revision}`} revision={current.revision}/>}
    </div>}
    {flow?.versions.filter(v=>v.revision!==draft.revision && (v.review || v.simulation || v.fact_check)).map(v=>
      <div className="previous-review" key={v.revision}>
        <p>第 {v.revision} 版 · {v.review?.decision==="approved"?"已审核":v.review?.decision==="changes_requested"?"已退回":"无终审决定"}</p>
        {v.fact_check && <p>事实校对意见（{v.fact_check.actor}）：{v.fact_check.note}</p>}
        {simulation(v)}
      </div>)}
  </div>;
}
export const WriterTools=React.createContext<HTMLElement|null>(null);
function EditorTool({title,children,handoffRevision}:{title:string;children:React.ReactNode;handoffRevision?:number}){
  const host=React.useContext(WriterTools), dialog=useRef<HTMLDialogElement>(null);
  const q=new URLSearchParams(location.search);
  const linked=Boolean(handoffRevision&&q.get("view")==="handoff");
  useEffect(()=>{if(host&&linked&&!dialog.current?.open)dialog.current?.showModal()},[host,linked]);
  if(!host)return <>{children}</>;
  return createPortal(<><button type="button" className="button" onClick={()=>dialog.current?.showModal()}>{title}</button>
    <dialog className="writer-dialog" ref={dialog} aria-label={title}><header className="dialog-title"><h2>{title}</h2><button className="icon-button plain" type="button" aria-label="关闭" onClick={()=>dialog.current?.close()}>×</button></header><div className="dialog-content">{linked&&q.get("revision")!==String(handoffRevision)?<><p role="alert">链接指向第 {q.get("revision")} 版；当前稿件为第 {handoffRevision} 版。</p><a href={"?"+new URLSearchParams({...Object.fromEntries(q),revision:String(handoffRevision)})}>查看当前第 {handoffRevision} 版 ›</a></>:children}</div></dialog></>,host);
}
type EditBuffer<T>={revision:number;base:T;fields:T};
function editStore<T>(){
  return {entries:new Map<string,EditBuffer<T>>(), listeners:new Set<()=>void>()};
}
type TextFields={title:string;body:string;layout:Layout};
type ThreadFields={title:string;segments:NonNullable<Draft["segments"]>};
const textEdits=editStore<TextFields>(),threadEdits=editStore<ThreadFields>();
function useEditorBuffer<T>(shared:ReturnType<typeof editStore<T>>|undefined,key:string,revision:number,fields:T,same:(a:T,b:T)=>boolean){
  const [store]=useState(()=>shared||editStore<T>());
  const subscribe=React.useCallback((fn:()=>void)=>{store.listeners.add(fn);return ()=>{store.listeners.delete(fn)}},[store]);
  const pending=React.useSyncExternalStore(subscribe,()=>store.entries.get(key));
  const notify=()=>store.listeners.forEach(fn=>fn());
  function edit(change:(fields:T)=>T){
    const current=store.entries.get(key)??{revision,base:fields,fields};
    const next=change(current.fields);
    if(current.revision===revision&&same(next,fields))store.entries.delete(key);
    else store.entries.set(key,{...current,fields:next});
    notify();
  }
  function reset(){store.entries.delete(key);notify()}
  function rebase(newRevision:number,base:T,change:(current:T)=>T=(value)=>value){
    const next=change(store.entries.get(key)?.fields??fields);
    if(same(next,base))store.entries.delete(key);
    else store.entries.set(key,{revision:newRevision,base,fields:next});
    notify();
  }
  function saved(newRevision:number,base:T){
    const latest=store.entries.get(key);
    if(latest===pending)reset();
    else if(latest&&latest.revision===(pending?.revision??revision)){
      // Edits made while this save was running now follow the acknowledged revision.
      rebase(newRevision,base);
    }
  }
  return {value:pending?.fields??fields,base:pending?.base??fields,baseRevision:pending?.revision??revision,dirty:!!pending,edit,rebase,saved};
}
type DraftEditorProps={day:Day;id:string;title:string;channel:Channel;onSaved:(draft:Draft)=>void;rememberEdits?:boolean};
export function DraftEditor(props:DraftEditorProps) {
  if(props.channel==="x_thread")return <ThreadEditor key={`${props.day.date}:${props.id}:x_thread`} {...props}/>;
  return <StandardDraftEditor {...props}/>;
}
const revisionConflict="草稿已更新，请重新载入后再保存";
const relationKey=(relation:PostRelation|null)=>{
  const url=(value:string)=>value.trim().toLowerCase();
  return JSON.stringify(relation?.kind==="quote"?["quote",url(relation.target_url)]
    :relation?.kind==="article_reply"?["article_reply",url(relation.parent_url),url(relation.article_url)]:null);
};
function RelationTargets({relation}:{relation:PostRelation|null}){
  if(relation?.kind==="quote")return <span>引用 <span>{relation.target_url||"（未填写目标）"}</span></span>;
  if(relation?.kind==="article_reply")return <span>回复主帖 <span>{relation.parent_url||"（未填写主帖）"}</span>
    <br/>长文 <span>{relation.article_url||"（未填写长文链接）"}</span></span>;
  return <span>不设帖文关系</span>;
}
function draftIdentity(day:string,id:string,channel:Channel,revision:number){
  return `${day} · ${id} · ${channelName[channel]} · ${revision? "第 "+revision+" 版":"未写首版"}`;
}
function DraftConflict({day,id,channel,baseRevision,serverRevision,relation,accept}:{day:string;id:string;channel:Channel;
  baseRevision:number;serverRevision:number;
  relation?:{base:PostRelation|null;local:PostRelation|null};accept:(latest:Draft,resolvedRelation:PostRelation|null)=>void}){
  const [latest,setLatest]=useState<Draft>();
  const [problem,setProblem]=useState("");
  const [loading,setLoading]=useState(false);
  const [choice,setChoice]=useState<{key:string;side:"local"|"latest"}>();
  const choiceGroup=React.useId();
  const latestRelation=latest?.layout?.post_relation??null;
  const baseKey=relationKey(relation?.base??null);
  const localKey=relationKey(relation?.local??null);
  const latestKey=relationKey(latestRelation);
  const localChanged=Boolean(relation&&localKey!==baseKey);
  const latestChanged=Boolean(relation&&latest&&latestKey!==baseKey);
  const bothChanged=localChanged&&latestChanged&&localKey!==latestKey;
  const key=JSON.stringify([latest?.revision,baseKey,localKey,latestKey]);
  const side=choice?.key===key?choice.side:undefined;
  const resolved=relation&&localChanged&&(!bothChanged||side==="local")?relation.local:latestRelation;
  async function readLatest(){
    setLoading(true);setLatest(undefined);setChoice(undefined);setProblem("");
    try{
      const fresh=await load<Day>(`/api/days/${day}`,{cache:"no-store"});
      const saved=fresh.drafts.find(d=>d.fact===id&&d.channel===channel);
      if(!saved)throw new Error("未找到这个稿位的已保存版本");
      setLatest(saved);
    }catch(e){setProblem((e as Error).message)}
    finally{setLoading(false)}
  }
  return <section className="previous-review" aria-label="处理保存冲突">
    <p role="alert">你正在编辑{baseRevision?`基于第 ${baseRevision} 版的旧稿`:"尚未保存首版的本地稿"}。服务器上已有{(latest?.revision||serverRevision)>baseRevision?`第 ${latest?.revision||serverRevision} 版`:"新版"}，本次没有保存。你编辑的内容仍保留。</p>
    <button type="button" disabled={loading} onClick={()=>void readLatest()}>读取已保存最新版</button>
    {problem&&<p role="alert">{problem}</p>}
    {latest&&<><h4>已保存的第 {latest.revision} 版 · {latest.title}</h4>
      <div style={{whiteSpace:"pre-wrap"}}>{latest.segments?.map((s,i)=><p key={i}>{i+1}. {s.body}（{s.media_ids.length} 张配图）</p>)||latest.body}</div>
      {latest.layout&&<p>配图 {latest.layout.images.length} 张{latest.layout.cover?" · 含封面":""}</p>}
      {relation&&bothChanged&&<fieldset style={{overflowWrap:"anywhere"}}>
        <legend>双方都修改了帖文关系，请选择保存哪个目标</legend>
        <p><label><input type="radio" name={choiceGroup} checked={side==="latest"} onChange={()=>setChoice({key,side:"latest"})}/>
          使用最新版的目标：<RelationTargets relation={latestRelation}/></label></p>
        <p><label><input type="radio" name={choiceGroup} checked={side==="local"} onChange={()=>setChoice({key,side:"local"})}/>
          使用我编辑的目标：<RelationTargets relation={relation.local}/></label></p>
      </fieldset>}
      {relation&&!bothChanged&&(latestRelation||latestChanged||localChanged)&&<div style={{overflowWrap:"anywhere"}}>
        <p>最新版帖文关系：<RelationTargets relation={latestRelation}/></p>
        <p>{localChanged?"保留我编辑的帖文关系：":"将沿用最新版帖文关系："}<RelationTargets relation={resolved}/></p>
      </div>}
      <p>请对照新版和当前编辑内容，合并需要保留的修改。下次保存会把编辑器内的内容写为新版本。</p>
      <button type="button" disabled={bothChanged&&!side} onClick={()=>accept(latest,resolved)}>已核对，保留我的编辑</button></>}
  </section>;
}
function StandardDraftEditor({day,id,title:fallbackTitle,channel,onSaved,rememberEdits}:DraftEditorProps) {
  const draft=day.drafts.find(r=>r.fact===id && r.channel===channel);
  const fieldsFrom=(d?:Draft):TextFields=>({title:d?.title||fallbackTitle,body:d?.body||"",layout:d?.layout||emptyLayout});
  const buffer=useEditorBuffer(rememberEdits?textEdits:undefined,JSON.stringify([day.date,id,channel]),draft?.revision||0,
    fieldsFrom(draft),
    (a,b)=>a.title===b.title&&a.body===b.body&&layoutKey(a.layout)===layoutKey(b.layout));
  const {value:{title,body,layout},baseRevision}=buffer;
  const setTitle=(title:string)=>buffer.edit(v=>({...v,title}));
  const setBody=(body:string)=>buffer.edit(v=>({...v,body}));
  const setLayout=(layout:Layout)=>buffer.edit(v=>({...v,layout}));
  const [message,setMessage]=useState("");
  const [busy,setBusy]=useState(false);
  const [conflict,setConflict]=useState(false);
  const needsReload=conflict||(draft?.revision||0)>baseRevision;
  // X 短帖的引用/回复关系。tri-state 语义：UI 里选了「不设关系」即显式 null 删除（保存生成新版）；
  // 稿件字段本身在后端按「省略保留、显式 null 删除」处理，编辑器总是携带完整 layout 提交，语义一致。
  const compact=Boolean(React.useContext(WriterTools));
  const savedRelation=layout.post_relation||null;
  const relationMode=channel!=="x"?"none":savedRelation?.kind==="quote"?"quote":savedRelation?.kind==="article_reply"?"article_reply":"none";
  const setRelationMode=(mode:string)=>{
    if(mode==="quote")setLayout({...layout,post_relation:{kind:"quote",target_url:""}});
    else if(mode==="article_reply")setLayout({...layout,post_relation:{kind:"article_reply",parent_url:"",article_url:""}});
    else setLayout({...layout,post_relation:null});
  };
  const patchRelation=(patch:Partial<PostRelation>)=>{
    if(!savedRelation)return;
    setLayout({...layout,post_relation:{...savedRelation,...patch} as PostRelation});
  };
  const xPermalink=(value:string)=>/^https:\/\/x\.com\/[A-Za-z0-9_]{1,15}\/status\/[1-9]\d{14,19}$/.test(value.trim());
  const identity=draftIdentity(day.date,id,channel,baseRevision);
  return <><form className="draft" aria-label={`编辑草稿 · ${identity}`} onChange={()=>setMessage("")} onSubmit={async e=>{
    e.preventDefault();if(busy||needsReload)return;setMessage("");setBusy(true);
    if(channel==="x"&&savedRelation){
      if(savedRelation.kind==="quote"&&!xPermalink(savedRelation.target_url)){setBusy(false);setMessage("引用目标须为 X 原帖永久链接（https://x.com/账号/status/数字，不含参数）");return}
      if(savedRelation.kind==="article_reply"){
        if(!xPermalink(savedRelation.parent_url)||!xPermalink(savedRelation.article_url)){setBusy(false);setMessage("父帖与文章链接都须为 X 永久链接");return}
        if(savedRelation.parent_url===savedRelation.article_url){setBusy(false);setMessage("要回复的主帖与文章链接不能是同一个对象");return}
      }
    }
    try {
      const result=await load<Draft>(`/api/days/${day.date}/drafts/${id}/${channel}`,{
        method:"PUT", headers:{"Content-Type":"application/json"}, body:JSON.stringify({title,body,layout,expected_revision:baseRevision}),
      });
      onSaved(result);buffer.saved(result.revision,fieldsFrom(result));
      setMessage(`已保存 · 第 ${result.revision} 版`);
    } catch(e) {
      const problem=(e as Error).message;
      if(problem===revisionConflict)setConflict(true);else setMessage(problem);
    }
    finally {setBusy(false)}
  }}>
    {/* 空槽（revision=0）显示「待创建」而非「第 0 版」；版本号只有写过首版才存在。 */}
    <h3>{channel==="web"?"网站草稿":channel==="x"?"X 草稿":"X 长文草稿"} <small>{draft&&draft.revision>0 ? `第 ${draft.revision} 版 · ${draft.owner}` : "待创建"}</small></h3>
    <p className="dim">{identity}</p>
    <div className="draft-field"><label htmlFor="draft-title">标题</label><input id="draft-title" required maxLength={300} value={title} onChange={e=>setTitle(e.target.value)}/></div>
    <div className="draft-field"><label htmlFor="draft-body">正文</label><textarea id="draft-body" rows={7} value={body} onChange={e=>setBody(e.target.value)}/></div>
    {channel==="x"&&<EditorTool title="引用与回复"><fieldset className="post-relation">
      <legend>引用或回复关系（可选）</legend>
      <div className="draft-field"><label htmlFor="relation-mode">帖文关系</label>
        <select id="relation-mode" value={relationMode} onChange={e=>setRelationMode(e.target.value)}>
          <option value="none">普通首帖（不设关系）</option>
          <option value="quote">引用帖——引用一条 X 原帖</option>
          <option value="article_reply">文章回复——在已核主帖下回复长文链接</option>
        </select></div>
      {savedRelation?.kind==="quote"&&<>
        <div className="draft-field"><label htmlFor="relation-target">引用目标的 X 永久链接</label>
          <input id="relation-target" type="url" placeholder="https://x.com/账号/status/数字"
            value={savedRelation.target_url}
            onChange={e=>patchRelation({target_url:e.target.value})}/></div>
        <p className="dim">可以是其他账号的原帖；保存后本稿为引用帖，不走普通发帖入口，由专用执行器接入后按 begin_related 办理。</p>
      </>}
      {savedRelation?.kind==="article_reply"&&<>
        <div className="draft-field"><label htmlFor="relation-parent">要回复的 @example_workbench_account 主帖永久链接</label>
          <input id="relation-parent" type="url" placeholder="https://x.com/example_workbench_account/status/数字"
            value={savedRelation.parent_url}
            onChange={e=>patchRelation({parent_url:e.target.value})}/></div>
        <div className="draft-field"><label htmlFor="relation-article">正文引用的已发布 Articles 永久链接</label>
          <input id="relation-article" type="url" placeholder="https://x.com/example_workbench_account/status/数字"
            value={savedRelation.article_url}
            onChange={e=>patchRelation({article_url:e.target.value})}/></div>
        <p className="dim">文章回复须为纯文：正文里只放这一条与所选文章完全对应的永久链接，且不能带配图。保存后本稿为回复帖，不走普通发帖入口，由专用执行器接入后按 begin_related 办理。</p>
        {layout.images.length>0&&<p role="alert">文章回复不能带配图，请先移除正文配图。</p>}
      </>}
    </fieldset></EditorTool>}
    <EditorTool title="封面与配图"><LayoutEditor date={day.date} fact={id} title={title} body={body} value={layout} change={setLayout}/></EditorTool>
    {needsReload&&<DraftConflict day={day.date} id={id} channel={channel} baseRevision={baseRevision} serverRevision={draft?.revision||0}
      relation={channel==="x"?{base:buffer.base.layout.post_relation??null,local:savedRelation}:undefined} accept={(latest,resolvedRelation)=>{
      onSaved(latest);
      buffer.rebase(latest.revision,fieldsFrom(latest),current=>channel==="x"
        ?{...current,layout:{...current.layout,post_relation:resolvedRelation}}:current);
      setConflict(false);
    }}/>}
    <div className="draft-save"><span role="status">{message || (compact?(buffer.dirty?"未保存":baseRevision?"r"+baseRevision+" · 已保存":"未写首版"):"")}</span>
      <button className={compact?"button primary":undefined} type="submit" disabled={busy||needsReload}>{busy?"保存中…":compact?"保存草稿":"保存本地草稿"}</button></div>
  </form>
  {/* 空槽（revision=0）不渲染审核面板：版本号还不存在，workflow 没有任何可审版本。
      写过首版后自然出现审核与模拟发布。 */}
  {draft && draft.revision>0 && <EditorTool title="稿件审核" handoffRevision={draft.revision}><ReviewPanel key={`${day.date}:${id}:${channel}:${draft.revision}`}
    day={day.date} draft={draft} daily={!!day.daily} prefill={!!day.prefill_preview}
    canReview={!busy && baseRevision===draft.revision && title===draft.title && body===draft.body
      && layoutKey(layout)===layoutKey(draft.layout)}/></EditorTool>}
  </>;
}
/*
 * X 串帖分段编辑器。后端契约（x_thread.rs / README「X 串帖后端交接」）：
 * PUT /api/days/:date/drafts/:fact/x_thread 只收 {title,expected_revision,segments}，
 * 不可带 body/layout；segments 2–25 段，每段正文 ≤4000 字（按字符计）、不能首尾留白、
 * 不含 \r，每段最多 4 张不重复的配图（本题已登记媒体的 sha256 id）。
 * 配图仍走选题原媒体入口 POST /api/days/:date/media/:fact（按内容哈希幂等，
 * 同一文件重传得到同一 id，不会重复）。
 */
const MAX_THREAD_SEGMENT_CHARS=4000;
const charCount=(s:string)=>[...s].length;
function emptySegment(){return{body:"",media_ids:[]} as {body:string;media_ids:string[]}}
// 会话内记住本题上传过的媒体，供各段挑选。接口幂等，重传同一文件即恢复同一 id。
const threadMediaMemory=new Map<string,{id:string;mime:string}[]>();
function ThreadEditor({day,id,title:fallbackTitle,onSaved,rememberEdits}:DraftEditorProps) {
  const draft=day.drafts.find(r=>r.fact===id && r.channel==="x_thread");
  const fieldsFrom=(d?:Draft):ThreadFields=>({title:d?.title||fallbackTitle,segments:d?.segments&&d.segments.length>=2
    ?d.segments.map(s=>({body:s.body,media_ids:[...s.media_ids]})):[emptySegment(),emptySegment()]});
  const buffer=useEditorBuffer(rememberEdits?threadEdits:undefined,JSON.stringify([day.date,id,"x_thread"]),draft?.revision||0,
    fieldsFrom(draft),(a,b)=>a.title===b.title&&canon(a.segments)===canon(b.segments));
  const {value:{title,segments},baseRevision}=buffer;
  const setTitle=(title:string)=>buffer.edit(v=>({...v,title}));
  const setSegments=(change:(s:ThreadFields["segments"])=>ThreadFields["segments"])=>buffer.edit(v=>({...v,segments:change(v.segments)}));
  const compact=Boolean(React.useContext(WriterTools));
  const [segmentIndex,selectSegment]=useState(0);
  const currentSegment=Math.min(segmentIndex,segments.length-1);
  const mediaKey=`${day.date}:${id}`;
  const [uploaded,setUploaded]=useState(()=>threadMediaMemory.get(mediaKey)||[]);
  const [message,setMessage]=useState("");
  const [uploading,setUploading]=useState(false);
  const [busy,setBusy]=useState(false);
  const [conflict,setConflict]=useState(false);
  const needsReload=conflict||(draft?.revision||0)>baseRevision;
  const mediaPath=`/api/days/${day.date}/media/${id}`;
  const canon=(ss:{body:string;media_ids:string[]}[])=>JSON.stringify(ss.map(s=>({body:s.body,media_ids:s.media_ids})));
  const updateSegment=(index:number,patch:Partial<{body:string;media_ids:string[]}>)=>
    setSegments(ss=>ss.map((s,i)=>i===index?{...s,...patch}:s));
  const setBody=(index:number,value:string)=>updateSegment(index,{body:value.replace(/\r/g,"")});
  const moveSegment=(index:number,direction:number)=>{
    selectSegment(index+direction);
    setSegments(ss=>{
      const copy=ss.slice();const next=index+direction;
      if(next<0||next>=copy.length)return ss;
      [copy[next],copy[index]]=[copy[index],copy[next]];return copy;
    });
  };
  const removeSegment=(index:number)=>setSegments(ss=>ss.filter((_,i)=>i!==index));
  const appendSegment=()=>{selectSegment(segments.length);setSegments(ss=>[...ss,emptySegment()])};
  const rememberMedia=(list:{id:string;mime:string}[])=>{threadMediaMemory.set(mediaKey,list);setUploaded(list)};
  async function uploadMedia(file:File){
    setUploading(true);setMessage("");
    try{
      const response=await fetch(mediaPath,{method:"POST",headers:{"Content-Type":file.type},body:file});
      if(!response.ok){
        if(response.status===413)throw new Error("图片最大 8 MB");
        const body=await response.json();throw new Error(body.error || "图片上传失败");
      }
      const {id:mediaId,mime}=await response.json();
      if(!uploaded.some(m=>m.id===mediaId))rememberMedia([...uploaded,{id:mediaId,mime}]);
      return mediaId as string;
    }catch(e){setMessage((e as Error).message);return null}
    finally{setUploading(false)}
  }
  async function uploadForSegment(index:number,file:File){
    const mediaId=await uploadMedia(file);
    if(mediaId)updateSegment(index,{media_ids:[...(segments[index]?.media_ids||[]),mediaId].filter((v,i,a)=>a.indexOf(v)===i).slice(0,4)});
  }
  const segmentProblems=(s:{body:string;media_ids:string[]}):string[]=>{
    const problems:string[]=[];
    if(!s.body.trim())problems.push("正文为空");
    if(s.body!==s.body.trim())problems.push("首尾不能留白");
    if(charCount(s.body)>MAX_THREAD_SEGMENT_CHARS)problems.push(`超出 ${MAX_THREAD_SEGMENT_CHARS} 字上限`);
    if(s.media_ids.length!==new Set(s.media_ids).size)problems.push("配图重复");
    return problems;
  };
  const allProblems=segments.map(segmentProblems);
  const hasProblem=allProblems.some(p=>p.length);
  const identity=draftIdentity(day.date,id,"x_thread",baseRevision);
  return <><form className="draft thread-form" aria-label={`编辑草稿 · ${identity}`} onChange={()=>setMessage("")} onSubmit={async e=>{
    e.preventDefault();if(busy||needsReload)return;setMessage("");
    if(segments.length<2){setMessage("串帖至少 2 段");return}
    if(segments.length>25){setMessage("串帖最多 25 段");return}
    if(hasProblem){setMessage("请先修正各段标出的问题再保存");return}
    setBusy(true);
    try{
      const result=await load<Draft>(`/api/days/${day.date}/drafts/${id}/x_thread`,{
        method:"PUT",headers:{"Content-Type":"application/json"},
        body:JSON.stringify({title,expected_revision:baseRevision,segments:segments.map(s=>({body:s.body,media_ids:s.media_ids}))}),
      });
      onSaved(result);buffer.saved(result.revision,fieldsFrom(result));setMessage(`已保存 · 第 ${result.revision} 版`);
    }catch(e){
      const problem=(e as Error).message;
      if(problem===revisionConflict)setConflict(true);else setMessage(problem);
    }
    finally{setBusy(false)}
  }}>
    <h3>X 串帖草稿 <small>{draft&&draft.revision>0?`第 ${draft.revision} 版 · ${draft.owner}`:"待创建"}</small></h3>
    <p className="dim">{identity}</p>
    <p className="dim">配图经本选题原媒体入口登记；同一文件重传即恢复同一图片，不会重复。执行时逐段由发布岗按下一段，自动回复上一段核过的原帖，保持原顺序。</p>
    <div className="draft-field"><label htmlFor="thread-title">标题</label><input id="thread-title" required maxLength={300} value={title} onChange={e=>setTitle(e.target.value)}/></div>
    {compact&&<div className="bar"><label>段落 <select value={currentSegment} onChange={e=>selectSegment(Number(e.target.value))}>{segments.map((_,i)=><option key={i} value={i}>第 {i+1} 段 / {segments.length}</option>)}</select></label><button type="button" className="button" disabled={segments.length>=25} onClick={appendSegment}>＋ 添加一段</button></div>}
    {segments.map((segment,index)=>{
      if(compact&&index!==currentSegment)return null;
      const problems=segmentProblems(segment);
      return <fieldset className="thread-segment" key={index}>
        <legend>第 {index+1} 段 · 共 {segments.length} 段</legend>
        <div className="draft-field">
          <label htmlFor={`thread-segment-${index}`}>本段正文</label>
          <textarea id={`thread-segment-${index}`} rows={6} value={segment.body} onChange={e=>setBody(index,e.target.value)}/>
          <small className="dim">{charCount(segment.body)} / {MAX_THREAD_SEGMENT_CHARS} 字</small>
        </div>
        {problems.length>0 && <p role="alert">{problems.join("；")}</p>}
        <div className="thread-segment-media">
          {segment.media_ids.length===0 && <small className="dim">本段无配图</small>}
          {segment.media_ids.map((mediaId,i)=><span className="placement" key={mediaId}>
            <img width="88" src={`${mediaPath}/${mediaId}`} alt={`第 ${index+1} 段配图 ${i+1}`}/>
            <button type="button" onClick={()=>updateSegment(index,{media_ids:segment.media_ids.filter((_,j)=>j!==i)})}>移除</button>
          </span>)}
        </div>
        <div className="asset-actions">
          <label>上传本段配图<input type="file" accept="image/png,image/jpeg,image/webp" disabled={uploading||segment.media_ids.length>=4}
            onChange={e=>{const file=e.currentTarget.files?.[0];e.currentTarget.value="";if(file)uploadForSegment(index,file)}}/></label>
        </div>
        {uploaded.length>0 && <div className="tabs">
          {uploaded.map(m=>{
            const attached=segment.media_ids.includes(m.id);
            return <button type="button" key={m.id} aria-pressed={attached}
              disabled={!attached && segment.media_ids.length>=4}
              onClick={()=>updateSegment(index,{media_ids:attached?segment.media_ids.filter(x=>x!==m.id):[...segment.media_ids,m.id]})}>
              本题图片 {m.id.slice(0,8)}…{attached?" ✓":""}
            </button>;
          })}
        </div>}
        <div className="tabs">
          <button type="button" disabled={index===0} onClick={()=>moveSegment(index,-1)}>上移</button>
          <button type="button" disabled={index===segments.length-1} onClick={()=>moveSegment(index,1)}>下移</button>
          <button type="button" disabled={segments.length<=2} onClick={()=>removeSegment(index)}>删除本段</button>
        </div>
      </fieldset>;
    })}
    {!compact&&<div className="tabs"><button type="button" disabled={segments.length>=25} onClick={appendSegment}>添加一段</button></div>}
    {needsReload&&<DraftConflict day={day.date} id={id} channel="x_thread" baseRevision={baseRevision} serverRevision={draft?.revision||0} accept={latest=>{
      onSaved(latest);buffer.rebase(latest.revision,fieldsFrom(latest));setConflict(false);
    }}/>}
    <button type="submit" disabled={busy||uploading||needsReload}>{busy?"保存中…":"保存串帖草稿"}</button> <span role="status">{message||(compact&&buffer.dirty?"未保存":"")}</span>
  </form>
  {draft && draft.revision>0 && <EditorTool title="稿件审核" handoffRevision={draft.revision}><ReviewPanel key={`${day.date}:${id}:x_thread:${draft.revision}`}
    day={day.date} draft={draft} daily={!!day.daily} prefill={false}
    canReview={!busy && baseRevision===draft.revision && title===draft.title
      && canon(segments)===canon((draft.segments||[]).map(s=>({body:s.body,media_ids:s.media_ids})))}/></EditorTool>}
  </>;
}
function LedgerTable({who,data}:{who:string;data:Ledger}) {
  return <section><h2>{who}</h2><p className="dim path">{data.source}</p>
    {!data.items.length?<p className="dim">{data.status==="missing"?"台账未找到":"台账暂无记录"}</p>:
    <table><thead><tr><th>编号</th><th>内容</th><th>状态</th><th>时间</th><th>去向</th></tr></thead><tbody>
    {data.items.map(r=><tr key={r.id}><td>{r.id}</td><td>{r.kind} {r.topic || ""}</td><td><Tag status={r.status}/></td>
      <td>{r.at}</td><td>{r.url && urlOkay(r.url)?<a href={r.url} target="_blank" rel="noreferrer">打开 ↗</a>:r.receipt || "—"}</td></tr>)}
    </tbody></table>}</section>;
}
/* ---------- 一卡多稿 · 稿位列表 ----------
 * 同一素材卡（事实卡/候选）下同渠道可有多篇独立稿：第 1 篇以素材键为稿号（存量旧稿），
 * 之后每篇是服务端铸造的 D-<yyyymmdd>-<seq> 不透明键（写入/审核/交接/派单全按这个键）。
 * 「另写一篇」调用 PUT /api/days/:date/draft-slots 铸造空槽（revision=0）；
 * 铸造成功不自动切走编辑器——正在编辑的内容不因连击或重试丢失，点行内链接再进入新稿。
 * 铸造失败仅内联报错，当前编辑内容原样保留。 */
export function DraftSlotList({date,day,sourceKey,channel,draftSlot,onPick,onMinted,compact=false}:{
  compact?:boolean;
  date:string;day:Day;sourceKey:string;channel:Channel;draftSlot:string;
  onPick:(slot:string)=>void;onMinted:(row:Draft)=>void;
}){
  const [minting,setMinting]=useState(false);
  const [mintMessage,setMintMessage]=useState<{kind:"error"|"created";text:string;key?:string}|null>(null);
  // 归组元组（CTO 契约）：source_day 与 source_key 同时比较，跨日同号不混。
  // 存量旧稿 slot_source 为空，等价于 (稿所在日, 稿号本身)；铸造稿按
  // (slot_source.source_day, slot_source.source_key) 归组——跨日铸造的稿不归进当日同号卡。
  const sourceTuple=(d:Draft):[string,string]=>d.slot_source?[d.slot_source.source_day,d.slot_source.source_key]:[date,d.fact];
  // 当前打开的铸造稿行：列表的组元组取自它自身的 slot_source（跨日稿用归档来源日归组），
  // 而不是当前浏览日——否则跨日深链进编辑后，同组的其他篇会凭空消失。
  const activeRow=draftSlot?day.drafts.find(d=>d.fact===draftSlot&&d.channel===channel):undefined;
  const groupDay=activeRow?.slot_source?.source_day || date;
  const groupKey=activeRow?.slot_source?.source_key || sourceKey;
  const rows=day.drafts
    .filter(d=>d.channel===channel && sourceTuple(d)[0]===groupDay && sourceTuple(d)[1]===groupKey)
    .sort((a,b)=>(a.slot_index||1)-(b.slot_index||1) || a.fact.localeCompare(b.fact));
  // 跨日铸造入口（sp 系列救援/历史卡场景）：默认当前业务日（当日解析链）；
  // 来源在归档日时可改填来源业务日，服务端按该日归档只读解析，不可用来源原样报中文原因。
  // 初值跟随当前组的来源日：跨日组（归档素材）里继续铸造默认仍用归档日，不需要每次手改。
  const [sourceDay,setSourceDay]=useState(()=>groupDay);
  const slotRows:{key:string;slot:number;draft:Draft|null}[]=[];
  // 第 1 篇（素材原稿）在当日来源组里永远有入口：即使还没写过，或先铸造了独立稿而原稿
  // 仍是空的，也不能从列表里消失——否则用户无法回到默认稿位。
  // 归档来源组（跨日组）不显示素材原稿入口：该组不存在素材键稿的合法位置
  // （素材键稿按自身所在日归组，不会落进归档组），硬造入口只会指向空稿。
  if(groupDay===date && !rows.some(r=>r.fact===groupKey))slotRows.push({key:"",slot:1,draft:null});
  for(const r of rows)slotRows.push({key:(groupDay===date&&r.fact===groupKey)?"":r.fact,slot:r.slot_index||1,draft:r});
  async function mint(){
    if(minting)return;
    setMinting(true);setMintMessage(null);
    try{
      const result=await load<{key:string;revision:number;slot_index:number;reused:boolean;
        slot_source:{source_day:string;source_key:string};source:Fact}>(`/api/days/${date}/draft-slots`,{
        method:"PUT",headers:{"Content-Type":"application/json"},
        body:JSON.stringify({channel,source_day:compact?groupDay:sourceDay,source_key:sourceKey}),
      });
      if(compact){
        if(!rows.some(d=>d.fact===result.key))onMinted({fact:result.key,channel,owner:"",title:"",body:"",revision:0,saved_at:"",source:result.source,slot_index:result.slot_index,slot_source:result.slot_source});
        onPick(result.key);return;
      }
      if(result.reused){
        setMintMessage({kind:"created",text:`已有未写内容的空槽 ${result.key}，不重复铸造`,key:result.key});
      }else{
        // 合成零版本空槽行加入日视图（后端列表左连接同样返回，无需等下次刷新）。
        onMinted({fact:result.key,channel,owner:"",title:"",body:"",revision:0,saved_at:"",
          source:result.source,slot_index:result.slot_index,slot_source:result.slot_source});
        setMintMessage({kind:"created",text:`已创建独立稿 ${result.key}`,key:result.key});
      }
    }catch(e){
      setMintMessage({kind:"error",text:String((e as Error).message)});
    }finally{setMinting(false)}
  }
  if(compact){
    const title=(r:typeof slotRows[number])=>(r.slot===1?"主稿":"稿 "+r.slot)+(r.draft?.revision?" r"+r.draft.revision:"");
    return <div className="draft-slots" role="group" aria-label={`本素材下的独立稿 · ${date} · ${channelName[channel]}`}><div className="controls">{slotRows.length<=3?slotRows.map(r=><button key={r.key} type="button" className="button slot" aria-label={`${title(r)} · ${r.key}`} title={[r.key,r.draft?.title].filter(Boolean).join(" · ")} aria-pressed={draftSlot===r.key} onClick={()=>onPick(r.key)}>{title(r)}</button>):<select aria-label="稿位" value={draftSlot} onChange={e=>onPick(e.target.value)}>{slotRows.map(r=><option key={r.key} value={r.key}>{title(r)} · {r.key}</option>)}</select>}
      <button type="button" className="button" disabled={minting} onClick={mint}>{minting?"打开中…":"＋ 新稿"}</button>{mintMessage?.kind==="error"&&<span role="alert">{mintMessage.text}</span>}</div>
    </div>;
  }
  return <div className="draft-slots" aria-label="本素材下的独立稿">
    <h4>本篇稿位 <small className="dim">同一素材可写多篇独立稿，各自修订、交审、排期</small></h4>
    <ul>
      {slotRows.map(row=>{
        const d=row.draft;
        const active=draftSlot===row.key;
        const label=d?(d.title.trim()||"（未写首版）"):"（未写首版）";
        const state=d&&d.revision>0?`第 ${d.revision} 版`:"待创建";
        return <li key={row.key||"base"}>
          <button type="button" className="slot-pick" aria-pressed={active} onClick={()=>onPick(row.key)}>
            <strong>第 {row.slot} 篇</strong> <span className="slot-label">{label}</span>
            <small className="dim">{state}{row.key?` · ${row.key}`:" · 素材原稿"}</small>
          </button>
        </li>;
      })}
    </ul>
    <button type="button" className="slot-mint" disabled={minting} onClick={mint}>
      {minting?"正在创建…":"+ 另写一篇（独立稿号）"}
    </button>
    <p className="slot-mint-source">
      来源业务日 <input type="date" value={sourceDay} onChange={e=>setSourceDay(e.target.value||date)} aria-label="来源业务日"/>
      {sourceDay!==date?<>（跨日来源按归档只读解析）</>:<>（当日快照）</>}
    </p>
    {mintMessage&&<p className={mintMessage.kind==="error"?"slot-mint-msg error":"slot-mint-msg"} role={mintMessage.kind==="error"?"alert":"status"}>
      {mintMessage.text}
      {mintMessage.key&&<button type="button" className="slot-open" onClick={()=>onPick(mintMessage.key!)}>打开此稿 →</button>}
    </p>}
  </div>;
}

/* ---------- 用历史素材新建稿（通用铸造入口） ----------
 * 不依赖当前选中的素材卡：填来源业务日+原卡号（如归档的 P-20261129-01）、选渠道，
 * 调用现有 PUT draft-slots。稿保存到当前业务日下。
 * 成功只打开返回的独立稿（不自动覆盖正在编辑的内容——编辑器按稿位键寻址，切换是显式动作）；
 * 失败（404/409 中文原因）原样内联展示，当前编辑内容不受影响。
 * 绝不先造同名素材卡或预写正文——服务端逐条校验真实来源。 */
export function NewDraftFromSource({date,onOpen,compact=false}:{
  date:string;compact?:boolean;
  onOpen:(key:string,channel:Channel,slotSource:{source_day:string;source_key:string},slotIndex:number,source:Fact)=>void;
}){
  const [srcDay,setSrcDay]=useState(date);
  const [srcKey,setSrcKey]=useState("");
  const [ch,setCh]=useState<Channel>("x");
  const [busy,setBusy]=useState(false);
  const [message,setMessage]=useState<{kind:"error"|"ok";text:string}|null>(null);
  async function mint(e:React.FormEvent){
    e.preventDefault();
    if(busy)return;
    const key=srcKey.trim();
    if(!key){setMessage({kind:"error",text:"请填写原卡号（如 P-20261129-01 或 C-20261129-10）"});return}
    setBusy(true);setMessage(null);
    try{
      const result=await load<{key:string;revision:number;slot_index:number;reused:boolean;
        slot_source:{source_day:string;source_key:string};source:Fact}>(`/api/days/${date}/draft-slots`,{
        method:"PUT",headers:{"Content-Type":"application/json"},
        body:JSON.stringify({channel:ch,source_day:srcDay,source_key:key}),
      });
      setMessage({kind:"ok",text:result.reused?`已有未写内容的空槽 ${result.key}，直接打开`:`已创建独立稿 ${result.key}（同素材第 ${result.slot_index} 篇）`});
      onOpen(result.key,ch,result.slot_source,result.slot_index,result.source);
    }catch(err){
      setMessage({kind:"error",text:String((err as Error).message)});
    }finally{setBusy(false)}
  }
  const fields=<>
    <p className="dim">填原素材的业务日和事实卡号（P 开头）。打开编辑器后，草稿保存到当前业务日（{date}）；后台会关联原素材。</p>
    <form onSubmit={mint}>
      <label>来源业务日 <input type="date" value={srcDay} onChange={e=>setSrcDay(e.target.value)} required/></label>
      <label>原卡号 <input value={srcKey} onChange={e=>setSrcKey(e.target.value)} required maxLength={60}
        placeholder="P-20261129-01 或 C-20261129-10"/></label>
      <label>渠道 <select value={ch} onChange={e=>setCh(e.target.value as Channel)}>
        {editChannels.map(c=><option key={c} value={c}>{c==="x"?"X 短帖":channelName[c]}</option>)}
      </select></label>
      <button type="submit" disabled={busy}>{busy?"正在打开…":"打开编辑器"}</button>
    </form>
    {message&&<p className={message.kind==="error"?"slot-mint-msg error":"slot-mint-msg"} role={message.kind==="error"?"alert":"status"}>{message.text}</p>}
  </>;
  return compact?<div className="new-draft-source">{fields}</div>:<details className="new-draft-source">
    <summary>用历史素材新建稿</summary>{fields}</details>;
}

export type FrameProps = {
  page:string; date:string; dates:string[]; day?:Day; error:string; notImported:boolean;
  writing:{source?:Candidate|Fact; candidate:boolean; detail:CandidateSource|null; problem:string; sourceDay:string; channel:Channel; slot:string;
    open:(id:string,ch:Channel,slot?:string)=>void; saved:(d:Draft)=>void; addSlot:(d:Draft)=>void; topic:boolean};
  chooseDate:(value:string)=>void; navigate:(page:string)=>void; children:React.ReactNode
};
export function App({Frame, initialPage}:{Frame?:React.ComponentType<FrameProps>;initialPage?:string} = {}){
  const [dates,setDates]=useState<string[]>([]);
  const [date,setDate]=useState("");
  const [day,setDay]=useState<Day>();
  const [page,setPage]=useState(()=>{
    const view=new URLSearchParams(window.location.search).get("view");
    // 默认首屏为「社媒总览」（原型核心视图）；深链 view 仍映射到对应业务页。
    return view==="creative-plan"?"每日创作清单":view==="timeline"?"时间线":view==="task-admin"?"任务管理":view==="browser-routing"?"设置"
      :view==="settings"?"设置"
      :view==="work"?"新任务":view==="calendar"?"排期":view==="insights"?"经营":view==="today"?"今天"
       :view==="plugins"?"插件中心":initialPage || "社媒总览";
  });
  const [candidate,setCandidate]=useState("");
  const [pickedFact,setPickedFact]=useState("");
  const [channel,setChannel]=useState<Channel>(Frame?"x":"web");
  const [topicView,setTopicView]=useState(false);
  /* 当前打开的稿位键：默认空串表示第 1 篇（素材键本身）；铸造的独立稿是 D- 键。
   * 编辑器/保存/媒体/审核全按这个键寻址（下游本就把它当不透明键）。
   * 切换素材上下文、渠道或业务日时回到默认稿位，避免串稿。 */
  const [draftSlot,setDraftSlot]=useState("");
  const [error,setError]=useState("");
  const [query,setQuery]=useState("");
  // 显式 ?date= 在 mount 时固定记录；用户用下拉手动改业务日后即视为显式选定。
  // 仅「默认今天」（两者皆无）允许跨零点自动校正，且办理具体稿件/深链时不切走。
  const explicitDateRef=useRef(Boolean(new URLSearchParams(window.location.search).get("date")));
  const userPickedRef=useRef(false);
  useEffect(()=>{ load<string[]>("/api/days").then(d=>{
    const requested=new URLSearchParams(window.location.search).get("date") || "";
    // 显式 ?date=X 一律尊重（可进历史也可看今日未导入），不回退成已入台末日；
    // 无显式 date 时默认北京时间今天，而非最后一入台日，避免跨日错读昨日任务。
    const beijingToday=new Date().toLocaleDateString("en-CA",{timeZone:"Asia/Shanghai"});
    setDates(d);setDate(requested || beijingToday);
  }).catch(e=>setError(e.message)) },[]);
  // 默认「今天」跨零点校正：仅在「今天」首页空闲时执行——无显式 date、用户未手动改日、
  // 当前在「今天」页且未选中事实卡/候选/稿件深链。派单、写稿或其他业务操作页面保持原业务日，
  // 返回默认「今天」时再校正；显式选定/历史稿深链不受影响。
  useEffect(()=>{
    const beijingToday=()=>new Date().toLocaleDateString("en-CA",{timeZone:"Asia/Shanghai"});
    const check=()=>{
      if(explicitDateRef.current || userPickedRef.current) return;
      const today=beijingToday();
      setDate(current=>{
        if(!current || current===today) return current;
        // 仅「今天」首页空闲才跟日；派单/写稿/其他业务操作页保持原业务日，避免丢失未提交输入。
        if(page!=="今天") return current;
        // 正在办理具体稿件（选中事实卡/候选或稿件深链）时不切走。
        if(pickedFact || candidate) return current;
        const params=new URLSearchParams(window.location.search);
        if(params.get("fact")) return current;
        return today;
      });
    };
    const timer=window.setInterval(check,60000);
    const onFocus=()=>check();
    const onVisible=()=>{if(document.visibilityState==="visible")check()};
    // effect 重跑说明刚进入/回到「今天」页（pickedFact/candidate/page 已变），此刻立即校正，
    // 不必等满 60 秒周期——单击「今天」但不额外触发 focus/可见性时也不应停留在昨天。
    check();
    window.addEventListener("focus",onFocus);
    document.addEventListener("visibilitychange",onVisible);
    return ()=>{window.clearInterval(timer);window.removeEventListener("focus",onFocus);document.removeEventListener("visibilitychange",onVisible)};
    // eslint-disable-next-line react-hooks/exhaustive-deps
  },[pickedFact,candidate,page]);
  useEffect(()=>{
    if (!date) return;
    let cancelled=false;
    const params=new URLSearchParams(window.location.search);
    const fact=params.get("date")===date ? params.get("fact") || "" : "";
    const candidateParam=params.get("date")===date ? params.get("candidate") || "" : "";
    setError(""); setDay(undefined); setCandidate(candidateParam); setPickedFact(fact); setDraftSlot("");
    if (fact || candidateParam) {
      setPage("选题与草稿");
// 深链渠道含 x_thread：编辑 tab 用 editChannels，排期/反馈等窄渠道场景另行过滤。
const channel=params.get("channel");
setChannel(editChannels.includes(channel as Channel)?channel as Channel:"web");
      setTopicView(params.get("view")==="topic");
    } else if(params.get("view")==="calendar")setPage("排期");
    else if(params.get("view")==="insights")setPage("经营");
    else if(params.get("view")==="work")setPage("新任务");
    else if(params.get("view")==="creative-plan")setPage("每日创作清单");
    else if(params.get("view")==="timeline")setPage("时间线");
    else if(params.get("view")==="task-admin")setPage("任务管理");
    else if(params.get("view")==="browser-routing")setPage("设置");
    else if(params.get("view")==="settings")setPage("设置");
    else if(params.get("view")==="plugins")setPage("插件中心");
    const read=()=>load<Day>(`/api/days/${date}`).then(d=>{if(!cancelled){setDay(d);setError("")}}).catch(e=>{if(!cancelled)setError(e.message)});
    read(); const timer=setInterval(read,15000);
    return ()=>{cancelled=true;clearInterval(timer)};
  },[date]);
  // 铸造稿深链重映射：?fact=D-... 的稿号不在当日 facts（它是独立稿的不透明键，不是素材卡）。
  // 按该稿的 slot_source.source_key 还原素材上下文（C- 开头是候选，否则是事实卡），
  // 并把稿位定位到这个铸造稿。只跑一次——重映射后 pickedFact 不再是 D- 键，天然终止。
  useEffect(()=>{
    if(!day || !pickedFact.startsWith("D-"))return;
    const row=day.drafts.find(d=>d.fact===pickedFact);
    if(!row?.slot_source?.source_key)return;
    const source=row.slot_source.source_key;
    setDraftSlot(row.fact);
    if(/^C-/.test(source)){setCandidate(source);setPickedFact("")}
    else{setCandidate("");setPickedFact(source)}
    // eslint-disable-next-line react-hooks/exhaustive-deps
  },[day,pickedFact]);
  function route(to:string) {setPage(to);setPickedFact("");setDraftSlot("")}
  // 跨日铸造稿的素材上下文：深链重映射后 source_key 可能不在当日 facts/candidates
  // （归档日的卡）。此时用稿行内嵌的冻结快照合成上下文——写稿/审核按稿号照常进行，
  // 来源素材的当日核据若不可解析会在 topics 接口照实报 404（候选源 pending），不编造。
  const mintedRow=day?.drafts.find(d=>d.fact===draftSlot);
  // 归档候选的合成上下文：铸造稿的来源是候选（C-）但该候选不在当日列表（跨日起稿）时，
  // 用稿行内嵌的冻结快照合成候选行——编辑器/稿位列表照常打开，如实标注归档来源。
  // 冻结快照是 Fact 形状，映射到候选的展示字段；归档候选的真实核据在 topics 接口按归档日解析。
  const mintedIsCandidate=Boolean(mintedRow?.slot_source && /^C-/.test(mintedRow.slot_source.source_key));
  const chosen=day?.candidates.find(c=>c.id===candidate)
    || (mintedIsCandidate && mintedRow?.slot_source?.source_key===candidate
      ? {id:candidate,title:mintedRow.source.title,status:"archived",pool:"归档来源",
         summary:mintedRow.source.title,evidence:mintedRow.source.evidence,links:[]} as Candidate
      : undefined);
  const fact=day?.facts.find(f=>f.id===pickedFact) || day?.facts.find(f=>f.id===chosen?.fact)
    || (!chosen && mintedRow && mintedRow.slot_source?.source_key===pickedFact ? mintedRow.source : undefined);
  // 合成上下文（不在当日 facts）的展示标签：如实标注来源业务日，不当成当日新卡。
  const factIsSynthetic=Boolean(fact && !day?.facts.some(f=>f.id===fact.id));
  // 编辑器的实际稿位键：选了铸造稿用铸造键，否则用素材键（第 1 篇）。
  // 后端把稿号当不透明键，铸造稿的写入/审核/媒体/交接全走原路径。
  const activeKey=(sourceKey:string)=>draftSlot||sourceKey;
  // 保存后合并日视图：后端 PUT 回执若不携带 slot 关联字段，沿用本行已有值，避免归组信息丢失。
  const mergeDraft=(saved:Draft)=>setDay(current=>{
    if(!current||current.date!==date)return current;
    const old=current.drafts.find(d=>d.fact===saved.fact&&d.channel===saved.channel);
    const merged:Draft={...saved,slot_source:saved.slot_source||old?.slot_source,slot_index:saved.slot_index||old?.slot_index};
    return {...current,drafts:[...current.drafts.filter(d=>!(d.fact===saved.fact&&d.channel===saved.channel)),merged]};
  });
  // 候选的当日核据源：writable/historical_fact/asset_links 只在 topics/:candidateID 接口。
  // 合成候选（归档来源）的核据解析用归档业务日——铸造时服务端已判定来源真实存在，
  // 按归档日的快照解析 topics 才能对上原件；当前日必然 404。
  const chosenIsSynthetic=Boolean(chosen && !day?.candidates.some(c=>c.id===chosen.id));
  const chosenSourceDay=chosenIsSynthetic&&mintedRow?.slot_source?.source_day?mintedRow.slot_source.source_day:date;
  const {source:chosenSource,problem:chosenSourceProblem}=useCandidateSource(chosenSourceDay, chosen?.id || "");
  // 事实卡（按 fact 开原稿）自身的素材：topics/:fact 同样返回 asset_links（如 P-20261129-01 的
  // 五份 TypeFree 媒体）。仅在未选候选、按事实卡浏览时取，避免与候选上下文重复请求。
  const factSourceId=(!chosen && fact)?fact.id:"";
  // 合成上下文（跨日铸造稿）的素材解析用归档业务日：topics 接口按来源日的归档快照解析，
  // 资产链接（官价原文/配图/视频）因此能对上原件，而不是在当前日必然 404。
  const factSourceDay=factIsSynthetic&&mintedRow?.slot_source?.source_day?mintedRow.slot_source.source_day:date;
  const {source:factSource,problem:factProblem}=useCandidateSource(factSourceDay, factSourceId);
  // 历史事实卡：候选引用的事实卡不在当日 facts（如 C-20261129-01/05 同引 P-20261121-14，
  // 而当日 facts 只有 11/29 新卡）——需明确标注其历史出处，不能当作当日新卡。
  const chosenFactId=chosen?.fact || "";
  const factIsHistorical=Boolean(chosen && chosenFactId && !day?.facts.some(f=>f.id===chosenFactId));
  // 渠道切换统一走这里：稿位回到默认（第 1 篇），防止在 x 渠道打开的铸造稿
  // 在切到 x_article 后仍按同一键寻址而串稿。深链 effect 的 setChannel 不包稿位，
  // 但深链解析顺序先渠道后稿位重映射，不受影响。
  const switchChannel=(c:Channel)=>{setChannel(c);setDraftSlot("")};
  const chooseFact=(id:string)=>{setCandidate("");setPickedFact(id);setTopicView(false);setDraftSlot("");setPage("选题与草稿")};
  // 按 业务日+候选ID 进入候选：保留候选身份与各自今日核据，事实卡上下文独立于「按事实卡开原稿」。
  const chooseCandidate=(id:string)=>{setCandidate(id);setPickedFact("");setTopicView(false);setDraftSlot("");setPage("选题与草稿")};
  // 业务日「尚未导入」判定，两种情形都走降级而非静默回退或展示占位零：
  // 1) day 接口 404 且未取到 day（旧行为）；
  // 2) day 返回 200 但只是 revision=0 的占位快照——后端在没有真实采集、仅有关系复核日或
  //    video_metrics（如 B 站原班回执）时生成 collection_owner="当日采集材料未入台" 的空骨架。
  //    此时 day 对象仍保留（经营页 video_metrics 的真实班次可读），但「今天」与依赖完整素材的
  //    页面不得把占位 counts 当作当日成果，也不显示 0 事实/0 候选。
  const notImported=(!day && /尚未导入/.test(error))
    || Boolean(day && day.revision===0 && day.collection_owner==="当日采集材料未入台");
  // 上一已入台业务日：dates 为降序/接口顺序，取不等于当前选定日的最近一个；不用固定日。
  // 取小于当前选定日的最近一个已入台业务日；未来快照不算「上个业务日」，也不用固定日。
  const previousDate=dates.filter(d=>d<date).sort().reverse()[0] || null;
  // 业务日下拉需包含当前选定日（今日未导入时不在已入台列表内），避免选框回跳。
  const dateOptions=dates.includes(date)?dates:(date?[date,...dates]:dates);
  const pages=(
      <PageFit resetKey={`${page}|${date}`}>
      {page!=="任务管理" && page!=="设置" && page!=="社媒总览" && <header><h1>{page}</h1>{page==="时间线"?<span className="dim">北京时间</span>:(day || date) && <span className="dim">{day?.date || date} · 北京时间</span>}</header>}
      {page==="社媒总览" && <SocialOverviewPage date={date}/>}
      {page!=="任务管理" && page!=="设置" && page!=="社媒总览" && error && !notImported && <p role="alert">{error}</p>}
      {notImported && page==="今天" && <DayNotImported date={date} previousDate={previousDate}/>}
      {notImported && page!=="今天" && page!=="新任务" && page!=="时间线" && page!=="任务管理" && page!=="经营" && page!=="设置" && page!=="社媒总览" && <p className="dim">{date} 的素材尚未导入运营工作台；本页依赖完整业务日数据，暂无可展示内容。</p>}
      {notImported && page==="经营" && <p className="dim">{date} 的采集素材尚未入台；下方仅列出真实平台班次与回执，无经营汇总数据。</p>}
      {notImported && page==="新任务" && <p className="dim">{date} 的素材尚未导入运营工作台；岗位派发回执仍按原接口可读，如下。</p>}
      {!error && !day && page!=="时间线" && page!=="任务管理" && page!=="设置" && page!=="社媒总览" && <p className="dim">{date?"正在读入…":"还没有业务日记录"}</p>}
      {day && !notImported && page==="今天" && <>
        <OpenWorkList/>
        {day.daily && <TodayProgress date={date} day={day}/>}
        <div className="metrics">
          <section><strong>{day.counts.x_complete_lists || day.counts.x_unique_observed ? day.counts.x_unique_observed:"—"}</strong>
            <span>X 窗内去重帖</span><small>{day.counts.x_complete_lists}/{day.counts.x_expected_lists} 列表达到边界{day.counts.x_count_complete?"":" · 当前已读"}</small></section>
          <section><strong>{day.counts.candidates}</strong><span>候选</span><small>{day.counts.pools_complete?"主池与社区工具池":"部分素材池缺失"}</small></section>
          <section><strong>{day.counts.facts}</strong><span>新事实卡</span><small>当日入池</small></section>
        </div>
        <section><h2>晨班时间线 <small>· {day.collection_owner}</small></h2>
          <ul className="timeline"><li><b>{time(day.planned)}</b> 计划启动</li>
            <li><b>{time(day.started || day.morning_job?.started)}</b> 实际启动 <Source date={date} id={day.start_evidence}/></li>
            {day.morning_job && <li>本地执行 · <Tag status={day.morning_job.state}/> · 尝试 {day.morning_job.attempt}</li>}
            {day.morning_job?.public_receipt && <li>W1 静态来源 · {day.morning_job.public_receipt.slice.captured}/{day.morning_job.public_receipt.slice.planned} 已存原件<br/>
              <small>尚未迁移：{day.morning_job.public_receipt.unmigrated.join("、")}</small></li>}
            {day.morning_job?.x_receipt && <li>X · AI 前沿 · {day.morning_job.x_receipt.list_complete?"本列已读到时间边界":"本列尚未读完"} · {day.morning_job.x_receipt.window_unique} 条窗内帖</li>}
            {day.inbox.map(r=><li key={r.id}>{r.title} · {r.status} <Source date={date} id={r.evidence}/></li>)}
          </ul>
        </section>
        <section><h2>来源与缺口</h2><p className="dim">{day.complete===true?"原入口判定本轮完整":day.complete===false?"本轮有未读完的来源":"本轮尚无汇总回执"} <Source date={date} id={day.receipt_evidence}/></p>
          <ul className="rows">{day.pools.map(p=><li key={p.id}><span>{p.id}</span><Tag status={p.status}/><span>{p.count===undefined?"—":`${p.count} 候选`}</span><Source date={date} id={p.evidence}/></li>)}
          {day.stages.map(s=><li key={s.id}><span>{name[s.id] || s.name || s.id}</span><Tag status={s.status}/>
            <span className="dim">{s.window_unique!=null?`${s.window_unique} 条窗内帖子`:s.reason}</span><Source date={date} id={s.evidence}/></li>)}</ul>
        </section>
      </>}
      {day && !notImported && page==="选题与草稿" && <div className="split">
        <section><h2>候选</h2><input type="search" aria-label="搜索候选" placeholder="搜索候选" value={query} onChange={e=>setQuery(e.target.value)}/>
          <ul className="pick">{day.candidates.filter(c=>`${c.id} ${c.title}`.toLowerCase().includes(query.toLowerCase())).map(c=><li key={c.id}>
            <button aria-pressed={c.id===candidate} onClick={()=>chooseCandidate(c.id)}>{c.title} <Tag status={c.status}/></button>
          </li>)}</ul>
          {/* 用历史素材新建稿：从归档日的真实卡起稿，不依赖当日列表里有这张卡。 */}
          <NewDraftFromSource date={date} onOpen={(key,ch,slotSource,slotIndex,source)=>{
            // 稿行合成进日视图（同后端左连接返回），避免等下次刷新才出现；
            // 素材上下文直接定位到这张卡——在当日列表里用真实行，归档卡靠稿行冻结快照兜底。
            // 原子 upsert：同一 fact+channel 已存在时复用本地行，绝不覆盖已写正文/版号或插第二行——
            // 幂等空槽被反复打开（reused）时，稿位列表必须只有一行，与后端一空槽对应。
            setDay(current=>{
              if(!current)return current;
              const row:Draft={fact:key,channel:ch,owner:"",title:"",body:"",revision:0,saved_at:"",
                source,slot_index:slotIndex,slot_source:slotSource};
              const exists=current.drafts.some(d=>d.fact===key&&d.channel===ch);
              return {...current,drafts:exists?current.drafts:[...current.drafts,row]};
            });
            setChannel(ch);
            if(/^C-/.test(slotSource.source_key)){chooseCandidate(slotSource.source_key)}else{chooseFact(slotSource.source_key)}
            setDraftSlot(key);
            // 顺序：setChannel 在 choose* 之前，choose* 重置稿位后再 setDraftSlot——
            // 任何一步都不能把刚选的稿位清掉。
          }}/>
        </section>
        <section>
          {chosen && <><h2>{chosen.title}</h2><p className="dim">{chosen.id} · {chosen.pool} · <Tag status={chosen.status}/></p>
            <div className="candidate-evidence"><small className="dim">候选今日核据（{chosen.id} · {date}）</small><p>{compact(chosen.summary)}</p>
            <p className="links">{chosen.links.map((l,i)=>l.url && urlOkay(l.url)?<a key={i} href={l.url} target="_blank" rel="noreferrer">{l.label} ↗</a>:<Source key={i} date={date} id={l.evidence}>{l.label}</Source>)}              <Source date={date} id={chosen.evidence}/></p>
            {/* 当日核据素材（官价原文/配图/视频等），Topaz C-01 三项在 source.asset_links。 */}
            {!!chosenSource?.asset_links?.length && <p className="links asset-links">
              {chosenSource.asset_links.map((a,i)=><AssetLinkView key={i} asset={a}/>)}
            </p>}
            </div>
            {chosenSourceProblem && <p role="alert">候选核据读取失败：{chosenSourceProblem}</p>}
            {/* 共用历史事实卡出处：链接指向 topics 接口里真实的来源业务日 evidence_url，
                不是拼当日 date 的 404。TypeFree 的五份素材在 historical_fact.asset_links。 */}
            {chosenSource?.historical_fact ? <div className="candidate-histfact">
              {/* 关联卡按所属业务日区分：与当前业务日同一天即「当日事实卡」（如 TypeFree 的 P-20261129-01
                  本就是 11/29 新卡），早于当前日才称「历史事实卡」。出处文案随之一致，不混用。 */}
              {(()=>{
                const hf=chosenSource.historical_fact;
                const sameDay=hf.day===date;
                const kindLabel=sameDay?"当日事实卡":"历史事实卡";
                return <>
              <p className="dim candidate-factref">共用{kindLabel} {hf.id}{sameDay?"":` · 出自 ${hf.day} 业务日`}，与共用该卡的其他候选分列。
                {hf.evidence_url
                  ? <a href={hf.evidence_url} target="_blank" rel="noreferrer">{sameDay?"查看事实卡出处 ↗":"查看历史出处 ↗"}</a>
                  : <span>出处原件未导入</span>}。
              </p>
                </>;
              })()}
              <details className="histfact-detail"><summary>{chosenSource.historical_fact.title}（{chosenSource.historical_fact.day}）</summary>
                <p>{compact(chosenSource.historical_fact.body)}</p>
                {!!chosenSource.historical_fact.links?.length && <p className="links">{chosenSource.historical_fact.links.map((l,i)=>l.url && urlOkay(l.url)?<a key={i} href={l.url} target="_blank" rel="noreferrer">{l.label} ↗</a>:null)}</p>}
                {!!chosenSource.historical_fact.asset_links?.length && <p className="links asset-links">
                  {chosenSource.historical_fact.asset_links.map((a,i)=><AssetLinkView key={i} asset={a}/>)}
                </p>}
              </details>
            </div> : chosen.fact ? <p className="dim candidate-factref">事实卡 {chosen.fact}{factIsHistorical?" · 历史事实卡（非当日新卡）":" · 当日新卡"}，与共用该卡的其他候选分列；历史出处读取中或不可得。</p> : null}</>}
          {chosen ? <>
            {/* 候选写作上下文：独立于事实卡。writable=true 时按 candidateID 寻址编辑器，
                Topaz C-01 与 Filmora C-05 各自独立保存，不串到共用历史卡。渠道 tabs 在 writable 时给出。 */}
            {chosenSource==null && !chosenSourceProblem ? (
              <p className="dim">正在读取候选核据与写入权限…</p>
            ) : chosenSource?.writable ? <>
              <div className="tabs">
              {editChannels.map(c=><button key={c} aria-pressed={channel===c} onClick={()=>switchChannel(c)}>{c==="x"?"X":channelName[c]}</button>)}
              </div>
              <DraftSlotList key={`slots:${date}:${chosen.id}:${channel}`} date={date} day={day} sourceKey={chosen.id} channel={channel} draftSlot={draftSlot}
                onPick={setDraftSlot} onMinted={row=>setDay(current=>current?{...current,drafts:[...current.drafts,row]}:current)}/>
              <DraftEditor key={`${date}:${activeKey(chosen.id)}:${channel}`} day={day} id={activeKey(chosen.id)} title={chosen.title} channel={channel} onSaved={mergeDraft}/>
            </> : (
              <div className="candidate-write-pending" role="note">
                <p><strong>{chosen.id}</strong> 暂不能在此保存本篇。</p>
                <p className="dim">该候选当前不可写入（核据源标记 writable=false）。可先核对上方今日核据与历史出处，待写入开通后再起稿。</p>
              </div>
            )}
          </> : fact ? <><h2>{fact.title}</h2><p className="dim">{fact.id} · <Source date={date} id={fact.evidence}>事实卡出处</Source></p>
            {factIsSynthetic&&<p className="dim">来源卡出自 {mintedRow?.slot_source?.source_day} 业务日归档（不在当日新卡列表）；此处按该稿入稿时冻结的素材快照起稿，素材原件解析失败时如实提示。</p>}
            <RelatedDrafts day={day} fact={fact} onOpenCandidate={chooseCandidate} onOpenDraft={(candidateId,draftChannel)=>{chooseCandidate(candidateId);setChannel(draftChannel)}}/>
            {/* 事实卡自身的素材（topics/:fact 的 asset_links），与候选上下文复用同一 AssetLinkView：
                视频页内播、图片页内放大、官价原文/取证新页原文。收件箱『首见/证据更新』?fact= 深链同走此分支。 */}
            {!!factSource?.asset_links?.length && <p className="links asset-links fact-asset-links">
              {factSource.asset_links.map((a,i)=><AssetLinkView key={i} asset={a}/>)}
            </p>}
            <div className="tabs"><button aria-pressed={topicView} onClick={()=>setTopicView(true)}>选题与反馈</button>
              {editChannels.map(c=><button key={c} aria-pressed={!topicView&&channel===c} onClick={()=>{switchChannel(c);setTopicView(false)}}>{c==="x"?"X":channelName[c]}</button>)}</div>
            {topicView ? <Topic key={`${date}:${fact.id}`} date={date} fact={fact.id}/> :
              <>
              <DraftSlotList key={`slots:${date}:${fact.id}:${channel}`} date={date} day={day} sourceKey={fact.id} channel={channel} draftSlot={draftSlot}
                onPick={setDraftSlot} onMinted={row=>setDay(current=>current?{...current,drafts:[...current.drafts,row]}:current)}/>
              <DraftEditor key={`${date}:${activeKey(fact.id)}:${channel}`} day={day} id={activeKey(fact.id)} title={fact.title} channel={channel} onSaved={mergeDraft}/>
              </>
            }
          </> : <><h2>事实卡</h2><ul className="pick">{day.facts.map(f=><li key={f.id}><button onClick={()=>chooseFact(f.id)}>{f.title}</button></li>)}</ul></>}
        </section>
      </div>}
      {page==="新任务" && (day?.daily || notImported) && <>
        {/* 交付版本只收 revision>0（CTO 契约）：零版本空槽不进队列/排期，防止占位稿被当可发布稿。 */}
        <ShortQueuePanel key={`sq:${date}`} date={date}
          drafts={(day?.drafts || []).filter(d=>d.channel==="x"&&d.revision>0).map(d=>({fact:d.fact,title:d.title,revision:d.revision}))}/>
        <RoleWork key={date} date={date} facts={day?.facts || []} drafts={day?.drafts || []}/>
      </>}
      {day && !notImported && page==="排期" && <>
        {/* 排期模拟后端只接受 web/x/x_article 三渠道，串帖稿不下拉（串帖不经模拟）。 */}
        {day.daily ? <p className="dim">{day.schedule.status==="archived"?"旧库当前不可读，以下为已保存快照。":"直接读旧排期；不复制到本地执行队列。"}</p>
          : <Calendar date={date} drafts={day.drafts.filter(d=>d.channel!=="x_thread"&&d.revision>0)}/>}
        <LedgerTable who="旧系统 X 长文排期（只读）" data={day.schedule}/></>}
      {page==="时间线" && <TimelineFeed/>}
      {page==="任务管理" && <TaskAdmin selectedDay={(explicitDateRef.current || userPickedRef.current) && date ? date : null}/>}
      {page==="设置" && <BrowserRouting/>}
      {day && page==="经营" && <><VideoWorkRegistry date={date} metrics={day.video_metrics}/><VideoStats data={day.video_metrics}/><Insights date={date} data={day.insights} followups={day.followups}/></>}
      {day && !notImported && page==="台账" && <><LedgerTable who="X 长文排期" data={day.schedule}/><LedgerTable who="X 关注互动" data={day.interaction}/></>}
          </PageFit>
  );
  if(Frame) return <Frame page={page} date={date} dates={dateOptions} day={day} error={error} notImported={notImported}
    writing={{source:chosen||fact,candidate:!!chosen,detail:chosen?chosenSource:factSource,problem:chosen?chosenSourceProblem:factProblem,
      sourceDay:chosen?chosenSourceDay:factSourceDay,channel,slot:draftSlot,topic:topicView,saved:mergeDraft,
      addSlot:row=>setDay(curr=>!curr||curr.drafts.some(d=>d.channel===row.channel&&d.fact===row.fact)?curr:{...curr,drafts:[...curr.drafts,row]}),
      open:(id,ch,slot="")=>{
        if(/^C-/.test(id))chooseCandidate(id);else chooseFact(id);setChannel(ch);setDraftSlot(slot);
        const u=new URL(location.href);u.search=new URLSearchParams({date,view:"write",channel:ch,[!slot&&/^C-/.test(id)?"candidate":"fact"]:slot||id}).toString();history.replaceState(null,"",u);
      }}}
    chooseDate={value=>{userPickedRef.current=true;setDate(value)}} navigate={to=>{
      const q=new URLSearchParams(location.search),d=q.get("date");
      explicitDateRef.current=!!d;userPickedRef.current=false;
      const nextDay=d||new Date().toLocaleDateString("en-CA",{timeZone:"Asia/Shanghai"});
      if(nextDay!==date){setDay(undefined);setDate(nextDay)}
      route(to);setCandidate(q.get("candidate")||"");setPickedFact(q.get("fact")||"");
      const ch=q.get("channel") as Channel;
      setChannel(editChannels.includes(ch)?ch:"x");setTopicView(q.get("view")==="topic");
    }}>{pages}</Frame>;
  return <div className="shell">
    <aside>
      <div className="brand"><span className="brandmark"><BrandIcon size={38}/></span><span className="brandtext"><strong>羊毛团</strong><span>运营工作台</span></span></div>
      <nav>{[
        ["社媒总览","bars"],
        ["今天","check"],
        ["选题与草稿","pen"],
        ...((day?.daily || notImported)?[["新任务","check"] as const]:[]),
        ["排期","calendar"],
        ["时间线","tree"],
        ["经营","layers"],
        ["台账","doc"],
        ["任务管理","users"],
        ["设置","gear"],
      ].map(([p,ic])=><button key={p} aria-current={page===p?"page":undefined} onClick={()=>route(p)}><Ico name={ic} size={18}/>{p}</button>)}</nav>
      <div className="platform-nav" aria-label="平台">
        <div className="platform-nav-title">平台</div>
        {[["x","X"],["bilibili","B站"],["youtube","YouTube"],["wechat","视频号"],["douyin","抖音"],["xiaohongshu","小红书"],["wechat_official","微信公众号"]].map(([pid,label])=>{
          const pm=PLATFORM_ICON_KEY[pid]||{icon:"doc",color:"#555"};
          return <button key={pid} type="button" onClick={()=>{
            // 平台导航归入「社媒总览」并锚定到对应平台卡片。
            window.location.hash=`platform-${pid}`;
            if(page!=="社媒总览")route("社媒总览");
            else{
              // 已在总览页时手动补发 hashchange（同值不自动触发），打开该平台详情；
              // 整页禁用滚动，不能再用 scrollIntoView 定位。
              window.dispatchEvent(new HashChangeEvent("hashchange"));
            }
          }}><span className="ptile" style={{color:pm.color}}><Ico name={pm.icon} size={15}/></span>{label}</button>
        })}
      </div>
      <label className="business">业务日<select value={date} onChange={e=>{userPickedRef.current=true;setDate(e.target.value)}}>{dateOptions.map(d=><option key={d}>{d}</option>)}</select></label>
    </aside>
    <main>
      {pages}
    </main>
  </div>;
}
function TimelineFeed() {
  const [days,setDays]=useState<React.ComponentProps<typeof Timeline>["days"]>();
  const [error,setError]=useState("");
  useEffect(()=>{
    let active=true;
    load<React.ComponentProps<typeof Timeline>["days"]>("/api/timeline")
      .then(out=>{if(active)setDays(out)}).catch(e=>{if(active)setError(e.message)});
    return ()=>{active=false};
  },[]);
  if(error)return <p role="alert">{error}</p>;
  return days?<Timeline days={days}/>:<p className="dim">正在读入时间线…</p>;
}
