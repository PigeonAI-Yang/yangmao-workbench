import React,{useEffect,useRef,useState} from "react";
import {createRoot} from "react-dom/client";
import {App,type FrameProps} from "../ui/main";
import {Icon} from "./icons";
import {Jobs} from "./jobs";
import {TaskAdmin} from "../ui/task-admin";
import {Business} from "./business";
import {Settings} from "./settings";
import {Schedule} from "./schedule";
import {Work} from "./work";
import {Queue} from "./queue";
import {Today} from "./today";
import {LegacyInboxNotice,RelationshipInboxLinks,WriterRecords,morningLink,relationshipsLink} from "./handoff-records";
import {Morning} from "./morning";
import {route} from "./controls";
import {Writing} from "./writing";
import {CreativePlan} from "./creative-plan";
import {Ledger} from "./ledger";
import {PluginsPage} from "./plugins-page";
import {UpdateBanner} from "./update-center";
import {Relationships} from "./relationships";
import {Social} from "./social";
import {AxisPage} from "./timeline";
import brand from "./brand.svg";
import "./reference.css";
import "./workbench.css";
import "./plugins-install.css";
import "./update-center.css";

const groups=[
  ["日常",[["today","今天","今天","cal-marks"],["creative-plan","每日创作清单","每日创作清单","table"],["write","写稿","选题与草稿","pen"],["work","派单与交接","新任务","handoff"],["queue","短帖队列","短帖队列","line"],["calendar","发布排期","排期","schedcal"],["relationships","账号互动","账号互动","people"]]],
  ["数据",[["social","社媒总览","社媒总览","bars"],["insights","经营","经营","layers"],["timeline","时间线","时间线","trending"]]],
  ["系统",[["task-admin","任务管理","任务管理","square-check"],["ledger","台账","台账","data"],["plugins","插件中心","插件中心","layers"]]]
] as const;
const settings=["settings","设置","设置","settings"] as const;
const routes=[...groups.flatMap(([,items])=>[...items] as readonly (readonly string[])[]),settings];
function migrateInboxUrl(url:URL){
  if(url.searchParams.get("view")!=="inbox")return;
  url.searchParams.set("view","write");
  url.searchParams.set("tab","handoffs");
  url.searchParams.set("moved","inbox");
  url.searchParams.delete("fact");url.searchParams.delete("candidate");
  history.replaceState(null,"",url);
}
migrateInboxUrl(new URL(location.href));
const view=new URLSearchParams(location.search).get("view");
function Frame({page,date,dates,day,error,notImported,writing,chooseDate,navigate,children}:FrameProps){
  const [theme,setTheme]=useState(()=>localStorage.getItem("workbench-theme")||(matchMedia("(prefers-color-scheme: dark)").matches?"dark":"light"));
  const [font,setFont]=useState(()=>localStorage.getItem("workbench-font")||"standard");
  useEffect(()=>{const scale=font==="small"?.92:font==="large"?1.08:1;
    for(const [k,n] of Object.entries({"--t-heading":15,"--t-body":14,"--t-meta":13,"--lh-heading":20,"--lh-body":20,"--lh-meta":18}))document.documentElement.style.setProperty(k,(n*scale)+"px");
    localStorage.setItem("workbench-font",font)},[font]);
  const [search,setSearch]=useState("");const jump=useRef<HTMLDialogElement>(null);
  const searchInput=useRef<HTMLInputElement>(null);
  const matches=routes.filter(r=>r[1].includes(search.trim()));
  const openJump=React.useCallback(()=>{
    setSearch("");jump.current?.showModal();searchInput.current?.focus();
  },[]);
  const selected=routes.find(r=>r[2]===page);
  useEffect(()=>{
    const html=document.documentElement;html.dataset.theme=theme;localStorage.setItem("workbench-theme",theme);
    const host=location.ancestorOrigins?.[0];
    if(window.parent!==window && host && /^https?:\/\/(?:dev)?tauri\.localhost$/.test(host)){
      html.dataset.desktop="true";
      const canvas=getComputedStyle(document.body).backgroundColor;
      window.parent.postMessage({type:"workbench-frame",theme,canvas},host);
    }
  },[theme]);
  useEffect(()=>{document.title=(selected?.[1]||page)+" · 羊毛团运营工作台"},[page]);
  useEffect(()=>{const f=(e:KeyboardEvent)=>{if((e.ctrlKey||e.metaKey)&&e.key.toLowerCase()==="k"){e.preventDefault();openJump()}};window.addEventListener("keydown",f);return ()=>window.removeEventListener("keydown",f)},[openJump]);
  const [routeVisit,visit]=useState(0);
  function applyRoute(url:URL){
    migrateInboxUrl(url);
    const q=url.searchParams,view=q.get("view");
    const to=q.has("fact")||q.has("candidate")?"选题与草稿":routes.find(r=>r[0]===view)?.[2]||(view==="browser-routing"?"设置":"今天");
    jump.current?.close();
    navigate(to);
    visit(v=>v+1);
  }
  useEffect(()=>{
    const back=()=>applyRoute(new URL(location.href));
    window.addEventListener("popstate",back);
    return ()=>window.removeEventListener("popstate",back);
  },[navigate]);
  function follow(e:React.MouseEvent){
    if(e.defaultPrevented||e.button!==0||e.ctrlKey||e.metaKey||e.altKey||e.shiftKey)return;
    const a=(e.target as Element).closest<HTMLAnchorElement>("a[href]");
    if(!a||a.hasAttribute("download")||(a.target&&a.target!=="_self"))return;
    const u=new URL(a.href),view=u.searchParams.get("view");
    if(u.origin!==location.origin||u.pathname!==location.pathname||!view||
       !(routes.some(r=>r[0]===view)||["handoff","topic","browser-routing","inbox"].includes(view)))return;
    e.preventDefault();
    if(u.href===location.href){jump.current?.close();return}
    history.pushState(null,"",u);applyRoute(u);
  }
  const link=(id:string)=>{const q=new URLSearchParams({view:id});if(date)q.set("date",date);return "?"+q};
  const params=new URLSearchParams(location.search),tab=params.get("tab");
  const item=(r:readonly string[])=><a key={r[0]} title={r[1]} href={link(r[0])} aria-current={r[2]===page?"page":undefined}><Icon name={r[3]}/><span className="nav-label">{r[1]}</span></a>;
  return <div className="screen" onClick={follow}><header className="top"><a className="logo" href={link("today")} aria-label="羊毛团运营工作台，返回今天"><img src={brand} alt=""/><span>羊毛团</span></a><div className="top-right"><label className="date"><Icon name="calendar"/><select aria-label="业务日" value={date} onChange={e=>{const d=e.target.value;const keep=selected?.[0]==="relationships"||selected?.[0]==="settings"||Boolean(tab&&["write","task-admin","ledger"].includes(selected?.[0]||""));const u=keep?new URL(location.href):new URL(link(selected?.[0]||"today"),location.href);u.searchParams.set("date",d);history.replaceState(null,"",u);chooseDate(d)}}>{dates.map(d=><option key={d}>{d}</option>)}</select> · 北京</label><button className="icon-button plain" onClick={()=>setTheme(theme==="dark"?"light":"dark")} aria-label="切换主题" title="切换主题">{theme==="dark"?"☾":"☼"}</button><button className="icon-button plain" onClick={openJump} title="跳转页面 · Ctrl+K" aria-label="跳转页面"><Icon name="search"/></button></div></header>
    <div className="app-body"><aside className="rail"><nav aria-label="主导航">{groups.map(([g,items])=><div className="nav-group" key={g}><p>{g}</p>{items.map(item)}</div>)}</nav><nav className="nav-foot" aria-label="设置">{item(settings)}</nav></aside>
    <main key={routeVisit} aria-label="当前页面"><UpdateBanner/>{page==="账号互动"&&date?<><RelationshipInboxLinks date={date} day={day}/><Relationships key={date} date={date} day={day} error={error}/></>:page==="经营"?<Business key={date} date={date} day={day} error={error}/>:page==="任务管理"?<><nav className="tabs" aria-label="任务管理入口"><a href={route("task-admin",date)}>班次管理</a><a href={morningLink(date)}>资讯晨采</a><a href={relationshipsLink(date)}>关系待办</a></nav>
      {tab==="morning"&&date?<Morning key={date} date={date} day={day} error={error}/>:tab==="relationships"&&date?<RelationshipInboxLinks date={date} day={day}/>:<TaskAdmin selectedDay={params.has("date")?date:null} Layout={Jobs} diagnosticsInSettings/>}</>:page==="设置"?<Settings date={date} day={day} dayError={error} theme={theme} setTheme={setTheme} font={font} setFont={setFont}/>:page==="排期"&&date?<Schedule key={date} date={date} day={day}/>:page==="新任务"&&date?<Work key={date} date={date} day={day}/>:page==="短帖队列"&&date?<Queue key={date} date={date} day={day}/>:page==="今天"&&date?<Today key={date} date={date} dates={dates} day={day} notImported={notImported} error={error}/>:page==="选题与草稿"&&date?<>{params.get("moved")==="inbox"&&<LegacyInboxNotice date={date}/>}
      {tab==="daily-script"||tab==="handoffs"?<WriterRecords key={date} date={date} day={day} error={error} tab={tab}/>:<Writing key={date} date={date} day={day} error={error} writing={writing}/>}</>:page==="每日创作清单"&&date?<CreativePlan key={date} date={date}/>:page==="时间线"&&date?<AxisPage key={date} date={date} dates={dates}/>:page==="社媒总览"&&date?<Social key={date} date={date} theme={theme}/>:page==="插件中心"?<PluginsPage/>:page==="台账"?(day?<Ledger key={date} day={day}/>:<p role="status">{error||"正在读取台账…"}</p>):<div className="business-content">{children}</div>}</main></div>
    <dialog ref={jump} aria-label="跳转页面"><header className="dialog-title"><h2>跳转页面</h2><form method="dialog"><button className="icon-button plain" aria-label="关闭">×</button></form></header><div className="dialog-content"><input ref={searchInput} onKeyDown={e=>{
      if(e.key==="Enter"&&!e.nativeEvent.isComposing&&e.nativeEvent.keyCode!==229){
        e.preventDefault();jump.current?.querySelector<HTMLAnchorElement>(".nav-group a")?.click();
      }
    }} aria-label="搜索页面" value={search} onChange={e=>setSearch(e.target.value)} placeholder="输入页面名称"/><div className="nav-group">{matches.map(item)}{!matches.length&&<p role="status">没有匹配的页面</p>}</div></div></dialog></div>;
}
createRoot(document.getElementById("root")!).render(<App Frame={Frame} initialPage={routes.find(r=>r[0]===view)?.[2]||"今天"}/>);
