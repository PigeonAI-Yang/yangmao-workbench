import React,{useCallback,useEffect,useLayoutEffect,useMemo,useRef,useState} from "react";
import {Pager} from "./controls";

// 每日创作清单：编排台账页。清单字段可编辑（题目/方向/素材/载体/门禁/配额），
// 执行状态与效果字段只读——全部由底层稿件、审核、交接、排期、回踩对象实时推导。
// 冲突处理遵循 CTO 方案：409 时保留输入并重新读取服务器版本，由用户显式选择
// 放弃或在新版本上重放，页面不提供静默强制覆盖。
// 布局遵循站主 2026-12-06 裁定（docs/ui/workbench-ia-20261201.md）：
// 表格宽度贴合容器、禁止任何滚动，可用高度放不下时按实测高度翻页，表头固定；
// 不使用折叠式交互，配额判定区为常显表式布局。
// 2026-12-07（item 128）：字段类型体系——编辑器全部由字段注册表驱动：
// enum 用键盘可操作的弹出列表，text 用输入框，materials 用令牌化输入并实时规范化；
// 注册表优先消费服务端 field_schema 元数据，缺失时回退到 CTO 冻结的同形状冻结表。
// 未知历史枚举值原样展示并标 invalid，编辑时只允许选规范值；保存其他字段不覆盖它。

type DraftRef={fact:string;channel:string;revision:number};
type ScheduleRef={job_id:number;due_at?:string;state:string;note?:string};
type Row={
 plan_item_id?:string;plan_item_version?:number;request_key:string;
 priority:string;format:string;section:string;title:string;direction:string;
 materials:string[];carrier:string;gate?:string;withdrawn:boolean;superseded_by?:string|null;
 last_event?:string;entered_by?:string;entered_at?:string;
 derived_state?:string;next_role?:string|null;draft?:DraftRef|null;schedule?:ScheduleRef|null;
 permalink?:string;effect?:{state:string;metrics?:unknown}|null;unknown_reason?:string|null;
 evidence?:unknown[];pending?:boolean;
};
type Plan={day:string;quotas?:Record<string,unknown>;items:Row[];page:{total:number};field_schema?:FieldSchema};
type Conflict={key:string;server:Row;local:Row;baseVersion:number;message:string};

// 字段注册表：与服务端 GET /creative-plan 响应里的 field_schema 同形状（CTO 12-07 冻结）。
// 服务端未提供时以这份冻结表回退；提供后整体替换（含 version），前端不改写值语义。
type SchemaLayout={width_weight?:number;min_width_px?:number;mobile_span?:1|2};
type SchemaField={
 key:string;type:"enum"|"text"|"materials"|"system";editable:boolean;required?:boolean;
 options?:{value:string;label:string}[];max_length?:number;max_items?:number;
 pattern?:string;validation_kind?:string;layout?:SchemaLayout;
};
type FieldSchema={version:number;fields:SchemaField[]};
// 布局契约（CTO 12-07 裁定）：width_weight 决定桌面列宽占比，min_width_px 是窄宽下限，
// mobile_span 决定移动卡片占 1 列还是整行。缺省键用通用默认值，不新增第二套散落配置。
// 这里的回填值就是现有 14 列视觉调优结果，服务端 schema 落地后同名回填。
const LAYOUT_DEFAULTS:Record<string,Required<SchemaLayout>>={
 priority:{width_weight:5.5,min_width_px:52,mobile_span:1},
 format:{width_weight:6,min_width_px:56,mobile_span:1},
 section:{width_weight:4.5,min_width_px:48,mobile_span:1},
 title:{width_weight:13,min_width_px:110,mobile_span:2},
 direction:{width_weight:12,min_width_px:100,mobile_span:2},
 materials:{width_weight:8.5,min_width_px:84,mobile_span:2},
 carrier:{width_weight:4.5,min_width_px:48,mobile_span:1},
 gate:{width_weight:7,min_width_px:72,mobile_span:2},
 body:{width_weight:7,min_width_px:72,mobile_span:1},
 next_role:{width_weight:6,min_width_px:60,mobile_span:1},
 schedule:{width_weight:9.5,min_width_px:90,mobile_span:2},
 state:{width_weight:6,min_width_px:60,mobile_span:1},
 entered_by:{width_weight:6,min_width_px:60,mobile_span:1},
 op:{width_weight:4.5,min_width_px:52,mobile_span:1},
};
const GENERIC_LAYOUT:Required<SchemaLayout>={width_weight:7,min_width_px:70,mobile_span:1};

function layoutFor(key:string,layout?:SchemaLayout):Required<SchemaLayout>{
 const d=LAYOUT_DEFAULTS[key]||GENERIC_LAYOUT;
 return {
  width_weight:layout&&layout.width_weight!=null?layout.width_weight:d.width_weight,
  min_width_px:layout&&layout.min_width_px!=null?layout.min_width_px:d.min_width_px,
  mobile_span:layout&&layout.mobile_span!=null?layout.mobile_span:d.mobile_span,
 };
}

const FALLBACK_SCHEMA:FieldSchema={
 version:1,
 fields:[
  {key:"priority",type:"enum",editable:true,required:true,options:["P0","P1","P2","-"].map(v=>({value:v,label:v}))},
  {key:"format",type:"enum",editable:true,required:true,options:["短帖","日报","长文"].map(v=>({value:v,label:v}))},
  {key:"section",type:"enum",editable:true,required:true,options:["X","日报","网站"].map(v=>({value:v,label:v}))},
  {key:"carrier",type:"enum",editable:true,required:true,options:["X","日报","网站"].map(v=>({value:v,label:v}))},
  {key:"title",type:"text",editable:true,required:true,max_length:200},
  {key:"direction",type:"text",editable:true,required:false,max_length:2000},
  {key:"materials",type:"materials",editable:true,required:false,max_items:20},
  {key:"gate",type:"text",editable:true,required:false,max_length:500},
 ],
};

// 展示层属性（标签、列宽类、长文标记、移动端占宽）属于前端职责，不进服务端元数据。
const PRESENTATION:Record<string,{label:string;cls:string;long?:boolean}>={
 priority:{label:"优先级",cls:"cp-c-priority"},
 format:{label:"文体",cls:"cp-c-format"},
 section:{label:"分区",cls:"cp-c-section"},
 title:{label:"选题题目",cls:"cp-c-title",long:true},
 direction:{label:"内容方向",cls:"cp-c-direction",long:true},
 materials:{label:"素材卡",cls:"cp-c-materials",long:true},
 carrier:{label:"载体",cls:"cp-c-carrier"},
 gate:{label:"核验门禁",cls:"cp-c-gate",long:true},
 body:{label:"正文",cls:"cp-c-body"},
 next_role:{label:"下一岗位",cls:"cp-c-next"},
 schedule:{label:"发布排期",cls:"cp-c-schedule"},
 state:{label:"自动状态",cls:"cp-c-state"},
 entered_by:{label:"填单人",cls:"cp-c-entered"},
 op:{label:"操作",cls:"cp-c-op"},
};
const SYSTEM_FIELDS=["body","next_role","schedule","state","entered_by","op"];

type Col={field:string;label:string;cls:string;editable:boolean;long?:boolean;weight:number;span:1|2};

// 药丸语义色：优先级红/琥珀按值，文体中性灰；编辑器选项与网格单元格共用同一套映射。
function chipTone(field:string,value:string){
 if(field==="priority")return value==="P0"?"red":value==="P1"?"amber":"";
 if(field==="format")return "format";
 return "";
}

const stateText:Record<string,string>={planned:"已列单",drafting:"已成稿待核",needs_changes:"待修改",approved:"已签发",in_delivery:"交付中",delivered:"已交接",scheduled:"已排期",publish_unknown:"待对账",published:"已发布",withdrawn:"已撤题"};
// 素材卡号格式：实测现网为 C-/P- + 日期(8 位) + 序号(2-3 位)。客户端按此给出录入提示，
// 服务端校验是最终裁决，这里只做录入期防错。
const MATERIAL_RE=/^[CP]-\d{8}-\d{2,3}$/;

// 行成本以像素计：桌面每行 34px（展开 102px），移动端为卡片网格，实测约 250px 起。
// 分页贪心填充，一行放不下整行顺延下一页，绝不溢出滚动。
const ROW_H=34,EXPAND_COST=102,HEAD_H=28,PAGER_H=30,MOBILE_ROW=316,MOBILE_EXPAND_EXTRA=150;

function writingUrl(date:string,row:Row){
 if(!row.draft)return "";
 const q=new URLSearchParams({view:"write",date,channel:row.draft.channel,fact:row.draft.fact});
 return "?"+q.toString();
}
function materialUrl(date:string,id:string){
 const q=new URLSearchParams({view:"write",date,fact:id});
 return "?"+q.toString();
}
async function api<T=unknown>(url:string,init?:RequestInit):Promise<T>{
 const r=await fetch(url,init);
 const x=await r.json().catch(()=>({})) as {error?:string}&Record<string,unknown>;
 if(!r.ok){
  const err=Object.assign(new Error(x.error||"请求失败"),{status:r.status,body:x});
  throw err;
 }
 return x as T;
}
const newKey=()=>`k${Date.now().toString(36)}${Math.random().toString(36).slice(2,8)}`;

function useMedia(query:string){
 const [on,setOn]=useState(()=>typeof window!=="undefined"&&window.matchMedia(query).matches);
 useEffect(()=>{
  const mq=window.matchMedia(query);
  const fn=()=>setOn(mq.matches);
  fn();
  mq.addEventListener("change",fn);
  return ()=>mq.removeEventListener("change",fn);
 },[query]);
 return on;
}

// 编辑器统一收进锚定单元格的浮层：fixed 定位不被单元格 overflow 裁切，
// 贴边翻转、不出视口。浮层外按下提交，Esc 由具体编辑器处理。
function Popover({anchor,children,onOutside}:{
 anchor:{left:number;top:number;width:number;height:number}|null;
 children:React.ReactNode;onOutside:()=>void;
}){
 const ref=useRef<HTMLDivElement>(null);
 // 首帧即按锚点算出近似位置（不隐藏元素，子编辑器 mount 时 focus 才有效），
 // 绘制前的 layout effect 再按实测宽高精确校正，用户看不到跳动。
 const guess=(a:{left:number;top:number;width:number;height:number}|null)=>{
  if(!a)return {left:8,top:8,maxH:320};
  const vw=window.innerWidth,vh=window.innerHeight;
  const wEst=300,hEst=220;
  const left=Math.min(a.left,Math.max(8,vw-wEst-8));
  let top=a.top+a.height+2;
  if(top+hEst>vh-8&&a.top-hEst-2>=8)top=a.top-hEst-2;
  return {left,top,maxH:Math.max(120,vh-16)};
 };
 const [pos,setPos]=useState(()=>guess(anchor));
 useEffect(()=>{
  const fn=(e:MouseEvent)=>{
   if(ref.current&&!ref.current.contains(e.target as Node))onOutside();
  };
  document.addEventListener("mousedown",fn,true);
  return ()=>document.removeEventListener("mousedown",fn,true);
 },[onOutside]);
 useLayoutEffect(()=>{
  const el=ref.current;
  if(!el||!anchor)return;
  const w=el.offsetWidth,h=el.offsetHeight;
  const vw=window.innerWidth,vh=window.innerHeight;
  const left=Math.min(anchor.left,Math.max(8,vw-w-8));
  let top=anchor.top+anchor.height+2;
  if(top+h>vh-8){
   const above=anchor.top-h-2;
   if(above>=8)top=above;
   else top=Math.max(8,vh-h-8);
  }
  setPos(p=>p.left===left&&p.top===top?p:{left,top,maxH:Math.max(120,vh-16)});
 },[anchor]);
 return <div ref={ref} className="cp-edpop" style={{left:pos.left,top:pos.top,maxHeight:pos.maxH}} role="dialog"
  onClick={e=>e.stopPropagation()} onDoubleClick={e=>e.stopPropagation()}>{children}</div>;
}

type CommitResult=string|null; // 字符串=校验错误（编辑器保持打开）；null=已提交或无改动
type EditorProps={
 field:SchemaField;row:Row;draftOverride?:string|null;serverError?:string|null;
 commit:(draft:string|string[])=>CommitResult;cancel:()=>void;nav:(dir:1|-1,draft:string|string[])=>void;
 report?:(draft:string|string[])=>void;
};

function TextEditor({field,row,draftOverride,serverError,commit,cancel,nav,report}:EditorProps){
 const key=field.key as "priority"|"format"|"section"|"title"|"direction"|"carrier"|"gate";
 const initial=draftOverride!=null?draftOverride:(row[key]||"");
 const ref=useRef<HTMLInputElement>(null);
 const [val,setVal]=useState(initial);
 useEffect(()=>{const el=ref.current;if(el){el.focus();el.select()}},[]);
 useEffect(()=>{report&&report(val)},[val,report]);
 return <>
  <input ref={ref} className="cp-edit-input" value={val} maxLength={field.max_length}
   aria-label={field.key} onChange={e=>setVal(e.target.value)}
   onKeyDown={e=>{
    if(e.key==="Enter"){e.preventDefault();commit(val)}
    if(e.key==="Escape"){e.preventDefault();cancel()}
    if(e.key==="Tab"){e.preventDefault();nav(e.shiftKey?-1:1,val)}
   }}/>
  {serverError&&<p className="cp-edit-error" role="alert">{serverError}</p>}
  {field.max_length!=null&&<p className="cp-edit-hint">{val.length}/{field.max_length}</p>}
 </>;
}

function EnumEditor({field,row,draftOverride,serverError,commit,cancel,nav}:EditorProps){
 const key=field.key as "priority"|"format"|"section"|"carrier";
 const current=draftOverride!=null?draftOverride:(row[key]||"");
 const opts=field.options||[];
 const valid=opts.some(o=>o.value===current);
 const [active,setActive]=useState(()=>{
  const i=opts.findIndex(o=>o.value===current);
  return i>=0?i:0;
 });
 const boxRef=useRef<HTMLDivElement>(null);
 useEffect(()=>{boxRef.current?.focus()},[]);
 const doCommit=(i:number)=>{if(opts[i])commit(opts[i].value)};
 return <div ref={boxRef} className="cp-edpop-list slim" tabIndex={-1} role="listbox" aria-label={field.key}
  onKeyDown={e=>{
   if(e.key==="ArrowDown"){e.preventDefault();setActive(a=>(a+1)%opts.length)}
   if(e.key==="ArrowUp"){e.preventDefault();setActive(a=>(a-1+opts.length)%opts.length)}
   if(e.key==="Enter"){e.preventDefault();doCommit(active)}
   if(e.key==="Escape"){e.preventDefault();cancel()}
   if(e.key==="Tab"){e.preventDefault();nav(e.shiftKey?-1:1,opts[active]?opts[active].value:current)}
  }}>
  {opts.map((o,i)=>{
   const tone=chipTone(field.key,o.value);
   const chipCls="cp-chip"+(tone==="red"?" red":tone==="amber"?" amber":tone==="format"?" cp-chip-format":"");
   return <button key={o.value} type="button" role="option" aria-selected={o.value===current}
   className={"cp-opt"+(i===active?" active":"")+(o.value===current?" sel":"")}
   onMouseEnter={()=>setActive(i)}
   onMouseDown={e=>e.preventDefault()}
   onClick={()=>doCommit(i)}
  ><span className={chipCls}>{o.label}</span>{o.value===current&&<span className="cp-opt-mark">当前</span>}</button>;
  })}
  {!valid&&current&&<p className="cp-edit-hint">现值「{current}」不在规范枚举内，选择下方规范值即修复。</p>}
  {serverError&&<p className="cp-edit-error" role="alert">{serverError}</p>}
 </div>;
}

function MaterialsEditor({field,row,draftOverride,serverError,commit,cancel,nav,report}:EditorProps){
 const initial=draftOverride!=null?draftOverride.split(/[,，\s]+/).map(s=>s.trim()).filter(Boolean):(row.materials||[]);
 const [chips,setChips]=useState<string[]>(initial);
 const [input,setInput]=useState("");
 const [err,setErr]=useState("");
 const [warn,setWarn]=useState("");
 const ref=useRef<HTMLInputElement>(null);
 useEffect(()=>{ref.current?.focus()},[]);
 useEffect(()=>{
  const rest=input.split(/[,,\s]+/).map(s=>s.trim()).filter(Boolean);
  const seen=new Set<string>();const merged:string[]=[];
  for(const t of [...chips,...rest]){const v=t.trim();if(v&&!seen.has(v)){seen.add(v);merged.push(v)}}
  report&&report(merged);
 },[chips,input,report]);
 const maxItems=field.max_items||20;
 // 校验契约（CTO 12-07 裁定）：服务端是最终裁决者。schema 下发 pattern 时编译为阻断校验；
 // 下发前本地正则只作录入期预警（warning），不构成拒绝提交的依据。
 const schemaRe=(()=>{try{return field.pattern?new RegExp(field.pattern):null}catch{return null}})();
 const warnings=(list:string[])=>{
  if(schemaRe)return "";
  const bad=list.filter(t=>!MATERIAL_RE.test(t));
  if(bad.length)return `卡号格式存疑：${bad.slice(0,3).join("、")}${bad.length>3?" 等":""}（现网形如 C-20261206-01；仅提示，不阻止保存）`;
  return "";
 };
 const problems=(list:string[])=>{
  if(schemaRe){
   const bad=list.filter(t=>!schemaRe.test(t));
   if(bad.length)return `不符合服务端校验规则：${bad.slice(0,3).join("、")}${bad.length>3?" 等":""}`;
  }
  if(list.length>maxItems)return `超过上限 ${maxItems} 张`;
  return "";
 };
 // 规范化：trim、按首次出现去重；服务端再做最终裁决，这里是录入期防错。
 const normalize=(list:string[])=>{
  const seen=new Set<string>();const out:string[]=[];
  for(const t of list){
   const v=t.trim();
   if(v&&!seen.has(v)){seen.add(v);out.push(v)}
  }
  return out;
 };
 const problem=problems(chips);
 const addTokens=(text:string)=>{
  const parts=text.split(/[,，\s]+/).map(s=>s.trim()).filter(Boolean);
  if(!parts.length)return;
  setChips(cs=>{
   const next=normalize([...cs,...parts]);
   setErr(problems(next));
   setWarn(warnings(next));
   return next;
  });
 };
 const onInput=(v:string)=>{
  if(/[,，\s]/.test(v)){
   const keep=v.replace(/[,，\s]+/g," ").trim().split(" ").filter(Boolean);
   // 最后一个片段未加分隔符时保留在输入框里
   const endsSep=/[,，\s]$/.test(v);
   const emit=endsSep?keep:keep.slice(0,-1);
   addTokens(emit.join(","));
   setInput(endsSep?"":keep[keep.length-1]||"");
  }else setInput(v);
 };
 // 阻断只看 problems()（schema pattern/数量上限）；warnings() 仅提示不阻止提交。
 const finish=(draftOut:string[])=>{
  const merged=normalize([...chips,...draftOut]);
  const p=problems(merged);
  if(p){setErr(p);return}
  commit(merged);
 };
 return <>
  <div className="cp-tokens">
   {chips.map((t,i)=><span key={t+i} className={"cp-token"+(MATERIAL_RE.test(t)?"":" bad")} title={MATERIAL_RE.test(t)?t:`${t}：卡号格式不符`}>
    {t}<button type="button" aria-label={`移除 ${t}`} onMouseDown={e=>e.preventDefault()}
     onClick={()=>{setChips(cs=>cs.filter((_,x)=>x!==i));setErr("");setWarn("")}}>×</button>
   </span>)}
   <input ref={ref} className="cp-edit-input cp-token-input" value={input}
    aria-label="素材卡号输入" placeholder="逗号或空格分隔"
    onChange={e=>onInput(e.target.value)}
    onKeyDown={e=>{
     if(e.key==="Backspace"&&!input&&chips.length){setChips(cs=>cs.slice(0,-1));setErr("");setWarn("")}
     if(e.key==="Enter"){
      e.preventDefault();
      const rest=input.split(/[,，\s]+/).map(s=>s.trim()).filter(Boolean);
      finish(rest);
     }
     if(e.key==="Escape"){e.preventDefault();cancel()}
     if(e.key==="Tab"){
      e.preventDefault();
      const rest=input.split(/[,，\s]+/).map(s=>s.trim()).filter(Boolean);
      const merged=normalize([...chips,...rest]);
      if(problems(merged)){setErr(problems(merged));return}
      nav(e.shiftKey?-1:1,merged);
     }
    }}/>
  </div>
  <p className="cp-edit-hint">规范结果：{normalize(chips).join(", ")||"（空）"} · {chips.length}/{maxItems} 张</p>
  {warn&&!err&&<p className="cp-edit-warn">{warn}</p>}
  {err&&<p className="cp-edit-error" role="alert">{err}</p>}
  {serverError&&<p className="cp-edit-error" role="alert">{serverError}</p>}
 </>;
}

// 编辑器分发：不再按字段名散落判断，类型来自注册表。
function CellEditor(props:EditorProps&{anchor:{left:number;top:number;width:number;height:number}|null}){
 const {anchor,field,...rest}=props;
 const commitRef=useRef(rest.commit);
 commitRef.current=rest.commit;
 const draftRef=useRef<string|string[]|null>(null);
 const inner=field.type==="enum"
  ?<EnumEditor {...rest} field={field} commit={d=>{draftRef.current=d;return rest.commit(d)}}/>
  :field.type==="materials"
  ?<MaterialsEditor {...rest} field={field} commit={d=>{draftRef.current=d;return rest.commit(d)}} report={d=>{draftRef.current=d}}/>
  :<TextEditor {...rest} field={field} commit={d=>{draftRef.current=d;return rest.commit(d)}} report={d=>{draftRef.current=d}}/>;
 return <Popover anchor={anchor} onOutside={()=>{
  // 浮层外按下等价于提交当前草稿；草稿为空（未触碰）时安全取消。
  if(draftRef.current!=null)rest.commit(draftRef.current);
  else rest.cancel();
 }}>{inner}</Popover>;
}

export function CreativePlan({date}:{date:string}){
 const [items,setItems]=useState<Row[]|null>(null);
 const [quotas,setQuotas]=useState<Record<string,unknown>>({});
 const [schema,setSchema]=useState<FieldSchema>(FALLBACK_SCHEMA);
 const [expanded,setExpanded]=useState<Record<string,boolean>>({});
 const [total,setTotal]=useState(0);
 const [error,setError]=useState("");
 const [notice,setNotice]=useState("");
 const [actor,setActor]=useState(()=>localStorage.getItem("cp-actor")||"哈基米");
 const [conflicts,setConflicts]=useState<Conflict[]>([]);
 const [side,setSide]=useState<Row|null>(null);
 const [sideHistory,setSideHistory]=useState<unknown[]|null>(null);
 const [editCell,setEditCell]=useState<{key:string;field:string}|null>(null);
 // 服务端校验驳回后重开编辑器：带草稿与服务端原文。
 const [editDraft,setEditDraft]=useState<string|null>(null);
 const [cellError,setCellError]=useState<{key:string;field:string;msg:string}|null>(null);
 const [anchorRect,setAnchorRect]=useState<{left:number;top:number;width:number;height:number}|null>(null);
 const [pageBudget,setPageBudget]=useState(220);
 const [page,setPage]=useState(0);
 const gridRef=useRef<HTMLDivElement>(null);
 const bases=useRef<Record<string,number>>({});
 const saving=useRef<Promise<unknown>>(Promise.resolve());
 const creating=useRef<Set<string>>(new Set());
 const editingRef=useRef(0);
 const mobile=useMedia("(max-width:720px)");

 // 有编辑器开着就暂停静默刷新，避免打断输入。
 useEffect(()=>{
  editingRef.current+=editCell?1:0;
  return ()=>{editingRef.current-=editCell?1:0};
 },[editCell]);

 const applyPlan=useCallback((x:Plan)=>{
  setItems(rs=>{
   // 服务端行覆盖同名行；本地未创建的 pending 行保留在尾部。
   const pend=(rs||[]).filter(r=>r.pending);
   return [...x.items,...pend.filter(p=>!x.items.some(s=>s.request_key===p.request_key))];
  });
  setQuotas(x.quotas||{});
  setTotal(x.page?.total??x.items.length);
  if(x.field_schema&&Array.isArray(x.field_schema.fields)&&x.field_schema.fields.length)setSchema(x.field_schema);
  for(const r of x.items)if(r.plan_item_id)bases.current[r.request_key]=r.plan_item_version||1;
 },[]);
 const refresh=useCallback(()=>api<Plan>(`/api/days/${date}/creative-plan?limit=500`).then(x=>{applyPlan(x);setError("")}).catch(e=>setError(String((e as Error).message))),[date,applyPlan]);
 useEffect(()=>{setItems(null);setConflicts([]);setSide(null);bases.current={};setPage(0);refresh()},[refresh]);
 // 自动状态由底层对象推导，产线其他岗位在别处推进后这里要跟上；
 // 只在用户没有正在编辑、没有待处理冲突时静默刷新，避免打断输入。
 useEffect(()=>{
  const t=setInterval(()=>{if(!editingRef.current&&!conflicts.length)refresh()},30000);
  return ()=>clearInterval(t);
 },[refresh,conflicts.length]);

 // 写操作串行化：连续快速编辑多个单元格不会互相踩版本。
 const queueSave=useCallback((fn:()=>Promise<void>)=>{
  saving.current=saving.current.then(fn,fn);
 },[]);

 const saveRows=useCallback(async(rows:Row[],reason:string,quotasPatch?:Record<string,unknown>)=>{
  if(!actor.trim())throw new Error("请先填写操作人姓名再保存");
  localStorage.setItem("cp-actor",actor);
  const payload={
   actor:actor.trim(),
   base_versions:{...bases.current},
   quotas:quotasPatch||{},
   items:rows.map(r=>({
    request_key:r.request_key,priority:r.priority,format:r.format,section:r.section,
    title:r.title,direction:r.direction,materials:r.materials,carrier:r.carrier,
    gate:r.gate||null,withdrawn:!!r.withdrawn,superseded_by:r.superseded_by||null,
   })),
   reason,
  };
  await api(`/api/days/${date}/creative-plan`,{method:"PUT",headers:{"Content-Type":"application/json"},body:JSON.stringify(payload)});
 },[actor,date]);

 const persist=useCallback((row:Row,field?:string)=>{
  queueSave(async()=>{
   try{
    await saveRows([row],`清单行编辑（${row.title||row.request_key}）`);
    await refresh();
    setNotice("已保存");
   }catch(e){
    const err=e as Error&{status?:number};
    if(err.status===409){
     try{
      const fresh=await api<Plan>(`/api/days/${date}/creative-plan?limit=500`);
      applyPlan(fresh);setError("");
      const server=fresh.items.find(x=>x.request_key===row.request_key);
      if(server){
       setConflicts(cs=>[...cs.filter(c=>c.key!==row.request_key),{key:row.request_key,server,local:{...row},baseVersion:server.plan_item_version||1,message:err.message}]);
       setNotice("保存冲突：该行已被更新，你的输入保留在下方待处理");
       return;
      }
     }catch{/* 读取失败时落到通用提示 */}
     setNotice(`保存失败：${err.message}`);
    }else{
     // 校验类驳回：回滚乐观值、重开编辑器并回显服务端原文。
     try{await refresh()}catch{/* 刷新失败也照常提示 */}
     if(field){
      const draft=field==="materials"?(row.materials||[]).join(", "):(row[field as keyof Row] as string)||"";
      setEditDraft(draft);
      setCellError({key:row.request_key,field,msg:err.message});
      setEditCell({key:row.request_key,field});
     }
     setNotice(`保存失败：${err.message}`);
    }
   }
  });
 },[saveRows,refresh,applyPlan,date]);

 // 长文本列单击切换展开/收回：展开格允许换行显示更多内容（高度有上限，全文看悬停提示），
 // 收回恢复单行截断。
 const toggleExpanded=useCallback((key:string)=>{
  setExpanded(x=>{
   const next={...x,[key]:!x[key]};
   if(!next[key])delete next[key];
   return next;
  });
 },[]);

 const addRow=useCallback(()=>{
  const row:Row={request_key:newKey(),priority:"",format:"",section:"",title:"",direction:"",materials:[],carrier:"",withdrawn:false,pending:true,evidence:[]};
  setItems(rs=>rs?[...rs,row]:[row]);
 },[]);

 const createRow=useCallback((row:Row)=>{
  if(creating.current.has(row.request_key))return;
  if(!row.title.trim()){setNotice("新行需要先填选题题目再创建");return}
  creating.current.add(row.request_key);
  queueSave(async()=>{
   try{
    await saveRows([row],"新建清单行");
    setNotice("已创建，服务端已登记不可变编号");
    await refresh();
   }catch(e){
    setNotice(`创建失败：${(e as Error).message}`);
   }finally{
    creating.current.delete(row.request_key);
   }
  });
 },[queueSave,saveRows,refresh]);

 const withdrawRow=useCallback((row:Row)=>{
  if(!window.confirm(`撤题「${row.title}」？撤题追加历史版本，不删除记录。`))return;
  queueSave(async()=>{
   try{
    await saveRows([{...row,withdrawn:true}],"撤题");
    setNotice("已撤题，历史版本保留");
    await refresh();
   }catch(e){setNotice(`撤题失败：${(e as Error).message}`)}
  });
 },[queueSave,saveRows,refresh]);

 const discardConflict=useCallback((c:Conflict)=>{
  setConflicts(cs=>cs.filter(x=>x.key!==c.key));
  setNotice("已放弃本地修改，保留服务端版本");
 },[]);
 const replayConflict=useCallback((c:Conflict)=>{
  setConflicts(cs=>cs.filter(x=>x.key!==c.key));
  persist({...c.local,plan_item_version:c.server.plan_item_version});
 },[persist]);

 const saveQuotas=useCallback(()=>{
  queueSave(async()=>{
   try{
    await saveRows([],"配额判定区更新",quotas);
    setNotice("配额已保存");
    await refresh();
   }catch(e){setNotice(`配额保存失败：${(e as Error).message}`)}
  });
 },[queueSave,saveRows,quotas,refresh]);

 const openSide=useCallback((row:Row)=>{
  if(!row)return;
  setSide(row);setSideHistory(null);
  if(row.plan_item_id){
   api<{history?:unknown[]}>(`/api/days/${date}/creative-plan/history/${row.plan_item_id}`)
    .then(x=>setSideHistory(x.history||[])).catch(()=>setSideHistory([]));
  }
 },[date]);

 const schemaByKey=useMemo(()=>{
  const m:Record<string,SchemaField>={};
  for(const f of schema.fields)if(f.type!=="system")m[f.key]=f;
  return m;
 },[schema]);

 // 编辑提交：按字段类型规范化并做录入期校验；校验失败返回错误串、编辑器保持打开。
 // 相同值视为无改动直接关闭。服务端驳回由 persist 重开编辑器回显原文。
 const commitEdit=useCallback((row:Row,fieldKey:string,draft:string|string[])=>{
  const sf=schemaByKey[fieldKey];
  const close=()=>{setEditCell(null);setEditDraft(null);setCellError(null)};
  if(!sf||!sf.editable){close();return null}
  if(sf.type==="materials"){
   const materials=(draft as string[]).map(s=>s.trim()).filter(Boolean).filter((v,i,a)=>a.indexOf(v)===i);
   if(materials.join(",")===((row.materials||[]).join(","))){close();return null}
   const next={...row,materials};
   setItems(rs=>rs?rs.map(r=>r.request_key===row.request_key?next:r):rs);
   close();
   if(!row.pending&&!row.withdrawn)persist(next,fieldKey);
   return null;
  }
  const value=(draft as string).trim();
  if(sf.required&&!value)return `${PRESENTATION[fieldKey]?.label||fieldKey}不能为空`;
  if(sf.max_length!=null&&value.length>sf.max_length)return `超过长度上限 ${sf.max_length} 字`;
  if(sf.type==="enum"&&value&&!(sf.options||[]).some(o=>o.value===value))return `不在规范枚举内`;
  const k=fieldKey as "priority"|"format"|"section"|"title"|"direction"|"carrier"|"gate";
  if((row[k]||"")===value){close();return null}
  const next={...row,[k]:value};
  setItems(rs=>rs?rs.map(r=>r.request_key===row.request_key?next:r):rs);
  close();
  if(!row.pending&&!row.withdrawn)persist(next,fieldKey);
  return null;
 },[persist,schemaByKey]);

 // 列定义：可编辑列由注册表生成，系统列固定在后。宽列为百分比、随容器伸缩，
 // 表格 table-layout fixed，任何容器宽度下都不产生横向滚动。
 const cols=useMemo<Col[]>(()=>{
  const out:Col[]=[];
  for(const f of schema.fields){
   if(f.type==="system")continue;
   // 契约要求新增字段只需登记 schema：前端未见过的键用键名作标签、通用布局兜底，照常可编辑。
   const p=PRESENTATION[f.key]||{label:f.key,cls:""};
   const ly=layoutFor(f.key,f.layout);
   out.push({field:f.key,label:p.label,cls:p.cls,editable:!!f.editable,long:p.long,weight:ly.width_weight,span:ly.mobile_span});
  }
  for(const key of SYSTEM_FIELDS){
   const p=PRESENTATION[key];
   const ly=layoutFor(key);
   out.push({field:key,label:p.label,cls:p.cls,editable:false,weight:ly.width_weight,span:ly.mobile_span});
  }
  return out;
 },[schema]);

 // 移动网格的单元格顺序：宽字段（span 2）必须落在整行起点，窄字段两两配对平铺。
 // 桌面列序保持业务顺序不变，只有渲染 td 时使用这个排列。
 const mobileCols=useMemo<Col[]>(()=>{
  const seq:Col[]=[];const narrowPool=cols.filter(c=>c.span===1);
  let take=0;
  const nextNarrow=()=>narrowPool[take++];
  let parity=0; // 当前行已占的半格数（0 或 1）
  for(const c of cols){
   if(c.span===2){
    if(parity===1){const n=nextNarrow();if(n)seq.push(n);parity=0}
    seq.push(c);
   }else{
    seq.push(c);take++;
    parity=parity===0?1:0;
   }
  }
  while(take<narrowPool.length)seq.push(narrowPool[take++]);
  // 去重（窄字段在配对填充时可能已入列）
  const seen=new Set<string>();
  return seq.filter(c=>{if(seen.has(c.field))return false;seen.add(c.field);return true});
 },[cols]);

 // Tab/Shift+Tab 串格：沿当前页可见行内的可编辑列前进/后退，出界即关闭编辑器。
 const navCell=useCallback((row:Row,fieldKey:string,dir:1|-1)=>{
  const rowsNow=rowsRef.current;
  const editCols=cols.filter(c=>c.editable);
  const ri=rowsNow.findIndex(r=>r.request_key===row.request_key);
  const ci=editCols.findIndex(c=>c.field===fieldKey);
  if(ri<0||ci<0){setEditCell(null);return}
  let nr=ri,nc=ci+dir;
  if(nc>=editCols.length){nr+=1;nc=0}
  if(nc<0){nr-=1;nc=editCols.length-1}
  if(nr<0||nr>=rowsNow.length){setEditCell(null);return}
  const target=rowsNow[nr];
  if(target.withdrawn){setEditCell(null);return}
  setEditDraft(null);setCellError(null);
  setEditCell({key:target.request_key,field:editCols[nc].field});
 },[cols]);
 const rowsRef=useRef<Row[]>([]);

 // 分页：预算按容器实测像素高度；每行成本桌面 34px（展开 102px）、移动端卡片约 250px 起。
 // 依赖 items：数据未就位时表格容器尚未挂载，效果要在挂载后再装一次 ResizeObserver。
 useEffect(()=>{
  if(!items)return;
  const el=gridRef.current;
  if(!el)return;
  const measure=()=>{
   const avail=el.clientHeight-(mobile?0:HEAD_H)-PAGER_H-4;
   setPageBudget(Math.max(ROW_H,avail));
  };
  measure();
  const ro=new ResizeObserver(measure);
  ro.observe(el);
  return ()=>ro.disconnect();
 },[items,mobile]);

 const pages=useMemo(()=>{
  if(!items)return [] as Row[][];
  const base=mobile?MOBILE_ROW:ROW_H;
  const cost=(r:Row)=>expanded[r.request_key]?(mobile?base+MOBILE_EXPAND_EXTRA:EXPAND_COST):base;
  const out:Row[][]=[];let cur:Row[]=[];let used=0;
  for(const row of items){
   const c=cost(row);
   if(used+c>pageBudget&&cur.length){out.push(cur);cur=[];used=0}
   cur.push(row);used+=c;
  }
  if(cur.length||!out.length)out.push(cur);
  return out;
 },[items,expanded,pageBudget,mobile]);
 const pageCount=pages.length;
 const pageSafe=Math.min(page,Math.max(0,pageCount-1));
 const rows=pages[pageSafe]||[];
 rowsRef.current=rows;
 useEffect(()=>{if(page!==pageSafe)setPage(pageSafe)},[page,pageSafe]);

 if(!items)return <section className="view creative-plan"><h1 className="view-title">每日创作清单</h1><p role="status">{error||"正在读取…"}</p></section>;

 const pendingCount=items.filter(r=>r.pending).length;

 const renderCell=(row:Row,c:Col)=>{
  const key=row.request_key;
  if(c.editable){
   const fieldKey=c.field;
   const sf=schemaByKey[fieldKey];
   const editing=editCell&&editCell.key===key&&editCell.field===fieldKey;
   if(editing&&sf&&!row.withdrawn){
    const errHere=cellError&&cellError.key===key&&cellError.field===fieldKey?cellError.msg:null;
    return <CellEditor key="ed" field={sf} row={row} anchor={anchorRect}
     draftOverride={editDraft} serverError={errHere}
     commit={draft=>commitEdit(row,fieldKey,draft)}
     cancel={()=>{setEditCell(null);setEditDraft(null);setCellError(null)}}
     nav={(dir,draft)=>{
      // Tab 串格：先提交（校验失败则停留），成功则进入下一格。
      const r=commitEdit(row,fieldKey,draft);
      if(r==null)navCell(row,fieldKey,dir);
      else{
       // 校验失败：错误串回显到编辑器——通过 serverError 通道复用。
       setCellError({key,field:fieldKey,msg:r});
       setEditCell({key,field:fieldKey});
      }
     }}/>;
   }
   const text=fieldKey==="materials"?(row.materials||[]).join(", "):(row[fieldKey as keyof Row] as string)||"";
   const wrap=c.long&&expanded[key];
   const cls=wrap?"cp-text wrap":"cp-text";
   // 枚举值用药丸；未知历史值原样展示并标 invalid，悬停给出修复方法。
   if(sf&&sf.type==="enum"&&text){
    const valid=(sf.options||[]).some(o=>o.value===text);
    if(!valid)return <span className="cp-chip invalid" title={`「${text}」不在规范枚举内（历史值）。双击选择规范值即修复。`}>{text} ⚠</span>;
    if(fieldKey==="priority"){
     const cls2=text==="P0"?"cp-chip red":text==="P1"?"cp-chip amber":"cp-chip";
     return <span className={cls2} title={text}>{text}</span>;
    }
    if(fieldKey==="format")return <span className="cp-chip cp-chip-format" title={text}>{text}</span>;
   }
   return <span className={cls} title={text||undefined}>{text||""}</span>;
  }
  if(c.field==="op"){
   if(row.pending)return <button className="button small" type="button" onClick={e=>{e.stopPropagation();createRow(row)}}>创建</button>;
   if(row.withdrawn)return null;
   // 文字链接样式：不与状态徽章撞脸，撤题是动作不是状态。
   return <button className="cp-action" type="button" title="撤题（追加历史，不删除记录）" onClick={e=>{e.stopPropagation();withdrawRow(row)}}>撤题</button>;
  }
  if(c.field==="body"){
   if(!row.draft)return <span className="dim">—</span>;
   return <a href={writingUrl(date,row)} target="_blank" rel="noreferrer" title={`${row.draft.fact} · ${row.draft.channel}`} onClick={e=>e.stopPropagation()}>r{row.draft.revision} 打开稿</a>;
  }
  if(c.field==="next_role")return <span className="cp-text">{row.next_role||"—"}</span>;
  if(c.field==="schedule")return <ScheduleCell row={row} date={date} actor={actor} onDone={refresh} onError={setNotice}/>;
  if(c.field==="state"){
   if(row.pending)return <span className="dim">未创建</span>;
   const st=row.derived_state||"";
   const cls=st==="published"?"cp-state ok":st==="publish_unknown"||st==="needs_changes"?"cp-state warn":st==="withdrawn"?"cp-state dim":"cp-state";
   return <span className={cls} title={stateText[st]||st||undefined}>{stateText[st]||st||"—"}</span>;
  }
  if(c.field==="entered_by")return <span className="cp-text">{row.entered_by||"—"}</span>;
  return null;
 };

 const onCellClick=(row:Row,c:Col)=>{
  if(row.pending)return;
  if(c.long){
   toggleExpanded(row.request_key);
   return;
  }
  if(!c.editable)openSide(row);
 };
 const onCellDoubleClick=(row:Row,c:Col,e:React.MouseEvent)=>{
  if(!c.editable||row.withdrawn)return;
  // 记录单元格位置供编辑器浮层锚定。
  const td=(e.currentTarget as HTMLElement).closest("td")||e.currentTarget as HTMLElement;
  const r=td.getBoundingClientRect();
  setAnchorRect({left:r.left,top:r.top,width:r.width,height:r.height});
  setEditDraft(null);setCellError(null);
  setEditCell({key:row.request_key,field:c.field});
 };

 return <section className="view creative-plan" data-view="creative-plan">
  <header className="view-title"><div><h1>每日创作清单</h1><p className="dim">业务日 {date} · 共 {total} 条</p></div><button className="button" type="button" onClick={()=>refresh()}>刷新</button></header>

  <QuotaPanel quotas={quotas} setQuotas={setQuotas} onSave={saveQuotas}/>

  <div className="creative-plan-toolbar">
   <label>操作人 <input value={actor} onChange={e=>setActor(e.target.value)} maxLength={40} aria-label="操作人（记账用）"/></label>
   <button className="button" type="button" onClick={addRow}>+ 新增选题行</button>
   {pendingCount>0&&<span className="dim">{pendingCount} 行未创建，填完点行首「创建」</span>}
   {notice&&<span role="status" className="cp-notice">{notice}</span>}
  </div>

  {conflicts.length>0&&<div className="cp-conflicts" role="alert">
   {conflicts.map(c=><div key={c.key} className="cp-conflict">
    <p><strong>「{c.local.title||c.server.title}」保存冲突</strong>：{c.message}。服务端已是第 {c.server.plan_item_version} 版，你的输入保留在下方，不会丢失。</p>
    <table><thead><tr><th>字段</th><th>服务端现值</th><th>你的输入</th></tr></thead><tbody>
     {schema.fields.filter(f=>f.editable).map(f=>{
      const sv=(c.server as unknown as Record<string,unknown>)[f.key];
      const lv=(c.local as unknown as Record<string,unknown>)[f.key];
      const sj=JSON.stringify(sv??""),lj=JSON.stringify(lv??"");
      if(sj===lj)return null;
      return <tr key={f.key}><td>{PRESENTATION[f.key]?.label||f.key}</td><td>{sj}</td><td>{lj}</td></tr>;
     })}
    </tbody></table>
    <p className="cp-conflict-actions">
     <button className="button" type="button" onClick={()=>discardConflict(c)}>放弃我的修改</button>
     <button className="button primary" type="button" onClick={()=>replayConflict(c)}>在服务端第 {c.server.plan_item_version} 版上重放我的修改</button>
    </p>
   </div>)}
  </div>}

  <div className="creative-plan-body">
   <div className="creative-grid" ref={gridRef}>
    <table className="tbl cp-table" aria-label="创作清单">
     <colgroup>
      {cols.map(c=>{
       const totalW=cols.reduce((s,x)=>s+x.weight,0)||1;
       const ly=layoutFor(c.field,schemaByKey[c.field]?.layout);
       return <col key={c.field} className={c.cls}
        style={{width:`calc(100% * ${(c.weight/totalW).toFixed(4)})`,minWidth:ly.min_width_px}}/>;
      })}
     </colgroup>
     <thead><tr>{cols.map(c=><th key={c.field} className={c.cls}>{c.label}</th>)}</tr></thead>
     <tbody>
      {rows.map(row=><tr key={row.request_key} className={(row.withdrawn?"cp-withdrawn ":"")+(expanded[row.request_key]?"cp-open":"")}>
       {(mobile?mobileCols:cols).map(c=><td key={c.field} data-th={c.label}
        className={c.cls+(c.span===2?" cp-wide":"")+(c.editable&&!row.withdrawn?" editable":"")}
        onClick={()=>onCellClick(row,c)}
        onDoubleClick={e=>onCellDoubleClick(row,c,e)}
       >{renderCell(row,c)}</td>)}
      </tr>)}
      {!rows.length&&<tr><td colSpan={cols.length} className="dim">本页没有行</td></tr>}
     </tbody>
    </table>
    <div className="cp-pagerbar"><Pager n={pageSafe} count={pageCount} go={setPage} label="创作清单"/></div>
   </div>
   {side&&<aside className="cp-side" aria-label="清单行详情">
    <header><h2>{side.title||"未命名选题"}</h2><button className="icon-button plain" type="button" aria-label="关闭" onClick={()=>setSide(null)}>×</button></header>
    <dl>
     <dt>清单编号</dt><dd><code>{side.plan_item_id||"未创建"}</code></dd>
     <dt>当前版本</dt><dd>v{side.plan_item_version||0}{side.last_event?`（${side.last_event}）`:""}</dd>
     <dt>填单</dt><dd>{side.entered_by||"—"}{side.entered_at?` · ${new Date(side.entered_at).toLocaleString()}`:""}</dd>
     <dt>自动状态</dt><dd>{stateText[side.derived_state||""]||side.derived_state||"—"}</dd>
     {side.unknown_reason&&<><dt>待对账原因</dt><dd>{side.unknown_reason}</dd></>}
     {side.permalink&&<><dt>原帖</dt><dd><a href={side.permalink} target="_blank" rel="noreferrer">{side.permalink}</a></dd></>}
     {side.effect&&<><dt>效果回踩</dt><dd>{{followup_received:"已回收到数据",followup_pending:"等待回踩",followup_failed:"回踩失败"}[side.effect.state]||side.effect.state}{side.effect.metrics!=null?<><br/><code className="cp-metrics">{JSON.stringify(side.effect.metrics)}</code></>:null}</dd></>}
     {!!side.materials?.length&&<><dt>素材卡</dt><dd>{side.materials.map(m=><a key={m} className="cp-mat" href={materialUrl(date,m)} target="_blank" rel="noreferrer">{m} </a>)}</dd></>}
     {side.draft&&<><dt>绑定稿件</dt><dd><a href={writingUrl(date,side)} target="_blank" rel="noreferrer">{side.draft.fact} · {side.draft.channel} · r{side.draft.revision}</a></dd></>}
     <dt>状态证据</dt><dd>
      {side.evidence?.length?<ul className="cp-evidence">{side.evidence.map((ev,i)=>{
       const o=ev as {object?:string;detail?:unknown};
       return <li key={i}><strong>{o.object}</strong> <code>{JSON.stringify(o.detail)}</code></li>;
      })}</ul>:"暂无（尚未绑定稿件）"}
     </dd>
     {sideHistory&&<><dt>编排历史</dt><dd>
      {sideHistory.length?<ul className="cp-evidence">{sideHistory.map((h,i)=>{
       const v=h as {version?:number;event?:string;actor?:string;changed_at?:string;reason?:string};
       return <li key={i}>v{v.version} {v.event} · {v.actor} · {v.changed_at?new Date(v.changed_at).toLocaleString():""}{v.reason?` · ${v.reason}`:""}</li>;
      })}</ul>:"无历史记录"}
     </dd></>}
    </dl>
   </aside>}
  </div>
 </section>;
}

function ScheduleCell({row,date,actor,onDone,onError}:{row:Row;date:string;actor:string;onDone:()=>void;onError:(s:string)=>void}){
 const [at,setAt]=useState("");
 const [busy,setBusy]=useState(false);
 const [msg,setMsg]=useState("");
 if(!row||row.pending)return null;
 if(row.withdrawn)return <span className="dim">已撤题</span>;
 const st=row.derived_state||"";
 if(st==="scheduled"&&row.schedule?.due_at)return <span className="cp-scheduled" title={`队列单 #${row.schedule.job_id}`}>{new Date(row.schedule.due_at).toLocaleString("zh-CN",{month:"numeric",day:"numeric",hour:"2-digit",minute:"2-digit"})}<small className="dim">已入队</small></span>;
 if(st==="published")return row.permalink?<a href={row.permalink} target="_blank" rel="noreferrer" onClick={e=>e.stopPropagation()}>已发 ↗</a>:<span>已发</span>;
 if(st==="publish_unknown")return <span className="cp-state warn" title={row.unknown_reason||""}>待对账</span>;
 if(row.schedule?.note)return <span className="dim" title={row.schedule.note}>未投出</span>;
 if(!row.draft||row.draft.channel!=="x")return <span className="dim">—</span>;
 if(st!=="delivered")return <span className="dim" title="签发并完成交接签收后可在行内排期">未就绪</span>;
 const submit=async(e:React.MouseEvent)=>{
  e.stopPropagation();
  if(!at){setMsg("先选时间");return}
  setBusy(true);setMsg("");
  try{
   const when=new Date(at);
   if(Number.isNaN(when.getTime()))throw new Error("时间无效");
   await api(`/api/days/${date}/drafts/${encodeURIComponent(row.draft!.fact)}/x/x-handoff/${row.draft!.revision}`,{
    method:"POST",headers:{"Content-Type":"application/json"},
    body:JSON.stringify({action:"authorize_schedule",at:when.toISOString(),actor:actor.trim()||"CEO",evidence:`每日创作清单行内排期（清单行 ${row.plan_item_id}）`}),
   });
   onDone();
  }catch(err){
   const m=(err as Error).message;
   setMsg(m);
   onError(`行内排期未成功：${m}`);
  }finally{setBusy(false)}
 };
 return <span className="cp-schedule" onClick={e=>e.stopPropagation()}>
  <input type="datetime-local" value={at} onChange={e=>setAt(e.target.value)} aria-label="排期时间"/>
  <button className="button small" type="button" disabled={busy} onClick={submit}>{busy?"…":"排期"}</button>
  {msg&&<small className="cp-state warn" title={msg}>未成功</small>}
 </span>;
}

// 配额判定区：站主 12-06 裁定禁止折叠式交互，改为常显表式布局——
// 逐行字段与值，编辑控件就地可见；关键配额汇总在首行常显。
function QuotaPanel({quotas,setQuotas,onSave}:{quotas:Record<string,unknown>;setQuotas:(q:Record<string,unknown>)=>void;onSave:()=>void}){
 const num=(k:string)=>quotas[k]==null?"":String(quotas[k]);
 const set=(k:string,v:string)=>setQuotas({...quotas,[k]:v===""?undefined:/^\d+$/.test(v)?Number(v):v});
 const target=Number(quotas.daily_notes_target)||0;
 const onhand=Number(quotas.daily_notes_on_hand)||0;
 const low=target>0&&onhand<target;
 const note=num("note");
 const cell=(label:string,k:string,ph?:string)=><td data-th={label}><input inputMode="numeric" aria-label={label} value={num(k)} onChange={e=>set(k,e.target.value)} placeholder={ph}/></td>;
 return <section className="cp-quota" aria-label="配额判定区">
  <div className="cp-quota-strip"><strong>配额判定区</strong>{low&&<strong className="cp-state warn">不足，需补料</strong>}<button className="button small" type="button" onClick={onSave}>保存配额</button></div>
  <table className="tbl cp-quota-table">
   <colgroup><col className="qp-num"/><col className="qp-num"/><col className="qp-num"/><col className="qp-num"/><col className="qp-tgt"/><col className="qp-tgt"/><col className="qp-note"/></colgroup>
   <thead><tr><th scope="col">X 短帖</th><th scope="col">合集帖</th><th scope="col">长文</th><th scope="col">日报口播</th><th scope="col">日报线索目标</th><th scope="col">现有线索</th><th scope="col">备注</th></tr></thead>
   <tbody><tr>
    {cell("X 短帖","x_short")}
    {cell("合集帖","x_collection")}
    {cell("长文","long_article")}
    {cell("日报口播","daily_script")}
    {cell("日报线索目标","daily_notes_target","8-15")}
    <td data-th="现有线索" className={low?"cp-low":""}><input inputMode="numeric" aria-label="现有线索" value={num("daily_notes_on_hand")} onChange={e=>set("daily_notes_on_hand",e.target.value)}/></td>
    <td data-th="备注"><input aria-label="配额备注" value={note} title={note} onChange={e=>set("note",e.target.value)} placeholder="一句话交代当日定案"/></td>
   </tr></tbody>
  </table>
 </section>;
}
