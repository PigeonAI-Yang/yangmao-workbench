// 视频指标 · 经营页班次与样本展示。
// 从 main.tsx 抽为独立模块，便于「经营」页与隔离 preview 复用同一 VideoStats 组件。
// 按 COO 反例在班次卡内按 surface 分「稿件列表 work_list / 单片分析 analysis」展示各自结果，
// 详情读到(observed)、错作品(analysis_work_unconfirmed)、限流(rate_limit+HTTP 429)三态分别可读。
import React from "react";

export type VideoMetrics = {
  platforms:{platform:string;configured:boolean;live_verified:boolean}[];
  jobs:{slot:string;state:string;scheduled_for:string;started_at?:string;finished_at?:string;
    result?:{scope?:string;gaps?:string[];video_disposition?:{no_new_video?:boolean};result?:{status:string;http_status?:number|null};
      // B 站创作者采集按 surface 分「稿件列表 work_list / 单片分析 analysis」，各自带 status/http_status，
      // 详情读到(observed)、错作品(analysis_work_unconfirmed)、限流(rate_limit+429)等需分别可读，
      // 不能三态共用同一句「后台读取样页已验证」。
      platforms?:{platform:string;work_id?:string;status?:string;original_url?:string|null;
        missing_metrics?:{metric:string;reason:string}[];
        surfaces?:{surface:string;status:string;http_status?:number|null;reason?:string;
          ambiguous_labels?:unknown;unconfirmed_labels?:unknown}[]}[]}}[];
  samples:{platform:string;account?:string;work_id:string;episode:string;metric:string;url:string;value:number;delta:number|null;
    observed_at:string|null;age_minutes:number|null;original:string;label?:string;unit?:string;period?:string;precision?:string}[];
};
const videoPlatforms:Record<string,string>={x:"X",bilibili:"B 站",youtube:"YouTube",wechat:"微信视频号"};
const metricNames:Record<string,string>={x_impressions:"展示量",x_post_views:"帖子查看",x_video_views:"视频浏览",
  x_unique_views:"独立浏览",bilibili_public_plays:"公开播放",bilibili_creator_plays:"创作中心播放量",
  video_views:"观看次数",thumbnail_impressions:"缩略图展示次数",unique_viewers:"独立观众",likes:"点赞数",comments:"评论数"};
export const videoRunLabels:Record<string,string>={queued:"待触发",running:"已启动，结果待回",archive_replayed:"归档已回放",
  creator_fixture_observed:"后台读取样页已验证",creator_observed:"创作中心样本已入库",identity_verified:"创作中心账号已核实",partial:"本班有缺口",failed:"执行失败",interrupted:"运行中断，结果待核",skipped:"未执行"};
const videoStopLabels:Record<string,string>={login_required:"统计专窗未登录",account_mismatch:"统计专窗账号不符",
  account_unconfirmed:"未能核实后台账号",work_unconfirmed:"未定位指定作品",metric_unconfirmed:"后台指标未能核实",
  rate_limit:"平台限流",forbidden:"后台拒绝访问",account_stop:"账号停点仍生效",verification_required:"平台要求验证",
  profile_reserved:"统计专窗正在使用",observer_error:"无法读取统计专窗",missed_window:"超过领取时窗",
  account_unconfigured:"尚未登记统计账号",account_identity_unconfirmed:"未能核实后台账号",
  profile_account_mismatch:"登记的统计账号与作品证据不符",shared_profile_unconfigured:"尚未配置受管共享窗口",
  no_bound_work:"尚无本期已核作品",work_identity_unconfirmed:"未核实所选作品",work_identity_ambiguous:"有多个候选作品，未读取",
  analytics_entry_unconfirmed:"未核实单片数据入口",metric_period_unconfirmed:"数据统计区间尚未核实",
  metrics_unconfirmed:"未读到可核指标",route_unconfirmed:"未到达登记页面",not_enabled:"本实例未启用后台读取"};
// B 站创作者采集的 surface（作品维度来源页）中文名与各自结果文案。
// 后端 platforms[].surfaces 已分「稿件列表 work_list / 单片分析 analysis」，status/http_status 各自独立，
// 详情读到/错作品/限流三态必须分开可读——不能用同一句笼统班次状态覆盖。
const videoSurfaceNames:Record<string,string>={work_list:"稿件列表",analysis:"单片分析"};
function videoSurfaceStatusLabel(s:{status:string;http_status?:number|null;reason?:string}):string{
  const code=s.http_status?`（HTTP ${s.http_status}）`:"";
  switch(s.status){
    case "observed":return "已读到";
    case "analysis_not_attempted":return s.reason&&s.reason!=="observed"?`本班未进入单片分析（列表侧：${videoSurfaceStatusLabel({status:s.reason})}）`:"本班未进入单片分析";
    case "analysis_work_unconfirmed":return "未定位指定作品，未读到分析";
    case "work_unconfirmed":return "未定位指定作品";
    case "rate_limit":return `平台限流${code}，未读到`;
    case "forbidden":return `后台拒绝访问${code}`;
    case "login_required":return "统计专窗未登录";
    case "account_mismatch":return "统计专窗账号不符";
    case "account_unconfirmed":return "未能核实后台账号";
    case "metric_unconfirmed":return "后台指标未能核实";
    case "sample_conflict":return s.reason?`样本冲突：${s.reason}`:"样本冲突";
    case "verification_required":return "平台要求验证";
    case "account_stop":return "账号停点仍生效";
    case "profile_reserved":return "统计专窗正在使用";
    case "observer_error":return "无法读取统计专窗";
    case "missed_window":return "超过领取时窗";
    default:return s.status;
  }
}
export function VideoStats({data}:{data?:VideoMetrics}) {
  if(!data)return null;
  const episodes=[...new Set(data.samples.map(s=>s.episode))];
  const when=(s:string)=>new Date(s).toLocaleString("zh-CN",{timeZone:"Asia/Shanghai",hour12:false});
  const slotLabel=(slot:string)=>{
    const platform=slot.match(/^(?:manual|scheduled)-(bili|youtube|wechat|x)-/)?.[1];
    const name=platform ? videoPlatforms[platform==="bili"?"bilibili":platform] : "";
    if(slot.startsWith("manual-"))return name+"手动采样";
    return [name,slot.endsWith("late")?"23:45 晚班":"19:00 班"].filter(Boolean).join(" · ");
  };
  return <section aria-label="视频指标"><h2>视频指标</h2>
    <p className="dim">此处区分各平台原始口径。回放读数来自历史原件。</p>
    {data.platforms.map(p=><p key={p.platform}>{videoPlatforms[p.platform]} · {p.live_verified?"后台已验证":p.configured?"已登记专窗，后台未验":"专窗未登记"}</p>)}
    {episodes.map(episode=><article key={episode}><h3>{episode} 期</h3>
      {data.samples.filter(s=>s.episode===episode).map((s,i)=><p key={s.platform+s.work_id+s.metric+i}>
        {s.url ? <a href={s.url} rel="noreferrer" target="_blank">{videoPlatforms[s.platform]}</a> : <strong>{videoPlatforms[s.platform]}</strong>}
        {" · "}{s.label||metricNames[s.metric]||s.metric} {s.value.toLocaleString("zh-CN")}{s.unit||""}
        {s.period==="since_published"&&" · 发布至今"}
        {s.precision==="creator_fixture_exact"&&" · 隔离样页"}
        {s.delta!==null&&" · 与前次相差 "+(s.delta>0?"+":"")+s.delta}
        {" · "}{s.observed_at?when(s.observed_at):"原班仅记约时"}{s.age_minutes!==null&&" · 片龄 "+s.age_minutes+" 分钟"}
        {" · "}<a href={"/api/video-originals/"+s.original} rel="noreferrer" target="_blank">原件</a>
      </p>)}
    </article>)}
    {data.jobs.map(job=><article key={job.slot}><h3>{slotLabel(job.slot)}</h3>
      <p>{videoRunLabels[job.state]??"班次状态待核"}
       {job.started_at&&" · 实际触发 "+when(job.started_at)}</p>
      {job.state==="creator_fixture_observed"&&<p className="dim">本机样页回执，未计入实际后台样本。</p>}
      {job.result?.result&&videoStopLabels[job.result.result.status]&&<p>{videoStopLabels[job.result.result.status]}
        {job.result.result.http_status&&`（HTTP ${job.result.result.http_status}）`}</p>}
      {job.result?.platforms?.filter(pl=>pl.platform==="youtube"||pl.platform==="wechat").map(pl=><p key={pl.platform}>
        {videoPlatforms[pl.platform]}{" · "}{pl.status==="sampled"?"已读到":(videoStopLabels[pl.status||""]||"结果待核")}
        {pl.missing_metrics?.length ? " · 未核："+pl.missing_metrics.map(m=>metricNames[m.metric]||m.metric).join("、") : ""}
        {pl.original_url&&<> · <a href={pl.original_url} rel="noreferrer" target="_blank">本班原件</a></>}
      </p>)}
      {/* B 站按 surface 分「稿件列表/单片分析」各自结果：详情读到、错作品、限流(429)三态分别可读，
          不再共用同一句班次状态。仅创作者采集班（platforms[].surfaces 存在）展示。 */}
      {job.result?.platforms?.map((pl,pi)=>pl.surfaces?.length?<div className="video-surfaces" key={pi}>
        {pl.surfaces.map((sf,si)=><p key={si} className={`video-surface video-surface--${sf.status==="observed"?"ok":"stop"}`}>
          <strong>{videoSurfaceNames[sf.surface]||sf.surface}</strong>
          {" · "}{videoSurfaceStatusLabel(sf)}
        </p>)}
      </div>:null)}
      {job.result?.video_disposition?.no_new_video&&<p>原班已观察范围内未见新增视频。</p>}
      {job.result?.gaps?.map(gap=><p key={gap}>{gap}</p>)}
    </article>)}
  </section>;
}
