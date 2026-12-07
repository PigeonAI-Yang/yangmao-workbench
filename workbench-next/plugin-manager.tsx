import React,{useEffect,useMemo,useRef,useState} from "react";
import {Pager,Sheet,useRead} from "./controls";
import {
  apiJson,apiGet,pluginAction,
  type ActionReply,type AuditRow,type Capability,type PluginHealth,type PluginHealthDetail,type PluginManifest,type PluginRow,
} from "./install-contract";
import {Pill,PLUGIN_STATE_LABEL,bjTimeShort,bjTimeFull,statusTone,useFitPages,useMobile,FitArea} from "./install-shared";

/* 插件管理：清单 / 详情 / 安装 / 生命周期五动作 / 能力状态 / 审计。
   全部状态只读自宿主 API；动作后强制重读，不回读一致不算成功。
   服务端 error 原文原样展示，界面不替换文案。 */

const KIND_LABEL:Record<string,string>={"required-reader":"必装 Reader","platform-adapter":"平台适配","optional":"可选"};
/* 报告链接：仅在宿主给出非同源 null 之外的 capability_href 且解析后确属本机同源时展示。
   停用后宿主返回 null，链接自然撤下，界面不缓存。 */
export function reportHref(href?:string|null):string|null{
 if(!href)return null;
 try{
  const u=new URL(href,window.location.origin);
  if(u.origin!==window.location.origin)return null;
  if(!u.pathname.startsWith("/"))return null;
  return u.pathname+u.search;
 }catch{return null}
}
export function ReportLink({href}:{href?:string|null}){
 const safe=reportHref(href);
 if(!safe)return null;
 return <a className="link-button" href={safe} target="_blank" rel="noreferrer">查看报告</a>;
}
const CAP_LABEL:Record<string,string>={"web.read":"网页读取","evidence.collect":"证据采集","workbench.core":"核心工作台"};
const ACTION_LABEL:Record<string,string>={install:"安装",enable:"启用",disable:"停用",upgrade:"升级",rollback:"回滚",uninstall:"卸载"};

function usePlugins(rev:number){
 const list=useRead<{plugins:PluginRow[]}>("/api/plugins",rev);
 const health=useRead<{plugins:PluginHealth[]}>("/api/plugins/health",rev);
 const merged=useMemo(()=>{
  const rows=list.data?.plugins||[];
  const hm=new Map((health.data?.plugins||[]).map(h=>[h.id,h]));
  return rows.map(r=>({row:r,health:hm.get(r.id)}));
 },[list.data,health.data]);
 return {merged,error:list.error||health.error,loading:!list.data&&!list.error,rawList:list.data,reloadToken:list};
}

function ErrorText({text}:{text:string}){return text?<p className="pl-err" role="alert">{text}</p>:null}

/* ---- 安装表单（粘贴 manifest JSON 或向导内嵌） ---- */
export function InstallForm({onDone,buttonLabel="安装插件",compact}:{onDone:(id:string)=>void;buttonLabel?:string;compact?:boolean}){
 const fileRef=useRef<HTMLInputElement>(null);
 const dirRef=useRef<HTMLInputElement>(null);
 const [picked,setPicked]=useState<{kind:string;name:string;payload:string}|null>(null);
 const [busy,setBusy]=useState(false);
 const [msg,setMsg]=useState<{kind:"ok"|"err";text:string}|null>(null);

 function toB64(buf:ArrayBuffer){
  const bytes=new Uint8Array(buf);
  let bin="";
  const CHUNK=8192;
  for(let k=0;k<bytes.length;k+=CHUNK)bin+=String.fromCharCode(...bytes.subarray(k,k+CHUNK));
  return btoa(bin);
 }
 function envelope(manifestB64:string,reportB64:string){return JSON.stringify({schema_version:1,manifest_base64:manifestB64,report_base64:reportB64})}
 function describeErr(e:unknown){return (e as Error).message}

 async function pickFile(list:FileList|null){
  setMsg(null);
  if(!list||!list.length)return;
  const f=list[0];
  try{
   const text=await f.text();
   let env:unknown;
   try{env=JSON.parse(text)}catch{setPicked(null);setMsg({kind:"err",text:"所选文件不是有效的发行文件（.ymplugin 应为 JSON 外壳）。"});return}
   const o=env as Record<string,unknown>;
   if(o?.schema_version!==1||typeof o?.manifest_base64!=="string"||typeof o?.report_base64!=="string"){
    setPicked(null);setMsg({kind:"err",text:"所选文件缺少 schema_version/manifest_base64/report_base64，不是发行外壳。"});return;
   }
   const payload=JSON.stringify(o);
   if(new Blob([payload]).size>16384){setPicked(null);setMsg({kind:"err",text:"发行文件超过 16 KiB 上限，宿主会拒绝（413）。请核对是否为正式发行的 .ymplugin。"});return}
   setPicked({kind:"发行文件",name:f.name,payload});
  }catch(e){setPicked(null);setMsg({kind:"err",text:"读取文件失败："+describeErr(e)})}
 }

 async function pickDir(list:FileList|null){
  setMsg(null);
  if(!list||!list.length)return;
  const files=Array.from(list);
  /* 只取同一发行目录顶层的 plugin.json 与 report.json（原始字节），不上传任何路径 */
  const rel=(f:File)=>(f as File&{webkitRelativePath?:string}).webkitRelativePath||f.name;
  const top=files.filter(f=>{const parts=rel(f).split("/");return parts.length===2&&(parts[1]==="plugin.json"||parts[1]==="report.json")});
  const manifest=top.find(f=>rel(f).endsWith("/plugin.json"));
  const report=top.find(f=>rel(f).endsWith("/report.json"));
  if(!manifest||!report){
   setPicked(null);setMsg({kind:"err",text:"所选目录顶层没有同时找到 plugin.json 与 report.json。请选择发行目录本身。"});return;
  }
  try{
   const payload=envelope(toB64(await manifest.arrayBuffer()),toB64(await report.arrayBuffer()));
   if(new Blob([payload]).size>16384){setPicked(null);setMsg({kind:"err",text:"两文件编码后超过 16 KiB 上限，宿主会拒绝（413）。请核对是否为批准的本地发行目录。"});return}
   const dirName=rel(manifest).split("/")[0]||manifest.name;
   setPicked({kind:"发行目录",name:dirName,payload});
  }catch(e){setPicked(null);setMsg({kind:"err",text:"读取目录文件失败："+describeErr(e)})}
 }

 async function submit(){
  if(!picked)return;
  setBusy(true);setMsg(null);
  try{
   const reply=await apiJson<{id?:string;version?:string;state?:string}>("/api/install/local-plugin",{method:"POST",headers:{"Content-Type":"application/json"},body:picked.payload});
   const state=reply.state==="disabled"?"待启用":(reply.state||"");
   setMsg({kind:"ok",text:`已安装：${reply.id||""} ${reply.version||""}，${state}。请在列表中启用后查看报告。`});
   setPicked(null);
   if(fileRef.current)fileRef.current.value="";
   if(dirRef.current)dirRef.current.value="";
   onDone(reply.id||"");
  }catch(e){setMsg({kind:"err",text:describeErr(e)})}
  finally{setBusy(false)}
 }

 return <div className="pl-installform">
  <div className="pl-pickrow">
   <button type="button" className="button" disabled={busy} onClick={()=>fileRef.current?.click()}>选择发行文件（.ymplugin）…</button>
   <button type="button" className="button" disabled={busy} onClick={()=>dirRef.current?.click()}>选择发行目录…</button>
   <input ref={fileRef} type="file" accept=".ymplugin,.json" hidden onChange={e=>void pickFile(e.target.files)}/>
   <input ref={dirRef} type="file" {...{webkitdirectory:"",directory:""} as Record<string,string>} hidden onChange={e=>void pickDir(e.target.files)}/>
  </div>
  {picked&&<p className="pl-ok" role="status">已选择{picked.kind}：{picked.name}。确认后点「{buttonLabel}」提交宿主登记。</p>}
  <div className="pl-actions-row">
   <button type="button" className="button" disabled={busy||!picked} onClick={()=>void submit()}>{busy?"安装中…":buttonLabel}</button>
  </div>
  {msg&&<p className={msg.kind==="err"?"pl-err":"pl-ok"} role={msg.kind==="err"?"alert":"status"}>{msg.text}</p>}
  <p className="dim">发行目录需含 plugin.json 与 report.json，按原始字节编码提交；不上传本机路径。宿主只登记批准的发行内容，校验失败原因原样显示（400/409/413/422）。</p>
 </div>;
}

/* ---- 单个动作确认与执行 ---- */
type PendingAction={action:"enable"|"disable"|"upgrade"|"rollback"|"uninstall";plugin:PluginRow};

function ActionDialog({pending,close,onDone}:{pending:PendingAction;close:()=>void;onDone:(reply:ActionReply|null,error:string)=>void}){
 const {action,plugin}=pending;
 const m=plugin.manifest;
 const [busy,setBusy]=useState(false);
 const [version,setVersion]=useState("");
 const [manifestText,setManifestText]=useState("");
 const [err,setErr]=useState("");
 const title=ACTION_LABEL[action]||action;
 const destructive=action==="uninstall";
 async function run(){
  setBusy(true);setErr("");
  try{
   let body:Record<string,unknown>={};
   if(action==="upgrade"){
    let manifest:unknown;
    try{manifest=JSON.parse(manifestText)}catch{setBusy(false);setErr("新 manifest 不是有效 JSON。");return}
    body={manifest};
   }
   if(action==="rollback"&&version.trim())body={version:version.trim()};
   const reply=await pluginAction(plugin.id,action,body);
   onDone(reply,"");
   close();
  }catch(e){
   const text=(e as Error).message;
   setErr(text);
   onDone(null,text);
  }finally{setBusy(false)}
 }
 return <Sheet title={`${title} · ${m.display_name||plugin.id}`} close={close}>
  <div className="pl-actiondialog">
   {action==="enable"&&<p>启用后宿主启动该插件 sidecar 并执行健康检查；依赖缺失时不会启用，缺口会原样列出。</p>}
   {action==="disable"&&<p>停用后该插件停止接收新任务并结算在途任务；依赖它的业务能力会标记为不可用。</p>}
   {action==="upgrade"&&<>
    <p>升级保留当前版本与数据；新 manifest 校验失败时原版本不动。当前版本 <strong>{m.version}</strong>。</p>
    <label className="pl-field"><span>新版 manifest（JSON）</span>
      <textarea value={manifestText} onChange={e=>setManifestText(e.target.value)} rows={8} spellCheck={false} placeholder={`{"schema_version":1,"id":"${plugin.id}","version":"…"}`}/>
    </label>
   </>}
   {action==="rollback"&&<>
    <p>回滚到已存档的旧版本，保留数据。可指定版本号；留空回滚到最近一次升级前的版本。</p>
    <label className="pl-field"><span>目标版本（可留空）</span>
     <input value={version} onChange={e=>setVersion(e.target.value)} placeholder="例如 0.1.0"/>
    </label>
   </>}
   {action==="uninstall"&&<>
    <p className="pl-warn-text">卸载先停用，默认只移除程序文件{m.uninstall?.preserve_data!==false?"，数据保留":"，且 manifest 声明不保留数据"}。删除数据是独立操作，本界面不提供。</p>
    <p>确认卸载 <strong>{m.display_name||plugin.id}</strong>（{plugin.id} · {m.version}）？该动作会写入审计。</p>
   </>}
   {err&&<p className="pl-err" role="alert">{err}</p>}
   <div className="pl-actions-row">
    <button type="button" className={destructive?"button pl-danger":"button"} disabled={busy||(action==="upgrade"&&!manifestText.trim())} onClick={()=>void run()}>{busy?"执行中…":`确认${title}`}</button>
    <button type="button" className="button" disabled={busy} onClick={close}>取消</button>
   </div>
  </div>
 </Sheet>;
}

/* ---- 插件详情 ---- */
function DetailSheet({plugin,health,close,onAction}:{plugin:PluginRow;health?:PluginHealth;close:()=>void;onAction:(a:PendingAction["action"])=>void}){
 const m=plugin.manifest;
 const [tick,setTick]=useState(0);
 /* 宿主首版只有集合健康端点（按插件 GET 返回 405）；从集合里取本插件条目 */
 const allHealth=useRead<{plugins:PluginHealthDetail[]}>(`/api/plugins/health`,tick);
 const d=(allHealth.data?.plugins||[]).find(x=>x.id===plugin.id);
 const reader=(d?.reader||null) as PluginHealthDetail["reader"];
 const isReader=m.kind==="required-reader";
 const rawDeps=m.dependencies as unknown;
  const depRows:[string,string][]=Array.isArray(rawDeps)
   ?rawDeps.map((d:{dependency?:string;required?:string})=>[d?.dependency||"?",d?.required||""])
   :Object.entries((rawDeps as Record<string,unknown>)||{}).map(([k,v])=>[k,typeof v==="string"?v:JSON.stringify(v)]);
 const busyState=plugin.state==="enabled";
 return <Sheet title={`${m.display_name||plugin.id} · 详情`} close={close}>
  <div className="pl-detail">
   <dl className="pl-kv">
    <dt>插件 ID</dt><dd className="mono">{plugin.id}</dd>
    <dt>版本</dt><dd>{m.version}</dd>
    <dt>类型</dt><dd>{KIND_LABEL[m.kind]||m.kind}</dd>
    <dt>状态</dt><dd><Pill status={plugin.state}/>{health&&<> <Pill status={health.status}/></>}</dd>
    <dt>入口</dt><dd className="mono">{m.entry.command}{(m.entry.args||[]).length?" "+m.entry.args!.join(" "):""}</dd>
    <dt>数据目录</dt><dd className="mono">{m.data_dir||"—"}</dd>
    <dt>安装根</dt><dd className="mono">{plugin.root||"—"}</dd>
    <dt>能力</dt><dd>{(m.capabilities||[]).length?<span className="pl-caplist">{(m.capabilities||[]).map(c=><code key={c} className="pl-cap">{c}</code>)}</span>:"—"}</dd>
    <dt>依赖</dt><dd>{depRows.length?depRows.map(([k,v])=><div key={k} className="mono">{k}{v?`（要求 ${v}）`:""}</div>):"—"}</dd>
   </dl>
   {health&&health.missing.length>0&&<div className="pl-gaplist" role="alert">
    <strong>依赖缺口</strong>
    <ul>{health.missing.map((x,i)=><li key={i}>{x.dependency}{x.required?`（要求 ${x.required}）`:""}{x.reason?`：${x.reason}`:""}</li>)}</ul>
   </div>}
   {health&&!health.entry_exists&&<p className="pl-err" role="alert">入口文件不存在：sidecar 不可用。请核对安装包完整性或重新安装。</p>}
   {d?.capability_href&&reportHref(d.capability_href)&&<p className="pl-reportline"><ReportLink href={d.capability_href}/><span className="dim"> 报告由宿主同源地址提供，内容为该插件核验后的发行快照。</span></p>}
   {allHealth.error&&<p className="pl-err" role="alert">健康详情读取失败：{allHealth.error}</p>}
   {isReader&&d&&<section className="pl-reader" aria-label="Reader 健康">
    <h3>Reader 健康</h3>
    {!reader||!reader.reported
     ? <p className="dim">{reader?.reason||"sidecar 未上报健康语义：读取能力未知，不视为可用。"}</p>
     : <dl className="pl-kv">
        <dt>可读取</dt><dd>{reader.can_read==null?"未上报":reader.can_read?"是":"否"}{reader.can_read===false&&reader.reason?`（${reader.reason}）`:""}</dd>
        <dt>上报版本</dt><dd>{reader.version||"未上报"}</dd>
        <dt>最近成功读取</dt><dd>{bjTimeFull(reader.last_successful_read_at)}</dd>
        <dt>浏览器 provider</dt><dd>{reader.browser_provider||"未上报"}</dd>
        <dt>profile 标识</dt><dd className="mono">{reader.profile_id||"未上报"}</dd>
       </dl>}
   </section>}
   <div className="pl-actions-row">
    {busyState
     ? <button type="button" className="button" onClick={()=>onAction("disable")}>停用</button>
     : <button type="button" className="button" onClick={()=>onAction("enable")}>启用</button>}
    <button type="button" className="button" onClick={()=>onAction("upgrade")}>升级</button>
    <button type="button" className="button" onClick={()=>onAction("rollback")}>回滚</button>
    {isReader
     ? <button type="button" className="button" disabled title="必装 Reader 只能停用，不提供普通卸载">卸载（必装插件不可）</button>
     : <button type="button" className="button pl-danger" onClick={()=>onAction("uninstall")}>卸载</button>}
   </div>
  </div>
 </Sheet>;
}

/* ---- 管理清单 ---- */
export function PluginManager({reloadSignal,onChanged}:{reloadSignal?:number;onChanged?:()=>void}){
 const [rev,setRev]=useState(0);
 useEffect(()=>{setRev(v=>v+1)},[reloadSignal]);
 const {merged,error,loading}=usePlugins(rev);
 const [focus,setFocus]=useState("");
 const [pending,setPending]=useState<PendingAction|null>(null);
 const [installing,setInstalling]=useState(false);
 const [flash,setFlash]=useState<{kind:"ok"|"err";text:string}|null>(null);
 const gridRef=useRef<HTMLDivElement>(null);
 const mobile=useMobile();
 const {rows,page,count,setPage}=useFitPages(merged.length?merged:null,gridRef,()=>mobile?191:46,mobile);
 const focused=merged.find(x=>x.row.id===focus);
 function refresh(){setRev(v=>v+1);onChanged?.()}
 function onActionDone(reply:ActionReply|null,err:string){
  if(reply){
   if(reply.status==="missing_dependency"){
    const gaps=(reply.missing||[]).map(x=>x.dependency+(x.reason?`（${x.reason}）`:"")).join("、");
    setFlash({kind:"err",text:`未启用：缺依赖${gaps?` ${gaps}`:""}。缺口消除后重新启用。`});
   }else{
    setFlash({kind:"ok",text:"操作已执行，状态以重新读取为准。"});
   }
  }else if(err){setFlash({kind:"err",text:err})}
  refresh();
 }
 return <div className="pl-manager" ref={gridRef}>
  <div className="pl-toolbar" data-fit-fixed="1">
   <button type="button" className="button" onClick={()=>setInstalling(true)}>安装插件…</button>
   <button type="button" className="link-button" onClick={refresh}>重新读取</button>
  </div>
  {flash&&<p className={flash.kind==="err"?"pl-err":"pl-ok"} role={flash.kind==="err"?"alert":"status"}>{flash.text}</p>}
  {error&&<ErrorText text={error}/>}
  {loading&&!error&&<p role="status" className="dim">正在读取插件清单…</p>}
  {!loading&&!error&&!merged.length&&<p className="dim">宿主还没有登记任何插件。必装 Reader 缺失时，采集与读取能力不可用——可用「安装插件」登记本地发行文件或目录。</p>}
  {merged.length>0&&!mobile&&<table className="tbl pl-table" data-fit-rows="1" aria-label="插件清单">
   <colgroup><col style={{width:"24%"}}/><col style={{width:"9%"}}/><col style={{width:"12%"}}/><col style={{width:"12%"}}/><col style={{width:"16%"}}/><col/></colgroup>
   <thead><tr>{["插件","版本","类型","状态","健康","操作"].map(h=><th key={h} scope="col">{h}</th>)}</tr></thead>
   <tbody>{rows.map(({row,health})=><tr key={row.id}>
    <td><button type="button" className="link-button" onClick={()=>setFocus(row.id)}>{row.manifest.display_name||row.id} ›</button><small className="dim mono pl-subid">{row.id}</small></td>
    <td className="mono">{row.manifest.version}</td>
    <td>{KIND_LABEL[row.manifest.kind]||row.manifest.kind}</td>
    <td><Pill status={row.state}/></td>
    <td>{health?<Pill status={health.status}/>:<span className="dim">—</span>}</td>
    <td className="pl-ops">
     <button type="button" className="link-button" onClick={()=>setPending({action:row.state==="enabled"?"disable":"enable",plugin:row})}>{row.state==="enabled"?"停用":"启用"}</button>
     <button type="button" className="link-button" onClick={()=>setFocus(row.id)}>详情</button>
     <ReportLink href={health?.capability_href}/>
    </td>
   </tr>)}</tbody>
  </table>}
  {merged.length>0&&mobile&&<div className="pl-cards" data-fit-rows="1">{rows.map(({row,health})=><article key={row.id} className="pl-card">
   <header><strong>{row.manifest.display_name||row.id}</strong><Pill status={row.state}/></header>
   <dl className="pl-kv">
    <dt>版本</dt><dd className="mono">{row.manifest.version}</dd>
    <dt>类型</dt><dd>{KIND_LABEL[row.manifest.kind]||row.manifest.kind}</dd>
    <dt>健康</dt><dd>{health?<Pill status={health.status}/>:<span className="dim">—</span>}</dd>
    <dt>插件 ID</dt><dd className="mono">{row.id}</dd>
   </dl>
   <div className="pl-actions-row">
    <button type="button" className="link-button" onClick={()=>setPending({action:row.state==="enabled"?"disable":"enable",plugin:row})}>{row.state==="enabled"?"停用":"启用"}</button>
    <button type="button" className="link-button" onClick={()=>setFocus(row.id)}>详情与操作 ›</button>
    <ReportLink href={health?.capability_href}/>
   </div>
  </article>)}</div>}
  <FitArea/><Pager n={page} count={count} go={setPage} label="插件"/>
  {focused&&<DetailSheet plugin={focused.row} health={focused.health} close={()=>setFocus("")}
   onAction={a=>{setFocus("");setPending({action:a,plugin:focused.row})}}/>}
  {pending&&<ActionDialog pending={pending} close={()=>setPending(null)} onDone={(r,e)=>{setPending(null);onActionDone(r,e)}}/>}
  {installing&&<Sheet title="安装插件" close={()=>setInstalling(false)}>
   <InstallForm onDone={()=>refresh()}/>
  </Sheet>}
 </div>;
}

/* ---- 能力状态 ----
   宿主首版没有独立能力端点与运行时授予状态机（实现侧注释二）；
   能力条目从插件健康推导:启用且 healthy/sidecar 在 = 可用,缺依赖/sidecar 缺失 = 受影响,
   停用 = 不可用。推导性质在表头明示,不把推导伪装成宿主上报。 */
export function deriveCapabilities(rows:{row:PluginRow;health?:PluginHealth}[]):Capability[]{
 const out:Capability[]=[];
 for(const {row,health} of rows){
  for(const cap of row.manifest?.capabilities||[]){
   let state="unavailable";let reason="";
   if(row.state==="enabled"){
    if(health?.status==="healthy"){state="available";reason="";}
    else if(health?.status==="missing_dependency"){
     state="degraded";
     reason="缺依赖 "+(health.missing||[]).map(m=>m.dependency+(m.required?`（要求 ${m.required}）`:"")+(m.reason?`：${m.reason}`:"")).join("、");
    }else if(health){state="degraded";reason="sidecar 入口缺失或不可用";}
   }else{
    reason="插件已停用";
   }
   out.push({id:cap,label:CAP_LABEL[cap]||cap,state,reason,plugin:row.id,since:null,roles:[]});
  }
 }
 return out;
}
export function CapabilityList(){
 const [rev,setRev]=useState(0);
 const {merged,error,loading}=usePlugins(rev);
 const gridRef=useRef<HTMLDivElement>(null);
 const mobile=useMobile();
 const items=useMemo(()=>loading||error?null:deriveCapabilities(merged),[merged,loading,error]);
 const hrefByPlugin=useMemo(()=>new Map(merged.map(x=>[x.row.id,x.health?.capability_href||null])),[merged]);
 const {rows,page,count,setPage}=useFitPages(items,gridRef,()=>mobile?158:46,mobile);
 if(error)return <div className="pl-caps"><p className="pl-err" role="alert">能力状态读取失败：{error}</p><button type="button" className="link-button" onClick={()=>setRev(v=>v+1)}>重新读取</button></div>;
 if(loading||items===null)return <p role="status" className="dim">正在读取能力状态…</p>;
 return <div className="pl-caps" ref={gridRef}>
  <p className="dim" data-fit-fixed="1">能力状态由插件健康推导（宿主尚无独立能力端点与授予状态机，实现侧注释二）；「受影响」按缺依赖与 sidecar 缺失如实标注。</p>
  {!items.length&&<p className="dim">宿主未登记任何带能力声明的插件。 Reader 与平台适配插件启用后，这里列出各项业务能力。</p>}
  {!mobile&&!!items.length&&<table className="tbl pl-table" data-fit-rows="1" aria-label="能力状态">
   <colgroup><col style={{width:"20%"}}/><col style={{width:"13%"}}/><col style={{width:"22%"}}/><col/><col style={{width:"13%"}}/></colgroup>
   <thead><tr>{["能力","状态","受影响岗位","原因","来源插件"].map(h=><th key={h} scope="col">{h}</th>)}</tr></thead>
   <tbody>{rows.map(c=><tr key={c.id}>
    <td>{c.label}<small className="dim mono pl-subid">{c.id}</small></td>
    <td><Pill status={c.state} title={c.since?`状态跃迁于 ${bjTimeFull(c.since)}`:undefined}/></td>
    <td>{c.roles&&c.roles.length?c.roles.join("、"):"—"}</td>
    <td>{c.reason||(c.state==="available"?"—":"宿主未给出原因")}</td>
    <td className="mono">{c.plugin||"—"}{" "}<ReportLink href={hrefByPlugin.get(c.plugin||"")}/></td>
   </tr>)}</tbody>
  </table>}
  {mobile&&!!items.length&&<div className="pl-cards" data-fit-rows="1">{rows.map(c=><article key={c.id} className="pl-card">
   <header><strong>{c.label}</strong><Pill status={c.state}/></header>
   <dl className="pl-kv">
    <dt>受影响岗位</dt><dd>{c.roles&&c.roles.length?c.roles.join("、"):"—"}</dd>
    <dt>原因</dt><dd>{c.reason||(c.state==="available"?"—":"宿主未给出原因")}</dd>
    <dt>来源插件</dt><dd className="mono">{c.plugin||"—"}</dd>
    <dt>能力 ID</dt><dd className="mono">{c.id}</dd>
   </dl>
   {(hrefByPlugin.get(c.plugin||""))&&<div className="pl-actions-row"><ReportLink href={hrefByPlugin.get(c.plugin||"")}/></div>}
  </article>)}</div>}
  <FitArea/><Pager n={page} count={count} go={setPage} label="能力"/>
 </div>;
}

/* ---- 审计 ---- */
export function AuditList(){
 const [rev,setRev]=useState(0);
 const {data,error}=useRead<{audit:AuditRow[]}>("/api/plugins/audit",rev);
 const gridRef=useRef<HTMLDivElement>(null);
 const mobile=useMobile();
 const items=data?.audit||null;
 const {rows,page,count,setPage}=useFitPages(items,gridRef,()=>mobile?217:46,mobile);
 if(error)return <div className="pl-audit"><p className="pl-err" role="alert">审计读取失败：{error}</p><button type="button" className="link-button" onClick={()=>setRev(v=>v+1)}>重新读取</button></div>;
 if(!items)return <p role="status" className="dim">正在读取审计记录…</p>;
 const ver=(r:AuditRow)=>{
  const from=r.old_version||"—";
  const to=r.new_version||"—";
  return from===to?from:`${from} → ${to}`;
 };
 return <div className="pl-audit" ref={gridRef}>
  {!items.length&&<p className="dim">还没有插件生命周期审计记录。</p>}
  {!mobile&&!!items.length&&<table className="tbl pl-table" data-fit-rows="1" aria-label="插件审计">
   <colgroup><col style={{width:"13%"}}/><col style={{width:"24%"}}/><col style={{width:"10%"}}/><col style={{width:"17%"}}/><col style={{width:"11%"}}/><col/></colgroup>
   <thead><tr>{["时间","插件","动作","版本","结果","说明"].map(h=><th key={h} scope="col">{h}</th>)}</tr></thead>
   <tbody>{rows.map((r,i)=><tr key={i}>
    <td className="time">{bjTimeShort(r.at)}</td>
    <td className="mono">{r.plugin_id}</td>
    <td>{ACTION_LABEL[r.action]||r.action}</td>
    <td className="mono">{ver(r)}</td>
    <td><Pill status={r.result}/></td>
    <td>{r.error||"—"}</td>
   </tr>)}</tbody>
  </table>}
  {mobile&&!!items.length&&<div className="pl-cards" data-fit-rows="1">{rows.map((r,i)=><article key={i} className="pl-card">
   <header><strong>{ACTION_LABEL[r.action]||r.action} · {r.plugin_id}</strong><Pill status={r.result}/></header>
   <dl className="pl-kv">
    <dt>时间</dt><dd>{bjTimeFull(r.at)}</dd>
    <dt>版本</dt><dd className="mono">{ver(r)}</dd>
    <dt>操作者</dt><dd>{r.actor}</dd>
    <dt>说明</dt><dd>{r.error||"—"}</dd>
   </dl>
  </article>)}</div>}
  <FitArea/><Pager n={page} count={count} go={setPage} label="审计"/>
 </div>;
}
