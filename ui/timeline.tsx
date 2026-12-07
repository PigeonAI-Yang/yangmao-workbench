import React, {useEffect, useMemo, useRef, useState} from "react";
import "./timeline.css";

/* ============================================================
 * 运营时间线 · 竖轴
 *
 * 数据 GET /api/timeline → DaySlice[]（实施方 Rust 只读接口）。
 * 排期(schedule.items[].at)与实发(publications[].published_at)分开：
 *   排期卡标「排期」；发布卡标「实发」，用真实 published_at。
 *   同一原帖两类卡各自按时间落点，便于核对原定 vs 实际。
 *   旧系统留档(archive_only / source 含「旧」)且无实发的排期 → 「旧排期 · 仅留档」，
 *   不套待执行/应执行视觉；有已确认实发的对照仍正常。
 * 时间从上到下、最新在上；缩放拉杆只改每小时纵向距离与刻度密度，范围不变。
 * ==========================================================*/

type LedgerItem = {
  id: string;
  kind: string;
  status: string;
  at: string;
  topic?: string;
  url?: string | null;
  receipt?: string | null;
  archive_only?: boolean;
};
type Ledger = {status: string; source: string; items: LedgerItem[]};

export type DaySlice = {
  date: string;
  schedule: Ledger;
  publications?: TLPublish[];
};

/* —— 实施方最小只读数据契约 ——
 * X 视频帖: runs/<date>/x-post-views.json → {post,url,published(UTC),postViews}
 * X 长文  : runs/<date>/x-long-read-*.json → published_at_utc,title,url,clean_text
 * B 站    : runs/<date>/bilibili-close-*-detail.json → html 内 BV 号/标题/UTC 时间
 */
export type TLPublish = {
  platform: "x" | "bilibili" | "web" | "wechat";
  kind: "video" | "article" | "post";
  title: string;
  url?: string | null;
  published_at?: string | null;
  date_only?: boolean;
  cover?: string | null;
  excerpt?: string | null;
  day: string;
};

/* ---- 岗位关系（关注/取关/复核）· 来自 /api/days/:date/role-work ——
 * 只取有 relationship 且 intent 非空的任务。
 * 真实动作仅 followed_manually / unfollowed_manually；
 * no_action / 复核类 / 未知 都不是关系变更，标「复核」不计为动作。
 * 夜审(nightly_audit)是对历史的复核，其记录不重复计作新一轮取关。 */
type RlObservation = {task: number; actor: string; outcome: string; at: string; evidence: string};
type RlRelationship = {
  account: string; target: string; url: string; intent: string;
  source: string; rationale: string; followback: string;
  observations: RlObservation[];
};
export type RlTask = {
  id: number; kind: string; title: string;
  relationship?: RlRelationship;
};

export type TLEvent = {
  key: string;
  ms: number;
  dateOnly: boolean;
  isSchedule: boolean;
  lane: string;
  platform: TLPublish["platform"];
  kindLabel: string;
  title: string;
  url?: string | null;
  excerpt?: string | null;
  cover?: string | null;
  state: "published" | "scheduled" | "due" | "pending" | "unknown" | "archive";
  stateLabel: string;
  timeLabel: string;
  timePrefix: "排期" | "实发" | "";
  subLabel?: string;
  paired: boolean;
  sortMs: number;
};

/* ---- 时间工具（北京时间）---- */
const BJ = "Asia/Shanghai";
function parseMs(iso: string | null | undefined): number | null {
  if (!iso) return null;
  const t = new Date(iso).getTime();
  return Number.isFinite(t) ? t : null;
}
function bjTime(ms: number): string {
  return new Date(ms).toLocaleTimeString("zh-CN", {timeZone: BJ, hour12: false, hour: "2-digit", minute: "2-digit"});
}
function bjDate(ms: number): string {
  return new Date(ms).toLocaleDateString("zh-CN", {timeZone: BJ, month: "numeric", day: "numeric"});
}
function bjWeekday(ms: number): string {
  return new Date(ms).toLocaleDateString("zh-CN", {timeZone: BJ, weekday: "short"});
}
function bjDateFull(ms: number): string {
  return new Date(ms).toLocaleDateString("zh-CN", {timeZone: BJ, year: "numeric", month: "numeric", day: "numeric"});
}
function dayMs(ms: number): number {
  return Math.floor((ms + 8 * 3600_000) / 86400_000) * 86400_000 - 8 * 3600_000;
}

const PLATFORM_CLASS: Record<string, string> = {
  x: "tl-platform--x", bilibili: "tl-platform--bilibili", web: "tl-platform--web", wechat: "tl-platform--wechat",
};
const PLATFORM_GLYPH: Record<string, string> = {
  x: "X", bilibili: "B", web: "站", wechat: "微",
};

function findScheduleByUrl(days: DaySlice[], url: string): LedgerItem | undefined {
  for (const day of days) {
    const hit = day.schedule.items.find(it => it.url === url);
    if (hit) return hit;
  }
  return undefined;
}
function isArchiveLedger(day: DaySlice): boolean {
  return day.schedule.source.includes("旧") || day.schedule.items.some(it => it.archive_only === true);
}

/* ---- 归一化：跨 day 收集 schedule 与 publications ---- */
export function collectAllEvents(days: DaySlice[]): TLEvent[] {
  const pubByUrl = new Map<string, TLPublish & {ms: number | null}>();
  const pubs: (TLPublish & {ms: number | null})[] = [];
  for (const day of days) {
    for (const p of day.publications || []) {
      const ms = parseMs(p.published_at);
      const rec = {...p, day:p.day || day.date, ms};
      pubs.push(rec);
      if (p.url) pubByUrl.set(p.url, rec);
    }
  }

  const out: TLEvent[] = [];
  const seenScheduleKeys = new Set<string>();

  for (const day of days) {
    const archiveLedger = isArchiveLedger(day);
    for (const it of day.schedule.items) {
      const dedupeKey = `${it.id}|${it.at}|${it.url || ""}`;
      if (seenScheduleKeys.has(dedupeKey)) continue;
      seenScheduleKeys.add(dedupeKey);

      const ms = parseMs(it.at);
      if (ms == null) continue;

      const executed = it.status === "published";
      const hasUrl = !!it.url;
      const pair = hasUrl && it.url ? pubByUrl.get(it.url) : undefined;
      const paired = !!pair;
      const realTitle = pair?.title;
      const title = realTitle || (it.topic ? `选题 ${it.topic}` : "X 长文");

      const archiveOnly = it.archive_only === true || archiveLedger;

      let state: TLEvent["state"];
      let stateLabel: string;
      let subLabel: string | undefined;

      if (executed) {
        if (paired && pair.ms != null) {
          state = "published";
          stateLabel = "排期已执行";
          subLabel = `实发 ${bjTime(pair.ms)}`;
        } else {
          state = "unknown";
          stateLabel = "结果待确认";
          subLabel = "实发时刻待确认";
        }
      } else if (archiveOnly) {
        // 旧系统留档、无实发的排队项：不会执行，仅留档
        state = "archive";
        stateLabel = "旧排期 · 仅留档";
        subLabel = undefined;
      } else if (it.status === "queued") {
        state = "scheduled";
        stateLabel = "待执行";
        subLabel = hasUrl ? undefined : "仅知排期";
      } else {
        state = "pending";
        stateLabel = it.status;
        subLabel = "仅知排期";
      }

      out.push({
        key: `sch|${it.id}|${it.at}|${it.url || ""}`,
        ms,
        dateOnly: false,
        isSchedule: true,
        lane: "X 长文",
        platform: "x",
        kindLabel: it.kind || "X 长文",
        title,
        url: it.url || null,
        excerpt: null,
        state,
        stateLabel,
        timeLabel: bjTime(ms),
        timePrefix: "排期",
        subLabel,
        paired,
        sortMs: ms,
      });
    }
  }

  for (const p of pubs) {
    const dateOnly = p.date_only === true || p.ms == null;
    const baseMs = dateOnly ? parseMs(`${p.day}T00:00:00+08:00`) : p.ms;
    if (baseMs == null) continue;
    let subLabel: string | undefined;
    if (p.url) {
      const sched = findScheduleByUrl(days, p.url);
      if (sched) {
        const sms = parseMs(sched.at);
        if (sms != null) subLabel = `排期 ${bjTime(sms)}`;
      }
    }
    const paired = !!(p.url && findScheduleByUrl(days, p.url));
    const lane = p.platform === "bilibili" ? "B 站"
      : p.kind === "article" ? "X 长文"
      : p.kind === "video" ? "X 视频"
      : p.kind === "post" ? "X 短帖"
      : "X 短帖";
    out.push({
      key: `pub|${p.platform}|${p.url || p.title}`,
      ms: baseMs,
      dateOnly,
      isSchedule: false,
      lane,
      platform: p.platform,
      kindLabel: p.kind === "video" ? "视频" : p.kind === "article" ? "长文" : "帖子",
      title: p.title,
      url: p.url || null,
      excerpt: p.excerpt || null,
      cover: p.cover || null,
      state: "published",
      stateLabel: "已发布",
      timeLabel: dateOnly ? "时刻未记录" : bjTime(baseMs),
      timePrefix: dateOnly ? "" : "实发",
      subLabel,
      paired,
      sortMs: baseMs,
    });
  }

  // 竖轴：最新在上 → 按时间倒序
  return out.sort((a, b) => b.sortMs - a.sortMs);
}

/* ---- 提取岗位关系事件（关注/取关/复核）----
 * 只取有 relationship 且 intent 非空的任务；按其 observations 分类。
 * 真实动作(followed/unfollowed_manually)标为已关注/已取关；
 * 其余(no_action/未知/复核/回关观察)标「复核」，不计为动作。
 * 夜审(nightly_audit)的取关记录是历史复核，不重复计作新一轮取关。 */
export function collectRelationshipEvents(daysTasks: {date: string; tasks: RlTask[]}[]): TLEvent[] {
  const out: TLEvent[] = [];
  for (const {tasks} of daysTasks) {
    for (const task of tasks) {
      const rel = task.relationship;
      if (!rel || !rel.intent) continue;
      const isNightly = rel.intent === "nightly_audit";
      for (const obs of rel.observations || []) {
        const ms = parseMs(obs.at);
        if (ms == null) continue;

        const isFollow = obs.outcome === "followed_manually";
        const isUnfollow = obs.outcome === "unfollowed_manually" && !isNightly;
        const isAction = isFollow || isUnfollow;

        let stateLabel: string;
        let title: string;
        let state: TLEvent["state"];
        if (isFollow) {
          stateLabel = "已关注";
          title = `已关注 @${rel.target}`;
          state = "published";
        } else if (isUnfollow) {
          stateLabel = "已取关";
          title = `已取关 @${rel.target}`;
          state = "due";
        } else {
          // 复核结论 / 未知 / 夜审历史：不是关系变更动作
          state = "unknown";
          if (obs.outcome === "no_action") {
            stateLabel = "复核 · 不操作";
            // 按 intent 区分「不操作」的含义：关注候选=不新增关注、取关复核=不取关、夜审=未改变关系
            if (rel.intent === "unfollow_review") {
              title = `复核 @${rel.target} · 本轮不取关`;
            } else if (isNightly) {
              title = `复核 @${rel.target} · 夜审未改变关系`;
            } else {
              title = `复核 @${rel.target} · 本轮不新增关注`;
            }
          } else if (obs.outcome === "followback_confirmed") {
            stateLabel = "复核 · 已回关";
            title = `复核 @${rel.target} · 已确认回关`;
          } else if (obs.outcome === "no_followback_observed") {
            stateLabel = "复核 · 未回关";
            title = `复核 @${rel.target} · 有明确未回关证据`;
          } else {
            stateLabel = "复核 · 待确认";
            title = `复核 @${rel.target}`;
          }
          if (isNightly) {
            stateLabel = `夜审 · ${stateLabel}`;
          }
        }

        out.push({
          key: `rl|${task.id}|${obs.at}|${obs.outcome}`,
          ms,
          dateOnly: false,
          isSchedule: false,
          lane: "互动",
          platform: "x",
          kindLabel: "互动",
          title,
          url: rel.url || null,
          excerpt: obs.evidence || rel.rationale || null,
          state,
          stateLabel,
          timeLabel: bjTime(ms),
          timePrefix: isAction ? "实发" : "",
          subLabel: isAction ? undefined : "非关注/取关动作",
          paired: false,
          sortMs: ms,
        });
      }
    }
  }
  return out;
}

/* ---- 列内纵向避重：按时间定位自然 y，重叠则顺延 ----
 * events 同列、已按时间倒序(新→旧)。yOf 给自然 y(新在上)。
 * 卡片高约 cardH，若当前卡 top < 上一卡 bottom+gap 则下移。返回 key→y。 */
function layoutColumn(events: TLEvent[], yOf: (ms: number) => number, cardH: number, gap: number) {
  const placed = new Map<string, number>();
  let lastBottom = -Infinity;
  // 按自然 y 升序(从上到下)处理
  const sorted = [...events].sort((a, b) => yOf(a.ms) - yOf(b.ms));
  for (const ev of sorted) {
    let top = yOf(ev.ms);
    if (top < lastBottom + gap) top = lastBottom + gap;
    placed.set(ev.key, top);
    lastBottom = top + cardH;
  }
  return placed;
}

/* ---- 刻度步长（随缩放密度选）---- */
function chooseTickStep(pxPerHour: number): number {
  // 目标：相邻刻度至少 ~44px，尽量用整齐步长
  const steps = [
    5 * 60_000, 10 * 60_000, 15 * 60_000, 30 * 60_000,
    3600_000, 2 * 3600_000, 3 * 3600_000, 6 * 3600_000, 12 * 3600_000, 86400_000,
  ];
  for (const s of steps) {
    const px = (s / 3600_000) * pxPerHour;
    if (px >= 44) return s;
  }
  return 86400_000;
}
function isBjMidnight(ms: number): boolean {
  return new Date(ms + 8 * 3600_000).getUTCHours() === 0;
}

const CARD_H = 92;
const CARD_GAP = 8;
const SCALE_COLS = ["X 视频", "X 长文", "X 短帖", "B 站", "互动"];

export function Timeline({days}: {days: DaySlice[]}) {
  const [mode, setMode] = useState<"today" | "7d" | "custom">("7d");
  const [customStart, setCustomStart] = useState("");
  const [customEnd, setCustomEnd] = useState("");
  const [openKey, setOpenKey] = useState<string | null>(null);
  // 缩放：每小时纵向像素，范围 24–240，默认 64
  const [pxPerHour, setPxPerHour] = useState(64);
  const scrollRef = useRef<HTMLDivElement>(null);
  // 换屏翻页（站主规则：任何区域不内部滚动，只翻页）：
  // 轨道总长 trackHeight 仍按真实时间比例排布；视口 overflow 隐藏，
  // 用 translateY(-ty) 一次挪一屏。tyRaw 是用户翻到的位移（未夹取），
  // 渲染时按轨高与视口实高夹取得到 ty，缩放/改窗口后不会越界。
  const [tyRaw, setTyRaw] = useState(0);
  const [vpH, setVpH] = useState(0);

  // 岗位关系（关注/取关/复核）：复用已存在的只读 /api/days/:date/role-work。
  // 数据不全时只显示实际可读日期，不用零补缺。
  const [relEvents, setRelEvents] = useState<TLEvent[]>([]);
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const datesRes = await fetch("/api/days");
        if (!datesRes.ok) return;
        const dateList: string[] = await datesRes.json();
        const perDay = await Promise.all(
          dateList.map(async d => {
            try {
              const r = await fetch(`/api/days/${d}/role-work`);
              if (!r.ok) return {date: d, tasks: [] as RlTask[]};
              const data = await r.json();
              return {date: d, tasks: (data.tasks || []) as RlTask[]};
            } catch {
              return {date: d, tasks: [] as RlTask[]};
            }
          })
        );
        if (!cancelled) setRelEvents(collectRelationshipEvents(perDay));
      } catch {
        /* 岗位关系接口不可达时静默：发布/排期不受影响 */
      }
    })();
    return () => { cancelled = true; };
  }, []);

  const allEvents = useMemo(() => {
    const base = collectAllEvents(days);
    return [...base, ...relEvents].sort((a, b) => b.sortMs - a.sortMs);
  }, [days, relEvents]);

  const range = useMemo(() => {
    const nowMs = Date.now();
    const todayStart = dayMs(nowMs);
    if (mode === "today") {
      return {start: todayStart, end: todayStart + 86400_000};
    }
    if (mode === "custom" && customStart && customEnd) {
      const s = parseMs(`${customStart}T00:00:00+08:00`);
      const e = parseMs(`${customEnd}T23:59:59+08:00`);
      if (s != null && e != null && e > s) return {start: s, end: e};
    }
    // 近 7 天：北京今日与前 6 个自然日，右端开区间（不含明天），不因未来排期右扩
    return {start: todayStart - 6 * 86400_000, end: todayStart + 86400_000};
  }, [mode, customStart, customEnd]);

  const spanMs = Math.max(range.end - range.start, 3600_000);
  const pxPerMs = pxPerHour / 3600_000;
  // 竖轴：y=0 在 range.end(最新)，向下增大到 range.start(最早)
  const yOf = (ms: number) => (range.end - ms) * pxPerMs;
  const trackHeight = Math.ceil(spanMs * pxPerMs) + 40;

  const visible = useMemo(
    () => allEvents.filter(e => e.ms >= range.start && e.ms < range.end),
    [allEvents, range]
  );

  // 列分配
  const cols = useMemo(() => {
    const m = new Map<string, TLEvent[]>();
    for (const c of SCALE_COLS) m.set(c, []);
    for (const ev of visible) {
      if (!m.has(ev.lane)) m.set(ev.lane, []);
      m.get(ev.lane)!.push(ev);
    }
    return m;
  }, [visible]);
  const activeCols = SCALE_COLS.filter(c => (cols.get(c) || []).length > 0);
  const colCount = Math.max(activeCols.length, 1);

  // 每列纵向避重
  const colLayouts = useMemo(() => {
    const m = new Map<string, Map<string, number>>();
    for (const c of activeCols) {
      m.set(c, layoutColumn(cols.get(c) || [], yOf, CARD_H, CARD_GAP));
    }
    return m;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [cols, activeCols.join(","), pxPerHour, range.start, range.end]);

  // 刻度
  const ticks = useMemo(() => {
    const step = chooseTickStep(pxPerHour);
    const out = new Map<number, {ms: number; isDay: boolean; label: string}>();
    const firstDay = dayMs(range.start);
    // 日期由贯穿标带表达，刻度轨只放时刻；0 点整仍用时刻刻度(00:00)锚定每天
    if (step < 86400_000) {
      for (let t = firstDay; t <= range.end; t += step) {
        if (t >= range.start && t < range.end) {
          if (!out.has(t)) out.set(t, {ms: t, isDay: false, label: bjTime(t)});
        }
      }
    }
    return Array.from(out.values()).sort((a, b) => a.ms - b.ms);
  }, [range, pxPerHour]);

  // 日期分段标带：每天 0 点一条，贯穿事件区。最新在上 → 从 range.end 往回找每天 0 点
  const dayBands = useMemo(() => {
    // 每天日期标在该天区域顶部。竖轴最新在上 → 一天的区域顶部是次日 0 点，
    // 「次日 0 点 − 1ms」仍属当天。故标带定位用 top = d + 86400（区域顶），label 用 d 的日期。
    const arr: {topMs: number; label: string; week: string; isToday: boolean}[] = [];
    const todayStart = dayMs(Date.now());
    for (let d = dayMs(range.end - 1); d >= range.start; d -= 86400_000) {
      arr.push({
        topMs: d + 86400_000,
        label: bjDate(d),
        week: bjWeekday(d),
        isToday: d === todayStart,
      });
    }
    return arr;
  }, [range]);

  // 视口实高：不能靠 flex 链（父块 overflow:hidden 只裁不约束，内容会把视口撑成轨高，
  // 分页就失效）。直接量「分页容器内部底缘 − 视口当前顶缘」，得到一屏真正可用的高度，
  // 用像素高度固定视口。ResizeObserver 跟着元素重算，窗口尺寸变化也兜底重算。
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const measure = () => setVpH(prev => {
      const host = el.closest(".pagefit") || el.parentElement;
      if (!host) return prev;
      const hostRect = host.getBoundingClientRect();
      const bottom = hostRect.top + host.clientHeight;
      const top = el.getBoundingClientRect().top;
      const v = Math.max(200, Math.floor(bottom - top) - 4);
      return Math.abs(v - prev) > 1 ? v : prev;
    });
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    window.addEventListener("resize", measure);
    return () => {ro.disconnect(); window.removeEventListener("resize", measure)};
  }, []);

  // 换屏后的位移夹取与可见时间窗（渲染期推导，tyRaw 不变，缩放/改窗自动收敛）。
  const scale = pxPerHour / 3600_000;
  const totalH = trackHeight;
  const maxTy = Math.max(0, totalH - vpH);
  const ty = Math.min(Math.max(tyRaw, 0), maxTy);
  const fits = totalH <= vpH + 1;
  const visibleMs = vpH > 0 ? vpH / scale : 0;
  const visEndMs = range.end - ty / scale;
  const visStartMs = Math.max(range.start, visEndMs - visibleMs);
  // 翻页步长比一屏短一张卡的高度，相邻两屏有重叠参照，不打断时间阅读。
  const pageStep = Math.max(160, vpH - CARD_H - CARD_GAP);
  const goNewer = () => setTyRaw(cur => Math.max(0, cur - pageStep));
  const goOlder = () => setTyRaw(cur => Math.min(maxTy, cur + pageStep));
  const winLabel = fits
    ? `${bjDate(visStartMs)} ${bjTime(visStartMs)} — ${bjDate(range.end - 1)} ${bjTime(range.end - 1)}（全部）`
    : `${bjDate(visStartMs)} ${bjTime(visStartMs)} — ${bjDate(visEndMs)} ${bjTime(visEndMs)}`;

  // 缩放锚定：用当前位移算出视口中心时刻，按新比例直接落到同一时刻，
  // 两个 setState 同批提交，不出现先跳顶再回位的闪烁。
  function onZoom(v: number) {
    const centerMs = range.end - (ty + vpH / 2) / scale;
    const ns = v / 3600_000;
    setTyRaw(Math.max(0, (range.end - centerMs) * ns - vpH / 2));
    setPxPerHour(v);
  }

  // 进页落点：不是范围最顶端（最新几小时常是空白，要连翻多屏才看到东西），
  // 而是「最新事件所在屏」——把最新事件放到视口上方留一屏头的位置。
  // 每个范围只自动定位一次（range 变化时复位标记），之后翻页/缩放/数据刷新都不再抢位置。
  const positionedRef = useRef(false);
  useEffect(() => { positionedRef.current = false; }, [mode, customStart, customEnd]);
  useEffect(() => {
    if (positionedRef.current) return;
    if (!visible.length) { setTyRaw(0); return; }
    const newestMs = Math.max(...visible.map(e => e.ms));
    setTyRaw(Math.max(0, yOf(newestMs) - 96));
    positionedRef.current = true;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [visible, mode, customStart, customEnd]);

  const zoomLabel = pxPerHour >= 120 ? "极细" : pxPerHour >= 80 ? "细" : pxPerHour >= 48 ? "适中" : pxPerHour >= 32 ? "粗" : "极粗";

  return (
    <div className="tl">
      <div className="tl-bar">
        <div className="tl-ranges" role="group" aria-label="时间范围">
          <button type="button" aria-pressed={mode === "today"} onClick={() => setMode("today")}>今天</button>
          <button type="button" aria-pressed={mode === "7d"} onClick={() => setMode("7d")}>近 7 天</button>
          <button type="button" aria-pressed={mode === "custom"} onClick={() => setMode("custom")}>自定义</button>
        </div>
        {mode === "custom" && (
          <label className="tl-custom">
            <input type="date" value={customStart} onChange={e => setCustomStart(e.target.value)} />
            至
            <input type="date" value={customEnd} onChange={e => setCustomEnd(e.target.value)} />
          </label>
        )}
        <div className="tl-zoom">
          <span className="tl-zoom-label">时间尺度</span>
          <input
            type="range"
            min={24}
            max={240}
            step={8}
            value={pxPerHour}
            aria-label={`时间尺度，当前每小时 ${pxPerHour} 像素，${zoomLabel}`}
            onChange={e => onZoom(Number(e.target.value))}
          />
          <span className="tl-zoom-val">{zoomLabel} · {pxPerHour}px/h</span>
        </div>
        <div className="tl-pager" role="group" aria-label="按屏翻页">
          <button type="button" disabled={fits || ty <= 0} onClick={goNewer}>上一屏 · 更新</button>
          <span className="tl-pager-win">{winLabel}</span>
          <button type="button" disabled={fits || ty >= maxTy} onClick={goOlder}>下一屏 · 更早</button>
        </div>
        <div className="tl-legend" aria-label="状态图例">
          <span><i className="tl-dot tl-dot--published" />已发布</span>
          <span><i className="tl-dot tl-dot--scheduled" />待执行</span>
          <span><i className="tl-dot tl-dot--due" />已取关</span>
          <span><i className="tl-dot tl-dot--unknown" />留档/复核/待确认</span>
        </div>
      </div>

      <div className="tl-scroll" ref={scrollRef} style={{height: vpH || undefined}}>
        {/* 泳道列头独立于平移内容，始终贴在视口顶部 */}
        <div className="tl-colheads" aria-hidden="true">
          {activeCols.map((colName, ci) => (
            <div key={colName} className="tl-colhead" style={{width: `${100 / colCount}%`}}>
              {colName}
            </div>
          ))}
        </div>
        <div className="tl-body" style={{height: trackHeight, transform: `translateY(${-ty}px)`}}>
          {/* 左刻度轨 */}
          <div className="tl-scale" style={{height: trackHeight}}>
            {ticks.map(t => (
              <div key={t.ms} className={t.isDay ? "tl-tick tl-tick--day" : "tl-tick"} style={{top: yOf(t.ms)}}>
                {t.label}
              </div>
            ))}
          </div>

          {/* 右事件区 */}
          <div className="tl-events" style={{position: "relative", height: trackHeight}}>
            {visible.length === 0 && (
              <div className="tl-empty">该时间范围内没有已记录的发布或排期事件</div>
            )}
            {/* 日期分段标带：贯穿事件区，醒目分隔每一天 */}
            {dayBands.map(b => (
              <div key={`band-${b.topMs}`} className="tl-dayband" style={{top: yOf(b.topMs)}}>
                <span className="tl-dayband-label">
                  {b.label}
                  <small>{b.week}{b.isToday ? " · 今天" : ""}</small>
                </span>
              </div>
            ))}
            {activeCols.map((colName, ci) => {
              const colEvents = cols.get(colName) || [];
              const layout = colLayouts.get(colName);
              const leftPct = (ci / colCount) * 100;
              const widthPct = 100 / colCount;
              return (
                <div
                  key={colName}
                  className="tl-col"
                  style={{left: `${leftPct}%`, width: `${widthPct}%`, paddingRight: 12, paddingTop: 4}}
                >
                  {colEvents.map(ev => {
                    const top = layout?.get(ev.key);
                    if (top == null) return null;
                    const open = openKey === ev.key;
                    const interactive = !!(ev.url || ev.excerpt);
                    return (
                      <div key={ev.key} className="tl-node" style={{top, left: 0, right: 12}}>
                        <span className="tl-node-dot" style={{background: stateColor(ev.state)}} title={ev.stateLabel} />
                        <span className="tl-lead" />
                        <div
                          className={interactive ? "tl-card tl-card--click" : "tl-card"}
                          role={interactive ? "button" : undefined}
                          tabIndex={interactive ? 0 : undefined}
                          aria-expanded={interactive ? open : undefined}
                          onClick={() => interactive && setOpenKey(open ? null : ev.key)}
                          onKeyDown={e => {
                            if (interactive && (e.key === "Enter" || e.key === " ")) {
                              e.preventDefault();
                              setOpenKey(open ? null : ev.key);
                            }
                          }}
                        >
                          <div className="tl-card-head">
                            <span className={`tl-platform ${PLATFORM_CLASS[ev.platform] || ""}`}>
                              {PLATFORM_GLYPH[ev.platform] || "·"}
                            </span>
                            <span className="tl-card-meta" style={{margin: 0}}>
                              <span className="tl-card-time">
                                {ev.timePrefix ? `${ev.timePrefix} ` : ""}{ev.timeLabel}
                              </span>
                              <span className={`tl-state tl-state--${ev.state}`}>{ev.stateLabel}</span>
                            </span>
                          </div>
                          <div className="tl-card-title">{ev.title}</div>
                          {ev.subLabel && <div className="tl-card-sub">{ev.subLabel}</div>}
                          {open && (
                            <div className="tl-detail">
                              {ev.isSchedule && <div><b>排期时间</b> {bjTime(ev.ms)}（{bjDateFull(ev.ms)}）</div>}
                              {ev.excerpt && <div>{ev.excerpt}</div>}
                              {ev.cover && <img src={ev.cover} alt="" style={{maxWidth: "100%", borderRadius: 4}} />}
                              {ev.url && (
                                <a className="tl-open" href={ev.url} target="_blank" rel="noreferrer" onClick={e => e.stopPropagation()}>
                                  打开原帖 ↗
                                </a>
                              )}
                              {!ev.url && !ev.excerpt && <div>仅知排期，暂无可打开的原帖</div>}
                            </div>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              );
            })}
          </div>
        </div>
      </div>
    </div>
  );
}

function stateColor(state: TLEvent["state"]): string {
  switch (state) {
    case "published": return "#a6dbab";
    case "scheduled": return "#edc479";
    case "due": return "#efad97";
    case "archive": return "#8a877c";
    default: return "#6a6860";
  }
}

export function TimelinePage({days}: {days: DaySlice[]}) {
  return (
    <main style={{maxWidth: 1360, margin: "auto", padding: "20px 32px 50px"}}>
      <header style={{display: "flex", alignItems: "center", justifyContent: "space-between", marginBottom: 16}}>
        <h1 style={{fontSize: 23, margin: 0}}>时间线</h1>
        <span className="dim">北京时间 · 竖轴 · 最新在上</span>
      </header>
      <Timeline days={days} />
    </main>
  );
}
