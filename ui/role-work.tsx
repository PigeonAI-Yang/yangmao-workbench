import React,{useEffect,useRef,useState} from "react";
import {jsonRequest} from "./operations";
import {RelationshipFollow,readNightReview,type FollowSchedule} from "./relationship-follow";

const kinds:Record<string,string>={
  material:"采集材料",short:"X 短帖",article:"X 长文",thread:"X 串帖",image:"配图",publish:"发稿交接",interaction:"互动记录与建议",
};
const states:Record<string,string>={assigned:"待领取",claimed:"处理中",delivered:"待签收",received:"已签收"};
const events:Record<string,string>={assign:"派发",claim:"领取",deliver:"交付",receive:"签收"};
const intents:Record<string,string>={follow_candidate:"关注候选",unfollow_review:"取关复核",nightly_audit:"夜审复核"};
const observations:Record<string,string>={observation_unknown:"回关未知",followback_confirmed:"已确认回关",no_followback_observed:"有明确未回关证据",
  no_action:"人工决定不操作",followed_manually:"已关注",unfollowed_manually:"已人工取关",action_unknown:"动作待对账"};
type Relationship={account:string;target:string;url:string;intent:string;source:string;rationale:string;followback:string;
  account_held?:boolean;
  execution_lane?:{enabled:boolean;local_spacing_until?:string|null};
  follow_schedule?:FollowSchedule|null;
  browser_observation?:{uid:string;source:string;viewer_relationship:string;followback:string;observed_at:string};
  unfollow_approval?:{actor:string;uid:string;approved_at:string};
  manual_action?:{status:string;uid:string;prepared_at:string;confirmed_at?:string;last_readback?:{viewer_relationship?:string}};
  observations:{task:number;actor:string;outcome:string;at:string;evidence:string}[]};
export type Task={
  id:number;kind:string;title:string;brief:string;fact:string|null;dispatcher:string;assignee:string;recipient:string;
  state:string;result:string|null;artifact:string|null;events:{action:string;actor:string;at:string}[];
  relationship?:Relationship;
  related_draft?:{fact:string;channel:string;revision:number;source_task?:number;sequence?:number};
  packages:{sequence:number;fact:string;channel:string;revision:number;result:string;artifact:string|null;
    received_by:string|null;received_at:string|null;current:boolean;review:string|null;media_ids:string[]}[];
};
type RelationshipRound={kind:string;state:string;due:string;checked_at:string;reason?:string;assigned:{task:number}[];skipped:{target:string}[]};
type Data={tasks:Task[];relationship_rounds?:RelationshipRound[]};
/* 一卡多稿：铸造稿 fact 是 D- 不透明键，slot_source 指向原始素材卡（跨日 source_day 与稿所在日不同）。
 * 派单/交付绑定只按稿号+渠道，绝不拿原素材键冒充稿号。 */
type Draft={fact:string;channel:string;revision:number;title:string;slot_index?:number;slot_source?:{source_day:string;source_key:string}};

type ArticleRepairEvent={step:string;kind:string;at:string;evidence?:unknown};
type ArticleRepairView=null|{
  scope:string;task:number;day:string;account:string;original_url:string;draft_id:string;
  revision:number;fingerprint:string;stage:string;pending:string|null;
  replacements:{position:number;after:number;old_id:string;new_id:string}[];
  applied:number;events:ArticleRepairEvent[];
};
type RepairReplacementDraft={position:string;old_id:string};

const repairStage:Record<string,string>={
  granted:"已放行，待撤下",
  editing:"已撤回，正在逐处换图",
  previewed:"预览已核，待重新发布",
  verified:"已重新发布并回查一致",
};
const repairPending=(pending:string|null)=>{
  if(!pending)return "";
  if(pending==="withdraw")return "撤下结果待核";
  if(pending==="republish")return "重新发布结果待核";
  if(pending.startsWith("replace_"))return `第 ${pending.slice(8)} 图位替换结果待核`;
  return `${pending} 结果待核`;
};
const shortSha=(value?:string)=>value?`${value.slice(0,10)}…`:"未记录";

/* ---------- X 长文 · article_workbench（契约 ARTICLE-WORKBENCH.md，后端候选 3BFEFFFA） ----------
 * 长文办理挂在原发布单的 /browser 读口下，不另建入口。
 * 关键约束：carrier=browser_adapter_required 表示日常浏览器尚未接入长文执行/回读能力——
 * 此时只显示原草稿绑定与历史进度，绝不给出可点的装版、放行或提交按钮（空动作）。
 * 能力确认前本组件保持只读；adapter 接入后再按 run/phase 给出对应步骤。 */
type ArticleWorkbenchRun={
  operation:string;editor?:string;started_at:string;intent_at?:string|null;
  layout?:{observed_at?:string;matched_blocks?:number;cover_id?:string|null;inline?:{id:string;after:number}[]}|null;
  preview?:{observed_at?:string}|null;
  reopened?:{observed_at?:string}|null;
  public?:{state?:string;url?:string;published_at?:string;public_media?:{status?:string}}|null;
  release_at?:string|null;public_url?:string|null;
};
/* 本机排期（x_dispatch 发布账，article 载体）：放行时间、计划时间与实际发布时间分别显示。
 * ready_for_browser 只表示时钟到点、等待浏览器消费——此时还没有提交意图，更不等于实发。
 * outcome 是后端结案 JSON（发布成功/错过窗口/账号停点等），原样如实展示。 */
type ArticleSchedule={
  state:string;due_at?:string;target_at?:string;granted_at?:string;
  deadline_at?:string|null;catchup_until?:string|null;catchup_approved_at?:string|null;
  effective_deadline_at?:string;intent_at?:string|null;public_url?:string|null;
  outcome?:{reason?:string;[k:string]:unknown}|null;wait_reason?:string|null;
};
type ArticleWorkbench={
  contract?:string;
  carrier:"browser_adapter_required"|"managed_firefox"|string;
  actor:string;account:string;
  editor:string|null;
  current_revision:number|null;
  current_fingerprint:string|null;
  approval_current?:boolean;
  phase:string;
  account_stop?:{reason?:string;observed_at?:string;evidence?:string}|null;
  historical_draft?:{draft_id:string;revision:number;attempted_at?:string|null;release_at?:string|null;public_link_recorded:boolean}|null;
  run:ArticleWorkbenchRun|null;
  schedule?:ArticleSchedule|null;
  clock_running?:boolean;
  /* transport（候选契约）：Chrome 长文能力的通道状态。online 是近 90 秒确有已配对
   * Chrome 从长文能力口报到（不等于班次开着）；channel_enabled 是任务开关，
   * 两者分列显示，不可合并成「已接通」。runs 是本次办理的执行回执。 */
  transport?:{
    capability?:string;online?:boolean;engine?:string;version?:string|null;
    last_seen_at?:string|null;channel_enabled?:boolean;
    public_readback_request_supported?:boolean;
    public_readback_request?:{url:string;requested_at:string}|null;
    runs?:{action:string;offered_at:string;finished_at?:string|null;result?:string|null;reason?:string|null}[];
  }|null;
  /* legacy_resume（旧草稿续核账本）：原单历史装版待对账时，服务端在原编辑器
   * 只读核回标题/正文块/封面状态与正文图位。expired 或 result_unknown 表示
   * 上一次续核没办成，可由原办理人重新登记；cover_only_available 表示正文逐块
   * 核齐且唯一缺本版审定封面，可沿原 prepare_layout 只补封面。 */
  legacy_resume?:{
    state?:string;operation?:string;expires_at?:string;bound_editor?:string|null;
    recovery?:{observed_at?:string;stop_id?:number}|null;
    readback?:{status?:string;title_matches?:boolean;body_matches?:boolean;
      cover_status?:string;cover_only_available?:boolean}|null;
    transport_result?:{status?:string}|null;
  }|null;
  /* creation（候选契约）：建稿账本。planned=已授权观察列表（尚未建稿意图），
   * awaiting_reconciliation=已留意图但结果未核（只能对账），bound=已绑定原草稿。
   * 为空表示从未计划建稿；legacy_reconciliation_required 在 phase 体现。 */
  creation?:{
    state?:"planned"|"awaiting_reconciliation"|"bound";
    carrier?:string;operation?:string;intent_at?:string;revision?:number;draft_id?:string;
  }|null;
};
const wbPhase:Record<string,string>={
  awaiting_original_draft:"待绑定原草稿",
  draft_creation_pending:"建稿结果待核",
  draft_creation_planned:"已授权观察列表，待执行端建稿",
  awaiting_review:"待审定稿版",
  legacy_reconciliation_required:"旧装版记录待对账",
  ready_for_layout:"可领取装版",
  awaiting_layout_readback:"待装版回读",
  awaiting_private_preview:"待私有预览核对",
  awaiting_reopen:"待退出预览重新打开核对",
  ready_for_release:"预览与重开已对版，可放行",
  released:"已放行",
  awaiting_public_readback:"已登记人工提交意图，待公开原帖回读",
  superseded:"审定稿已改版，本次办理作废需重新核",
  published:"已发有原帖",
  scheduled:"已本机排期，等待时钟到点",
  ready_for_browser:"时钟已到点，等待浏览器消费（尚无提交意图，未实发）",
  schedule_blocked:"排期被阻断",
  missed:"已过最终时限未执行，记为错过（重启不补发）",
  legacy_readback_in_progress:"旧草稿只读续核办理中",
  legacy_editor_bound_needs_review:"旧草稿已核回，待补装版核对",
};
const wbSchedState:Record<string,string>={
  queued:"已排期在队",
  ready_for_browser:"到点，待浏览器消费",
  intent:"已登记提交意图",
  missed:"已错过最终时限",
  published:"已发布",
  blocked:"阻断",
};
const wbWait:Record<string,string>={
  channel_disabled:"长文发布开关 x_article_local_dispatch 未开启",
  account_stop:"账号有访问停点",
  browser_adapter_required:"浏览器执行端尚未接入，到点后无人消费",
  window_elapsed_before_submit:"最终时限已过且未取得执行包，将记为错过",
  article_unresolved:"同账号有未决长文，先对账",
  article_last_hour:"同账号上一小时内已提交过长文，先对账",
};
const wbStop:Record<string,string>={login_required:"需要登录",challenge:"平台核查",access_denied:"访问被拒",rate_limit:"平台限流"};
function ArticleWorkbench({endpoint,actor}:{endpoint:string;actor:string}){
  const [wb,setWb]=useState<ArticleWorkbench|null|undefined>(undefined);
  const [busy,setBusy]=useState(false);
  const [problem,setProblem]=useState("");
  const [due,setDue]=useState("");
  const [catchupOn,setCatchupOn]=useState(false);
  const [catchupAt,setCatchupAt]=useState("");
  const [readbackUrl,setReadbackUrl]=useState("");
  useEffect(()=>{
    setReadbackUrl("");
    let current=true;
    jsonRequest<{article_workbench?:ArticleWorkbench|null}>(endpoint)
      .then(v=>{if(current)setWb(v.article_workbench??null)})
      .catch(()=>{if(current)setWb(null)});
    return ()=>{current=false};
  },[endpoint]);
  if(!wb)return null;
  const adapterPending=wb.carrier==="browser_adapter_required";
  const run=wb.run;
  const bj=(v?:string|null)=>v?new Date(v).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",month:"2-digit",day:"2-digit",hour:"2-digit",minute:"2-digit",hour12:false}):"—";
  const schedule=wb.schedule||null;
  /* transport/creation 通道条件（CTO 契约）：
   * 建稿确认只在全部满足时出现——当前已审定（approval_current 真值）、车道开（channel_enabled）、
   * Chrome 已报到（transport.online 真）、无账号停点、无既有建稿意图（creation 非空即有计划/意图/绑定，
   * 绑定本身也说明建稿环节已过）、草稿未绑定、无待核装版（run 为空）、无排期。
   * 已计划（state=planned）同样收起按钮，显示服务端返回的原状态。 */
  const transport=wb.transport||null;
  const chromeOnline=Boolean(transport?.online);
  const channelEnabled=Boolean(transport?.channel_enabled);
  const readbackRequest=transport?.public_readback_request;
  const readbackRun=transport?.runs?.find(r=>r.action==="observe_public");
  const canRequestReadback=Boolean(transport?.public_readback_request_supported && !wb.account_stop
    && run?.intent_at && !run.public && !run.public_url && !readbackRequest && !readbackRun);
  const creationState=wb.creation?.state||null;
  const noCreateIntent=!wb.creation;
  const canPlanCreate=Boolean(
    transport && wb.approval_current===true && channelEnabled && chromeOnline
    && !wb.account_stop && noCreateIntent && !wb.editor && !run && !schedule
    && wb.current_revision!=null && wb.current_fingerprint
  );
  /* 装版入口：绑定原稿且状态 ready_for_layout 时显示（准备装版是一次授权动作，
   * 由人在原单办理；之后的装版回读/预览/重开由浏览器上报，本页只显示原状态）。 */
  const canPrepareLayout=Boolean(
    transport && wb.approval_current===true && channelEnabled && chromeOnline
    && !wb.account_stop && wb.editor && wb.phase==="ready_for_layout"
    && wb.current_revision!=null && wb.current_fingerprint
  );
  /* 旧草稿续核（契约 ARTICLE-TRANSPORT.md / HANDOFF）：
   * 历史装版待对账时,原办理人先登记一次只读续核,Chrome 在同草稿编辑器只读核回。
   * expired/result_unknown/revision_changed 是上一次续核没办成或已过期,允许重登记；
   * 重登记与首次登记同参数幂等——服务端在已有未过期办理时只读回原记录。 */
  const legacyResume=wb.legacy_resume||null;
  const legacyState=legacyResume?.state||"";
  const legacyRebookable=["not_requested","expired","result_unknown","revision_changed",""].includes(legacyState);
  const coverOnlyReady=legacyState==="bound_needs_review"&&legacyResume?.readback?.cover_only_available===true;
  const canPlanLegacyReadback=Boolean(
    transport && wb.approval_current===true && chromeOnline && !wb.account_stop
    && (wb.phase==="legacy_reconciliation_required"||wb.phase==="legacy_readback_in_progress")
    && legacyRebookable && wb.current_revision!=null && wb.current_fingerprint
  );
  /* 补封面装版:续核已证明正文逐块核齐、唯一缺本版审定封面时,同一份 prepare_layout
   * 请求走 legacy_cover_only——只补封面,不进正文输入；服务端仍完整复核版本与指纹。 */
  const canPrepareCoverOnly=Boolean(
    transport && wb.approval_current===true && channelEnabled && chromeOnline && !wb.account_stop
    && wb.phase==="legacy_editor_bound_needs_review" && coverOnlyReady
    && wb.current_revision!=null && wb.current_fingerprint
  );
  /* 只读续核（预览/重开相位）：链条停在 awaiting_private_preview / awaiting_reopen 时,
   * 原办理人可在原单授权一次只读核对。登记只是台账授权——不做在线请求、不改正文、
   * 不上传、不提交；已配对 Chrome 在十分钟窗口内只读核回一次,授权随该次尝试
   * 结算自动消耗,无论成败都不自动重复。服务端完整复核稿版指纹、相位位置与在办冲突。 */
  const canPlanReadonlyRecheck=Boolean(
    transport && wb.approval_current===true && wb.current_revision!=null && wb.current_fingerprint
    && (wb.phase==="awaiting_private_preview"||wb.phase==="awaiting_reopen")
  );
  async function planReadonlyRecheck(){
    const phase=wb.phase==="awaiting_private_preview"?"private_preview":"reopen_draft";
    const label=phase==="private_preview"?"私有预览":"重开草稿";
    if(!window.confirm(`确认为第 ${wb.current_revision} 版授权一次「${label}」只读续核？\nChrome 执行端只读核回标题、正文块、封面与正文图位；不改正文、不上传、不提交。授权十分钟内有效，随该次尝试结算自动消耗。`))return;
    await postStep({step:"plan_readonly_recheck",revision:wb.current_revision,fingerprint:wb.current_fingerprint,phase});
  }
  async function planLegacyReadback(){
    if(!window.confirm(`确认为第 ${wb.current_revision} 版登记旧草稿只读续核？\nChrome 执行端只读核回标题、正文块、封面与正文图位；不改正文、不上传、不提交。续核窗口约三分钟。`))return;
    await postStep({step:"plan_legacy_readback",revision:wb.current_revision,fingerprint:wb.current_fingerprint});
  }
  async function postStep(step:Record<string,unknown>){
    setProblem("");
    setBusy(true);
    try{
      const reply=await jsonRequest<{article_workbench:ArticleWorkbench}>(endpoint+"/draft","POST",{
        action:"article_workbench",actor:actor.trim(),
        command:step,
      });
      setWb(reply.article_workbench);
    }catch(e){setProblem((e as Error).message)}
    finally{setBusy(false)}
  }
  async function confirmCreate(){
    if(!window.confirm(`确认在 Articles 中为第 ${wb.current_revision} 版长文建稿？\n建稿仅授权观察列表，Chrome 执行端按原包在原标签办理；服务端仍完整复核版本与指纹。`))return;
    await postStep({step:"plan_create",revision:wb.current_revision,fingerprint:wb.current_fingerprint,confirmed:true});
  }
  async function prepareLayout(){
    if(!window.confirm(`确认为第 ${wb.current_revision} 版领取装版？\n装版由本机 Chrome 执行端在同一草稿标签办理，服务端签发冻结材料；同一请求不会发第二份写入包。`))return;
    await postStep({step:"prepare_layout",revision:wb.current_revision,fingerprint:wb.current_fingerprint});
  }
  // 排期放行表单仅在同一办理的预览与重开都已对版、尚无排期/意图/原帖时才有意义；
  // 否则就是可点空动作。提交后端仍完整复核（版本、指纹、时窗、防重）。
  const canScheduleForm=!adapterPending&&!schedule&&!run?.intent_at&&!run?.public_url
    &&!!run?.layout&&!!run?.preview&&!!run?.reopened
    &&wb.phase==="ready_for_release"&&!wb.account_stop;
  const iso=(local:string)=>local?`${local}:00+08:00`:"";
  async function submitSchedule(){
    setProblem("");
    if(!due){setProblem("请先选择到期时刻");return}
    const dueAt=new Date(iso(due));
    if(Number.isNaN(dueAt.getTime())){setProblem("到期时刻格式不正确");return}
    const deadline=new Date(dueAt.getTime()+30*60*1000);
    let catchupIso:string|undefined;
    if(catchupOn){
      if(!catchupAt){setProblem("勾选补发须给出晚于常规截止的同日时刻");return}
      catchupIso=iso(catchupAt);
    }
    if(!window.confirm(
      `确认排期放行本版长文？\n到期 ${bj(dueAt.toISOString())} · 常规截止 ${bj(deadline.toISOString())}${catchupIso?`\n补发最晚 ${bj(new Date(catchupIso).toISOString())}`:""}\n排期属于本机，不代表平台已接受预约。`))return;
    setBusy(true);
    try{
      const reply=await jsonRequest<{article_workbench:ArticleWorkbench}>(endpoint+"/draft","POST",{
        action:"article_workbench",actor:actor.trim(),
        command:{step:"schedule",operation:run!.operation,confirmed:true,
          window:{due_at:iso(due),
            ...(catchupIso?{catchup_until:catchupIso,catchup_confirmed:true}:{})}},
      });
      setWb(reply.article_workbench);
    }catch(e){setProblem((e as Error).message)}
    finally{setBusy(false)}
  }
  return <section aria-label="X 长文办理" className="article-workbench">
    <h3>X 长文办理</h3>
    {transport&&<div className="wb-transport">
      {/* 通道状态分列：online 是近 90 秒确有已配对 Chrome 从长文能力口报到，
          channel_enabled 是长文班次开关，两者独立——报到过不代表开关开着，
          开关开着也不代表现在有浏览器在线。 */}
      <p className="wb-transport__row">
        <span>Chrome 长文通道：</span>
        {chromeOnline
          ?<strong className="wb-ok">已报到{transport.last_seen_at?`（${bj(transport.last_seen_at)}）`:""}</strong>
          :<strong className="wb-off">未在线{transport.last_seen_at?`（上次 ${bj(transport.last_seen_at)}）`:"（尚未有已配对 Chrome 报到）"}</strong>}
        {transport.version?` · 能力 ${transport.capability||"article-transport"} ${transport.version}`:""}
      </p>
      <p className="wb-transport__row">
        <span>长文班次开关：</span>
        {channelEnabled?<strong className="wb-ok">已开启</strong>:<strong className="wb-off">未开启</strong>}
        <span className="dim"> · 开关与浏览器在线分列，互不代表</span>
      </p>
      {!!transport.runs?.length&&<ul className="wb-steps">
        {transport.runs.map((r,i)=><li key={i}>
          {r.action} · 派发 {bj(r.offered_at)}{r.finished_at?` · 完成 ${bj(r.finished_at)}`:" · 未完成"}
          {r.result?` · ${r.result}`:""}{r.reason?` · ${r.reason}`:""}
        </li>)}
      </ul>}
    </div>}
    {creationState==="planned"&&<p className="dim">已授权观察 Articles 列表（尚未产生建稿意图），Chrome 执行端按原包办理；服务端返回的原状态照实显示。</p>}
    {creationState==="awaiting_reconciliation"&&<p role="alert">已有建稿意图但结果未核——只能对账，不能再次新建或下发写包。</p>}
    {creationState==="bound"&&wb.creation?.draft_id&&<p className="dim">原草稿已绑定：{wb.creation.draft_id}。</p>}
    {canPlanCreate&&<div className="tabs">
      <button type="button" disabled={busy||!actor.trim()} onClick={()=>void confirmCreate()}>建稿确认（授权观察 Articles 列表）</button>
    </div>}
    {canPrepareLayout&&<div className="tabs">
      <button type="button" disabled={busy||!actor.trim()} onClick={()=>void prepareLayout()}>准备装版（领取本版装版办理）</button>
    </div>}
    {legacyResume&&legacyResume.state!=="not_requested"&&<div className="previous-review">
      <h3>旧草稿续核</h3>
      <ul className="wb-steps">
        {legacyResume.recovery&&<li>编辑器恢复观察：{bj(legacyResume.recovery.observed_at)}（停点 #{legacyResume.recovery.stop_id} 已按原账归档）</li>}
        <li>续核状态：{
          legacyState==="queued"?"已登记，等待 Chrome 领取（只读，不改正文）":
          legacyState==="reading"?"Chrome 正在只读核对":
          legacyState==="bound_needs_review"?"已核回，待补装版核对":
          legacyState==="layout_verified"?"正文与媒体全部核齐":
          legacyState==="expired"?"上一次登记已过续核窗口，未办成":
          legacyState==="result_unknown"?"续核结果未知，保留原登记不重派":
          legacyState==="revision_changed"?"审定稿已改版，原续核作废":
          legacyState||"未登记"}</li>
        {legacyResume.expires_at&&["queued","reading"].includes(legacyState)&&<li>续核窗口截止：{bj(legacyResume.expires_at)}</li>}
        {legacyResume.readback&&<>
          <li>标题核对：{legacyResume.readback.title_matches===true?"一致":legacyResume.readback.title_matches===false?"不符":"未核"}</li>
          <li>正文逐块核对：{legacyResume.readback.body_matches===true?"一致":legacyResume.readback.body_matches===false?"不符":"未核"}</li>
          <li>封面状态：{
            legacyResume.readback.cover_status==="matched"?"已核":
            legacyResume.readback.cover_status==="missing"?"明确缺失":
            legacyResume.readback.cover_status==="unexpected"?"出现未经审定的封面":
            legacyResume.readback.cover_status==="visible_identity_unconfirmed"?"有图但身份未核":
            legacyResume.readback.cover_status||"未确认"}</li>
          {legacyResume.readback.cover_only_available===true&&<li>正文逐块核齐且唯一缺本版审定封面——可沿原装版办理只补封面。</li>}
        </>}
        {legacyResume.transport_result&&<li>传输回执：{legacyResume.transport_result.status||"已回执"}</li>}
      </ul>
    </div>}
    {canPlanLegacyReadback&&<div className="tabs">
      <button type="button" disabled={busy||!actor.trim()} onClick={()=>void planLegacyReadback()}>登记旧草稿只读续核</button>
    </div>}
    {canPlanReadonlyRecheck&&<div className="tabs">
      <button type="button" disabled={busy||!actor.trim()} onClick={()=>void planReadonlyRecheck()}>授权只读续核（{wb.phase==="awaiting_private_preview"?"私有预览":"重开草稿"}）</button>
    </div>}
    {canPrepareCoverOnly&&<div className="tabs">
      <button type="button" disabled={busy||!actor.trim()} onClick={()=>void prepareLayout()}>补装封面（仅补本版审定封面，不进正文）</button>
    </div>}
    <p className="dim">
      {wbPhase[wb.phase]||wb.phase}
      {wb.current_revision?` · 第 ${wb.current_revision} 版`:""}
      {wb.approval_current===false&&wb.phase!=="superseded"?" · 审定稿与本次装版不一致":""}
      {wb.editor?<> · 草稿已绑定 {!wb.account_stop&&<a href={wb.editor} target="_blank" rel="noreferrer">编辑器 ↗</a>}</>
        :wb.historical_draft?" · 原草稿待对账":" · 草稿未绑定"}
      {wb.clock_running===false?" · 本机发布时钟未运行":""}
    </p>
    {wb.account_stop&&<p role="alert">
      账号访问停点：{wbStop[wb.account_stop.reason||""]||wb.account_stop.reason}
      {wb.account_stop.observed_at?`（${bj(wb.account_stop.observed_at)} 观察）`:""} · 停点解除前不办理。
    </p>}
    {wb.historical_draft&&<p className="dim">
      旧台账记录：草稿 {wb.historical_draft.draft_id} · 第 {wb.historical_draft.revision} 版
      {wb.historical_draft.attempted_at?` · 曾尝试装版 ${bj(wb.historical_draft.attempted_at)}`:""}
      {wb.historical_draft.release_at?` · 留有放行记录 ${bj(wb.historical_draft.release_at)}`:" · 旧装版账未登记放行"}
      {wb.historical_draft.public_link_recorded?" · 留有历史原帖记录":" · 旧装版账未登记原帖"}。
    </p>}
    {schedule&&<div className="previous-review">
      <h3>本机排期 <small>· {wbSchedState[schedule.state]||schedule.state}</small></h3>
      <ul className="wb-steps">
        <li>放行登记：{bj(schedule.granted_at)}</li>
        <li>计划到期：{bj(schedule.due_at||schedule.target_at)}</li>
        <li>常规截止：{schedule.deadline_at?bj(schedule.deadline_at):"旧排期未单独登记"}</li>
        {schedule.catchup_until&&<li>获准补发最晚：{bj(schedule.catchup_until)}{schedule.catchup_approved_at?`（${bj(schedule.catchup_approved_at)} 登记）`:""}</li>}
        <li>最终时限：{bj(schedule.effective_deadline_at)}</li>
        {schedule.intent_at&&<li>提交意图：{bj(schedule.intent_at)}</li>}
        {schedule.public_url&&<li>实际原帖：<a href={schedule.public_url} target="_blank" rel="noreferrer">原帖 ↗</a></li>}
        {schedule.outcome?.reason&&<li>结案：{schedule.outcome.reason}</li>}
        {schedule.wait_reason&&<li>等待原因：{wbWait[schedule.wait_reason]||schedule.wait_reason}</li>}
      </ul>
      {schedule.state==="ready_for_browser"&&
        <p className="dim">到点只表示等待浏览器消费本机执行包，还没有提交意图，更不等于已发布；过期未取得执行包将记为错过，重启不补发。</p>}
    </div>}
    {run&&<div className="previous-review">
      <h3>本次办理记录</h3>
      <p className="dim">办理 {run.operation.slice(0,12)}… · 开始 {bj(run.started_at)}</p>
      <ul className="wb-steps">
        <li>装版回读：{run.layout?`${bj(run.layout.observed_at)} · 正文块 ${run.layout.matched_blocks??"?"} · 封面${run.layout.cover_id?"已核":"无"} · 正文图 ${run.layout.inline?.length??0} 处`:"未登记"}</li>
        <li>私有预览：{run.preview?`已核 ${bj(run.preview.observed_at)}`:"未登记"}</li>
        <li>重开核对：{run.reopened?`已核 ${bj(run.reopened.observed_at)}`:"未登记"}</li>
        <li>放行：{run.release_at?`已放行 ${bj(run.release_at)}`:"未放行"}</li>
        <li>提交意图：{run.intent_at?`${bj(run.intent_at)} 已登记，实发以原帖为准`:"未登记"}</li>
        <li>公开原帖：{run.public?.url||run.public_url
          ?<><a href={(run.public?.url||run.public_url) as string} target="_blank" rel="noreferrer">原帖 ↗</a>
            {run.public?.published_at?` · 实发 ${bj(run.public.published_at)}`:""}
            {run.public?.public_media?.status==="mismatch"?" · 媒体核验不符，可对账核图":""}</>
          :run.intent_at?"待原帖回读（正文与媒体核验分列；媒体未知不填估算值）":"—"}</li>
      </ul>
      {readbackRequest&&!run.public_url&&!run.public&&<p className="dim">
        已登记只读对账 · {bj(readbackRequest.requested_at)} ·
        {readbackRun?.finished_at?" 已回执，核对上方处理结果":readbackRun?" Chrome 正在核对":channelEnabled?" 等待日常 Chrome 领取":" 等待长文班次开启"}
      </p>}
      {canRequestReadback&&<form className="ops-form" onSubmit={e=>{
        e.preventDefault();
        void postStep({step:"request_public_readback",operation:run.operation,url:readbackUrl.trim()});
      }}>
        <label>已知原帖永久链接<input required type="url" value={readbackUrl}
          onChange={e=>setReadbackUrl(e.target.value)} placeholder="https://x.com/example_workbench_account/status/…" /></label>
        <button type="submit" disabled={busy||!actor.trim()}>登记只读对账</button>
      </form>}
    </div>}
    {canScheduleForm&&<form className="ops-form" onSubmit={e=>{e.preventDefault();void submitSchedule()}}>
      <label>计划到期时刻（北京）<input required type="datetime-local" value={due} onChange={e=>setDue(e.target.value)}/></label>
      <p className="dim">常规截止为到期后 30 分钟，由本机发布账登记；这类排期不代表平台已接受预约。</p>
      <label><input type="checkbox" checked={catchupOn} onChange={e=>setCatchupOn(e.target.checked)}/> 明确获准补发（须另给晚于常规截止的同日时刻）</label>
      {catchupOn&&<label>补发最晚时刻（北京）<input required type="datetime-local" value={catchupAt} onChange={e=>setCatchupAt(e.target.value)}/></label>}
      <button type="submit" disabled={busy||!actor.trim()}>排期放行本版（一次登记，不需先行即时放行）</button>
    </form>}
    {problem&&<p role="alert">{problem}</p>}
    {!run&&wb.phase==="legacy_reconciliation_required"&&
      <p className="dim">原单历史待核。核清前不会再次建稿、装版或提交。</p>}
    {adapterPending
      ?<p className="dim">日常浏览器的长文执行尚未接入。这里可以核对原草稿、已有排期与回执；接通前本页不开放新排期或提交。</p>
      :wb.carrier==="managed_firefox"
        ?<p className="dim">本单为受管 Firefox 路线，装版与回读沿原单专窗的既有操作办理。</p>
        :null}
  </section>;
}


function ArticleRepair({endpoint,date,task,actor,active}:{endpoint:string;date:string;task:Task;actor:string;active?:Task["packages"][number]}){
  const repairEndpoint=`${endpoint}/${task.id}/article-repair`;
  const browserEndpoint=`${endpoint}/${task.id}/browser`;
  const [record,setRecord]=useState<BrowserSlot>();
  const [view,setView]=useState<ArticleRepairView|undefined>(undefined);
  const [problem,setProblem]=useState("");
  const [busy,setBusy]=useState(false);
  const [showGrant,setShowGrant]=useState(false);
  const [originalUrl,setOriginalUrl]=useState("");
  const [draftId,setDraftId]=useState("");
  const [acknowledgement,setAcknowledgement]=useState("");
  const [rows,setRows]=useState<RepairReplacementDraft[]>([{position:"",old_id:""}]);
  const publishPackage=active?.current?active:null;
  const allMediaIds=publishPackage?.media_ids||[];
  // media_ids[0] 是封面，后面才是正文图位；封面不计入正文图位。
  const images=allMediaIds.slice(1);
  const deliveryUrl=record?.article_delivery?.public_url||"";
  const revision=publishPackage?.revision||0;
  const eligibleActor=actor.trim()==="统筹";
  const ready=task.kind==="publish"&&task.state!=="assigned"&&eligibleActor&&!!publishPackage&&images.length>0;

  async function refresh(){
    const [repair,browser]=await Promise.all([
      jsonRequest<ArticleRepairView>(repairEndpoint),
      jsonRequest<BrowserSlot>(browserEndpoint),
    ]);
    setView(repair);
    setRecord(browser);
    if(!originalUrl&&browser.article_delivery?.public_url)setOriginalUrl(browser.article_delivery.public_url);
  }
  useEffect(()=>{
    let activeRequest=true;
    Promise.all([
      jsonRequest<ArticleRepairView>(repairEndpoint),
      jsonRequest<BrowserSlot>(browserEndpoint),
    ]).then(([repair,browser])=>{
      if(!activeRequest)return;
      setView(repair);
      setRecord(browser);
      if(browser.article_delivery?.public_url)setOriginalUrl(current=>current||browser.article_delivery?.public_url||"");
    }).catch(e=>{if(activeRequest)setProblem((e as Error).message)});
    return ()=>{activeRequest=false};
  },[repairEndpoint,browserEndpoint]);

  async function apply(action:Record<string,unknown>){
    setBusy(true);setProblem("");
    try{
      const next=await jsonRequest<ArticleRepairView>(repairEndpoint,"POST",{...action,actor:actor.trim()});
      setView(next);
      if(action.action==="grant")setShowGrant(false);
      return true;
    }catch(e){
      setProblem((e as Error).message);
      try{await refresh()}catch{/* 保留原错误 */}
      return false;
    }finally{setBusy(false)}
  }
  function updateRow(index:number,key:keyof RepairReplacementDraft,value:string){
    setRows(current=>current.map((row,i)=>i===index?{...row,[key]:value}:row));
  }
  const replacements=rows.map(row=>({position:Number(row.position),old_id:row.old_id.trim()}))
    .filter(row=>Number.isInteger(row.position)&&row.position>0&&row.old_id);
  const stage=view?.stage||"";
  const pending=view?.pending||null;
  const canWithdraw=view&&stage==="granted"&&!pending;
  const canReplace=view&&stage==="editing"&&!pending&&view.applied<view.replacements.length;
  const canPreview=view&&stage==="editing"&&!pending&&view.applied===view.replacements.length;
  const canRepublish=view&&stage==="previewed"&&!pending;
  const nextPosition=view?.replacements?.[view.applied]?.position;
  const latestEvents=(view?.events||[]).slice(-4).reverse();

  return <section aria-label="已发稿按位置修图" className="article-repair">
    <div className="ops-title"><h3>已发稿按位置修图</h3>
      {view?.original_url&&<a href={view.original_url} target="_blank" rel="noreferrer">打开原帖 ↗</a>}
      {!view?.original_url&&deliveryUrl&&<a href={deliveryUrl} target="_blank" rel="noreferrer">打开已核原帖 ↗</a>}
    </div>
    <p className="dim">仅用于隔离站点演练的已发稿定点修图。真实 X 未开放正式写入；未接正式写入时这里只读展示。</p>
    {!ready&&!view&&<p className="dim">
      {task.kind!=="publish"?"仅发稿交接任务可办理。":!eligibleActor?"仅统筹可从原发布任务开启修图。":task.state==="assigned"?"请先领取本发布任务。":!publishPackage?"请先签收本选题唯一一份当前 X 长文稿图包。":images.length===0?"当前稿包没有可核对的正文图位。":"暂不可办理。"}
    </p>}
    {ready&&!view&&<p className="dim">
      当前稿版：{publishPackage?.fact} · 第 {revision} 版 · 正文图位 {images.length} 处
      {deliveryUrl?" · 已从专窗读取已核原帖":" · 未读到已核原帖，需要粘贴精确原帖链接"}
    </p>}
    {publishPackage&&images.length>0&&!view&&<div className="repair-media-list">
      {images.map((id,index)=><p key={id}>
        图位 {index+1} · 新图 {shortSha(id)} · <a href={`/api/days/${date}/media/${publishPackage.fact}/${id}`} target="_blank" rel="noreferrer">查看审定图 ↗</a>
      </p>)}
    </div>}
    {problem&&<p role="alert">{problem}</p>}
    {view===undefined&&<p className="dim">正在读取修图状态…</p>}
    {view===null&&ready&&<div className="previous-review">
      <p>尚未放行本篇修图。开启后必须按顺序撤下、逐处换图、核预览、再发布、原帖回查；任何一步结果不明时只允许对账，不会重复提交。</p>
      <button type="button" disabled={busy} onClick={()=>setShowGrant(v=>!v)}>{showGrant?"收起初次放行":"开启定点修图"}</button>
    </div>}
    {view===null&&ready&&showGrant&&<form className="ops-form repair-grant" onSubmit={async e=>{
      e.preventDefault();
      await apply({action:"grant",acknowledgement,account:"@example_workbench_account",original_url:originalUrl.trim(),draft_id:draftId.trim(),revision,replacements});
    }}>
      <label>精确原帖链接<input required type="url" value={originalUrl} onChange={e=>setOriginalUrl(e.target.value)} placeholder="https://x.com/example_workbench_account/status/…"/></label>
      <label>草稿编号<input required value={draftId} onChange={e=>setDraftId(e.target.value)} placeholder="平台草稿数字编号"/></label>
      <label>短时下线确认<input required value={acknowledgement} onChange={e=>setAcknowledgement(e.target.value)} placeholder="我确认允许这篇文章短时下线"/></label>
      <div className="repair-rows">
        <p className="dim">逐图填写要替换的图位和原帖当前旧图身份；图位按顺序唯一，旧图身份必须不同于本版新图。</p>
        {rows.map((row,index)=><div className="repair-row" key={index}>
          <label>图位<input required inputMode="numeric" value={row.position} onChange={e=>updateRow(index,"position",e.target.value)} placeholder="如 3"/></label>
          <label>旧图身份<input required value={row.old_id} onChange={e=>updateRow(index,"old_id",e.target.value)} placeholder="64 位旧图 sha256"/></label>
          {rows.length>1&&<button type="button" onClick={()=>setRows(current=>current.filter((_,i)=>i!==index))}>移除</button>}
        </div>)}
        <button type="button" onClick={()=>setRows(current=>[...current,{position:"",old_id:""}])}>增加图位</button>
      </div>
      <button type="submit" disabled={busy||!originalUrl.trim()||!draftId.trim()||!acknowledgement.trim()||replacements.length===0}>登记放行</button>
    </form>}
    {view&&<div className="previous-review">
      <p>修复状态：{repairStage[stage]||stage||"待核"}{pending?` · ${repairPending(pending)}`:""}</p>
        <p className="dim">原帖 <a href={view.original_url} target="_blank" rel="noreferrer">{view.original_url.replace(/^https:\/\/x\.com\/example_workbench_account\/status\//,"")}</a> · 草稿编号 {view.draft_id} · 稿版第 {view.revision} 版 · 已完成 {view.applied}/{view.replacements.length} 处</p>
      {nextPosition&&<p className="dim">下一处待换：图位 {nextPosition}</p>}
      {pending&&<p role="alert">上一步结果待核；只允许按服务器回读对账，不要重送撤下、替换或发布。</p>}
      <div className="tabs">
        {pending&&<button type="button" disabled={busy} onClick={()=>apply({action:"reconcile"})}>核对上一步结果</button>}
        {canWithdraw&&<button type="button" disabled={busy} onClick={()=>apply({action:"withdraw"})}>撤下原帖</button>}
        {canReplace&&<button type="button" disabled={busy} onClick={()=>apply({action:"replace_next"})}>替换下一处图位</button>}
        {canPreview&&<button type="button" disabled={busy} onClick={()=>apply({action:"verify_preview"})}>核对私有预览</button>}
        {canRepublish&&<button type="button" disabled={busy} onClick={()=>apply({action:"republish"})}>重新发布</button>}
      </div>
      {latestEvents.length>0&&<div className="repair-events">
        <h4>最近回执</h4>
        {latestEvents.map((event,index)=><p key={`${event.step}-${event.kind}-${index}`}>
          {event.step} · {event.kind} · {new Date(event.at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false})}
        </p>)}
      </div>}
    </div>}
  </section>;
}

type BrowserSlot={draft_observer_enabled:boolean;default_article_entry?:string;draft_target?:"articles_home"|"bound_draft"|null;draft_creation_pending?:boolean;draft_creation_recoverable?:boolean;
  default_short_entry?:string;draft_lane?:"x-short"|"x-article"|null;short_media_attempted?:boolean;
  normal_firefox?:{available:boolean;engine?:string;assigned_actor:string;lane:"x-short"|"x-article"|null;active:boolean;account_stop:unknown};
  desktop_open?:{available:boolean;engine?:string;assigned_actor:string;lane:"x-short"|"x-article"|null;active:boolean;account_stop:unknown};
  desktop_observations?:DesktopObservationRow[];
  article_delivery?:null|{attempted_at:string|null;release_at:string|null;public_url:string|null;cover_attempted?:boolean};
  reservation:null|{state:string;lane:string;actor:string;object:string;account_stop:unknown;window_observation?:string;window_observation_reason?:string}};

// 「平时的 Firefox 打开编辑器」契约（POST .../browser/normal）：
// 后端只负责让选定的 Chrome/Edge/Firefox 新开一个标签加载本单编辑地址；
// account_verified/page_verified 固定为 false——已发出打开请求不等于已登录或已看到编辑框。
// engine 为本次选择的浏览器，缺省用业务/全局生效浏览器；所选浏览器未找到时后端拒绝，
// 不会静默改用其他浏览器。
type NormalOpenReply={
  id?:number;
  state?:string;
  browser?:string;
  engine?:string;
  task?:number;
  lane?:"x-short"|"x-article"|string;
  revision?:number;
  account?:string;
  account_verified?:boolean;
  page_verified?:boolean;
  requested_at?:string;
};
/*
 * 已核对的桌面回读（desktop_observations）：人工具名核实过账号和编辑框的记录，
 * 与「打开请求」严格分开。provenance 固定 operator_supplied_browser_observation。
 */
type DesktopObservationRow={
  sha256?:string;
  reported_by?:string;
  observer?:string;
  recorded_at?:string;
  provenance?:string;
  observation?:{
    browser?:string;
    url?:string;
    observed_at?:string;
    method?:string;
    account?:string;
    account_verified?:boolean;
    page_verified?:boolean;
    editor_empty?:boolean;
    filled?:boolean;
    scheduled?:boolean;
    submitted?:boolean;
    revision?:number;
    source_task?:number;
  };
};
const DESKTOP_ENGINE_LABEL:Record<string,string>={chrome:"Chrome",edge:"Edge",firefox:"Firefox"};
type DraftObservation={connected:boolean;reason?:string;observed_at?:string;account_confirmation:{expected:string|null};page:null|{
  type:string;draft_id?:string;title?:string|null;paragraphs?:string[]|null;cover?:string|null;object_matched?:boolean;truncated?:boolean;
  new_draft_control?:boolean;http_status?:number;platform_account?:string;account_required?:boolean;
  home_observation?:{heading:string|null;controls:{label:string;available:boolean;recognized:boolean}[];
    visible_draft_links:number;draft_list_heading:boolean;document_ready:string};
  draft_match?:{state:string;visible_rows:number;matched_rows:number;unread_rows:number};
  text_checkpoint?:{matched_blocks:number;total_blocks:number}|null;
  editor_readback?:{status:string;platform_message?:string};
  short_status?:string;body_length?:number;media_visible?:boolean;
};creation?:string;navigation?:string;layout?:string;matching_draft?:string;package?:{source_task:number;revision:number;cover:string|null};
layout_steps?:{text?:string;cover?:string;crop?:string;readback?:string;saved_confirmed?:boolean};
short_prefill?:string;short_package?:{source_task:number;revision:number;media:string|null};
delivery?:{state?:string;public_url?:string|null}};
const articleHome="https://x.com/compose/articles";
const observedPage:Record<string,string>={blank:"专窗空白页",home:"X 首页",drafts_home:"长文草稿列表",articles_home_unconfirmed:"已到 Articles · 未识别草稿列表",editor:"草稿编辑页",
  empty_draft:"空稿",existing_draft:"已有稿件内容",editor_unavailable:"编辑器暂不可用",verification:"平台需要人工核查",
  private_preview:"本单私有预览",private_preview_unconfirmed:"私有预览未读全",unknown:"未识别页面"};
observedPage.short_composer="短帖编辑器";
const offlineReason:Record<string,string>={not_enabled:"此工作台未启用专窗读取。",not_product_window:"此窗口不由工作台启动，无法读取页面。",
  account_stop:"该账号仍有访问停点。",window_or_page_unconfirmed:"原窗口或标签无法确认，请核对专窗。",
  no_reservation:"本单尚未预留专窗。",not_attached:"本单当前没有可读取的专窗。",reservation_changed:"窗口预留刚刚变化，请核对原单。",
  creation_unknown:"尚不能确认平台是否建稿，工作台不会再建一份。"};

function FirefoxDraft({endpoint,actor,publishing}:{endpoint:string;actor:string;publishing:boolean}) {
  const [record,setRecord]=useState<BrowserSlot>();
  const [result,setResult]=useState<DraftObservation>();
  const [busy,setBusy]=useState(false);
  const [problem,setProblem]=useState("");
  const [normalRequested,setNormalRequested]=useState(false);
  const [normalReply,setNormalReply]=useState<NormalOpenReply>();
  // 本次打开选用的浏览器：null 表示跟随生效浏览器（业务指定 → 全局默认）。
  const [engineOverride,setEngineOverride]=useState<string|null>(null);
  const continuation=useRef<{stop:boolean}|null>(null);
  const lane=record?.reservation?.lane||record?.draft_lane||"x-article";
  const short=lane==="x-short";
  async function run(action:"reserve"|"start"|"reopen"|"observe"|"open"|"open_match"|"create"|"reconcile_create"|"layout"|"resume_layout"|"apply_cover"|"check_layout"|"preview_layout"|"allow_submit"|"reconcile"|"fill_short"|"apply_short_media") {
    if(action==="reopen"&&!window.confirm("原专窗已正常关闭，确认草稿已保存或没有未保存内容？"))return;
    if(action==="allow_submit"&&!window.confirm("确认已获本版本实发授权，并在专窗核对账号与封面？确认后由你在 X 提交。"))return;
    let accountConfirmed=false;
    if(action==="create"||action==="layout"){
      if(result?.page?.platform_account&&result.page.platform_account!=="@example_workbench_account"){
        setProblem("专窗账号与本单不符，未写入。");return;
      }
      if(!result?.page?.platform_account){
        accountConfirmed=window.confirm("确认本单专窗当前登录的是 @example_workbench_account？");
        if(!accountConfirmed)return;
      }
    }
    const current=action==="layout"||action==="resume_layout"||action==="fill_short"?{stop:false}:null;
    continuation.current=current;
    setBusy(true);setProblem("");setResult(undefined);
    try {
      if(action==="reserve")await jsonRequest(endpoint,"POST",{action,actor,lane,
        object:short?record?.default_short_entry:record?.default_article_entry||articleHome});
      else {
        let reply=await jsonRequest<DraftObservation>(endpoint+"/draft","POST",
          {action,actor,...(action==="reopen"?{saved_confirmed:true}:action==="allow_submit"?{account_confirmed:true,cover_confirmed:true}:
            (action==="create"||action==="layout")?{account_confirmed:accountConfirmed}:{})});
        setResult(action==="start"||action==="reopen"
          ? reply.connected ? await jsonRequest<DraftObservation>(endpoint+"/draft","POST",{action:"open",actor}) : reply
          : reply);
        if(current) {
          const deadline=Date.now()+600_000;
          for(let batch=0;!current.stop&&batch<120&&Date.now()<deadline&&
            (reply.layout==="resume_available"||reply.short_prefill==="continue_text");batch++){
            await new Promise(resolve=>window.setTimeout(resolve,300));
            if(current.stop)break;
            reply=await jsonRequest<DraftObservation>(endpoint+"/draft","POST",{action:short?"fill_short":"resume_layout",actor});
            setResult(reply);
          }
        }
      }
      setRecord(await jsonRequest<BrowserSlot>(endpoint));
    }catch(e){setProblem((e as Error).message)}
    finally{continuation.current=null;setBusy(false)}
  }
  useEffect(()=>{
    let current=true;
    jsonRequest<BrowserSlot>(endpoint).then(v=>{if(current)setRecord(v)}).catch(e=>{if(current)setProblem(e.message)});
    return ()=>{current=false;if(continuation.current)continuation.current.stop=true};
  },[endpoint]);
  const slot=record?.reservation;
  const delivery=record?.article_delivery;
  const canLayout=publishing && record?.draft_observer_enabled && slot?.state==="attached" &&
    slot.actor===actor && slot.lane==="x-article" && record.draft_target==="bound_draft" && !slot.account_stop;
  const page=result?.page;
  if(record?.normal_firefox){
    if(!publishing)return null;
    const normal=record.normal_firefox;
    const effectiveEngine=normal.engine||"";
    const chosenEngine=engineOverride||effectiveEngine;
    const chosenLabel=DESKTOP_ENGINE_LABEL[chosenEngine]||chosenEngine;
    const disableReasons:string[]=[];
    if(!normal.available)disableReasons.push("生效浏览器在本机未找到，或本工作台不是正式业务库；不会静默改用其他浏览器");
    if(!normal.active)disableReasons.push("请先领取本单");
    if(!normal.lane)disableReasons.push("请先签收本单唯一一份当前版稿图");
    if(normal.assigned_actor!==actor)disableReasons.push(`本单由 ${normal.assigned_actor||"他人"} 办理，请切换对应角色`);
    if(Boolean(normal.account_stop))disableReasons.push("本渠道有访问停点，请先核实恢复");
    const canOpen=disableReasons.length===0;
    const observations=record.desktop_observations||[];
    return <section aria-label="桌面浏览器人工发布">
      <div className="tabs" style={{alignItems:"center"}}>
        <label>本次浏览器{" "}
          <select value={chosenEngine} disabled={busy||!canOpen} onChange={e=>setEngineOverride(e.target.value===effectiveEngine?null:e.target.value)}>
            {["chrome","edge","firefox"].map(engine=>
              <option key={engine} value={engine}>{DESKTOP_ENGINE_LABEL[engine]}{engine===effectiveEngine?"（生效）":""}</option>)}
          </select>
        </label>
      <button type="button" disabled={busy||!canOpen}
        onClick={async()=>{
          setBusy(true);setProblem("");setNormalRequested(false);
          try{
            const reply=await jsonRequest<NormalOpenReply>(endpoint+"/normal","POST",{actor,engine:chosenEngine||undefined});
            setNormalReply(reply);setNormalRequested(true);
          }
          catch(e){setProblem((e as Error).message)}
          finally{setBusy(false)}
        }}>用 {chosenLabel||"生效浏览器"} 打开{normal.lane==="x-article"?"长文编辑器":"短帖编辑器"}</button>
      </div>
      {normalRequested&&normalReply&&<p role="status">
        已请 {DESKTOP_ENGINE_LABEL[normalReply.engine||chosenEngine]||normalReply.browser||chosenLabel} 在新标签打开{normalReply.lane==="x-article"?"长文":"短帖"}撰写页
        {normalReply.revision?`（第 ${normalReply.revision} 版）`:""}
        {normalReply.id?`，回执 #${normalReply.id}`:""}
        {normalReply.requested_at?` · ${new Date(normalReply.requested_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false})}`:""}。
        请在新标签里核对登录的是 {normalReply.account||"@example_workbench_account"}，再把审定正文与配图放进去。
        工作台只发出了打开请求：没有预填、没有提交、也不代表已经看到编辑框或已登录。
      </p>}
      {!normalRequested&&disableReasons.length>0&&<p className="dim">{disableReasons.join("；")}。</p>}
      {observations.length>0&&<div className="previous-review">
        <p><b>已核对的账号与编辑框</b>（人工具名回读，与打开请求分开）</p>
        {observations.map((row,index)=>{
          const o=row.observation||{};
          return <p key={row.sha256||index}>
            {o.observed_at?new Date(o.observed_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false}):row.recorded_at?new Date(row.recorded_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false}):"时间未记录"}
            {" · "}{row.observer||row.reported_by||"未具名"}在 {DESKTOP_ENGINE_LABEL[o.browser||""]||o.browser||"浏览器"} 核对：
            账号 {o.account||"未写"}（{o.account_verified?"已核":"未核"}），
            编辑框{o.page_verified?"已核实":""}{o.editor_empty===true?"空白":o.editor_empty===false?"非空白":"状态未写"}；
            未填写、未排期、未提交。{o.method?`方式：${o.method}`:""}
          </p>;
        })}
      </div>}
      {problem&&<p role="alert">{problem}</p>}
    </section>;
  }
  return <section aria-label="Firefox 草稿核对">
    <div className="tabs">
      <button disabled={busy} onClick={()=>run("observe")}>读取本单草稿</button>
      {record?.draft_observer_enabled&&slot?.state==="attached"&&slot.actor===actor&&["x-article","x-short"].includes(slot.lane)&&!slot.account_stop&&
        <button disabled={busy} onClick={()=>run("open")}>打开本单编辑器</button>}
      {record?.draft_observer_enabled&&(!slot||slot.state==="waiting"&&slot.actor===actor)&&
        <button disabled={busy} onClick={()=>run("reserve")}>{slot?"检查专窗是否空闲":short?"预留短帖专窗":"预留长文专窗"}</button>}
      {record?.draft_observer_enabled&&slot?.state==="reserved"&&slot.actor===actor&&["x-article","x-short"].includes(slot.lane)&&!slot.account_stop&&
        <button disabled={busy} onClick={()=>run("start")}>{short?"启动短帖专窗":"启动长文专窗"}</button>}
      {record?.draft_observer_enabled&&slot&&(slot.state==="attached"||slot.state==="human")&&slot.actor===actor&&["x-article","x-short"].includes(slot.lane)
        &&!slot.account_stop&&slot.window_observation==="reconciliation_required"&&
        <button disabled={busy} onClick={()=>run("reopen")}>重开本单专窗</button>}
    </div>
    {slot?.window_observation_reason==="firefox_image_unconfirmed"&&
      <p className="dim">Windows 报告的运行文件无法核实为 Firefox。原窗口继续交由人工，工作台不会接入。</p>}
    {record?.draft_creation_pending&&<p>建稿结果待核，本单不会再次建稿。</p>}
    {record?.draft_creation_recoverable&&
      <button disabled={busy} onClick={()=>run("reconcile_create")}>核对刚创建的草稿</button>}
    {short&&record?.draft_observer_enabled&&slot?.state==="attached"&&slot.actor===actor&&!slot.account_stop&&
      <div className="tabs">
        <button disabled={busy} onClick={()=>run("fill_short")}>填入审定短帖</button>
        {result?.short_prefill==="body_verified_image_pending"&&!record.short_media_attempted&&
          <button disabled={busy} onClick={()=>run("apply_short_media")}>上传审定配图</button>}
        {busy&&continuation.current&&<button onClick={()=>{if(continuation.current)continuation.current.stop=true;}}>暂停续填</button>}
      </div>}
    {canLayout&&<div className="tabs">
      {busy&&continuation.current&&<button onClick={()=>{if(continuation.current)continuation.current.stop=true;}}>暂停续填</button>}
      {!delivery?.attempted_at&&!delivery?.release_at&&<button disabled={busy} onClick={()=>run("layout")}>装版审定稿</button>}
      {delivery?.attempted_at&&!delivery.release_at&&result?.layout!=="body_matches_cover_pending"&&result?.layout!=="page_matches"&&
        <button disabled={busy} onClick={()=>run("resume_layout")}>续填本单原稿</button>}
      {delivery?.attempted_at&&!delivery.release_at&&!delivery.cover_attempted&&result?.layout==="body_matches_cover_pending"&&
        <button disabled={busy} onClick={()=>run("apply_cover")}>上传审定封面</button>}
      {!delivery?.release_at&&<button disabled={busy} onClick={()=>run("check_layout")}>核对平台草稿</button>}
      {!delivery?.release_at&&result?.layout==="page_matches"&&!result.layout_steps?.saved_confirmed&&
        <button disabled={busy} onClick={()=>run("preview_layout")}>核对私有预览与保存</button>}
      {!delivery?.release_at&&result?.layout==="page_matches"&&
        <button disabled={busy} onClick={()=>run("allow_submit")}>登记实发放行</button>}
      {delivery?.release_at&&!delivery.public_url&&<button disabled={busy} onClick={()=>run("reconcile")}>核对原帖</button>}
    </div>}
    {delivery?.release_at&&(delivery.public_url?<p><a href={delivery.public_url} target="_blank" rel="noreferrer">已核公开原帖 ↗</a></p>:
      <p>已登记实发放行。请在原 Firefox 人工提交；若已提交或结果不明，先核对原帖。</p>)}
    {problem&&<p role="alert">{problem}</p>}
    {result&&<div className="previous-review" role="status">
      <p>{page?.platform_account?`专窗显示 ${page.platform_account}`:
        `账号由人工核对${result.account_confirmation.expected?" · 预期 "+result.account_confirmation.expected:""}`}</p>
      {!result.connected?<p>{offlineReason[result.reason??""]||"未连接可读取专窗。"}</p>
        :!page?<p>已启动专窗。</p>
        :<>
          <p>{observedPage[page.type]}{result.observed_at&&" · "+new Date(result.observed_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai"})}</p>
          {page.http_status&&<p>平台返回 HTTP {page.http_status}，本单已停。</p>}
          {page.object_matched===false&&<p>当前草稿没有绑定到本单，工作台保留该页。</p>}
          {result.creation==="outcome_unknown"&&<p>尚不能确认平台是否建稿，工作台不会再建一份。</p>}
          {result.creation==="not_dispatched"&&<p>{page.account_required?"请先核实专窗账号。":"未确认可用的撰写入口，未创建草稿。"}</p>}
          {result.package&&<p>本次稿件：#{result.package.source_task} · 第 {result.package.revision} 版</p>}
          {result.short_package&&<p>本次短帖：#{result.short_package.source_task} · 第 {result.short_package.revision} 版</p>}
          {result.short_prefill==="continue_text"&&<p>已核对 {page.body_length} 个正文字符。</p>}
          {page.short_status==="body_conflict"&&<p>编辑器正文与本单不符，未覆盖。</p>}
          {page.short_status==="composer_unconfirmed"&&<p>尚未核实短帖编辑器和账号，未写入。</p>}
          {result.short_prefill==="body_verified_image_pending"&&<p>正文已核对，配图待处理。</p>}
          {result.short_prefill==="body_and_one_image_visible"&&<p>正文与编辑器内的一张配图可见。未排期、未发布。</p>}
          {result.short_prefill==="outcome_unknown"&&<p>预填结果待核，未继续输入。</p>}
          {result.short_prefill==="image_result_unknown"&&<p>图片操作结果待核，工作台不会重复上传。</p>}
          {result.layout==="page_matches"&&<p>平台可见标题、正文结构已核齐。{result.package?.cover?"请核对平台封面是否与审定图一致。":""}</p>}
          {result.layout_steps?.saved_confirmed&&<p>私有预览与重新打开的原稿一致，已确认保存。</p>}
          {result.layout==="preview_unconfirmed"&&<p>私有预览或重开读回未核齐，无法确认已保存。</p>}
          {result.layout==="resume_available"&&<p>已核对 {page.text_checkpoint?.matched_blocks??0}/{page.text_checkpoint?.total_blocks??0} 个正文块{busy?"，正在续填。":"，可以继续。"}</p>}
          {result.layout==="body_matches_cover_pending"&&<p>标题和正文结构已核齐。{delivery?.cover_attempted?"封面操作已有记录，先核对原稿。":"接下来上传审定封面。"}</p>}
          {result.layout==="editor_unconfirmed"&&<p>当前编辑器未读全，未把草稿当成空稿。{page.editor_readback?.platform_message}</p>}
          {result.layout==="partial"&&<p>装版结果还未确认。先核对原稿；续填只从能证明的断点开始。</p>}
          {result.layout==="not_matched"&&<p>原稿内容或编辑控件无法核对，工作台没有覆盖现有稿件。</p>}
          {result.delivery?.state==="awaiting_reconciliation"&&<p>原帖尚未核实，继续保留待对账。</p>}
          {result.matching_draft==="opened_unconfirmed"&&<p>已打开候选，未能核对为本单稿件。没有绑定或新建草稿。</p>}
          {result.matching_draft==="verified_existing"&&<p>已核对并绑定本单原有草稿。</p>}
          {page.draft_match?.state==="unique"&&!result.matching_draft&&record?.draft_target==="articles_home"&&!record.draft_creation_pending&&
            <button disabled={busy} onClick={()=>run("open_match")}>打开本单匹配草稿</button>}
          {(page.draft_match?.state==="ambiguous"||page.draft_match?.state==="incomplete")&&
            <p>可见草稿条目无法排除重复，未开放新建。</p>}
          {page.draft_match?.state==="loading"&&<p>草稿列表还没有可核实的结果，请稍后读取；当前不能新建。</p>}
          {page.draft_match?.state==="first_without_confirmed_match"&&<p>这是本单首次建稿。未发现可确认的同稿；旧草稿中有标题不可核对的条目。</p>}
          {page.type==="drafts_home"&&page.new_draft_control&&(!publishing||["not_found_visible","first_without_confirmed_match"].includes(page.draft_match?.state||""))&&
            record?.draft_target==="articles_home"&&!record.draft_creation_pending&&
            <button disabled={busy} onClick={()=>run("create")}>准备空白新稿</button>}
          {(page.type==="drafts_home"||page.type==="articles_home_unconfirmed")&&!page.new_draft_control&&
            <p>没有识别到唯一的撰写按钮；工作台没有创建草稿。</p>}
          {page.home_observation&&<dl>
            <dt>页面标题</dt><dd>{page.home_observation.heading||"未读到"}</dd>
            <dt>可见草稿入口</dt><dd>{page.home_observation.visible_draft_links}</dd>
            <dt>可能的撰写入口</dt><dd>{page.home_observation.controls.length?
              page.home_observation.controls.map((c,i)=><span key={i}>{i>0?"、":""}{c.label}（{c.available?"可用":"不可用"}）</span>):"未读到"}</dd>
          </dl>}
          {page.draft_id&&<p>草稿编号：{page.draft_id}</p>}
          {page.object_matched&&<dl><dt>标题</dt><dd>{page.title??"未读到"}</dd>
            <dt>正文</dt><dd>{page.paragraphs?.length?page.paragraphs.map((p,i)=><p style={{whiteSpace:"pre-wrap"}} key={i}>{p}</p>):page.paragraphs?"空":"未读到"}</dd>
            <dt>封面</dt><dd>{page.cover==="visible"?"页面可见，未核对是否为本次配图":page.cover==="not_visible"?"页面未显示":"未读到"}</dd></dl>}
          {page.truncated&&<p>内容超过读取上限，请在 Firefox 查看完整草稿。</p>}
          <p className="dim">仅反映当时页面显示；未确认平台已保存或已发布。</p>
        </>}
    </div>}
  </section>;
}

/*
 * 串帖发布只读视图（契约 x_thread.rs / README「X 串帖后端交接」）。
 * 正式发布器未接入（execution==="local_contract_only"），因此本组件只读：
 * 不在 UI 提供 release / begin_segment / reconcile_segment 任何操作入口，
 * 只展示放行、逐段状态、父帖与原帖回执。写操作由接入器按契约经服务端办理。
 */
type XThreadSegmentProgress={index:number;state:"confirmed"|"unknown";attempt_id:string;parent_url:string|null;
  intent_at:string;permalink:string|null;published_at:string|null;observed_at:string|null;receipt?:unknown};
type XThreadSegment={index:number;body:string;media_ids:string[];progress?:XThreadSegmentProgress|null};
type XThreadRelease={id:number;revision:number;title:string;current_revision:boolean;source_task:number;source_sequence:number;
  publisher:string;released_by:string;note:string;opens_at:string;expires_at:string;released_at:string;superseded_at:string|null;
  state:string;next_segment:number|null;reconcile_segment:number|null;segments:XThreadSegment[]};
type XThreadView={day:string;task:number;fact:string;account:string;publisher:string;dispatcher:string;execution:string;
  online_hold:unknown;releases:XThreadRelease[]};
const xThreadState:Record<string,string>={
  ready_for_next_segment:"可办理下一段",waiting_window:"未到放行时窗",window_closed:"放行时窗已过",
  access_hold:"账号访问有停点",publisher_not_active:"发布岗未在办",stale_revision:"放行稿版已不是当前版",
  superseded:"已被后续放行取代",confirmed:"全段已核",reconcile_only:"有段待对账，只可对账",
};
function XThreadStatus({date,task}:{date:string;task:number}){
  const [view,setView]=useState<XThreadView|null>(null);
  useEffect(()=>{
    let gone=false;
    // 旧后端或候选库可能无此路由：读失败静默不渲染，不干扰发布单其余操作。
    jsonRequest<XThreadView>(`/api/days/${date}/role-work/${task}/x-thread`)
      .then(v=>{if(!gone)setView(v)})
      .catch(()=>{});
    return ()=>{gone=true};
  },[date,task]);
  if(!view)return null;
  const mediaPath=(mediaId:string)=>`/api/days/${view.day}/media/${view.fact}/${mediaId}`;
  const beijing=(iso:string|null)=>iso?new Date(iso).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false}):"—";
  return <section aria-label="X 串帖办理">
    <h3>X 串帖 · {view.account}</h3>
    {!!view.online_hold&&<p role="alert">账号在线访问有停点，暂停逐段提交。</p>}
    {view.execution==="local_contract_only"&&
      <p className="dim">正式尚无串帖执行器接入，这里只读展示放行、逐段状态与原帖回执；提交与对账不按本页操作。</p>}
    {view.releases.length===0&&<p className="dim">尚无放行记录。写手交接签收后，由原发布任务派单人放行稿版。</p>}
    {view.releases.map(release=><div className="previous-review" key={release.id}>
      <h3>放行 #{release.id} · 第 {release.revision} 版{release.current_revision?"":" · 非当前版"} · {xThreadState[release.state]||release.state}</h3>
      <p className="dim">
        {release.publisher} 发布 · {release.released_by} 放行 · 时窗 {beijing(release.opens_at)} — {beijing(release.expires_at)}
        {release.superseded_at&&` · 已被取代 ${beijing(release.superseded_at)}`}
      </p>
      {release.note&&<p>{release.note}</p>}
      {release.next_segment&&<p>下一段：第 {release.next_segment} 段</p>}
      {release.reconcile_segment&&<p role="alert">第 {release.reconcile_segment} 段结果待核，未核前不能办理后续段。</p>}
      {release.segments.map(segment=>{
        const progress=segment.progress;
        return <div className="thread-segment-read" key={segment.index}>
          <p>
            <strong>第 {segment.index} 段</strong> · {
              progress?.state==="confirmed"?"已核"
                :progress?"结果待核"
                  :"未提交"
            }
            {progress?.permalink&&<> · <a href={progress.permalink} target="_blank" rel="noreferrer">原帖 ↗</a></>}
            {progress?.published_at&&<> · 实发 {beijing(progress.published_at)}</>}
          </p>
          {progress?.parent_url&&<p className="dim">父帖：<a href={progress.parent_url} target="_blank" rel="noreferrer">{progress.parent_url} ↗</a></p>}
          <p style={{whiteSpace:"pre-wrap"}}>{segment.body}</p>
          {segment.media_ids.length>0&&<p className="links">{segment.media_ids.map(mediaId=>
            <a key={mediaId} href={mediaPath(mediaId)} target="_blank" rel="noreferrer">
              <img width="72" src={mediaPath(mediaId)} alt={`第 ${segment.index} 段配图`}/></a>)}</p>}
        </div>;
      })}
    </div>)}
  </section>;
}

function RelationshipDetail({task,actor,apply,refresh,date}:{task:Task;actor:string;apply:(action:object)=>Promise<boolean>;refresh:()=>Promise<void>;date:string}) {
  const [outcome,setOutcome]=useState("observation_unknown");
  const [evidence,setEvidence]=useState("");
  const [key,setKey]=useState(()=>crypto.randomUUID());
  const [manual,setManual]=useState({account:"",profile_url:"",uid:"",viewer_relationship:"",followback:"unknown",evidence:""});
  const [feedback,setFeedback]=useState("");
  const [manualBusy,setManualBusy]=useState(false);
  const [ready,setReady]=useState(false);
  const [pauseReason,setPauseReason]=useState("");
  const caseRecord=task.relationship;
  if(!caseRecord)return null;
  const status=caseRecord.followback==="confirmed"?"已确认回关":caseRecord.followback==="explicitly_not_seen"?"有明确观察":"回关待核";
  const eligible=task.state!=="assigned" && [task.assignee,task.recipient].includes(actor.trim());
  const operator=task.state==="claimed"&&actor.trim()===task.assignee;
  const approver=task.state==="claimed"&&actor.trim()===task.recipient;
  const managed=caseRecord.account_held!==undefined&&caseRecord.intent!=="nightly_audit";
  const action=caseRecord.manual_action;
  const takingOff=caseRecord.intent==="unfollow_review";
  const verb=takingOff?"取关":"关注";
  const before=caseRecord.browser_observation&&["human_confirmed_page","workbench_chrome_night_review"].includes(caseRecord.browser_observation.source)
    ?caseRecord.browser_observation:null;
  const relationLabel=(state?:string)=>state==="following"?"当前已关注":state==="not_following"?"当前未关注":"关系未核清";
  async function openTarget(){
    setManualBusy(true);setFeedback("");
    try {
      await jsonRequest(`/api/days/${date}/role-work/${task.id}/browser/normal-relationship`,"POST",{actor:actor.trim()});
      setFeedback("已请平时的 Firefox 打开本单对象，请核对页面和登录账号。");
    } catch(e) {setFeedback((e as Error).message)}
    finally {setManualBusy(false)}
  }
  async function observeNight(){
    setManualBusy(true);setFeedback("");
    try{
      setFeedback(await readNightReview(date,task.id,actor.trim()));
      await refresh();
    }catch(e){setFeedback((e as Error).message)}
    finally{setManualBusy(false)}
  }
  async function perform(step:string, includeEvidence=false){
    setManualBusy(true);setFeedback("");setReady(false);
    try {
      const v=await jsonRequest<{status:string}>(`/api/days/${date}/role-work/${task.id}/browser/relationship`,
        "POST",{actor:actor.trim(),action:step,...(includeEvidence?{evidence:manual}:{}),
          ...(step==="report_stop"?{reason:pauseReason}:{})});
      setReady(v.status==="manual_step_ready");
      if(includeEvidence)setManual({account:"",profile_url:"",uid:"",viewer_relationship:"",followback:"unknown",evidence:""});
      setFeedback(v.status==="approved"?"已放行这份复核证据":v.status==="confirmed"?"已收下人工回读，关系变化已对上":
        v.status==="observed"?"已保存人工核对结果":v.status==="pending_reconciliation"?"关系变化尚未证实；只继续对账":
        v.status==="platform_stop_recorded"?"账号已暂停，保留原单和操作记录":"");
      await refresh();
    }catch(e){setFeedback((e as Error).message)}
    finally{setManualBusy(false)}
  }
  return <section aria-label="账号关系记录">
    <p>{intents[caseRecord.intent]} · {status} · @{caseRecord.target}</p>
    <p>{caseRecord.rationale} · {caseRecord.account_held?<span>{caseRecord.source}</span>:<a href={caseRecord.source} target="_blank" rel="noreferrer">来源 ↗</a>}</p>
    {caseRecord.observations.map((item,i)=><p key={i}>{observations[item.outcome]} · {item.actor} · {item.evidence}</p>)}
    {managed&&caseRecord.intent==="follow_candidate"&&operator&&
      <RelationshipFollow key={date+":"+task.id} date={date} id={task.id} actor={actor.trim()}
        target={caseRecord.target} held={caseRecord.account_held} phase={action?.status}
        lane={caseRecord.execution_lane} schedule={caseRecord.follow_schedule} refresh={refresh}/>}
    {managed&&caseRecord.intent!=="follow_candidate"&&<div>
      {!caseRecord.account_held&&takingOff&&operator&&action?.status!=="confirmed"&&
        <button type="button" disabled={manualBusy} onClick={()=>void observeNight()}>
          {action?"用 Chrome 只读核对取关结果":"用 Chrome 只读核对当前关系"}
        </button>}
      {caseRecord.account_held?<p>本项业务访问暂停。保留本单等待恢复；暂不打开 X 或执行关系动作。</p>:
        (operator&&action?.status!=="confirmed")&&<button type="button" disabled={manualBusy} onClick={()=>void openTarget()}>
          用平时的 Firefox 打开本单对象
        </button>}
      {before&&<p>{before.source==="workbench_chrome_night_review"?"Chrome 关系回读":"操作前人工核对"} · UID {before.uid} · {relationLabel(before.viewer_relationship)} · {new Date(before.observed_at).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai"})}</p>}
      {caseRecord.unfollow_approval&&!action&&<p>{caseRecord.unfollow_approval.actor}已放行本次证据。状态变化时须重新核对。</p>}
      {action?.status==="pending_reconciliation"&&<p role="status">{ready&&!caseRecord.account_held?
        `已登记操作前状态。请现在在原业务标签手动${verb}一次，然后核对当前关系。`:
        `本单人工${verb}结果待核。不要再点，只读回同一对象。`}
        {action.last_readback?.viewer_relationship&&` 最近回读：${relationLabel(action.last_readback.viewer_relationship)}。`}</p>}
      {action?.status==="confirmed"&&<p>已收到同一 UID 的人工回读：{relationLabel(action.last_readback?.viewer_relationship)}。</p>}
      {!caseRecord.account_held&&task.state==="claimed"&&<>
        {operator&&action?.status!=="confirmed"&&<form className="ops-form" onSubmit={e=>{
          e.preventDefault();void perform(action?"reconcile":"observe",true);
        }}>
          <label>页面登录账号<input required value={manual.account} placeholder={caseRecord.account} onChange={e=>setManual({...manual,account:e.target.value})}/></label>
          <label>对象主页<input required type="url" value={manual.profile_url} placeholder={caseRecord.url} onChange={e=>setManual({...manual,profile_url:e.target.value})}/></label>
          <label>对象 UID<input required inputMode="numeric" pattern="[1-9][0-9]{0,23}" value={manual.uid} onChange={e=>setManual({...manual,uid:e.target.value})}/></label>
          <label>当前关系<select required value={manual.viewer_relationship} onChange={e=>setManual({...manual,viewer_relationship:e.target.value})}>
            <option value="">请选择</option><option value="following">已关注</option><option value="not_following">未关注</option>
          </select></label>
          {takingOff&&!action&&<label>回关<select value={manual.followback} onChange={e=>setManual({...manual,followback:e.target.value})}>
            <option value="unknown">未知</option><option value="confirmed">明确回关</option><option value="explicitly_not_seen">有明确未回关证据</option>
          </select></label>}
          <label>可核观察依据<input required maxLength={1500} value={manual.evidence} onChange={e=>setManual({...manual,evidence:e.target.value})}/></label>
          <button disabled={manualBusy}>{action?"登记人工回读":"保存操作前核对"}</button>
        </form>}
        {before&&!action&&takingOff&&approver&&before.followback==="explicitly_not_seen"&&<button disabled={manualBusy}
          onClick={()=>perform("approve_unfollow")}>放行本次手动取关</button>}
        {before&&!action&&operator&&(!takingOff||caseRecord.unfollow_approval)&&<button disabled={manualBusy}
          onClick={()=>perform("prepare_human")}>{`确认开始手动${verb}`}</button>}
        {operator&&action?.status!=="confirmed"&&<form className="ops-form" onSubmit={e=>{e.preventDefault();void perform("report_stop")}}>
          <label>页面停点<select required value={pauseReason} onChange={e=>setPauseReason(e.target.value)}>
            <option value="">请选择实际提示</option><option value="rate_limit">限流</option><option value="forbidden">访问被拒</option>
            <option value="login">要求登录</option><option value="challenge">要求验证</option>
          </select></label><button disabled={manualBusy||!pauseReason}>记录停点并暂停</button>
        </form>}
      </>}
      {feedback&&<p role="status">{feedback}</p>}
    </div>}
    {eligible&&(!managed||!action)&&<form className="ops-form" onSubmit={async e=>{
      e.preventDefault();
      if(await apply({action:"record_relationship",id:task.id,observation:{key,outcome:managed?"no_action":outcome,evidence}})){
        setKey(crypto.randomUUID());setEvidence("");
      }
    }}>
      <label>观察或人工结果<select value={managed?"no_action":outcome} onChange={e=>setOutcome(e.target.value)}>
        {Object.entries(observations).filter(([id])=>managed?id==="no_action":(id!=="followed_manually"||caseRecord.intent==="follow_candidate")
          &&(id!=="unfollowed_manually"||caseRecord.intent==="unfollow_review")).map(([id,label])=><option key={id} value={id}>{label}</option>)}</select></label>
      <label>回执或出处<input required value={evidence} maxLength={1500} onChange={e=>setEvidence(e.target.value)}/></label>
      <button type="submit">登记观察</button>
    </form>}
  </section>;
}

export function RoleWork({date,facts,drafts,focus,onAssigned}:{onAssigned?:()=>void;focus?:number|"assign"|"receipts";date:string;facts:{id:string;title:string}[];drafts:Draft[]}){
  const endpoint=`/api/days/${date}/role-work`;
  const [tasks,setTasks]=useState<Task[]>([]);
  const [rounds,setRounds]=useState<RelationshipRound[]>([]);
  // 任务管理班卡会用 ?view=work&actor=采集 直接送采集岗进来；
  // 岗位页保留手工输入，但先用 URL 中的真实角色预填，避免进来还要再抄一遍班卡责任岗。
  const [actor,setActor]=useState(()=>new URLSearchParams(window.location.search).get("actor")||"");
  const requestedRelationship=new URLSearchParams(window.location.search).get("relationship");
  const relationshipFilter=requestedRelationship==="follow_candidate"||requestedRelationship==="unfollow_review"?requestedRelationship:null;
  const [mine,setMine]=useState(false);
  const [error,setError]=useState("");
  const [busy,setBusy]=useState(false);
  const [assigning,setAssigning]=useState(focus==="assign");
  const [requestKey,setRequestKey]=useState(()=>crypto.randomUUID());
  const [form,setForm]=useState({kind:"short",title:"",brief:"",assignee:"",recipient:"",fact:""});
  const [relation,setRelation]=useState({intent:"",target:"",source:"",rationale:""});
  const [delivering,setDelivering]=useState<number|null>(null);
  const [result,setResult]=useState("");
  const [artifact,setArtifact]=useState("");
  const [version,setVersion]=useState("");
  useEffect(()=>{
    let active=true;
    const refresh=()=>jsonRequest<Data>(endpoint).then(v=>{
      if(active){setTasks(v.tasks);setRounds(v.relationship_rounds||[])}
    }).catch(e=>{if(active)setError(e.message)});
    refresh();
    const timer=setInterval(refresh,10000);
    return()=>{active=false;clearInterval(timer)};
  },[endpoint]);
  // 跨日待办深链（/?date=原日&view=work&task=原ID）：加载后定位/聚焦对应卡片。
  // 用 data-task-id 查找，高亮并滚动到可视区，无须遍历业务日。
  // tasks 每 10 秒刷新会重建数组，若直接依赖 tasks 会反复滚动抢焦点；
  // 用 focusedRef 保证同一任务只自动滚动一次，后续刷新保持高亮不再跳动。
  const focusedRef=useRef("");
  useEffect(()=>{
    const taskId=new URLSearchParams(window.location.search).get("task");
    if(focus||!taskId||tasks.length===0)return;
    if(focusedRef.current===taskId)return;
    const el=document.querySelector(`[data-task-id="${CSS.escape(taskId)}"]`);
    if(el){
      focusedRef.current=taskId;
      el.classList.add("rw-focus");
      // 等布局稳定后再滚动，避免在列表初次渲染中途被后续内容推开。
      requestAnimationFrame(()=>el.scrollIntoView({block:"center",behavior:"smooth"}));
    }
  },[tasks]);
  async function act(action:object){
    setBusy(true);setError("");
    try {
      const response=await jsonRequest<Data>(endpoint,"POST",{...action,actor:actor.trim()});
      setTasks(response.tasks);setRounds(response.relationship_rounds||[]);
      return true;
    }catch(e){setError((e as Error).message);return false}
    finally{setBusy(false)}
  }
  function field(key:keyof typeof form,value:string){setForm(current=>({...current,[key]:value}))}
  const draftKey=(d:Draft)=>JSON.stringify([d.fact,d.channel,d.revision]);
  return <section>
    {!focus&&<><div className="ops-title"><h2>新任务交接</h2>
      <button type="button" onClick={()=>setAssigning(!assigning)}>{assigning?"收起派单":"派新任务"}</button></div>
    <p className="dim">X 短帖到点由扩展提交，以原帖回执为准。X 长文与串帖在浏览器执行能力接入前只读办理。关注与取关由工作台按已入台材料自动发现候选、采样判定后排队派给采集岗，派出与否以下方班次回执为准；班次开关在任务管理。</p>
    </>}{(!focus||focus==="receipts")&&<><p><a href={`/api/days/${date}/relationship-parity`} target="_blank" rel="noreferrer">查看原增长规则和夜审对照 ↗</a></p>
    {rounds.length>0&&<div aria-label="关系派单回执" className="previous-review">
      <h3>关系派单回执</h3>
      {["follow_candidate","unfollow_review"].filter(kind=>!relationshipFilter||kind===relationshipFilter).map(kind=>{
        const runs=rounds.filter(r=>r.kind===kind);
        const run=runs.at(-1); if(!run)return null;
        const assigned=runs.flatMap(r=>r.assigned.map(a=>"#"+a.task));
        const status:Record<string,string>={awaiting_material:"等待业务日材料",account_held:"账号访问待恢复",
          source_incomplete:"已入台来源不全，尚无可派对象",source_not_connected:"增长观察来源未接",
          growth_evidence_incomplete:"当日回复证据不足，本轮未派单",skipped:"本班已跳过",
          previous_slot:"该业务日已有原班回执，沿用未再派单",
          growth_assigned_partial:"部分候选已派单",no_eligible:"本轮没有新的合格对象",assigned:"已派给采集"};
        return <p key={kind}>{kind==="follow_candidate"?"关注候选":"零点到期复核"} · {status[run.state]||run.state||"状态未登记"}
          {run.reason?` · ${run.reason}`:""}
          {assigned.length>0?" · "+assigned.join("、"):""}</p>;
      })}
    </div>}
    </>}{focus!=="receipts"&&<div className="ops-form"><label>我使用的角色名<input value={actor} onChange={e=>setActor(e.target.value)}
      placeholder="填任务上的角色名" maxLength={100}/></label>
      {!focus&&<label><span><input type="checkbox" checked={mine} onChange={e=>setMine(e.target.checked)}/> 仅看与我有关</span></label>}</div>}
    {assigning&&<form className="ops-form" onSubmit={async e=>{
      e.preventDefault();
      if(await act({action:"assign",request_key:requestKey,...form,fact:form.fact||null,
        ...(form.kind==="interaction"&&relation.intent?{relationship:relation}:{})})){
        setRequestKey(crypto.randomUUID());setForm({kind:"short",title:"",brief:"",assignee:"",recipient:"",fact:""});setAssigning(false);onAssigned?.();
        setRelation({intent:"",target:"",source:"",rationale:""});
      }
    }}>
      <label><span id="role-work-kind">任务类型</span><select aria-labelledby="role-work-kind" value={form.kind} onChange={e=>field("kind",e.target.value)}>
        {Object.entries(kinds).map(([id,label])=><option key={id} value={id}>{label}</option>)}</select></label>
      <label>标题<input required maxLength={200} value={form.title} onChange={e=>field("title",e.target.value)}/></label>
      <label>负责角色<input required maxLength={100} value={form.assignee} onChange={e=>field("assignee",e.target.value)}/></label>
      <label>下一个接收角色<input required maxLength={100} value={form.recipient} onChange={e=>field("recipient",e.target.value)}/></label>
      <label><span id="role-work-fact">{form.kind==="publish"?"关联事实卡或稿号":"关联事实卡"}</span><select aria-labelledby="role-work-fact" value={form.fact} onChange={e=>field("fact",e.target.value)}><option value="">暂不关联</option>
        {facts.map(f=><option value={f.id} key={f.id}>{f.title}</option>)}
        {form.kind==="publish"&&[...new Map(drafts.filter(d=>d.revision>0&&!facts.some(f=>f.id===d.fact)).map(d=>[d.fact,d])).values()].map(d=><option value={d.fact} key={d.fact}>{d.title} · {d.fact}</option>)}</select></label>
      <label>交付要求<textarea required maxLength={4000} rows={3} value={form.brief} onChange={e=>field("brief",e.target.value)}/></label>
      {form.kind==="interaction"&&<>
        <label>互动用途<select value={relation.intent} onChange={e=>setRelation({...relation,intent:e.target.value})}>
          <option value="">通用互动记录</option>{Object.entries(intents).map(([id,label])=><option key={id} value={id}>{label}</option>)}</select></label>
        {relation.intent&&<>
          <label>对象的 X 主页<input required type="url" value={relation.target} onChange={e=>setRelation({...relation,target:e.target.value})}/></label>
          <label>来源链接<input required type="url" value={relation.source} onChange={e=>setRelation({...relation,source:e.target.value})}/></label>
          <label>理由<input required maxLength={1000} value={relation.rationale} onChange={e=>setRelation({...relation,rationale:e.target.value})}/></label>
        </>}
      </>}
      <button type="submit" disabled={busy||!actor.trim()}>派单</button>
    </form>}
    {error&&<p role="alert">{error}</p>}
    {tasks.length===0&&<p className="dim">还没有新任务。旧排期不会出现在这里。</p>}
    {relationshipFilter&&<p>{intents[relationshipFilter]} · <a href={`/?date=${date}&view=work`}>查看本日全部任务</a></p>}
    {relationshipFilter&&tasks.length>0&&!tasks.some(t=>t.relationship?.intent===relationshipFilter)&&
      <p className="dim">本业务日还没有这类对象单。以此处班次回执为准。</p>}
    {tasks.filter(t=>(!focus||focus===t.id)&&(!relationshipFilter||t.relationship?.intent===relationshipFilter)&&
      (!mine || [t.assignee,t.recipient,t.dispatcher].includes(actor.trim()))).map(t=>{
      const active=t.packages?.[0];
      const linked=active?.current?active:t.related_draft;
      const linkedFact=linked?.fact??t.fact;
      const linkedChannel=linked?.channel??(t.kind==="article"?"x_article":t.kind==="short"?"x":null);
      const hasVersions=["short","article","thread","image","publish"].includes(t.kind);
      // 交付版本只收 revision>0（CTO 契约）：零版本空槽不是可交付的稿版，不出现在选择里。
      // 匹配必须精确：后端 check_draft（src/work_handoffs.rs）要求已指定 task.fact 与
      // binding.fact 完全相等。来源相同不等于稿件相同——D- 铸造稿只能用自己的稿号派单，
      // 不能作为素材键任务的交付选项；反之亦然。
      const taskKey=active?.fact || t.fact;
      const options=drafts.filter(d=>d.revision>0
        && (!taskKey||d.fact===taskKey)
        && (!active || active.channel===d.channel)
        && (t.kind==="short"?d.channel==="x":t.kind==="article"?d.channel==="x_article":t.kind==="thread"?d.channel==="x_thread":true));
      const canDeliver=t.state==="claimed" || (hasVersions && (t.state==="delivered" || t.state==="received") && !active?.current);
      // 发布岗「已发稿按位置修图」的初始入口：
      // publish 任务自身没有稿包；后端 related_draft 指同一 fact 下作者任务已签收给统筹的稿包。
      // 用 related_draft.source_task 找到作者任务，再用 sequence/revision 定位对应 package。
      let repairPackage:Task["packages"][number]|undefined;
      if(t.kind==="publish"&&t.related_draft?.source_task){
        const authorTask=tasks.find(x=>x.id===t.related_draft!.source_task);
        if(authorTask){
          repairPackage=authorTask.packages.find(p=>
            p.sequence===t.related_draft!.sequence
            &&p.fact===t.related_draft!.fact
            &&p.channel==="x_article"
            &&p.revision===t.related_draft!.revision
            &&p.received_by===actor.trim()
            &&p.received_at
            &&p.current
          );
        }
      }
      // 发布单渠道判定：长文看 related_draft 的 x_article 已签收链（repairPackage 同源），
      // 串帖看本 fact 的 x_thread 草稿；其余按 X 短帖。只按 kind==="publish" 挂面板会把
      // 长文修图、串帖办理的未开始提示错挂到短帖单上。
      const boundChannel=t.kind!=="publish"?null
        :(t.related_draft?.channel==="x_article"||repairPackage)?"x_article"
        :drafts.some(d=>d.fact===linkedFact&&d.channel==="x_thread")?"x_thread"
        :"x";
      return <article key={t.id} data-task-id={t.id} className="pagefit-item">
      <h3>#{t.id} · {t.title}</h3>
      <p className="dim">{kinds[t.kind]} · {states[t.state]} · {t.dispatcher} → {t.assignee} → {t.recipient}</p>
      <p>{t.brief}</p>
      {t.relationship&&<RelationshipDetail task={t} actor={actor} apply={act} date={date}
        refresh={async()=>{const v=await jsonRequest<Data>(endpoint);setTasks(v.tasks);setRounds(v.relationship_rounds||[])}}/>}
      {["article","publish"].includes(t.kind)&&t.state!=="assigned"&&[t.assignee,t.recipient].includes(actor.trim())&&
        <FirefoxDraft key={actor.trim()} endpoint={endpoint+"/"+t.id+"/browser"} actor={actor.trim()} publishing={t.kind==="publish"}/>}
      {t.kind==="publish"&&boundChannel==="x_article"&&<ArticleRepair endpoint={endpoint} date={date} task={t} actor={actor} active={repairPackage}/>}
      {t.kind==="publish"&&boundChannel==="x_article"&&t.state!=="assigned"&&[t.assignee,t.recipient].includes(actor.trim())&&
        <ArticleWorkbench key={`awb:${date}:${t.id}`} endpoint={endpoint+"/"+t.id+"/browser"} actor={actor.trim()}/>}
      {t.kind==="publish"&&boundChannel==="x_thread"&&<XThreadStatus key={`xt:${date}:${t.id}`} date={date} task={t.id}/>}
      {linkedFact && <a href={`/?date=${date}&fact=${linkedFact}${linkedChannel?`&channel=${linkedChannel}`:"&view=topic"}`}>{linkedChannel?"打开关联稿件":"打开关联事实卡"} ↗</a>}
      {t.result&&<div className="previous-review"><h3>已交付</h3><p style={{whiteSpace:"pre-wrap"}}>{t.result}</p>
        {t.artifact&&<code>{t.artifact}</code>}
        {hasVersions&&<p className="dim">历史文字交付，未绑定稿版。</p>}</div>}
      {t.packages?.map(p=><div className="previous-review" key={p.sequence}>
        <h3>{p.fact} · {p.channel} 第 {p.revision} 版{!p.current&&" · 旧版"}</h3>
        <p>{p.received_by?`${p.received_by} 已签收此版`:"待签收"} · {p.review==="approved"?"本地审稿已通过":p.review==="changes_requested"?"本地审稿已退回":"尚无本地审批"}</p>
        <p style={{whiteSpace:"pre-wrap"}}>{p.result}</p>{p.artifact&&<code>{p.artifact}</code>}
        {p.media_ids.map((id,i)=><p key={i}><a href={`/api/days/${date}/media/${p.fact}/${id}`} target="_blank" rel="noreferrer">打开本版图片 {i+1} ↗</a></p>)}
      </div>)}
      <small>{t.events.map(e=>`${events[e.action]} ${e.actor} ${new Date(e.at).toLocaleTimeString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false})}`).join("；")}</small>
      <div className="tabs">
        {t.state==="assigned"&&t.assignee===actor.trim()&&<button disabled={busy} onClick={()=>act({action:"claim",id:t.id})}>领取</button>}
        {canDeliver&&t.assignee===actor.trim()&&<button disabled={busy} onClick={()=>{setDelivering(t.id);setResult("");setArtifact("");setVersion("")}}>{t.state==="claimed"?"交付产物":"补交当前版本"}</button>}
        {t.state==="delivered"&&t.recipient===actor.trim()&&<button disabled={busy||(hasVersions&&!active?.current)}
          onClick={()=>act({action:"receive",id:t.id,package:active?.sequence??null})}>签收</button>}
      </div>
      {delivering===t.id&&canDeliver&&<form className="ops-form" onSubmit={async e=>{
        e.preventDefault();
        const chosen=options.find(d=>draftKey(d)===version);
        if(hasVersions&&!chosen)return;
        const binding=chosen?{fact:chosen.fact,channel:chosen.channel,revision:chosen.revision}:null;
        if(await act({action:"deliver",id:t.id,result,artifact:artifact||null,binding}))setDelivering(null);
      }}>
        {hasVersions&&<label><span id={`package-version-${t.id}`}>绑定已保存稿版</span>
          <select required aria-labelledby={`package-version-${t.id}`} value={version} onChange={e=>setVersion(e.target.value)}>
            <option value="">选择稿版</option>
            {/* 同素材多篇时稿号（D- 键）区分篇次：标题相同的两稿不能靠正文猜，按 slot_index 与稿号列明。 */}
            {options.map(d=><option key={draftKey(d)} value={draftKey(d)}>{d.title} · {d.channel} 第 {d.revision} 版{d.slot_index&&d.slot_index>1?` · 同素材第 ${d.slot_index} 篇`:""}{d.fact.startsWith("D-")?` · ${d.fact}`:""}</option>)}
          </select></label>}
        {hasVersions&&options.length===0&&<p className="dim">请先在对应渠道保存草稿；交图前先保存装版。</p>}
        <label>{t.kind==="material"?"核验结果与出处":"产物内容或交接说明"}<textarea required value={result} onChange={e=>setResult(e.target.value)} maxLength={16000} rows={4}/></label>
        <label>{t.kind==="material"?"原件编号或路径":"产物编号或路径"}<input value={artifact} onChange={e=>setArtifact(e.target.value)} maxLength={1500}/></label>
        <button disabled={busy||(hasVersions&&!options.some(d=>draftKey(d)===version))} type="submit">交给 {t.recipient}</button>
      </form>}
    </article>})}
  </section>;
}
