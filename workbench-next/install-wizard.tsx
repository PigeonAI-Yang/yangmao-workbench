import React,{useEffect,useMemo,useRef,useState} from "react";
import {Pager,useRead} from "./controls";
import {
  apiJson,apiGet,
  type Capability,type PluginHealth,type PluginRow,type PreflightReport,type ScanItem,
} from "./install-contract";
import {Pill,bjTimeFull,useFitPages,useMobile,engineLabel,FitArea} from "./install-shared";
import {InstallForm,deriveCapabilities} from "./plugin-manager";

/* 安装向导：预检扫描 → 浏览器选择 → Reader 配置 → 完成核对。
   每一步都是独立横向页（站主裁定：禁止向下线性滚动管理内容）。
   扫描与能力结论只来自宿主 API；配置保存后必须回读核对；
   缺依赖明确列出受影响能力，绝不出现「安装成功」式假成功。 */

type RoutingData={
  routes?:{lane:string;label:string;desktop_open?:{engine?:string;available?:boolean}|null}[];
  desktop?:{default:string;overrides:Record<string,string>;available:{engine:string;installed:boolean}[]};
};

const STEPS=[["scan","环境扫描","扫描"],["browser","浏览器选择","浏览器"],["reader","Reader 配置","Reader"],["done","完成核对","核对"]] as const;
type StepKey=(typeof STEPS)[number][0];

const GROUP_LABEL:Record<string,string>={core:"核心运行",browser:"浏览器",reader:"Reader 运行时",network:"网络与代理",plugins:"插件文件",database:"数据库"};
const GROUP_ORDER=["core","browser","reader","network","plugins","database"];

function useStep():[StepKey,(s:StepKey)=>void]{
 const read=()=>{
  const v=new URLSearchParams(location.search).get("step");
  return (STEPS.some(([k])=>k===v)?v:"scan") as StepKey;
 };
 const [step,setStepState]=useState<StepKey>(read);
 useEffect(()=>{
  const on=()=>setStepState(read());
  window.addEventListener("popstate",on);
  return ()=>window.removeEventListener("popstate",on);
 },[]);
 const set=(s:StepKey)=>{
  const u=new URL(location.href);
  u.searchParams.set("step",s);
  history.pushState(null,"",u);
  setStepState(s);
 };
 return [step,set];
}

/* ---------- 步骤一：环境扫描 ---------- */
function ScanStep(){
 const [rev,setRev]=useState(0);
 const {data,error}=useRead<PreflightReport>("/api/install/preflight",rev);
 const [group,setGroup]=useState("core");
 const gridRef=useRef<HTMLDivElement>(null);
 const mobile=useMobile();
 const groups=useMemo(()=>{
  const items=data?.items||[];
  const present=GROUP_ORDER.filter(g=>items.some(i=>i.group===g));
  for(const it of items)if(!present.includes(it.group))present.push(it.group);
  return present;
 },[data]);
 useEffect(()=>{if(groups.length&&!groups.includes(group))setGroup(groups[0])},[groups,group]);
 const items=useMemo(()=>(data?.items||[]).filter(i=>i.group===group),[data,group]);
 const {rows,page,count,setPage}=useFitPages(data?items:null,gridRef,()=>mobile?133:46,mobile);
 if(error)return <div className="pl-scan" role="alert">
  <p className="pl-err">预检扫描读取失败：{error}</p>
  <p className="dim">宿主尚未提供预检扫描端点（/api/install/preflight），此项缺口已列入待协调清单。扫描缺位时向导不能核对本机依赖，结论页会如实标注；浏览器选择与 Reader 配置仍可先行填写。</p>
  <button type="button" className="button" onClick={()=>setRev(v=>v+1)}>重新扫描</button>
 </div>;
 if(!data)return <p role="status" className="dim">正在扫描本机环境…</p>;
 const sum=data.summary||{pass:0,missing:0,degraded:0};
 return <div className="pl-scan" ref={gridRef}>
  <div className="pl-scanbar" data-fit-fixed="1">
   <span className="pl-sum"><Pill status="pass" label={`通过 ${sum.pass}`}/> <Pill status="missing" label={`缺失 ${sum.missing}`}/> <Pill status="degraded" label={`受影响 ${sum.degraded}`}/></span>
   <span className="dim">扫描于 {bjTimeFull(data.generated_at)}</span>
   <button type="button" className="link-button" onClick={()=>setRev(v=>v+1)}>重新扫描</button>
  </div>
  <div className="tabs pl-gtabs" role="group" aria-label="扫描分组" data-fit-fixed="1">{groups.map(g=>{
   const gitems=(data.items||[]).filter(i=>i.group===g);
   const bad=gitems.filter(i=>i.status!=="pass").length;
   return <button type="button" className="tab" key={g} aria-pressed={group===g} onClick={()=>{setGroup(g);setPage(0)}}>{GROUP_LABEL[g]||g}{bad?` · ${bad}`:""}</button>
  })}</div>
  {!mobile&&<table className="tbl pl-table" data-fit-rows="1" aria-label={`${GROUP_LABEL[group]||group}扫描结果`}>
   <colgroup><col style={{width:"22%"}}/><col style={{width:"11%"}}/><col style={{width:"34%"}}/><col/></colgroup>
   <thead><tr>{["检查项","结果","实况","影响"].map(h=><th key={h} scope="col">{h}</th>)}</tr></thead>
   <tbody>{rows.map(it=><ScanRow key={it.key} item={it}/>)}
    {!rows.length&&<tr><td colSpan={4} className="dim">该分组没有检查项。</td></tr>}</tbody>
  </table>}
  {mobile&&<div className="pl-cards" data-fit-rows="1">{rows.map(it=><ScanCard key={it.key} item={it}/>)}
   {!rows.length&&<p className="dim">该分组没有检查项。</p>}</div>}
  <FitArea/><Pager n={page} count={count} go={setPage} label="扫描结果"/>
  {group==="browser"&&<BrowserStrip browsers={data.browsers||[]}/>}
 </div>;
}

function scanImpact(it:ScanItem){
 if(it.affects&&it.affects.length)return `影响：${it.affects.join("、")}`;
 if(it.status==="pass")return "—";
 return it.group==="core"?"影响：核心工作台":"影响：宿主未标注具体能力";
}
function scanObserved(it:ScanItem){
 const bits:string[]=[];
 if(it.detail)bits.push(it.detail);
 if(it.required)bits.push(`要求 ${it.required}`);
 if(it.observed)bits.push(`实测 ${it.observed}`);
 return bits.length?bits.join(" · "):"—";
}
function ScanRow({item}:{item:ScanItem}){
 return <tr>
  <td>{item.label}<small className="dim mono pl-subid">{item.key}</small></td>
  <td><Pill status={item.status}/></td>
  <td>{scanObserved(item)}</td>
  <td>{scanImpact(item)}</td>
 </tr>;
}
function ScanCard({item}:{item:ScanItem}){
 return <article className="pl-card">
  <header><strong>{item.label}</strong><small className="dim mono pl-subid">{item.key}</small><Pill status={item.status}/></header>
  <dl className="pl-kv">
   <dt>实况</dt><dd>{scanObserved(item)}</dd>
   <dt>影响</dt><dd>{scanImpact(item)}</dd>
  </dl>
 </article>;
}
function BrowserStrip({browsers}:{browsers:{engine:string;installed:boolean;path?:string|null;version?:string|null}[]}){
 if(!browsers.length)return null;
 return <div className="pl-browsers" aria-label="扫描到的浏览器" data-fit-fixed="1">
  {browsers.map(b=><div key={b.engine} className="pl-browser">
   <strong>{engineLabel(b.engine)}</strong>
   {b.installed
    ?<><Pill status="pass" label="已安装"/><small className="dim mono">{b.version||"版本未读到"} · {b.path||"路径未读到"}</small></>
    :<><Pill status="missing" label="未安装"/><small className="dim">对应浏览器车道的业务不可用</small></>}
  </div>)}
 </div>;
}

/* ---------- 步骤二：浏览器选择 ---------- */
function BrowserStep(){
 const [rev,setRev]=useState(0);
 const routing=useRead<RoutingData>("/api/browser-routing",rev);
 const scan=useRead<PreflightReport>("/api/install/preflight",rev);
 const gridRef=useRef<HTMLDivElement>(null);
 const mobile=useMobile();
 const [draftGlobal,setDraftGlobal]=useState("");
 const [draftLanes,setDraftLanes]=useState<Record<string,string>>({});
 const [dirty,setDirty]=useState(false);
 const [busy,setBusy]=useState(false);
 const [msg,setMsg]=useState<{kind:"ok"|"err";text:string}|null>(null);
 const data=routing.data;
 useEffect(()=>{
  if(!data||dirty)return;
  setDraftGlobal(data.desktop?.default||"chrome");
  const init:Record<string,string>={};
  for(const r of data.routes||[])if(r.desktop_open)init[r.lane]=(data.desktop?.overrides||{})[r.lane]||"default";
  setDraftLanes(init);
 },[data,dirty]);
  /* hooks 必须先于一切 return（React 序数规则），数据未到时 items 传 null。 */
  const lanes=(data?.routes||[]).filter(r=>r.desktop_open);
  const scanBrowsers=scan.data?.browsers||[];
  const installed:Record<string,boolean>={};
  for(const b of scanBrowsers)installed[b.engine]=b.installed;
  for(const a of data?.desktop?.available||[])if(!(a.engine in installed))installed[a.engine]=a.installed;
  const engines=["chrome","edge","firefox"];
  type LaneRow={lane:string;label:string;engine:string};
  const laneRows:LaneRow[]=lanes.map(r=>({lane:r.lane,label:r.label,engine:draftLanes[r.lane]||"default"}));
  const ROWS:({kind:"global"}|{kind:"lane";row:LaneRow})[]=data?[{kind:"global"},...laneRows.map(row=>({kind:"lane" as const,row}))]:[];
  const {rows,page,count,setPage}=useFitPages(data&&ROWS.length?ROWS as any:null,gridRef,()=>mobile?130:46,mobile);
  if(routing.error)return <div role="alert"><p className="pl-err">浏览器路由读取失败：{routing.error}</p><button type="button" className="button" onClick={()=>setRev(v=>v+1)}>重新读取</button></div>;
  if(!data)return <p role="status" className="dim">正在读取浏览器路由…</p>;
 async function saveAll(){
  setBusy(true);setMsg(null);
  try{
   const writes:[string,string|null][]=[["global",draftGlobal]];
   for(const lr of laneRows)writes.push([lr.lane,lr.engine==="default"?null:lr.engine]);
   let last:RoutingData["desktop"]|null=null;
   for(const [scope,engine] of writes){
    last=await apiJson<NonNullable<RoutingData["desktop"]>>("/api/browser-routing/desktop",{method:"PUT",headers:{"Content-Type":"application/json"},body:JSON.stringify({scope,engine})});
   }
   // 回读核对：每一处都要与目标值一致，否则不算成功。
   const readback=await apiGet<RoutingData>("/api/browser-routing");
   const problems:string[]=[];
   if(readback.desktop?.default!==draftGlobal)problems.push("全局默认");
   for(const lr of laneRows){
     const want=lr.engine==="default"?undefined:lr.engine;
     const got=(readback.desktop?.overrides||{})[lr.lane];
     if(got!==want)problems.push(lr.label||lr.lane);
   }
   if(problems.length){
    setMsg({kind:"err",text:`保存后回读与预期不一致：${problems.join("、")}。请重新读取核对实际生效浏览器。`});
   }else{
    setMsg({kind:"ok",text:"已保存并回读一致。登录与扩展配对请在对应浏览器里完成，工作台不复制 Cookie。"});
    setDirty(false);
   }
   setRev(v=>v+1);
  }catch(e){setMsg({kind:"err",text:(e as Error).message})}
  finally{setBusy(false)}
 }
 function laneSelect(lr:LaneRow){
  return <select value={draftLanes[lr.lane]||"default"} disabled={busy}
   onChange={e=>{setDraftLanes(cur=>({...cur,[lr.lane]:e.target.value}));setDirty(true);setMsg(null)}}>
   <option value="default">跟随全局默认</option>
   {engines.map(en=><option key={en} value={en}>{engineLabel(en)}{installed[en]===false?" · 未安装":""}</option>)}
  </select>;
 }
 return <div className="pl-browserstep" ref={gridRef}>
  {scanBrowsers.length>0&&<BrowserStrip browsers={scanBrowsers}/>}
  {!mobile&&<table className="tbl pl-table" data-fit-rows="1" aria-label="浏览器选择">
   <colgroup><col style={{width:"34%"}}/><col style={{width:"30%"}}/><col/></colgroup>
   <thead><tr>{["业务","使用浏览器","说明"].map(h=><th key={h} scope="col">{h}</th>)}</tr></thead>
   <tbody>{rows.map((row:any)=>row.kind==="global"
    ?<tr key="global">
      <td><strong>全局默认浏览器</strong></td>
      <td><select value={draftGlobal} disabled={busy} onChange={e=>{setDraftGlobal(e.target.value);setDirty(true);setMsg(null)}}>
       {engines.map(en=><option key={en} value={en}>{engineLabel(en)}{installed[en]===false?" · 未安装":""}</option>)}
      </select></td>
      <td className="dim">未单独指定的业务跟随全局默认</td>
     </tr>
    :<tr key={row.row.lane}>
      <td>{row.row.label}<small className="dim mono pl-subid">{row.row.lane}</small></td>
      <td>{laneSelect(row.row)}</td>
      <td className="dim">{row.row.engine!=="default"&&installed[row.row.engine]===false?"所选浏览器未安装，该业务不可用且不会静默改用其他浏览器":"—"}</td>
     </tr>)}</tbody>
  </table>}
  {mobile&&<div className="pl-cards" data-fit-rows="1">{rows.map((row:any)=>row.kind==="global"
   ?<article key="global" className="pl-card">
     <header><strong>全局默认浏览器</strong></header>
     <select value={draftGlobal} disabled={busy} onChange={e=>{setDraftGlobal(e.target.value);setDirty(true);setMsg(null)}}>
      {engines.map(en=><option key={en} value={en}>{engineLabel(en)}{installed[en]===false?" · 未安装":""}</option>)}
     </select>
     <p className="dim">未单独指定的业务跟随全局默认</p>
    </article>
   :<article key={row.row.lane} className="pl-card">
     <header><strong>{row.row.label}</strong></header>
     {laneSelect(row.row)}
     <p className="dim mono">{row.row.lane}</p>
     {row.row.engine!=="default"&&installed[row.row.engine]===false&&<p className="pl-err">所选浏览器未安装，该业务不可用且不会静默改用其他浏览器。</p>}
    </article>)}</div>}
  <FitArea/><Pager n={page} count={count} go={setPage} label="业务"/>
  <div className="pl-actions-row" data-fit-fixed="1">
   <button type="button" className="button" disabled={busy||!dirty} onClick={()=>void saveAll()}>{busy?"保存中…":"保存浏览器选择"}</button>
   {!dirty&&!msg&&<span className="dim">修改后统一保存；保存以回读核对为准。</span>}
  </div>
  {msg&&<p className={msg.kind==="err"?"pl-err":"pl-ok"} role={msg.kind==="err"?"alert":"status"}>{msg.text}</p>}
  <p className="dim" data-fit-fixed="1">选择只保存浏览器路径与业务车道，不复制 Cookie、不导出登录态。请在目标机浏览器里自行登录 X、B 站等平台并完成扩展配对；验证码、限流与人工接管都停在浏览器侧。</p>
 </div>;
}

/* ---------- 步骤三：Reader 配置 ---------- */
const READER_KEYS=["reader.browser_provider","reader.profile_root","reader.cache_dir","reader.receipt_dir"] as const;
const READER_KEY_LABEL:Record<string,string>={
 "reader.browser_provider":"浏览器 provider",
 "reader.profile_root":"profile 根目录",
 "reader.cache_dir":"缓存目录",
 "reader.receipt_dir":"回执目录",
};

function ReaderStep(){
 const [rev,setRev]=useState(0);
 const plugins=useRead<{plugins:PluginRow[]}>("/api/plugins",rev);
 const health=useRead<{plugins:PluginHealth[]}>("/api/plugins/health",rev);
 const config=useRead<Record<string,string>>("/api/install/config",rev);
 const [draft,setDraft]=useState<Record<string,string>>({});
 const baselineRef=useRef<Record<string,string>|null>(null);
 /* 用户一旦开始输入,迟到的配置初始化不得覆盖草稿(item117 同款竞态教训) */
 const touchedRef=useRef(false);
 const [busy,setBusy]=useState(false);
 const [checking,setChecking]=useState(false);
 const [msg,setMsg]=useState<{kind:"ok"|"err";text:string}|null>(null);
 const [healthNote,setHealthNote]=useState<string>("");
 const readerRow=(plugins.data?.plugins||[]).find(p=>p.manifest?.kind==="required-reader");
 const readerHealth=(health.data?.plugins||[]).find(h=>h.id===readerRow?.id);
 useEffect(()=>{
  if(!config.data||baselineRef.current||touchedRef.current)return;
  const init:Record<string,string>={};
  for(const k of READER_KEYS)init[k]=config.data[k]||"";
  baselineRef.current=init;
  setDraft(init);
 },[config.data]);
 /* 编辑脏判断由 draft 与已加载基线派生，不依赖 onChange 时序——
    自动化填充与真实输入都可能绕过受控组件的值追踪，派生比较两种路径都可靠 */
 const isDirty=baselineRef.current!=null&&READER_KEYS.some(k=>(draft[k]||"")!==(baselineRef.current?.[k]||""));
 const error=plugins.error||health.error||config.error;
 if(error)return <div role="alert"><p className="pl-err">Reader 状态读取失败：{error}</p><button type="button" className="button" onClick={()=>setRev(v=>v+1)}>重新读取</button></div>;
 if(!plugins.data||!config.data)return <p role="status" className="dim">正在读取 Reader 状态…</p>;
 async function saveConfig(){
  setBusy(true);setMsg(null);
  try{
   const body:Record<string,string>={};
   for(const k of READER_KEYS)if(draft[k])body[k]=draft[k];
   await apiJson("/api/install/config",{method:"PUT",headers:{"Content-Type":"application/json"},body:JSON.stringify(body)});
   const readback=await apiGet<Record<string,string>>("/api/install/config");
   const mismatch=Object.keys(body).filter(k=>(readback[k]||"")!==body[k]);
   if(mismatch.length){
    setMsg({kind:"err",text:`保存后回读不一致：${mismatch.map(k=>READER_KEY_LABEL[k]||k).join("、")}。请核对实际生效值。`});
   }else{
    setMsg({kind:"ok",text:"配置已保存并回读一致。"});
    baselineRef.current={...body};
   }
   setRev(v=>v+1);
  }catch(e){setMsg({kind:"err",text:(e as Error).message})}
  finally{setBusy(false)}
 }
 async function runHealthCheck(){
  if(!readerRow)return;
  setChecking(true);setHealthNote("");
  try{
   /* 宿主首版只有集合健康端点（按插件 GET 返回 405）；从集合里取本插件条目。
      sidecar 健康上报端点尚未实现，reader.reported 恒为空时如实说「未上报」，不当作可读取。 */
   const all=await apiGet<{plugins:{id:string;status?:string;missing?:{dependency:string;required?:string|null;reason?:string|null}[];reader?:{reported?:boolean;can_read?:boolean|null;reason?:string|null;version?:string|null;last_successful_read_at?:string|null;browser_provider?:string|null;profile_id?:string|null}|null}[]}>("/api/plugins/health");
   const d=(all.plugins||[]).find(x=>x.id===readerRow.id)||{status:"未上报",missing:[]};
   setRev(v=>v+1);
   if(d.status==="healthy"&&d.reader?.reported&&d.reader.can_read===true){
    setHealthNote(`健康检查通过：可读取。版本 ${d.reader.version||"未上报"}，最近成功读取 ${bjTimeFull(d.reader.last_successful_read_at)}。`);
   }else if(d.status==="healthy"){
    setHealthNote(`进程侧健康，但读取能力未确认：${d.reader?.reason||(d.reader?.reported?"can_read 未为 true":"sidecar 未上报健康语义（宿主上报端点未实现）")}。采集岗位不视为可用。`);
   }else if(d.status==="missing_dependency"){
    const gaps=(d.missing||[]).map(x=>x.dependency+(x.reason?`（${x.reason}）`:"")).join("、");
    setHealthNote(`缺依赖：${gaps||"宿主未列出明细"}。请先补齐依赖再检查。`);
   }else{
    setHealthNote(`健康检查未通过：${d.status||"未知状态"}${d.reader?.reason?`（${d.reader.reason}）`:""}。`);
   }
  }catch(e){setHealthNote(`健康检查请求失败：${(e as Error).message}`)}
  finally{setChecking(false)}
 }
 return <div className="pl-readerstep">
  {!readerRow&&<div className="pl-gaplist" role="alert">
   <strong>必装 Reader 未安装</strong>
   <p className="dim">网页读取、采集与证据回执能力全部不可用。安装发行 manifest 并完成健康检查后才会开放采集岗位。</p>
   <InstallForm compact buttonLabel="安装本地发行插件" onDone={()=>setRev(v=>v+1)}/>
  </div>}
  {readerRow&&<>
   <div className="pl-readerstatus">
    <strong>{readerRow.manifest.display_name||readerRow.id}</strong>
    <span className="mono dim">{readerRow.id} · v{readerRow.manifest.version}</span>
    <Pill status={readerRow.state}/>
    {readerHealth?<Pill status={readerHealth.status}/>:<span className="dim">健康未读到</span>}
   </div>
   {readerHealth&&readerHealth.missing.length>0&&<div className="pl-gaplist" role="alert">
    <strong>依赖缺口</strong>
    <ul>{readerHealth.missing.map((x,i)=><li key={i}>{x.dependency}{x.required?`（要求 ${x.required}）`:""}{x.reason?`：${x.reason}`:""}</li>)}</ul>
   </div>}
   <div className="pl-formgrid">
    {READER_KEYS.map(k=>k==="reader.browser_provider"
     ?<label key={k} className="pl-field"><span>{READER_KEY_LABEL[k]}</span>
       <select value={draft[k]||""} disabled={busy} onChange={e=>{touchedRef.current=true;setDraft(cur=>({...cur,[k]:e.target.value}));setMsg(null)}}>
        <option value="">未配置</option>
        {["edge","chrome","firefox"].map(en=><option key={en} value={en}>{engineLabel(en)}</option>)}
       </select>
      </label>
     :<label key={k} className="pl-field"><span>{READER_KEY_LABEL[k]}</span>
       <input value={draft[k]||""} disabled={busy} placeholder="目标机绝对路径" onChange={e=>{touchedRef.current=true;setDraft(cur=>({...cur,[k]:e.target.value}));setMsg(null)}}/>
      </label>)}
   </div>
   <div className="pl-actions-row">
    <button type="button" className="button" disabled={busy||!isDirty} onClick={()=>void saveConfig()}>{busy?"保存中…":"保存 Reader 配置"}</button>
    <button type="button" className="button" disabled={checking||readerRow.state!=="enabled"} title={readerRow.state!=="enabled"?"插件未启用，请先在插件管理启用":"执行健康检查"} onClick={()=>void runHealthCheck()}>{checking?"检查中…":"执行健康检查"}</button>
   </div>
   {readerRow.state!=="enabled"&&<p className="dim">插件当前停用。启用动作在「插件管理」进行；依赖缺失时不会被启用，缺口会原样列出。</p>}
   {msg&&<p className={msg.kind==="err"?"pl-err":"pl-ok"} role={msg.kind==="err"?"alert":"status"}>{msg.text}</p>}
   {healthNote&&<p className={/通过/.test(healthNote)?"pl-ok":"pl-err"} role={/通过/.test(healthNote)?"status":"alert"}>{healthNote}</p>}
   <p className="dim">健康检查只读取版本与 reader.health 语义，不开始真实采集。检查通过前，采集岗位保持不可用并显示原因。</p>
  </>}
 </div>;
}

/* ---------- 步骤四：完成核对 ---------- */
function DoneStep({restart}:{restart:()=>void}){
 const plugins=useRead<{plugins:PluginRow[]}>("/api/plugins");
 const health=useRead<{plugins:PluginHealth[]}>("/api/plugins/health");
 const scan=useRead<PreflightReport>("/api/install/preflight");
 const gridRef=useRef<HTMLDivElement>(null);
 const mobile=useMobile();
  const items=useMemo(()=>{
   const hm=new Map((health.data?.plugins||[]).map(h=>[h.id,h]));
   return deriveCapabilities((plugins.data?.plugins||[]).map(r=>({row:r,health:hm.get(r.id)})));
  },[plugins.data,health.data]);
  const gaps=items.filter(c=>c.state!=="available");
  const scanGaps=(scan.data?.items||[]).filter(i=>i.status!=="pass");
  const loaded=!!plugins.data&&!plugins.error&&!health.error;
  const {rows,page,count,setPage}=useFitPages(loaded&&items.length?items:null,gridRef,()=>mobile?158:46,mobile);
  const capsError=plugins.error||health.error;
  if(capsError)return <div role="alert"><p className="pl-err">能力状态读取失败：{capsError}</p></div>;
  if(!loaded)return <p role="status" className="dim">正在核对能力状态…</p>;
 return <div className="pl-donestep" ref={gridRef}>
  {items.length===0
   ?<p className="pl-err" role="alert">宿主未报告任何可用能力条目。核心工作台可以打开，但读取、采集等能力状态未知，不能视为已配置完成。</p>
   :gaps.length===0
    ?<p className="pl-ok" role="status">全部 {items.length} 项能力可用。</p>
    :<p className="pl-warn-text" role="status">{items.length-gaps.length}/{items.length} 项能力可用，{gaps.length} 项不可用或降级。缺口如下，消除后回到任一步骤重新核对。</p>}
  {scan.error&&<p className="pl-err" role="alert">预检扫描不可用：{scan.error}。宿主尚未提供该端点，本机依赖缺口未经扫描核对，以上结论只反映插件登记与健康状态。</p>}
  {scanGaps.length>0&&<div className="pl-gaplist">
   <strong>扫描仍有的缺口（{scanGaps.length}）</strong>
   <ul>{scanGaps.map(i=><li key={i.key}><Pill status={i.status}/> {i.label}：{scanObserved(i)}{i.affects&&i.affects.length?` · 影响 ${i.affects.join("、")}`:""}</li>)}</ul>
  </div>}
  {items.length>0&&!mobile&&<table className="tbl pl-table" data-fit-rows="1" aria-label="能力核对">
   <colgroup><col style={{width:"22%"}}/><col style={{width:"12%"}}/><col style={{width:"24%"}}/><col/></colgroup>
   <thead><tr>{["能力","状态","受影响岗位","原因"].map(h=><th key={h} scope="col">{h}</th>)}</tr></thead>
   <tbody>{rows.map(c=><tr key={c.id}>
    <td>{c.label}<small className="dim mono pl-subid">{c.id}</small></td>
    <td><Pill status={c.state}/></td>
    <td>{c.roles&&c.roles.length?c.roles.join("、"):"—"}</td>
    <td>{c.reason||(c.state==="available"?"—":"宿主未给出原因")}</td>
   </tr>)}</tbody>
  </table>}
  {items.length>0&&mobile&&<div className="pl-cards" data-fit-rows="1">{rows.map(c=><article key={c.id} className="pl-card">
   <header><strong>{c.label}</strong><Pill status={c.state}/></header>
   <dl className="pl-kv">
    <dt>受影响岗位</dt><dd>{c.roles&&c.roles.length?c.roles.join("、"):"—"}</dd>
    <dt>原因</dt><dd>{c.reason||(c.state==="available"?"—":"宿主未给出原因")}</dd>
   </dl>
  </article>)}</div>}
  <FitArea/><Pager n={page} count={count} go={setPage} label="能力"/>
  <div className="pl-actions-row">
   <button type="button" className="button" onClick={restart}>回到扫描重新核对</button>
   <a className="button" href="?view=plugins">前往插件管理</a>
  </div>
  <p className="dim">向导不写入「安装完成」标记：能力状态以宿主实时报告为准。本次未消除的缺口会持续显示在能力状态页，不会被静默跳过。</p>
 </div>;
}

/* ---------- 向导骨架 ---------- */
export function InstallWizard(){
 const [step,setStep]=useStep();
 const mobile=useMobile();
 const idx=STEPS.findIndex(([k])=>k===step);
 return <div className="pl-wizard">
  <nav className="pl-steps" aria-label="安装向导步骤" data-fit-fixed="1">
   {STEPS.map(([key,label,short],i)=><button type="button" key={key} aria-current={key===step?"step":undefined} onClick={()=>setStep(key)}>
    <span className="pl-stepno">{i+1}</span><span className="pl-steplabel">{mobile?short:label}</span>
   </button>)}
  </nav>
  <div className="pl-stepbody">
   {step==="scan"&&<ScanStep/>}
   {step==="browser"&&<BrowserStep/>}
   {step==="reader"&&<ReaderStep/>}
   {step==="done"&&<DoneStep restart={()=>setStep("scan")}/>}
  </div>
  <div className="pl-stepnav" data-fit-fixed="1">
   <button type="button" className="button" disabled={idx<=0} onClick={()=>setStep(STEPS[idx-1][0])}>‹ 上一步</button>
   <button type="button" className="button" disabled={idx>=STEPS.length-1} onClick={()=>setStep(STEPS[idx+1][0])}>下一步 ›</button>
  </div>
 </div>;
}
