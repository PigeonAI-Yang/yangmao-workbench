import React, {useMemo, useState} from "react";
import {Ico} from "./proto-icons";
import type {Platform, WorkItem, AccountMetrics} from "./social-overview";

/*
 * 平台详情页（站主验收原型的 expanded 模式）。
 * 点平台卡片或左侧平台名进入，覆盖内容区；「返回平台总览」/Escape 回列表。
 * 结构对照原型：platform-heading（logo+名称+粉丝）→ 指标 segment → 大图表（每日读数）
 * → 创作者数据分组 segment（账号总览/稿件分析/流量与观众/收益与直播…，按平台不同）
 * → studio-grid 指标项 → 查看账号。时间范围 7/30/90 在详情内仍生效。
 *
 * 数据归属严格：账号公示粉丝来自 account_metrics（public_snapshot），不插造缺日；
 * 单帖读数来自 work_metrics.observations（individual_work_snapshots），非账号总量；
 * 未接入/无权限/未采的字段一律标「—」，绝不造值。creator_state 标注后台采样状态。
 */

/* 各平台创作者数据分组（对照原型 creatorFields）。键用平台 id。
 * 每组 [标签, 字段名列表]；字段值由 fillStudio 按真实来源填充，无来源给 —。 */
export const CREATOR_GROUPS: Record<string, Array<[string, string]>> = {
  bilibili: [
    ["账号总览", "当前粉丝|粉丝净增|播放|点赞|评论|投币|收藏|分享|弹幕|稿件数|主页访问|新增关注"],
    ["稿件分析", "播放|点赞|投币|收藏|评论|弹幕|分享|平均播放进度|观众留存|播放转粉率|稿件带来的关注|完播率"],
    ["流量与观众", "播放来源|粉丝播放|游客播放|粉丝活跃时段|观众年龄|观众性别|观众地区|新增关注|取消关注"],
    ["收益与直播", "创作激励|充电收益|直播观看人数|峰值在线|新增关注|直播收益"],
  ],
  youtube: [
    ["频道总览", "当前订阅|订阅净增|播放|观看时长（小时）|点赞|评论|分享|估算收入"],
    ["内容与触达", "播放|缩略图展示|展示点击率|独立观众|流量来源|YouTube 搜索字词|外部来源|Shorts 有效观看|选择观看比例|发布内容数"],
    ["互动与留存", "点赞|评论|分享|观看时长（小时）|平均观看时长|平均观看百分比|观众留存|片尾画面点击率"],
    ["受众", "月度观众|新观众|偶尔观看者|常看观众|回访观众|当前订阅|订阅净增|观众年龄|观众性别|主要地区|观看设备|观众活跃时段"],
    ["收益", "估算收入|每千次观看收入 RPM|广告收入|会员收入|超级留言及感谢|按内容收入"],
  ],
  wechat: [
    ["账号总览", "当前粉丝|粉丝净增|新增关注|取消关注|播放|点赞|评论|转发|收藏|发布数"],
    ["视频分析", "播放|点赞|评论|转发|收藏|平均观看时长|完播率|视频带来的关注|播放来源"],
    ["观众与粉丝", "当前粉丝|新增关注|取消关注|粉丝净增|观众年龄|观众性别|观众地区|粉丝活跃时段"],
    ["直播与收益", "观看人数|观看次数|峰值在线|平均观看时长|点赞|评论|分享|直播新增关注|直播收益|创作分成"],
  ],
  douyin: [
    ["账号总览", "当前粉丝|粉丝净增|新增关注|取消关注|播放|点赞|评论|分享|收藏|作品数|主页访问"],
    ["作品分析", "播放|点赞|评论|分享|收藏|完播率|平均观看时长|观看留存|作品带来的关注"],
    ["流量与粉丝", "流量来源|当前粉丝|新增关注|取消关注|粉丝净增|粉丝活跃时段|观众年龄|观众性别|观众地区"],
    ["直播与收益", "观看人数|观看次数|峰值在线|平均停留时长|点赞|评论|分享|直播新增关注|直播收益"],
  ],
  xiaohongshu: [
    ["账号总览", "当前粉丝|粉丝净增|新增粉丝|主页访客|曝光|观看／阅读|互动|笔记发布数"],
    ["笔记分析", "曝光|观看／阅读|封面点击率|点赞|收藏|评论|分享|笔记带来的关注|流量来源|平均观看时长|完播率"],
    ["粉丝与来源", "当前粉丝|新增粉丝|流失粉丝|粉丝净增|观众年龄|观众性别|观众地区|活跃时段|推荐来源|搜索来源"],
    ["直播", "直播观看人数|观看次数|在线峰值|平均观看时长|互动|直播新增粉丝"],
  ],
  wechat_official: [
    ["账号总览", "当前关注|关注净增|新增关注|取消关注|阅读人数|阅读次数|分享人数|发布篇数"],
    ["图文分析", "送达人数|公众号会话阅读人数|公众号会话阅读次数|图文页阅读人数|图文页阅读次数|原文页阅读人数|原文页阅读次数|分享人数|分享次数|收藏人数|收藏次数|阅读来源"],
    ["用户与消息", "当前关注|新增关注|取消关注|关注净增|关注来源|用户地区|用户性别|消息发送人数|消息发送次数"],
    ["广告收益", "广告曝光|广告点击|广告点击率|广告收入"],
  ],
  // X 用默认四分组（原型 studioTabs）。
  x: [
    ["账号总览", "当前粉丝|粉丝净增|曝光|互动|互动率|主页访问|发帖数|点赞|回复|转发|书签|分享"],
    ["单帖指标", "帖子曝光|点赞|回复|转发|引用|书签|分享|链接点击|详情展开|媒体互动|主页点击|帖子带来的关注"],
    ["视频指标", "视频播放|自然播放|推广播放|播放启动|平均观看时长|观看总时长|25% 留存|50% 留存|75% 留存|完播率|行动按钮点击|观看设备"],
    ["受众", "当前粉丝|粉丝净增|新增关注|取消关注|观看地区|观看设备"],
  ],
};

const PLATFORM_ICON: Record<string, {icon: string; color: string}> = {
  x: {icon: "x", color: "#171717"},
  bilibili: {icon: "bili", color: "#0e9fd8"},
  youtube: {icon: "yt", color: "#e43137"},
  wechat: {icon: "wxv", color: "#f08519"},
  douyin: {icon: "dou", color: "#171717"},
  xiaohongshu: {icon: "red", color: "#e43137"},
  wechat_official: {icon: "wx", color: "#20bf53"},
};

const fmt = (n: number | null | undefined) => (n == null ? "—" : n.toLocaleString("zh-CN"));
const compact = (n: number | null | undefined) =>
  n == null ? "—" : n >= 10000 ? Number((n / 10000).toFixed(1)) + "万" : fmt(n);
const signed = (n: number | null | undefined) => (n == null ? "—" : (n >= 0 ? "+" : "") + fmt(n));

export function accountMetricsOf(p: Platform): AccountMetrics | undefined {
  const v = p.account_metrics as AccountMetrics[] | AccountMetrics | undefined;
  if (!v) return undefined;
  return Array.isArray(v) ? v[0] : v;
}

/* 把真实来源映射到分组字段值。规则：
 * - 当前粉丝/当前订阅/当前关注 ← account_metrics.latest（public_snapshot）；
 * - 粉丝净增/订阅净增/关注净增 ← change_between_samples（样本间变动，非完整时窗净增，但
 *   是唯一真实口径；原型语义即「样本间变动」，此处沿用并依赖页面口径说明）；
 * - 播放/曝光/帖子查看/视频浏览量 等 ← 单帖 observations（individual_work_snapshots），
 *   取该 metric 最新一笔，仅作单帖参考；多帖不合计；
 * - 其余无来源字段一律 —。 */
export function fillStudio(p: Platform, label: string): string {
  const am = accountMetricsOf(p);
  const obs = p.work_metrics?.observations || [];
  const latestFans = am?.latest?.value ?? null;
  const change = am?.change_between_samples ?? null;
  // 单帖 metric 最新值索引。
  const latestByMetric = (key: string) => {
    const rows = obs.filter(o => o.metric === key && typeof o.value === "number");
    if (!rows.length) return null;
    return [...rows].sort((a, b) => ((a.observed_at || "") < (b.observed_at || "") ? -1 : 1)).at(-1)?.value ?? null;
  };
  const fansWords = ["当前粉丝", "当前订阅", "当前关注"];
  if (fansWords.includes(label)) return fmt(latestFans);
  if (["粉丝净增", "订阅净增", "关注净增"].includes(label)) return signed(change);
  // 单帖口径映射（按平台 metric 名）。
  const singleMap: Record<string, string[]> = {
    曝光: ["x_impressions"],
    帖子曝光: ["x_impressions"],
    展示量: ["x_impressions"],
    播放: ["bilibili_public_plays", "x_video_views"],
    视频播放: ["x_video_views"],
    视频浏览量: ["x_video_views"],
    帖子查看: ["x_post_views"],
    独立浏览量: ["x_unique_views"],
    独立观众: ["x_unique_views"],
  };
  for (const key of Object.keys(singleMap)) {
    if (label === key) {
      for (const mk of singleMap[key]) {
        const v = latestByMetric(mk);
        if (v != null) return compact(v) + ""; // 单帖读数，口径在页脚说明
      }
      return "—";
    }
  }
  return "—";
}

export function PlatformDetailPage({
  p,
  days,
  onBack,
  chart,
  embedded=false,
}: {
  embedded?: boolean;
  p: Platform;
  days: number;
  onBack: () => void;
  chart: React.ReactNode;
}) {
  const meta = PLATFORM_ICON[p.id] || {icon: "doc", color: "#555"};
  const am = accountMetricsOf(p);
  const latestFans = am?.latest?.value ?? null;
  const fansLabel = am?.label || (p.id === "youtube" ? "订阅" : p.id === "wechat_official" ? "关注" : "粉丝");
  const groups = CREATOR_GROUPS[p.id] || CREATOR_GROUPS.x;
  const [tab, setTab] = useState(0);
  const activeGroup = groups[Math.min(tab, groups.length - 1)];
  const fields = activeGroup[1].split("|");
  const integrated = p.integration !== "not_integrated";
  const creatorState = p.work_metrics?.creator_state;
  // 该分组是否有任何真实值（决定note文案）。
  const readings = fields.map(name=>({name,value:integrated?fillStudio(p,name):"—"}));
  const anyValue = readings.some(r=>r.value!=="—");
  const missing = readings.filter(r=>r.value==="—");

  return (
    <div className="pdt">
      {!embedded&&<div className="pdt-topbar">
        <button type="button" className="pdt-back" onClick={onBack}>
          <Ico name="back" size={16} />
          返回平台总览
        </button>
      </div>}

      <div className="pdt-heading">
        <span className="pdt-logo" style={embedded?undefined:{color: meta.color}}>
          <Ico name={meta.icon} size={30} />
        </span>
        <span className="pdt-title">
          <strong>{p.name}</strong>
          <small>
            {fansLabel} {integrated ? fmt(latestFans) : "—"}
            {creatorState ? (
              <em className={`pdt-creator pbadge ${creatorState === "observed" ? "pbadge--good" : "pbadge--wait"}`}>
                {creatorState === "observed" ? "后台有样本" : creatorState === "no_samples" ? "后台无样本" : creatorState === "not_integrated" ? "后台未接入" : creatorState}
              </em>
            ) : null}
          </small>
        </span>
      </div>

      {/* 大图表（指标 segment + 每日读数），由父级按 days/metric 渲染 */}
      {chart}

      {/* 创作者数据分组 */}
      <section className="pdt-studio" aria-label={`${p.name} 创作者数据`}>
        <div className="studio-top">
          <h2>{p.name} 创作者数据</h2>
          <div className="pseg studio-seg" role="group" aria-label="创作者数据分类">
            {groups.map(([label], i) => (
              <button key={label} className={embedded?"tab":undefined} type="button" aria-pressed={i === tab} onClick={() => setTab(i)}>
                {label}
              </button>
            ))}
          </div>
        </div>
        {(!embedded||anyValue)&&<div className="studio-grid">
          {(embedded?readings.filter(r=>r.value!=="—"):readings).map(r=><div className="studio-item" key={r.name}><small>{r.name}</small><strong>{r.value}</strong></div>)}
        </div>}
        {embedded&&missing.length>0&&<details className="missing-fields" key={activeGroup[0]}><summary>暂无读数的指标（{missing.length}）</summary><ul>{missing.map(r=><li key={r.name}>{r.name}</li>)}</ul></details>}
        <p className="studio-note">
          {embedded&&integrated&&anyValue?"单帖读数不代表账号总量。":!integrated
            ? "该平台未接入，暂无创作者数据。"
            : anyValue
              ? "— 表示暂无该字段数据或未核对账号权限；单帖读数非账号总量。"
              : embedded?"本组暂无读数或未核对账号权限。":"— 暂无对应数据或未核对账号权限。"}
        </p>
      </section>

      {p.account?.url ? (
        <a className="sov-account pdt-account" href={p.account.url} target="_blank" rel="noreferrer">
          <Ico name="external" size={16} />
          查看账号
        </a>
      ) : null}
    </div>
  );
}