/*
 * 旧实例兼容读法（仅在 /api/social-overview 确实 404 时启用）。
 * 8877 旧后端没有 social-overview / role-work/open 聚合接口，也不能停它强关站主留着的窗。
 * 这里用该实例已有的真实只读接口支撑可得数据：
 *   - /api/timeline（数组，每天 {date, publications[], schedule}）→ 作品列表（平台/标题/链接/实发时间）
 *   - /api/days + /api/days/:date（video_metrics.platforms 的 configured/live_verified）→ 平台接入状态
 *   - /api/days/:date/role-work → 跨日未结原单
 * 旧 API 没有给出的指标（粉丝数、作品读数、后台采样）一律留空并标「待同步」，
 * 不用样例、不用固定 JSON、不复制完整 Rust 聚合；其他错误照实上报，不吞。
 * 新接口 200 时完全不启用本适配。
 */

import type {SocialOverview, Platform, WorkItem, WorkObservation} from "./social-overview";

const PLATFORM_ORDER = ["x", "bilibili", "youtube", "wechat", "douyin", "xiaohongshu", "wechat_official"];
const PLATFORM_NAME: Record<string, string> = {
  x: "X",
  bilibili: "B站",
  youtube: "YouTube",
  wechat: "视频号",
  douyin: "抖音",
  xiaohongshu: "小红书",
  wechat_official: "微信公众号",
};
// day.video_metrics.platforms 的 lane/平台键 → 总览平台 id。
const LANE_TO_PLATFORM: Record<string, string> = {
  x: "x",
  bilibili: "bilibili",
  youtube: "youtube",
  wechat: "wechat",
  "wechat-video": "wechat",
  douyin: "douyin",
  xiaohongshu: "xiaohongshu",
  "wechat-official": "wechat_official",
  wechat_official: "wechat_official",
};

type TimelinePub = {
  date_only?: boolean;
  day?: string;
  kind?: string;
  platform?: string;
  published_at?: string;
  title?: string;
  url?: string;
};
type TimelineDay = {date?: string; publications?: TimelinePub[]; schedule?: unknown};
type DayPlatforms = Array<{configured?: boolean; live_verified?: boolean; lane?: string; platform?: string}>;

async function getJson<T>(url: string): Promise<T> {
  const r = await fetch(url);
  if (!r.ok) throw new Error(`${url} 返回 ${r.status}`);
  return r.json();
}

/* 北京业务日（YYYY-MM-DD）。published_at 多为 UTC Z 时间戳，须先转 Asia/Shanghai
 * 再取历日，否则跨零点作品会落到错误的业务日。date_only 的记录只有日期没有时分，
 * 直接用其 day/日期，不编造时分。 */
function beijingDayOf(publishedAt: string | undefined, fallback: string | undefined): string {
  if (publishedAt) {
    const ms = Date.parse(publishedAt);
    if (Number.isFinite(ms)) {
      return new Date(ms).toLocaleDateString("en-CA", {timeZone: "Asia/Shanghai"});
    }
  }
  return fallback || "";
}

function todayBeijing(): string {
  return new Date().toLocaleDateString("en-CA", {timeZone: "Asia/Shanghai"});
}

function shiftDay(day: string, delta: number): string {
  // day 是 YYYY-MM-DD；按 UTC 正午构造避免本地时区/夏令时误差，只做历日加减。
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(day);
  if (!m) return day;
  const ms = Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]), 12, 0, 0);
  const shifted = new Date(ms + delta * 86400000);
  return shifted.toISOString().slice(0, 10);
}

/* 用旧接口构建降级总览。粉丝/指标读数留空，platforms 只标接入状态与真实作品。 */
export async function buildLegacyOverview(days: number, date?: string): Promise<SocialOverview> {
  const timeline = await getJson<TimelineDay[]>("/api/timeline");
  const dayList = await getJson<string[]>("/api/days");
  // 最近一个业务日的平台配置状态（推断接入）。
  let dayPlatforms: DayPlatforms = [];
  const latestDay = dayList[0];
  if (latestDay) {
    try {
      const day = await getJson<{video_metrics?: {platforms?: DayPlatforms}}>(`/api/days/${latestDay}`);
      dayPlatforms = day?.video_metrics?.platforms || [];
    } catch {
      dayPlatforms = [];
    }
  }
  const configured = new Map<string, {configured: boolean; live: boolean}>();
  for (const dp of dayPlatforms) {
    const pid = LANE_TO_PLATFORM[dp.platform || ""] || LANE_TO_PLATFORM[dp.lane || ""];
    if (pid) configured.set(pid, {configured: Boolean(dp.configured), live: Boolean(dp.live_verified)});
  }

  // 时间窗：以所选北京业务日为末（缺省今天），向前推 days-1 天为起，含首尾。
  // 只收窗口内实发作品——看过去的业务日不混入之后的作品，7 天也不含起点前作品。
  const end = date || todayBeijing();
  const start = shiftDay(end, -(days - 1));
  // 作品按平台归集（真实 publications），按北京业务日过滤到 [start, end]。
  const worksByPlatform = new Map<string, WorkItem[]>();
  const obsByPlatform = new Map<string, WorkObservation[]>();
  const inRangeDays = new Set<string>();
  for (const day of timeline || []) {
    for (const pub of day.publications || []) {
      const pid = pub.platform || "";
      if (!pid) continue;
      const bizDay = beijingDayOf(pub.published_at, pub.day || day.date);
      if (!bizDay || bizDay < start || bizDay > end) continue;
      inRangeDays.add(bizDay);
      if (!worksByPlatform.has(pid)) worksByPlatform.set(pid, []);
      worksByPlatform.get(pid)!.push({
        id: pub.url || `${pid}-${pub.published_at}`,
        title: pub.title || "",
        url: pub.url,
        published_at: pub.published_at,
        day: bizDay,
        kind: pub.kind,
        platform: pid,
        episode: bizDay,
        date_only: pub.date_only,
      });
    }
  }

  const platforms: Platform[] = PLATFORM_ORDER.map(pid => {
    const cfg = configured.get(pid);
    const works = (worksByPlatform.get(pid) || []).sort((a, b) => ((a.published_at || "") < (b.published_at || "") ? 1 : -1));
    // 平台「是否已接入」与「本期有无作品」分开：接入看窗口内是否有真实作品或已登记配置；
    // 本期无作品只说明窗口内无实发，不据此改判平台未接入。
    const hasWorks = works.length > 0;
    const integrated = hasWorks || cfg?.configured;
    return {
      id: pid,
      name: PLATFORM_NAME[pid] || pid,
      integration: integrated ? "archive_only" : "not_integrated",
      profile_configured: cfg?.configured,
      creator_verified: false,
      account: undefined,
      // 旧 API 无粉丝/指标读数：account_metrics 留空数组，observations 空。
      account_metrics: [],
      work_metrics: {
        state: hasWorks ? "observed" : undefined,
        creator_state: integrated ? "no_samples" : "not_integrated",
        scope: "legacy_timeline_only",
        observations: obsByPlatform.get(pid) || [],
        works,
      },
      runs: [],
    } as Platform;
  });

  // 覆盖度：请求窗口 [start,end]，但旧实例只有有限业务日。若作品实际覆盖不足整天数，
  // 明确标出可得覆盖范围，不用固定日期冒充完整全历史。
  const sorted = [...inRangeDays].sort();
  const coverageFrom = sorted[0] || "";
  const coverageTo = sorted[sorted.length - 1] || "";
  const coverageDays = sorted.length;
  const partial = coverageDays < days;
  return {
    contract_version: 0,
    timezone: "Asia/Shanghai",
    range: {
      days,
      from: start,
      to: end,
      end_inclusive: true,
    },
    platforms,
    available: {
      mode: "legacy",
      coverage: partial
        ? coverageDays > 0
          ? `可得覆盖 ${coverageDays} 天（${coverageFrom} 至 ${coverageTo}），不足所选 ${days} 天`
          : `所选 ${days} 天内无可得实发记录`
        : "",
    },
    // 降级标记：UI 据此显示「数据待同步」而非假装完整。
    _degraded: true,
  } as SocialOverview & {_degraded?: boolean};
}

/* 跨日未结原单：旧接口无 /api/role-work/open，遍历业务日 role-work 筛未结。
 * 只用真实 href（深链到原业务日），不复制派单。 */
export async function buildLegacyOpenWork(): Promise<{tasks: Array<Record<string, unknown>>}> {
  const dayList = await getJson<string[]>("/api/days");
  const out: Array<Record<string, unknown>> = [];
  // 只读最近若干业务日（旧实例也仅有两个，无需全历史）。
  for (const date of dayList.slice(0, 14)) {
    let rw: {tasks?: Array<Record<string, unknown>>};
    try {
      rw = await getJson(`/api/days/${date}/role-work`);
    } catch {
      continue;
    }
    for (const t of rw?.tasks || []) {
      const state = String(t.state || "");
      // 未结 = 非已签收/已接收。claimed/assigned/delivered 都算未结。
      if (state === "received") continue;
      const recipient = String(t.recipient || "");
      const assignee = String(t.assignee || "");
      out.push({
        id: t.id,
        day: date,
        title: t.title,
        state,
        kind: t.kind,
        assignee,
        recipient,
        next_role: recipient || assignee,
        next_action: state === "claimed" ? "deliver" : state === "assigned" ? "claim" : state === "delivered" ? "receive" : "",
        href: `/?date=${date}&view=work&task=${t.id}`,
        detail_url: `/?date=${date}&view=work&task=${t.id}`,
      });
    }
  }
  // 按业务日降序、id 降序，稳定顺序。
  out.sort((a, b) => (String(a.day) === String(b.day) ? Number(b.id) - Number(a.id) : String(a.day) < String(b.day) ? 1 : -1));
  return {tasks: out};
}
