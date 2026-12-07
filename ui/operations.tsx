import React, {useEffect, useState} from "react";

export type Channel="web"|"x"|"x_article"|"x_thread";
// channels 只列三个通用渠道：排期模拟与选题反馈后端不接受 x_thread。
// 编辑 tab 用 editChannels（含串帖）。
export const channels:Channel[]=["web","x","x_article"];
export const editChannels:Channel[]=["web","x","x_article","x_thread"];
export const channelName:Record<Channel,string>={web:"网站",x:"X 短帖",x_article:"X 长文",x_thread:"X 串帖"};
export type Layout={cover:string|null;images:{media:string;after:number;alt:string}[];post_relation?:PostRelation|null};
export const emptyLayout:Layout={cover:null,images:[]};
/*
 * X 短帖稿版的引用/回复关系（post_relation）：
 * quote——引用其他账号的 X 永久链接；article_reply——在已核的 @example_workbench_account 主帖下
 * 回复一条含已发布 Articles 链接的纯文。保存时省略字段保留旧关系，显式 null 删除并生成新版。
 * 关系稿不走普通发帖入口：x-handoff 报 editor=null、browser_execution='explicit_relation_required'，
 * 专用执行器（begin_related）接入前界面只读显示「执行器待接」。
 */
export type PostRelation=
  |{kind:"quote";target_url:string}
  |{kind:"article_reply";parent_url:string;article_url:string};
export type SavedDraft={fact:string;channel:Channel;title:string;revision:number};
export async function jsonRequest<T>(path:string,method="GET",body?:unknown):Promise<T>{
  const response=await fetch(path,{method,...(body===undefined?{}:{headers:{"Content-Type":"application/json"},body:JSON.stringify(body)})});
  const value=await response.json();
  if(!response.ok) throw new Error(value.error || "操作未完成");
  return value as T;
}
function useData<T>(path:string){
  const [data,setData]=useState<T>();
  const [error,setError]=useState("");
  const [busy,setBusy]=useState(false);
  useEffect(()=>{
    let done=false;
    setData(undefined);setError("");
    jsonRequest<T>(path).then(v=>{if(!done)setData(v)}).catch(e=>{if(!done)setError(e.message)});
    return()=>{done=true};
  },[path]);
  async function update(method:string,body:unknown,suffix=""){
    setBusy(true);setError("");
    try{setData(await jsonRequest<T>(path+suffix,method,body));return true}
    catch(e){setError((e as Error).message);return false}
    finally{setBusy(false)}
  }
  return {data,error,busy,update};
}
const detail=(day:string,id?:string|null)=>id?<a href={`/api/days/${day}/evidence/${id}`} target="_blank" rel="noreferrer">原件 ↗</a>:null;
const topicLink=(date:string,fact:string,channel?:Channel,topic=false)=>
  `/?date=${date}&fact=${fact}&channel=${channel||"web"}${topic?"&view=topic":""}`;
const localTime=(value:string)=>new Date(value).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false});
const text=(value:string)=>value.replace(/\[([^\]]+)\]\([^)]+\)/g,"$1").replace(/`/g,"");

export function LayoutEditor({date,fact,title,body,value,change}:{date:string;fact:string;title:string;body:string;value:Layout;change:(v:Layout)=>void}){
  const [error,setError]=useState("");
  const [uploading,setUploading]=useState(false);
  const [preview,setPreview]=useState(false);
  const paragraphs=body.replace(/\r\n/g,"\n").split("\n\n").filter(p=>p.trim());
  const path=`/api/days/${date}/media/${fact}`;
  async function upload(file:File,cover:boolean){
    setUploading(true);setError("");
    try{
      const response=await fetch(path,{method:"POST",headers:{"Content-Type":file.type},body:file});
      if(!response.ok){
        if(response.status===413)throw new Error("图片最大 8 MB");
        const body=await response.json();throw new Error(body.error || "图片上传失败");
      }
      const {id}=await response.json();
      change(cover ? {...value,cover:id} : {...value,images:[...value.images,{media:id,after:paragraphs.length,alt:""}]});
    }catch(e){setError((e as Error).message)}finally{setUploading(false)}
  }
  function adjust(index:number,after:number){
    change({...value,images:value.images.map((img,i)=>i===index?{...img,after}:img).sort((a,b)=>a.after-b.after)});
  }
  function move(index:number,direction:number){
    const copy=value.images.slice(); const next=index+direction;
    if(next<0||next>=copy.length||copy[next].after!==copy[index].after)return;
    [copy[next],copy[index]]=[copy[index],copy[next]]; change({...value,images:copy});
  }
  const draw=(n:number)=>value.images.filter(img=>img.after===n).map((img,i)=><img key={i} src={`${path}/${img.media}`} alt={img.alt}/>);
  return <div className="layout-editor">
    <div className="ops-title"><h3>封面与图位</h3><button type="button" aria-pressed={preview} onClick={()=>setPreview(!preview)}>{preview?"返回装版":"预览成稿"}</button></div>
    {preview ? <div className="article-preview" aria-label="预览成稿">
      {value.cover && <img data-role="cover" src={`${path}/${value.cover}`} alt="封面"/>}
      <h2>{title}</h2>{draw(0)}
      {paragraphs.map((p,i)=><React.Fragment key={i}><p>{p}</p>{draw(i+1)}</React.Fragment>)}
      {value.images.some(i=>i.after>paragraphs.length) && <p role="alert">有配图超出正文段落，请返回装版调整。</p>}
    </div>:<>
      <div className="asset-actions">
        <label>选择封面<input type="file" accept="image/png,image/jpeg,image/webp" disabled={uploading} onChange={e=>{
          const file=e.currentTarget.files?.[0];e.currentTarget.value="";if(file)upload(file,true);
        }}/></label>
        <label>添加正文配图<input type="file" accept="image/png,image/jpeg,image/webp" disabled={uploading || value.images.length>=24} onChange={e=>{
          const file=e.currentTarget.files?.[0];e.currentTarget.value="";if(file)upload(file,false);
        }}/></label>
      </div>
      {value.cover && <div className="placement"><img src={`${path}/${value.cover}`} alt="当前封面"/>
        <button type="button" onClick={()=>change({...value,cover:null})}>移除封面</button></div>}
      {value.images.map((img,i)=><div className="placement" key={i}>
        <img src={`${path}/${img.media}`} alt={img.alt || `正文配图 ${i+1}`}/>
        <label>图 {i+1} <select value={img.after} onChange={e=>adjust(i,Number(e.target.value))}>
          {Array.from({length:paragraphs.length+1},(_,j)=><option key={j} value={j}>{j?`第 ${j} 段后`:"正文开头"}</option>)}
          {img.after>paragraphs.length && <option value={img.after}>请重新选位置</option>}
        </select></label>
        <input aria-label={`图 ${i+1} 的说明`} value={img.alt} placeholder="图片说明" maxLength={300} onChange={e=>
          change({...value,images:value.images.map((item,j)=>j===i?{...item,alt:e.target.value}:item)})}/>
        <button type="button" aria-label={`上移图 ${i+1}`} disabled={value.images[i-1]?.after!==img.after} onClick={()=>move(i,-1)}>↑</button>
        <button type="button" aria-label={`下移图 ${i+1}`} disabled={value.images[i+1]?.after!==img.after} onClick={()=>move(i,1)}>↓</button>
        <button type="button" onClick={()=>change({...value,images:value.images.filter((_,j)=>i!==j)})}>移除</button>
      </div>)}
    </>}
    {error&&<p role="alert">{error}</p>}
  </div>;
}

type CalendarRow={fact:string;channel:Channel;revision:number;due:string;deadline:string;issuer:string;state:string;title:string;job_id?:string;confirmed_at?:string};
type CalendarData={entries:CalendarRow[];pauses:{channel:Channel;reason:string}[]};
const slots:Record<string,string>={queued:"待执行",submitted:"待对账",cancelled:"已撤销",manual:"已交接人工",expired:"已过期",superseded:"已有新版"};
function beijingInput(offset:number) {
  return new Date(Date.now()+8*3600_000+offset*60_000).toISOString().slice(0,16);
}
export function Calendar({date,drafts}:{date:string;drafts:SavedDraft[]}){
  const {data,error,busy,update}=useData<CalendarData>(`/api/days/${date}/calendar`);
  const [selected,setSelected]=useState("");
  const [due,setDue]=useState(()=>beijingInput(0));
  const [deadline,setDeadline]=useState(()=>beijingInput(60));
  const [issuer,setIssuer]=useState("");
  const [pauseChannel,setPause]=useState<Channel>("x");
  const [reason,setReason]=useState("");
  const draft=drafts.find(d=>d.fact+":"+d.channel===selected);
  const send=(action:string,row:SavedDraft)=>update("POST",{action,channel:row.channel,fact:row.fact,revision:row.revision});
  return <section><h2>模拟排期 <small>· 北京时间</small></h2>
    <form className="ops-form" onSubmit={e=>{e.preventDefault();if(draft)update("POST",{
      action:"queue",fact:draft.fact,channel:draft.channel,revision:draft.revision,due:due+":00+08:00",
      deadline:deadline+":00+08:00",note:issuer,
    })}}>
      <label>稿件<select required value={selected} onChange={e=>setSelected(e.target.value)}><option value="">选择稿件</option>
        {drafts.map(r=><option key={r.fact+":"+r.channel} value={r.fact+":"+r.channel}>{channelName[r.channel]} · {r.title} · 第 {r.revision} 版</option>)}</select></label>
      <label>执行时刻<input required type="datetime-local" value={due} onChange={e=>setDue(e.target.value)}/></label>
      <label>最晚执行<input required type="datetime-local" value={deadline} onChange={e=>setDeadline(e.target.value)}/></label>
      <label>模拟授权人<input required value={issuer} maxLength={200} onChange={e=>setIssuer(e.target.value)}/></label>
      <button type="submit" disabled={busy || !draft}>排入模拟队列</button>
    </form>
    <div className="ops-form">
      <label>模拟渠道<select value={pauseChannel} onChange={e=>setPause(e.target.value as Channel)}>
        {channels.map(c=><option key={c} value={c}>{channelName[c]}</option>)}</select></label>
      {data?.pauses.find(p=>p.channel===pauseChannel) ? <>
        <span>{data.pauses.find(p=>p.channel===pauseChannel)?.reason}</span>
        <button disabled={busy} onClick={()=>update("POST",{action:"unpause",channel:pauseChannel})}>恢复渠道</button></>
      : <><label>暂停原因<input value={reason} maxLength={200} onChange={e=>setReason(e.target.value)}/></label>
        <button disabled={busy||!reason.trim()} onClick={()=>update("POST",{action:"pause",channel:pauseChannel,note:reason})}>暂停渠道</button></>}
    </div>
    {error&&<p role="alert">{error}</p>}
    {data?.entries.map(r=><article key={r.fact+":"+r.channel+":"+r.revision}>
      <p><a href={topicLink(date,r.fact,r.channel)}>{r.title}</a> · {channelName[r.channel]} · 第 {r.revision} 版</p>
      <p className="dim">{localTime(r.due)} 至 {localTime(r.deadline)} · {r.issuer} · {r.confirmed_at?"模拟已确认":slots[r.state]}</p>
      {r.state==="queued" && <div className="tabs">
        <button type="button" disabled={busy} onClick={()=>send("run_due",r)}>处理到期任务</button>
        <button type="button" disabled={busy} onClick={()=>send("cancel",r)}>撤销</button>
        <button type="button" disabled={busy} onClick={()=>send("manual",r)}>交给人工</button></div>}
      {r.job_id && <a href={r.confirmed_at?`/api/days/${date}/drafts/${r.fact}/${r.channel}/receipts/${r.revision}`:topicLink(date,r.fact,r.channel)}>{r.confirmed_at?"查看模拟回执":"打开稿件对账"} ↗</a>}
    </article>)}
    {data?.entries.length===0&&<p className="dim">还没有本地模拟排期。</p>}
  </section>;
}

type TopicData={topic:{revision:number;audience:string;question:string;owner:string}|null;
  feedback:{id:string;kind:string;channel:Channel;publication:string;source:string;quote:string;decision:string;owner:string;review_day:string;observed_at:string}[]};
export function Topic({date,fact}:{date:string;fact:string}){
  const {data,error,busy,update}=useData<TopicData>(`/api/days/${date}/topics/${fact}`);
  const topic=data?.topic;
  const [audience,setAudience]=useState("");
  const [question,setQuestion]=useState("");
  const [owner,setOwner]=useState("");
  const [feedback,setFeedback]=useState({kind:"observed",channel:"web",publication:"",source:"",quote:"",decision:"",owner:"",review_day:date,observed_at:beijingInput(0)});
  useEffect(()=>{if(data){setAudience(topic?.audience||"");setQuestion(topic?.question||"");setOwner(topic?.owner||"")}},[topic?.revision,!!data]);
  const field=(key:keyof typeof feedback,v:string)=>setFeedback({...feedback,[key]:v});
  return <>
    <h2>共享选题</h2>
    <form className="ops-form" onSubmit={e=>{e.preventDefault();update("PUT",{revision:topic?.revision||0,audience,question,owner})}}>
      <label>服务读者<input required value={audience} onChange={e=>setAudience(e.target.value)} maxLength={200}/></label>
      <label>要回答的问题<input required value={question} onChange={e=>setQuestion(e.target.value)} maxLength={600}/></label>
      <label>选题负责人<input required value={owner} onChange={e=>setOwner(e.target.value)} maxLength={100}/></label>
      <button disabled={busy||!data} type="submit">保存共享选题</button>
      {topic && <small>选题第 {topic.revision} 版</small>}
    </form>
    <h2>反馈与复查</h2>
    {data?.feedback.map(r=><article key={r.id}>
      <h3>{r.kind==="simulation"?"模拟反馈":"原件观察"} · {channelName[r.channel]}</h3>
      <p>{r.quote}</p><p>{r.decision} · {r.owner} · {r.review_day} 复查</p>
      {r.kind==="simulation"?<small>{r.publication} · {r.source}</small>:<><a href={r.publication} target="_blank" rel="noreferrer">公开稿件 ↗</a> {detail(date,r.source)}</>}
    </article>)}
    <form className="ops-form" onSubmit={async e=>{e.preventDefault();if(await update("POST",{...feedback,observed_at:feedback.observed_at+":00+08:00"},"/feedback")){
      setFeedback({...feedback,publication:"",source:"",quote:"",decision:""});
    }}}>
      <label>证据类型<select value={feedback.kind} onChange={e=>field("kind",e.target.value)}>
        <option value="observed">真实归档</option><option value="simulation">本地模拟</option></select></label>
      <label>渠道<select value={feedback.channel} onChange={e=>field("channel",e.target.value)}>{channels.map(c=><option key={c} value={c}>{channelName[c]}</option>)}</select></label>
      {([["publication",feedback.kind==="simulation"?"模拟任务号":"公开稿件链接"],["source",feedback.kind==="simulation"?"模拟回执号":"归档原件编号"],
        ["quote","归档原话或模拟反馈"],["decision","复查决定"],["owner","复查负责人"]] as const).map(([k,title])=>
        <label key={k}>{title}<input required value={feedback[k]} onChange={e=>field(k,e.target.value)}/></label>)}
      <label>观察时刻（北京）<input required type="datetime-local" value={feedback.observed_at} onChange={e=>field("observed_at",e.target.value)}/></label>
      <label>复查日（北京）<input required type="date" value={feedback.review_day} onChange={e=>field("review_day",e.target.value)}/></label>
      <button disabled={busy||!data} type="submit">登记反馈</button>
    </form>
    {error&&<p role="alert">{error}</p>}
  </>;
}

type Metric={engine:string;impressions:number|null;clicks:number|null;observed_at:string|null;scope?:string;window?:string;evidence?:string};
type WeekSample={title:string;url:string;value:number;age_minutes:number;archive_day:string};
type CurrentWeek={start:string;end:string;as_of:string;week_complete:boolean;basis:string;
  cohorts:{metric:string;observed_posts:number;at_24h:number;can_compare:boolean;samples:WeekSample[]}[];
    observed_decisions:(Followup&{publication:string})[];simulation_decisions_omitted:number;
    editorial_followups?:EditorialFollowup[]};
  // 编辑后续（原岗签收的编辑决定）：与读者回复分开，不计入真实反馈。
  export type EditorialFollowup={
    id:string; kind:string; channel:string; title:string; owner:string;
    decision:string; observation?:{label:string; scope:string; source:string; value:number};
    observed_at?:string; publication?:string;
    original_task?:{id:number; href:string; api_href:string; day:string; state:string; assignee:string; received_by?:string; received_at?:string};
    scope_note?:string; reader_reply_verified?:boolean; fact?:string|null;
  };
export type InsightsData={search:Metric[];search_review?:string;weekly:{date:string;summary:string[];actions:string[];evidence?:string}|null;
  current_week?:CurrentWeek;
  current_week_unavailable?:boolean;
  last_completed_week?:CurrentWeek;
  x:{samples:{title:string;url:string;observed_at:string;age_minutes:number|null;comparable_24h:boolean;metrics:Record<string,string|null>}[];observed_day?:string;
    account?:string;n_24h:number;comparison_ready:boolean;comparison_basis?:string;evidence?:string};
  nightly:{unknown_policy?:string;outcomes:{status:string;records:number}[];recent:{id:number;handle:string;status:string;date?:string;receipt_confirmed:boolean}[];
    unique_submissions?:number;confirmed_submissions?:number;source:string}};
export type Followup={day:string;fact:string;id:string;kind:string;channel:Channel;decision:string;owner:string;review_day:string};
function WeekEvidence({week}:{week:CurrentWeek}){
  return <section><h2>本周复盘 <small>{week.start} 至 {week.end} · {week.week_complete?"完整周":"进行中"}</small></h2>
    <p className="dim">观察截至 {localTime(week.as_of)}。{week.basis}。</p>
    <table><thead><tr><th>指标</th><th>有原件的帖子</th><th>约 24 小时</th><th>判断</th></tr></thead>
      <tbody>{week.cohorts.map(c=><tr key={c.metric}><td>{c.metric}</td><td>{c.observed_posts}</td>
        <td>{c.at_24h}</td><td>{c.can_compare?"有同口径样本":"样本不足，不排序"}</td></tr>)}</tbody></table>
    {week.cohorts.flatMap(c=>c.samples.map(r=><p key={c.metric+":"+r.url}>
      <a href={r.url} target="_blank" rel="noreferrer">{r.title} ↗</a> · {c.metric} {r.value} · 发出后 {r.age_minutes} 分钟
    </p>))}
    <h3>真实反馈与下次复查</h3>
    {week.observed_decisions.length===0&&<p className="dim">这周还没有登记到选题的真实反馈决定。</p>}
    {week.observed_decisions.map(r=><article key={r.day+":"+r.id}>
      <a href={topicLink(r.day,r.fact,r.channel,true)}>{r.decision} ↗</a> · {r.owner} · {r.review_day}
    </article>)}
    {!!week.editorial_followups?.length&&<>
      <h3>编辑后续</h3>
      <p className="dim">原岗签收的编辑决定；不与读者回复混合。</p>
      {week.editorial_followups.map(f=><article key={f.id}>
        <h4>{f.title}</h4>
        <p>{f.decision}</p>
        <p className="dim">
          {f.owner}
          {f.observation&&` · ${f.observation.label} ${f.observation.value}`}
          {f.observed_at&&` · 观察于 ${localTime(f.observed_at)}`}
        </p>
        <div className="tabs">
          {f.publication&&<a href={f.publication} target="_blank" rel="noreferrer">已发原帖 ↗</a>}
          {f.original_task?.href&&<a href={f.original_task.href}>原任务 #{f.original_task.id} ↗</a>}
        </div>
        {f.scope_note&&<p className="dim">{f.scope_note}</p>}
      </article>)}
    </>}
  </section>;
}
export function Insights({date,data,followups=[]}:{date:string;data?:InsightsData;followups?:Followup[]}){
  if(!data)return <p className="dim">本快照还未导入经营数据。</p>;
  return <>
    <section><h2>搜索</h2>{data.search.map(row=><article key={row.engine}><h3>{row.engine}</h3>
      <p>{row.impressions ?? "未取得"} 展示 · {row.clicks ?? "未取得"} 点击 · {row.scope}{row.window&&` · ${row.window}`} {detail(date,row.evidence)}</p>
      {row.observed_at&&<small>{localTime(row.observed_at)}</small>}</article>)}
      {detail(date,data.search_review)}</section>
    <section><h2>X 内容观察</h2>
      <p>{data.x.account} {data.x.observed_day} · {data.x.n_24h} 条有约 24 小时同口径读数
        {!data.x.comparison_ready&&" · 样本不足，不做表现排序"} {detail(date,data.x.evidence)}</p>
      {data.x.comparison_ready && <table><caption>{data.x.comparison_basis}</caption>
        <thead><tr><th>稿件</th><th>观察时长</th><th>展示量</th><th>链接点击量</th></tr></thead>
        <tbody>{data.x.samples.filter(r=>r.comparable_24h).map(r=><tr key={r.url}>
          <td>{r.title}</td><td>{r.age_minutes} 分钟</td>
          <td>{r.metrics?.展示量 ?? "未取得"}</td><td>{r.metrics?.链接点击量 ?? "未取得"}</td>
        </tr>)}</tbody></table>}
      {data.x.samples.map((r,i)=><article key={i}>{r.url?.startsWith("https://x.com/")?<a href={r.url} target="_blank" rel="noreferrer">{r.title} ↗</a>:<span>{r.title}</span>}
        <p>{localTime(r.observed_at)} · {r.age_minutes==null?"缺发布时间，无法确认观察时长":`${r.age_minutes} 分钟`}</p>
        <small>{Object.entries(r.metrics||{}).map(([k,v])=>`${k}：${v??"未取得"}`).join(" · ")}</small></article>)}
    </section>
    <section><h2>X 互动夜审 <small>· 旧台账只读</small></h2><p>{data.nightly.unknown_policy}</p>
      <p>动作收据 {data.nightly.unique_submissions??"未取得"} 条；其中已确认 {data.nightly.confirmed_submissions??"未取得"} 条。</p>
      <p>{data.nightly.outcomes.map(s=>`${({unknown:"回关未知",followed_back:"已回关",unconfirmed:"动作未确认",unfollowed:"已取关"} as Record<string,string>)[s.status]||s.status} ${s.records}`).join(" · ")}</p>
      <p className="path dim">{data.nightly.source}</p></section>
    <section><h2>选题复查</h2>
      {followups.length===0&&<p className="dim">还没有已登记的复查决定。</p>}
      {followups.map(r=><article key={r.day+":"+r.fact+":"+r.id}><a href={topicLink(r.day,r.fact,r.channel,true)}>{r.decision} ↗</a>
        <p>{r.review_day} · {r.owner} · {r.kind==="simulation"?"模拟":"真实归档"}</p></article>)}
    </section>
    {data.current_week&&<WeekEvidence week={data.current_week}/>}
    {data.current_week_unavailable&&<p role="status">本周复盘原件暂时读不到。</p>}
    {data.last_completed_week&&<WeekEvidence week={data.last_completed_week}/>}
    {data.weekly&&<section><h2>经营周报 · {data.weekly.date}</h2>
      {data.weekly.summary.map((line,i)=><p key={i}>{text(line)}</p>)}
      {data.weekly.actions.map((line,i)=><p key={i}>{text(line.replace(/^\| | \|$/g,"").replaceAll(" | "," · "))}</p>)}
      {detail(date,data.weekly.evidence)}</section>}
  </>;
}
