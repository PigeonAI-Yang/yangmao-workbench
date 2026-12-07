import React,{useEffect,useRef,useState} from "react";
export function useRead<T>(url:string,revision=0){
 const [state,set]=useState<{url:string;data?:T;error?:string}>({url:""});
 useEffect(()=>{if(!url)return;const ctrl=new AbortController();fetch(url,{signal:ctrl.signal}).then(async r=>{if(!r.ok)throw Error("接口返回 "+r.status);return r.json()}).then(data=>{if(!ctrl.signal.aborted)set({url,data})}).catch(e=>{if(!ctrl.signal.aborted)set({url,error:e.message})});return ()=>ctrl.abort()},[url,revision]);
 return state.url===url?state:{url};
}
export function Pager({n,count,go,label}:{n:number;count:number;go:(n:number)=>void;label:string}){
 return count>1?<nav className="pager" aria-label={label+"分页"}><button className="icon-button plain" aria-label={"上一页"+label} disabled={!n} onClick={()=>go(n-1)}>‹</button><span>{n+1} / {count}</span><button className="icon-button plain" aria-label={"下一页"+label} disabled={n>=count-1} onClick={()=>go(n+1)}>›</button></nav>:null
}
export function Sheet({title,children,close}:{title:string;children:React.ReactNode;close:()=>void}){
 const ref=useRef<HTMLDialogElement>(null);useEffect(()=>{ref.current?.showModal()},[]);
 return <dialog className="writer-dialog" ref={ref} aria-label={title} onClose={close}><header className="dialog-title"><h2>{title}</h2><button className="icon-button plain" aria-label="关闭" onClick={()=>ref.current?.close()}>×</button></header><div className="dialog-content">{children}</div></dialog>
}
export const route=(view:string,date:string,extra:Record<string,string>={})=>"?"+new URLSearchParams({view,date,...extra});
export function bjTime(at?:string){const n=Date.parse(at||"");return Number.isFinite(n)?new Date(n).toLocaleTimeString("zh-CN",{hour:"2-digit",minute:"2-digit",timeZone:"Asia/Shanghai",hour12:false}):"—"}
export function bjDay(at?:string){const n=Date.parse(at||"");return Number.isFinite(n)?new Date(n).toLocaleDateString("en-CA",{timeZone:"Asia/Shanghai"}):""}
