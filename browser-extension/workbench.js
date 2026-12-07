// 维护页只呈现四件事:扩展版本与协议、连接状态、本机配对、投递开关,
// 以及它们出现故障时的原始事实。放行、入队、办理、对账全部在原工作台
// 业务页——本页没有任何执行入口,也没有稿件内容。
const service = "/api/browser-extension/jobs";
const byId = id => document.getElementById(id);
let extension=null, requiredProtocol=null, connected=false, busy=false;
const message = text => { byId("result").textContent=text; };
function connection(){
  connected=Boolean(extension?.version&&requiredProtocol&&extension.protocol===requiredProtocol);
  byId("connection").textContent=connected?`工作台扩展已连接：${extension.version}（${extension.protocol}）。到点业务由扩展自动办理，本页关闭不影响。`:
    extension?.version?`扩展版本 ${extension.version}（${extension.protocol}）与工作台协议 ${requiredProtocol||"读取中"} 不一致，请重新加载扩展。`:
    "等待扩展版本握手；首次升级请在 Chrome 扩展管理页重载原扩展。";
  byId("reload-extension").disabled=!extension?.version||busy||Boolean(extension.busy);
  const pairing=byId("pairing"),pairButton=byId("pair-extension");
  if(extension?.version){
    pairing.textContent=extension.paired?
      "本机配对已建立：扩展可自动接单办理。":"本机未配对：扩展无法自动接单。配对一次即可，结果持久保存。";
    if(extension.poll){
      pairing.textContent+=extension.poll.error?
        ` 最近一次心跳失败（${extension.poll.at}）：${extension.poll.error}`:
        ` 最近一次心跳正常（${extension.poll.at}）。`;
    }
    if(extension.busy)pairing.textContent+=" 扩展正在办理任务。";
    pairButton.hidden=false;
    pairButton.disabled=!extension.version||busy||Boolean(extension.busy);
    pairButton.textContent=extension.paired?"重新配对（轮换令牌）":"为本机自动接单配对扩展";
  }else{
    pairing.textContent="";pairButton.hidden=true;
  }
}
async function refresh(){
  try{
    const r=await fetch(service,{cache:"no-store"});
    const data=await r.json();
    if(!r.ok)throw Error(data.error||"工作台未处理这个请求");
    requiredProtocol=data.extension_protocol;
    connection();
    byId("channel").textContent=data.channel_enabled===false?
      "短帖投递开关当前暂停：不会派发、领取或提交任何单；排队单原样保留，暂停期间过窗的由工作台照常结算，不会补发。开关在任务时钟页管理。":
      data.channel_enabled===true?"短帖投递开关开启：到点业务由服务端时钟派发给已配对扩展。":"";
  }catch(error){message(error.message);}
}
window.addEventListener("message",event=>{
  if(event.origin!==location.origin||event.source!==window)return;
  if(event.data?.type==="ym-extension-ready"){
    extension=event.data;connection();void refresh();
    const old=sessionStorage.getItem("ym-reload-from");
    if(old&&event.data.version){
      sessionStorage.removeItem("ym-reload-from");
      message(old===event.data.version?`扩展已重载，当前版本仍为 ${old}。`:`已重新连接：${old} → ${event.data.version}。`);
    }
  }
  if(event.data?.type==="ym-extension-maintenance"){
    if(event.data.reloadRequested){
      sessionStorage.setItem("ym-reload-from",event.data.version);
      message("扩展正在重载，重新连接后显示实际版本。");
      setTimeout(()=>location.reload(),1600);
    }else{busy=false;message(event.data.error||"没有收到重载回执");void refresh();}
  }
  if(event.data?.type==="ym-extension-pair-result"){
    if(event.data.error){
      message(`配对失败：${event.data.error}`);
    }else{
      extension={...extension,paired:true};connection();
      message("本机配对已建立。扩展现在可以自动接单。");
    }
  }
});
byId("reload-extension").onclick=()=>{
  if(busy||!extension?.version)return;
  busy=true;connection();
  window.postMessage({type:"ym-extension-reload"},location.origin);
};
byId("pair-extension").onclick=()=>{
  if(busy||!extension?.version)return;
  message("正在配对…");
  window.postMessage({type:"ym-extension-pair"},location.origin);
};
window.postMessage({type:"ym-extension-hello"},location.origin);
void refresh();
