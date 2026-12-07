import React,{useEffect,useLayoutEffect,useMemo,useRef,useState} from "react";

/** 视口宽度小于 720px 视为移动端（与 creative-plan 的移动卡片断点一致）。 */
export function useMobile():boolean{
 const [mobile,setMobile]=useState(()=>typeof matchMedia!=="undefined"&&matchMedia("(max-width: 720px)").matches);
 useEffect(()=>{
  const mq=matchMedia("(max-width: 720px)");
  const on=()=>setMobile(mq.matches);
  mq.addEventListener("change",on);
  return ()=>mq.removeEventListener("change",on);
 },[]);
 return mobile;
}

/**
 * 实测高度分页（PageFit 裁定：表格不滚动，放不下的行按实测像素翻页，表头固定；
 * 宁可少放一行不可超高 1px；实测元素高度，不用硬编码估算）。
 *
 * 用法：分页区容器（table/cards 与 Pager 的共同父级）内设一个 data-fit-area 哨兵
 * 块（flex:1 占满表格/卡片剩余空间、Pager 之前），本钩子实测该哨兵的像素高度
 * 作为行区预算；扫描条、分组 tab、说明文字等固定开销因此自然排除，无需手工估算。
 * rowCost 给每行每卡的内容成本上限（按真实渲染实测校准）。
 * 依赖 items 就位后再装 ResizeObserver（item117 踩过的坑：数据未到时容器未挂载）。
 */
export function useFitPages<T>(
 items:T[]|null,
 containerRef:React.RefObject<HTMLElement|null>,
 rowCost:(row:T,mobile:boolean)=>number,
 mobile:boolean,
 reserve:number=10,
){
 const [budget,setBudget]=useState(0);
 const [page,setPage]=useState(0);
 /* 实测校正状态:freeze=发生过超高收紧(此后只收不放,防振荡);relaxed=已做过一次填充放松 */
 const freezeRef=useRef(false);
 const passes=useRef(0);

 /* 行区可用高度 = 容器全高 - 行区以外全部直接子元素实测占位(含翻页器) - 表头实测 - flex 间隙。
    行区容器以 data-fit-rows 标注;这些兄弟元素高度不随行数变化,不构成测量-行数反馈环。 */
 function measureSpace(el:HTMLElement):number|null{
  const area=el.querySelector<HTMLElement>("[data-fit-area]");
  if(!area)return null;
  const total=area.getBoundingClientRect().height;
  const kids=Array.from(el.children) as HTMLElement[];
  let used=0;
  for(const node of kids){
   if(node.hasAttribute("data-fit-area")||node.hasAttribute("data-fit-rows"))continue;
   used+=node.getBoundingClientRect().height;
  }
  const thead=el.querySelector<HTMLElement>("thead");
  if(thead)used+=thead.getBoundingClientRect().height;
  const gaps=Math.max(0,kids.length-1)*9;
  return total-used-gaps-reserve;
 }

 useLayoutEffect(()=>{
  if(!items)return;
  const el=containerRef.current;
  if(!el)return;
  const measure=()=>{
   const raw=measureSpace(el);
   if(raw==null)return;
   setBudget(b=>Math.max(rowCost(items[0],mobile),Math.min(b||raw,raw)));
  };
  measure();
  const ro=new ResizeObserver(measure);
  ro.observe(el);
  return ()=>ro.disconnect();
 },[items,mobile,containerRef,reserve]);

 const pages=useMemo(()=>{
  if(!items||!items.length||budget<=0)return [] as T[][];
  const out:T[][]=[];let cur:T[]=[];let used=0;
  for(const row of items){
   const c=rowCost(row,mobile);
   if(used+c>budget&&cur.length){out.push(cur);cur=[];used=0}
   cur.push(row);used+=c;
  }
  if(cur.length)out.push(cur);
  return out;
 },[items,budget,mobile]);
 const count=pages.length;
 const safe=Math.min(page,Math.max(0,count-1));
 useEffect(()=>{if(page!==safe)setPage(safe)},[page,safe]);
 useEffect(()=>{setPage(0);freezeRef.current=false;passes.current=0},[items]);

 /* 实测校正(IA 裁定:按真实渲染高度分页):
    1. 行区实测总高超过打包估算 2% 以上 → 行比估算高,收紧预算重打包,并冻结放松方向;
    2. 未冻结且页面上还有剩余实测空间、下一行按实测比例放得进 → 放宽预算把它拉进来,按实测空余一次到位;
    两个方向都以渲染落地的真实高度为准,最多四轮收敛。 */
 useLayoutEffect(()=>{
  if(!items||!pages.length||passes.current>=8)return;
  const el=containerRef.current;
  if(!el)return;
  const rowsEl=el.querySelector<HTMLElement>("[data-fit-rows]");
  if(!rowsEl)return;
  const cur=pages[safe]||[];
  if(!cur.length)return;
  const isCards=rowsEl.classList.contains("pl-cards");
  let estimated=0;
  for(const row of cur)estimated+=rowCost(row,mobile);
  if(isCards&&cur.length>1)estimated+=(cur.length-1)*9;
  if(estimated<=0)return;
  /* 表格的 data-fit-rows 标在 <table> 上,实测高度含 thead;行成本只覆盖数据行,
     必须扣除表头实测高度,否则 ratio 虚高会误判超高并永久冻结放松方向 */
  let actual=rowsEl.getBoundingClientRect().height;
  if(rowsEl.tagName==="TABLE"){
   const th=rowsEl.querySelector<HTMLElement>("thead");
   if(th)actual-=th.getBoundingClientRect().height;
  }
  const ratio=actual/estimated;
  const consumed=pages.slice(0,safe+1).reduce((n,p)=>n+p.length,0);
  const hasNext=consumed<items.length;
  /* 超高判定以实测溢出为准:行区底边超出容器底边的像素量。
     不能用行高/成本比——卡片实际比估算矮时该比值永远小于 1,
     溢出再多也不会触发收紧(移动审计页 5 卡溢出 86px 的根因)。 */
  const overflow=rowsEl.getBoundingClientRect().bottom-el.getBoundingClientRect().bottom;
  if(overflow>1){
   passes.current+=1;freezeRef.current=true;
   /* 像素溢出换算成成本单位收缩预算;比率夹住防极端行比失真 */
   const perCost=Math.min(1.1,Math.max(0.3,ratio));
   setBudget(b=>Math.max(rowCost(items[0],mobile),b-Math.ceil(overflow/perCost)-2));
   return;
  }
  if(!freezeRef.current&&hasNext){
   const space=measureSpace(el);
   if(space==null)return;
   const slack=space-actual;
   const nextCost=rowCost(items[consumed],mobile)+(isCards?9:0);
   /* 剩余实测空间换算成估算单位后,一次拉进放得下的行数;
      拉过头由收紧方向兜底并永久冻结放松,保证收敛 */
   const room=slack/Math.max(ratio,0.4);
   const k=nextCost>0?Math.floor((room-4)/nextCost):0;
   if(k>=1){
    passes.current+=1;
    setBudget(b=>b+k*nextCost+1);
   }
  }
 },[pages,safe,items,mobile,containerRef,reserve]);

 return {rows:pages[safe]||[],page:safe,count,setPage};
}

/** 行区哨兵：flex:1 占满表格/卡片剩余空间，高度即行区实测预算。 */
export function FitArea(){
 return <div data-fit-area="1" aria-hidden="true" style={{position:"absolute",left:0,right:0,top:0,bottom:0,visibility:"hidden",pointerEvents:"none",zIndex:-1}}/>;
}

/** 语义状态徽章：颜色只按状态语义，未知值原样显示灰丸。 */
export function statusTone(status:string):string{
 if(["healthy","available","pass","enabled","success"].includes(status))return "ok";
 if(["degraded","missing_dependency","blocked","rolled_back"].includes(status))return "warn";
 if(["unavailable","sidecar_unavailable","missing","failed"].includes(status))return "bad";
 return "flat";
}

export const PLUGIN_STATE_LABEL:Record<string,string>={
 enabled:"已启用",disabled:"已停用",
 healthy:"健康",missing_dependency:"缺依赖",sidecar_unavailable:"sidecar 不可用",
 pass:"通过",missing:"缺失",degraded:"受影响",
 available:"可用",unavailable:"不可用",
 success:"成功",blocked:"被阻止",failed:"失败",rolled_back:"已回滚",
 install:"安装",enable:"启用",disable:"停用",upgrade:"升级",rollback:"回滚",uninstall:"卸载",
};

export function Pill({status,label,title}:{status:string;label?:string;title?:string}){
 return <span className={`pl-pill pl-${statusTone(status)}`} title={title}>{label||PLUGIN_STATE_LABEL[status]||status}</span>;
}

export function bjTimeFull(at?:string|null){
 const n=Date.parse(at||"");
 return Number.isFinite(n)?new Date(n).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false}):"—";
}
export function bjTimeShort(at?:string|null){
 const n=Date.parse(at||"");
 if(!Number.isFinite(n))return "—";
 const d=new Date(n);
 const today=new Date().toLocaleDateString("en-CA",{timeZone:"Asia/Shanghai"});
 const day=d.toLocaleDateString("en-CA",{timeZone:"Asia/Shanghai"});
 const hm=d.toLocaleTimeString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false,hour:"2-digit",minute:"2-digit"});
 return day===today?hm:`${day.slice(5)} ${hm}`;
}

const ENGINE_LABEL:Record<string,string>={chrome:"Chrome",edge:"Edge",firefox:"Firefox"};
export function engineLabel(engine:string){return ENGINE_LABEL[engine]||engine}