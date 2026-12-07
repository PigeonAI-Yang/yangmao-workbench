import React, {useEffect, useLayoutEffect, useMemo, useRef, useState} from "react";
import {Ico, PLATFORM_META} from "./proto-icons";
import {PlatformDetailPage} from "./platform-detail";
import {buildLegacyOverview} from "./compat-overview";

/*
 * 社媒总览 · 站主验收原型的核心视图，接真实只读接口 GET /api/social-overview。
 * 布局/交互复刻原型：左平台卡片列表（logo+粉丝+核心指标+趋势火花线+右箭头），
 * 右详情面板（每日柱状/粉丝折线图、指标 segment、近 N 天 fact 行、查看账号）。
 *
 * 真实数据归属（README:111，严格区分）：
 * - account_metrics 是账号公示粉丝的有出处观察（points/latest），不插造缺日；
 *   change_between_samples 只是首尾两笔之差，不是完整时窗粉丝净增。
 * - work_metrics.observations 是「单作品采样」，附作品 ID/来源/数值，不是账号总量，
 *   也不能合计成每日平台总量；卡片与详情都按单帖口径展示并标注。
 * - integration=not_integrated 的平台明确标「未接入」，不用演示值冒充。
 * - creator_state 区分 后台样本/无后台样本/未接入；账号公示数与作品公开计数不算后台采样。
 */

export type MetricPoint = {
  artifact?: string;
  day?: string;
  observed_at?: string | null;
  source?: string;
  url?: string;
  value: number;
};

export type AccountMetrics = {
  id?: string;
  label?: string;
  latest?: MetricPoint | null;
  points?: MetricPoint[];
  change_between_samples?: number | null;
  change_from?: MetricPoint | null;
  scope?: string;
  state?: string;
};

export type WorkObservation = {
  label: string;
  // 采集当时的指标原名（最终后端 A191171A+ 提供）：label 已被 canonical 化为「视频浏览量」，
  // 11/27 等历史批次的原名「浏览量」在 raw_label。点详情优先 raw_label 再退 label，
  // 兼容只回 label 的旧后端（5E77，11/27 label 本身就是「浏览量」）。
  raw_label?: string | null;
  metric: string;
  value: number | string;
  unit?: string | null;
  observed_at?: string | null;
  day?: string;
  source?: string;
  surface?: string;
  precision?: string;
  work_id?: string;
  original_url?: string | null;
  age_minutes?: number;
};

/* ===== 单作品指标的「序列身份」 =====
 * 后端 creator 采样器把同一作品 analysis 页的多个不同指标（播放量/完播率/平均播放时长…）
 * 都写成同一个 metric=bilibili_creator_visible_metric，只能靠 原名label+单位unit+来源surface 区分；
 * 而 X 等平台本身 metric 已唯一。因此序列身份不能只用 metric——否则四个不同指标会串成一条线、
 * 不同单位（次/%/秒）画在一起、完播率等条目还会在去重时丢失。
 * 这里用 metric+label+unit+surface 复合键作为序列身份；metric 唯一时退化为原 metric，行为不变。 */
export function seriesKeyOf(o: WorkObservation): string {
  // canonical 平台指标（x_video_views 等）本身已唯一确定口径，序列键不含 label——
  // 同一 metric 的不同采集命名（浏览量/视频浏览量）归并同一条线；其余（B 站压扁 metric）
  // 仍需 label+unit+surface 复合键区分不同指标。
  const labelPart = isCanonicalMetric(o.metric) ? "" : (o.label || "");
  return [o.metric || "", labelPart, o.unit ?? "", o.surface ?? ""].join("::");
}

/* 观测数值：可能是数字也可能是字符串（creator fixture 的 value:"1300"/"32.5"/"25.5"）。
 * 解析成数字用于绘图与比较；无法解析返回 null，该点不参与序列。 */
function numValue(o: WorkObservation): number | null {
  if (typeof o.value === "number" && Number.isFinite(o.value)) return o.value;
  if (typeof o.value === "string") {
    const n = parseFloat(o.value.replace(/[,\s]/g, ""));
    if (Number.isFinite(n)) return n;
  }
  return null;
}

/* 指标tab/序列身份条目：按复合键去重，label 同名但来源 surface 不同的标注来源页区分。 */
type MetricSeries = {
  key: string;
  label: string;
  unit?: string | null;
  surface?: string;
  obs: WorkObservation;
};

/* 来源页中文名（标注同名指标区分用）。 */
const SURFACE_LABEL: Record<string, string> = {
  work_list: "稿件列表",
  analysis: "稿件分析",
};
/* 平台特定且本身唯一的 canonical 指标：后端把 X 后台同一视频浏览指标在不同采集批次的
 * 命名（「浏览量」/「视频浏览量」）都映射到同一 metric=x_video_views，label 只保留当时原名。
 * 这些 metric 本身就唯一确定口径，序列归组不拆 label——否则同一作品同一视频浏览会被拆成
 * 「浏览量」「视频浏览量」两条线。display 统一用 canonical 中文名；当时原名在点详情保留。
 * B 站 bilibili_creator_visible_metric 不在此列——它把多个不同指标压进同一 metric，
 * 必须靠 label+unit+surface 区分（播放量/完播率/平均播放时长）。 */
const CANONICAL_METRIC_LABEL: Record<string, string> = {
  x_impressions: "展示量",
  x_post_views: "帖子查看",
  x_unique_views: "独立浏览量",
  x_video_views: "视频浏览量",
};
function isCanonicalMetric(metric?: string): boolean {
  return !!metric && metric in CANONICAL_METRIC_LABEL;
}
function surfaceTag(surface?: string): string {
  if (!surface) return "";
  return SURFACE_LABEL[surface] || surface;
}

/* 从 observations 构建去重后的指标序列身份列表（按出现顺序）。
 * 同名 label 若对应多个不同复合键（不同 surface/单位），在 label 后附来源页区分，
 * 保证列表与详情同名「播放量」能区分来自稿件列表还是稿件分析。 */
function buildMetricSeries(obs: WorkObservation[]): MetricSeries[] {
  const seen = new Map<string, MetricSeries>();
  for (const o of obs) {
    if (!o.metric) continue;
    const key = seriesKeyOf(o);
    // canonical 指标的 display 统一用 canonical 中文名（视频浏览量），不随采集批次命名漂移；
    // 其余用采集原 label。
    const displayLabel = isCanonicalMetric(o.metric) ? CANONICAL_METRIC_LABEL[o.metric!] : (o.label || o.metric);
    if (!seen.has(key)) seen.set(key, {key, label: displayLabel, unit: o.unit, surface: o.surface, obs: o});
  }
  const list = [...seen.values()];
  // 同名 label 出现多次时，给每个附来源页/单位后缀区分。
  const labelCount = new Map<string, number>();
  for (const s of list) labelCount.set(s.label, (labelCount.get(s.label) || 0) + 1);
  return list.map(s => {
    if ((labelCount.get(s.label) || 0) > 1) {
      const tag = surfaceTag(s.surface) || (s.unit ? `单位${s.unit}` : "");
      if (tag) return {...s, label: `${s.label}·${tag}`};
    }
    return s;
  });
}

export type WorkItem = {
  id: string;
  title: string;
  url?: string;
  published_at?: string;
  day?: string;
  kind?: string;
  platform?: string;
  episode?: string;
  date_only?: boolean;
};

export type WorkMetrics = {
  state?: string;
  creator_state?: string;
  scope?: string;
  observations?: WorkObservation[];
  works?: Array<{items?: WorkItem[]; scope?: string; state?: string} | WorkItem>;
};

export type PlatformRun = {
  id: string;
  day?: string;
  state?: string;
  result?: string;
  started_at?: string;
  finished_at?: string;
  work_id?: string;
};

export type Platform = {
  id: string;
  name: string;
  integration?: string;
  profile_configured?: boolean;
  creator_verified?: boolean;
  account?: {id?: string; url?: string} | null;
  account_metrics?: AccountMetrics[] | AccountMetrics;
  work_metrics?: WorkMetrics;
  runs?: PlatformRun[];
};

/* account_metrics 是数组（每平台一个粉丝/订阅指标元素），取首元素；兼容对象形态。 */
function accountMetricsOf(p: Platform): AccountMetrics | undefined {
  const v = p.account_metrics as AccountMetrics[] | AccountMetrics | undefined;
  if (!v) return undefined;
  return Array.isArray(v) ? v[0] : v;
}

export type SocialOverview = {
  contract_version?: number;
  timezone?: string;
  range?: {days: number; from: string; to: string; end_inclusive?: boolean};
  platforms: Platform[];
  available?: Record<string, string>;
};

/* 平台卡片顺序 = 后端约定顺序，图标/品牌色映射。 */
const PLATFORM_ORDER = ["x", "bilibili", "youtube", "wechat", "douyin", "xiaohongshu", "wechat_official"];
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
/* 单位拼接：百分比直接贴数字（32.5%），其余单位前留一个空格（25.5 秒）；无单位留空。 */
const unitSuffix = (unit?: string | null) => (!unit ? "" : unit === "%" ? "%" : " " + unit);
const signed = (n: number | null | undefined) => (n == null ? "—" : (n >= 0 ? "+" : "") + fmt(n));

export function useOverview(date: string, days: number, refresh=0) {
  const [data, setData] = useState<SocialOverview | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);
  useEffect(() => {
    let active = true;
    setLoading(true);
    const q = new URLSearchParams();
    if (date) q.set("date", date);
    q.set("days", String(days));
    fetch(`/api/social-overview?${q}`)
      .then(async r => {
        if (!r.ok) {
          // 旧实例无此聚合接口（8877 404）。仅 404 时降级用已有的 timeline/days
          // 真实字段构建可得作品与接入状态；粉丝/指标读数旧接口未提供，留空标待同步。
          // 其他错误（5xx/网络）照实上报，不降级掩盖。
          if (r.status === 404) return {legacy: true as const};
          throw new Error(`接口返回 ${r.status}`);
        }
        return r.json();
      })
      .then(async d => {
        if ((d as {legacy?: boolean})?.legacy) {
          const legacyData = await buildLegacyOverview(days, date);
          if (active) {
            setData(legacyData);
            setError("");
          }
          return;
        }
        if (active) {
          setData(d);
          setError("");
        }
      })
      .catch(e => {
        if (active) setError(e.message || "读取失败");
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [date, days, refresh]);
  return {data, error, loading};
}


/* 用 ResizeObserver 量容器宽度，让内部图表按可用空间重排坐标，
 * 而不是把固定宽 SVG 整体缩放——缩放会把轴刻度和文字一起缩到看不清。 */
function useMeasureWidth(): [React.RefObject<HTMLDivElement | null>, number] {
  const ref = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(entries => {
      const w = entries[0]?.contentRect?.width || 0;
      setWidth(prev => (Math.abs(prev - w) > 1 ? w : prev));
    });
    ro.observe(el);
    setWidth(el.clientWidth || 0);
    return () => ro.disconnect();
  }, []);
  return [ref, width];
}

/* 测卡片列的「可用高度」：不能量元素自身（父块 overflow:hidden 只裁不约束，
 * 内容会把容器撑到全高，分页失效）。量「分页容器内部底缘 − 元素顶缘 − 后续兄弟占用」，
 * 减足底部注释行与其间距，卡片在 720p 下正确分页而不压住注释。 */
function useMeasureHeight(dep: unknown): [React.RefObject<HTMLDivElement | null>, number] {
  const ref = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(0);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setHeight(prev => {
      const host = el.closest(".pagefit") || el.parentElement;
      if (!host) return prev;
      const hostRect = host.getBoundingClientRect();
      const bottom = hostRect.top + host.clientHeight;
      const top = el.getBoundingClientRect().top;
      // 卡片列之后还有底部注释行（约一行字 + 上间距），给它留出位置。
      const reserve = 34;
      const v = Math.max(120, Math.floor(bottom - top) - reserve);
      return Math.abs(v - prev) > 1 ? v : prev;
    });
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    window.addEventListener("resize", measure);
    return () => {ro.disconnect(); window.removeEventListener("resize", measure)};
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [dep]);
  return [ref, height];
}

/* 粉丝趋势火花线：用 account_metrics.points 的真实观察值（不插造缺日）。
 * 少于 2 笔或全为 null 时返回 null，由调用方显示「—」。 */
function Sparkline({points, id}: {points: MetricPoint[]; id: string}) {
  const ref = useRef<HTMLSpanElement>(null);
  const series = useMemo(() => {
    const vals = (points || []).map(p => p?.value).filter(v => typeof v === "number") as number[];
    return vals;
  }, [points]);
  if (series.length < 2) return <span className="sov-spark-missing">—</span>;
  const w = 220;
  const h = 64;
  const lo = Math.min(...series);
  const hi = Math.max(...series);
  const span = Math.max(1, hi - lo);
  const step = w / Math.max(1, series.length - 1);
  const y = (v: number) => h - 8 - ((v - lo) / span) * (h - 18);
  const pts = series.map((v, i) => `${(i * step).toFixed(1)},${y(v).toFixed(1)}`).join(" ");
  return (
    <svg className="sov-spark" viewBox={`0 0 ${w} ${h}`} aria-hidden="true">
      <defs>
        <linearGradient id={`sov-fade-${id}`} x2="0" y2="1">
          <stop stopColor="#3188ff" stopOpacity=".18" />
          <stop offset="1" stopColor="#3188ff" stopOpacity="0" />
        </linearGradient>
      </defs>
      <polygon fill={`url(#sov-fade-${id})`} points={`0,${h} ${pts} ${w},${h}`} />
      <polyline
        points={pts}
        fill="none"
        stroke="#1675f2"
        strokeWidth="1.7"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

export function SocialOverviewPage({date}: {date: string}) {
  const [days, setDays] = useState(30);
  const {data, error, loading} = useOverview(date, days);
  const platforms = useMemo(() => {
    const list = data?.platforms || [];
    return [...list].sort((a, b) => PLATFORM_ORDER.indexOf(a.id) - PLATFORM_ORDER.indexOf(b.id));
  }, [data]);
  const [selected, setSelected] = useState(0);
  // 卡片列表分页：按容器实高决定每页几张，溢出只翻页不滚动（站主要求）。
  const [cardsRef, cardsHeight] = useMeasureHeight(Boolean(data));
  const firstCardRef = useRef<HTMLDivElement>(null);
  const [cardRowH, setCardRowH] = useState(0);
  const [cardPage, setCardPage] = useState(0);
  useLayoutEffect(() => {
    const h = firstCardRef.current?.offsetHeight || 0;
    if (h && h !== cardRowH) setCardRowH(h);
  });
  // expandedId 非空 = 详情模式（对照原型 expanded）：点平台卡片/左侧平台名进入，
  // 覆盖内容区，「返回平台总览」/Escape 回列表。右侧简报不等于详情。
  const [expandedId, setExpandedId] = useState<string | null>(null);
  useEffect(() => {
    if (selected >= platforms.length) setSelected(0);
  }, [platforms.length, selected]);
  const cur = platforms[selected];
  const expandedPlatform = expandedId ? platforms.find(p => p.id === expandedId) : null;

  const openDetail = (id: string, index: number) => {
    setSelected(index);
    setExpandedId(id);
  };
  const closeDetail = () => setExpandedId(null);

  // 详情模式 Escape 返回（对照原型）。
  useEffect(() => {
    if (!expandedId) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setExpandedId(null);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [expandedId]);

  // 左侧「平台」导航点击：写入 hash(#platform-id)，进入该平台详情（原型：点平台名展开完整数据区）。
  useEffect(() => {
    const applyHash = () => {
      const h = (window.location.hash || "").replace(/^#platform-/, "");
      if (!h) return;
      const idx = platforms.findIndex(p => p.id === h);
      if (idx >= 0) {
        setSelected(idx);
        setExpandedId(h);
        window.scrollTo({top: 0});
      }
    };
    applyHash();
    window.addEventListener("hashchange", applyHash);
    return () => window.removeEventListener("hashchange", applyHash);
  }, [platforms]);

  if (error) return <p role="alert" className="sov-error">社媒总览读取失败：{error}</p>;
  if (loading && !data) return <p className="dim">正在读取社媒总览…</p>;
  if (!data) return null;

  const degraded = Boolean((data as {_degraded?: boolean})._degraded);

  // ===== 详情模式：单平台完整数据区 =====
  if (expandedPlatform) {
    return (
      <div className="sov sov--detail">
        <PlatformDetailPage
          p={expandedPlatform}
          days={days}
          onBack={closeDetail}
          chart={<DetailChart p={expandedPlatform} days={days} degraded={degraded} />}
        />
        <div className="sov-detail-range">
          <span className="dim">时间范围</span>
          <div className="pseg" role="group" aria-label="时间范围">
            {[7, 30, 90].map(d => (
              <button key={d} type="button" aria-pressed={days === d} onClick={() => setDays(d)}>
                {d} 天
              </button>
            ))}
          </div>
        </div>
        <p className="sov-footnote dim">
          {data.range ? `${data.range.from} 至 ${data.range.to}` : ""}
          {" · "}数据来自平台公开快照与已核原帖，单作品读数非账号总量；未接入平台不提供数据。
          {data.available?.coverage ? ` ${data.available.coverage}。` : ""}
          {degraded ? " 当前为旧实例兼容读法，粉丝数与指标读数待同步。" : ""}
        </p>
      </div>
    );
  }

  // ===== 总览模式：平台卡片列表 + 右侧简报 =====
  return (
    <div className="sov">
      <div className="sov-head">
        <div className="sov-title">
          <h1>社媒总览</h1>
          <span className="muted">{platforms.length} 个平台</span>
        </div>
        <div className="pseg sov-range" role="group" aria-label="时间范围">
          {[7, 30, 90].map(d => (
            <button key={d} type="button" aria-pressed={days === d} onClick={() => setDays(d)}>
              {d} 天
            </button>
          ))}
        </div>
      </div>

      {degraded ? (
        <p className="sov-degraded-note dim">旧实例兼容读法：作品与接入状态为真实记录，粉丝数与指标读数旧接口未提供，待同步。</p>
      ) : null}

      <div className="sov-body">
        <div ref={cardsRef} style={{display: "flex", flexDirection: "column", minHeight: 0}}>
          {(() => {
            // 卡片行高：layout effect 量的首卡实高（含间距 12px），未量到先按 104px 估计
            const rowH = (cardRowH || 92) + 12;
            // 容器高度未量到之前先整页（不进分页），量到后按实高切片；
            // 注意不能 || platforms.length——Math.max 的返回值恒真，会把测量结果丢掉。
            // 底部注释行的位置已在测量时预留；这里只为翻页条留 40px（无翻页时也不亏，1 张卡的误差可接受）。
            const perPage = cardsHeight ? Math.max(1, Math.floor((cardsHeight - 40) / rowH)) : platforms.length;
            const pageCount = Math.max(1, Math.ceil(platforms.length / perPage));
            const pg = Math.min(cardPage, pageCount - 1);
            const slice = platforms.slice(pg * perPage, pg * perPage + perPage);
            return <>
              <div className="sov-cards" role="list" aria-label="平台列表" style={{flex: 1, minHeight: 0}}>
                {slice.map((p, si) => {
                  const i = pg * perPage + si;
                  return (
                    <div key={p.id} id={`platform-card-${p.id}`} ref={si === 0 ? firstCardRef : undefined}>
                      <PlatformCard p={p} active={i === selected} onClick={() => openDetail(p.id, i)} />
                    </div>
                  );
                })}
              </div>
              {pageCount > 1 ? (
                <div className="sov-cardsnav" aria-label="平台分页">
                  <button type="button" disabled={pg <= 0} onClick={() => setCardPage(pg - 1)}>上一页</button>
                  <span>{pg + 1} / {pageCount}</span>
                  <button type="button" disabled={pg >= pageCount - 1} onClick={() => setCardPage(pg + 1)}>下一页</button>
                </div>
              ) : null}
            </>;
          })()}
        </div>
        <aside className="sov-detail" aria-label="所选平台详情">
          {cur && <PlatformDetail key={cur.id + ":" + days} p={cur} days={days} range={data.range} />}
        </aside>
      </div>

      <p className="sov-footnote dim">
        {data.range ? `${data.range.from} 至 ${data.range.to}` : ""}
        {" · "}数据来自平台公开快照与已核原帖，单作品读数非账号总量；未接入平台不提供数据。
        {data.available?.coverage ? ` ${data.available.coverage}。` : ""}
      </p>
    </div>
  );
}

/* 详情模式的图表区：指标 segment + 放大的每日读数图。
 * 复用 FansChart（粉丝累计折线）/DailyBars（单作品分线/柱）逻辑，容器更宽。 */
function DetailChart({p, days, degraded}: {p: Platform; days: number; degraded?: boolean}) {
  const am = accountMetricsOf(p);
  const obs = p.work_metrics?.observations || [];
  const works = ((p.work_metrics?.works || []) as WorkItem[]).filter(w => w && (w.id || w.title));
  const fansLabel = am?.label || (p.id === "youtube" ? "订阅" : "粉丝");
  // 序列身份用 metric+label+unit+surface 复合键——后端 creator 采样器把同一作品
  // analysis 页的播放量/完播率/平均播放时长都写成同一 metric，单靠 metric 会串线丢条目。
  const metricSeries = useMemo(() => buildMetricSeries(obs), [obs]);
  const hasFans = (am?.points || []).filter(pt => typeof pt?.value === "number").length > 0;
  const metricTabs = useMemo(() => {
    const tabs: Array<{key: string; label: string; kind: "fans" | "work"}> = [];
    if (hasFans) tabs.push({key: "__fans", label: fansLabel, kind: "fans"});
    for (const s of metricSeries) {
      tabs.push({key: s.key, label: s.label, kind: "work"});
    }
    return tabs;
  }, [hasFans, metricSeries, fansLabel]);
  const [metric, setMetric] = useState<string>("");
  useEffect(() => {
    if (!metricTabs.some(t => t.key === metric)) setMetric(metricTabs[0]?.key || "");
  }, [metricTabs, metric]);
  const activeTab = metricTabs.find(t => t.key === metric) || metricTabs[0];

  if (p.integration === "not_integrated") {
    return (
      <div className="sov-plot pdt-plot">
        <div className="sov-plot-empty">该平台未接入，暂无数据图表。</div>
      </div>
    );
  }
  if (metricTabs.length === 0) {
    return (
      <div className="sov-plot pdt-plot">
        <div className="sov-plot-empty">
          {degraded ? "旧实例未提供该平台粉丝数与指标读数，待同步；作品见下方列表。" : "暂无指标读数。"}
        </div>
      </div>
    );
  }
  return (
    <div className="pdt-chart">
      {metricTabs.length > 1 ? (
        <div className="pseg sov-metricseg pdt-metricseg" role="group" aria-label="图表指标">
          {metricTabs.map(t => (
            <button key={t.key} type="button" aria-pressed={metric === t.key} onClick={() => setMetric(t.key)}>
              {t.label}
            </button>
          ))}
        </div>
      ) : null}
      <div className="pdt-plotwide">
        {activeTab?.kind === "fans" ? (
          <FansChart p={p} days={days} />
        ) : activeTab?.kind === "work" ? (
          <DailyBars obs={obs} metricKey={activeTab.key} label={activeTab.label} p={p} works={works} />
        ) : (
          <div className="sov-plot">
            <div className="sov-plot-empty">暂无可绘制指标。</div>
          </div>
        )}
      </div>
    </div>
  );
}

function PlatformCard({p, active, onClick}: {p: Platform; active: boolean; onClick: () => void}) {
  const meta = PLATFORM_ICON[p.id] || {icon: "doc", color: "#555"};
  const am = accountMetricsOf(p);
  const integrated = p.integration !== "not_integrated";
  const latestFans = am?.latest?.value ?? null;
  const fansLabel = am?.label || (p.id === "youtube" ? "订阅" : "粉丝");
  const points = am?.points || [];
  // 单作品读数（非账号总量）：取最近一笔作品观测作卡片示意，标注口径。
  const obs = p.work_metrics?.observations || [];
  const rep = obs[0];
  return (
    <button type="button" className="pcard sov-card" aria-pressed={active} onClick={onClick} role="listitem">
      <span className="pcard__logo" style={{color: meta.color}}>
        <Ico name={meta.icon} size={42} />
      </span>
      <span className="pcard__copy">
        <strong>{p.name}</strong>
        <span className="pmeta">
          <Ico name="users" size={15} />
          <span className="muted">{fansLabel}</span>
          <span>{integrated ? fmt(latestFans) : "—"}</span>
        </span>
        {integrated ? (
          rep ? (
            <span className="pmeta">
              <Ico name={rep.metric?.includes("video") || rep.metric?.includes("plays") ? "play" : "eye"} size={15} />
              <span className="muted">{rep.label}</span>
              <span>{compact(rep.value)}</span>
              <i />
              <span className="muted sov-card-scope">单帖</span>
            </span>
          ) : (
            <span className="pmeta">
              <Ico name="users" size={15} />
              <span className="muted">粉丝变动</span>
              <span>{signed(am?.change_between_samples ?? null)}</span>
            </span>
          )
        ) : (
          <span className="pmeta">
            <span className="muted sov-notintegrated">未接入</span>
          </span>
        )}
      </span>
      {integrated ? <Sparkline points={points} id={p.id} /> : <span className="sov-spark-missing">—</span>}
      <span className="chevron">
        <Ico name="next" size={18} />
      </span>
    </button>
  );
}

/* 把单作品观测按业务日聚合：value 取该日最新一笔（同日多指标不合计成每日平台总量，
 * 这里只对同一 metric 跨日做时间序列；同 metric 同日取最新）。 */
/* 单作品指标按 work_id 分组的时间序列。真实数据里同一 metric 会有多条作品交错
 * （如 MAGI-2 与 TypingMind 的「帖子查看」），绝不能按 metric+day 取最新把它们
 * 串成一条假增长线。这里按 work_id+metric 分组，返回每个作品各自按业务日排序的
 * 读数序列，调用方按作品分别绘线/柱；同日同作品取最新一笔。 */
type WorkSeries = {
  workId: string;
  title?: string;
  url?: string;
  // label 是该点采集时的指标原名（如「浏览量」/「视频浏览量」），点详情保留原名，
  // 即便序列已按 canonical metric 归并到同一「视频浏览量」曲线。
  points: Array<{day: string; value: number; observed_at?: string | null; unit?: string | null; label?: string}>;
};

function workSeriesByMetric(obs: WorkObservation[], metricKey: string, works: WorkItem[]): WorkSeries[] {
  // metricKey 是 seriesKeyOf 的复合身份键；只取该序列的行，且能解析出数字读数。
  const rows = obs.filter(o => seriesKeyOf(o) === metricKey && numValue(o) != null && o.day);
  // 作品元数据索引（标题/链接），无匹配作品时用 work_id 兜底。
  const meta = new Map<string, WorkItem>();
  for (const w of works || []) if (w?.id) meta.set(String(w.id), w);
  const byWork = new Map<string, Map<string, WorkObservation>>();
  for (const o of rows) {
    const wid = String(o.work_id || "unknown");
    if (!byWork.has(wid)) byWork.set(wid, new Map());
    const dayMap = byWork.get(wid)!;
    const prev = dayMap.get(o.day!);
    if (!prev || (o.observed_at || "") > (prev.observed_at || "")) dayMap.set(o.day!, o);
  }
  const out: WorkSeries[] = [];
  for (const [wid, dayMap] of byWork) {
    const pts = [...dayMap.values()]
      .sort((a, b) => (a.day! < b.day! ? -1 : 1))
      .map(o => ({day: o.day!, value: numValue(o)!, observed_at: o.observed_at, unit: o.unit ?? null,
        // 点详情的指标原名：优先采集当时原名 raw_label（A191171A+），再退 label（5E77 旧后端
        // 的 label 本身就是当时原名）。
        label: o.raw_label || o.label || undefined}));
    const m = meta.get(wid);
    out.push({workId: wid, title: m?.title, url: m?.url, points: pts});
  }
  // 按首日记序，保证稳定可读。
  out.sort((a, b) => (a.points[0]?.day || "") < (b.points[0]?.day || "") ? -1 : 1);
  return out;
}

function PlatformDetail({p, days, range}: {p: Platform; days: number; range?: SocialOverview["range"]}) {
  const am = accountMetricsOf(p);
  const integrated = p.integration !== "not_integrated";
  const latestFans = am?.latest?.value ?? null;
  const fansLabel = am?.label || (p.id === "youtube" ? "订阅" : "粉丝");
  const change = am?.change_between_samples ?? null;
  const obs = p.work_metrics?.observations || [];
  const creatorState = p.work_metrics?.creator_state;
  const works = ((p.work_metrics?.works || []) as WorkItem[]).filter(w => w && (w.id || w.title));
  // 指标 segment：粉丝（有观察点）+ 各单作品 metric（去重，按出现顺序）。
  // 序列身份用 metric+label+unit+surface 复合键——后端 creator 采样器把同一作品
  // analysis 页的播放量/完播率/平均播放时长都写成同一 metric，单靠 metric 会串线丢条目。
  const metricSeries = useMemo(() => buildMetricSeries(obs), [obs]);
  const hasFans = (am?.points || []).filter(pt => typeof pt?.value === "number").length > 0;
  const metricTabs = useMemo(() => {
    const tabs: Array<{key: string; label: string; kind: "fans" | "work"}> = [];
    if (hasFans) tabs.push({key: "__fans", label: fansLabel, kind: "fans"});
    for (const s of metricSeries) {
      tabs.push({key: s.key, label: s.label, kind: "work"});
    }
    return tabs;
  }, [hasFans, metricSeries, fansLabel]);
  const [metric, setMetric] = useState<string>("");
  useEffect(() => {
    if (!metricTabs.some(t => t.key === metric)) setMetric(metricTabs[0]?.key || "");
  }, [metricTabs, metric]);
  const activeTab = metricTabs.find(t => t.key === metric) || metricTabs[0];

  return (
    <div className="sov-detailin panim-in">
      {!integrated ? (
        <>
          <div className="sov-detailhead">
            <strong>{p.name}</strong>
            <span className="pbadge">未接入</span>
          </div>
          <div className="sov-plot">
            <div className="sov-plot-empty">该平台未接入，暂无趋势与作品读数；接入后在此展示。</div>
          </div>
        </>
      ) : (
        <>
          <div className="sov-detailhead">
            <div className="sov-detailtitle">
              <strong>{p.name}</strong>
              {activeTab?.kind === "fans" && latestFans != null ? (
                <span className="muted sov-detailsub">近{days}天{fansLabel} <em>{fmt(latestFans)}</em></span>
              ) : activeTab?.kind === "work" ? (
                <span className="muted sov-detailsub">
                  {activeTab.label}
                  {(() => {
                    // 单作品：显示该帖读数并带作品标题，归属一致；多作品：不取单一数字，
                    // 避免把某帖读数误当代表，作品归属见下方分线图注。
                    const rel = obs.filter(o => seriesKeyOf(o) === activeTab.key);
                    const workIds = [...new Set(rel.map(o => String(o.work_id || "unknown")))];
                    if (workIds.length === 1) {
                      const latest = [...rel].sort((a, b) => ((a.observed_at || "") < (b.observed_at || "") ? -1 : 1)).at(-1);
                      const w = works.find(x => String(x.id) === workIds[0]);
                      return (
                        <>
                          {" "}
                          <em>{compact(latest ? numValue(latest) : null) + unitSuffix(latest?.unit)}</em>
                          <small> · 单帖{w?.title ? `（${w.title}）` : ""}</small>
                        </>
                      );
                    }
                    return <small> · {workIds.length} 帖分线见下</small>;
                  })()}
                </span>
              ) : null}
            </div>
            {creatorState ? (
              <span className={`pbadge ${creatorState === "observed" ? "pbadge--good" : creatorState === "not_integrated" ? "" : "pbadge--wait"}`}>
                {creatorState === "observed" ? "后台有样本" : creatorState === "no_samples" ? "后台无样本" : creatorState === "not_integrated" ? "后台未接入" : creatorState}
              </span>
            ) : null}
          </div>

          {metricTabs.length > 1 ? (
            <div className="pseg sov-metricseg" role="group" aria-label="指标">
              {metricTabs.map(t => (
                <button key={t.key} type="button" aria-pressed={metric === t.key} onClick={() => setMetric(t.key)}>
                  {t.label}
                </button>
              ))}
            </div>
          ) : null}

          {activeTab?.kind === "fans" ? (
            <FansChart p={p} days={days} />
          ) : activeTab?.kind === "work" ? (
            <DailyBars obs={obs} metricKey={activeTab.key} label={activeTab.label} p={p} works={works} />
          ) : (
            <div className="sov-plot">
              <div className="sov-plot-empty">暂无可绘制指标。</div>
            </div>
          )}

          <div className="sov-facts">
            <h2>近{days}天</h2>
            <div className="fact">
              <Ico name="users" size={17} />
              <span>当前{fansLabel}</span>
              <strong>{fmt(latestFans)}</strong>
            </div>
            <div className="fact">
              <Ico name="users" size={17} />
              <span>{fansLabel}样本间变动</span>
              <strong>{change != null ? signed(change) : "—"}</strong>
            </div>
            {obs.slice(0, 4).map((o, i) => (
              <div className="fact" key={i}>
                <Ico name={o.metric?.includes("video") || o.metric?.includes("plays") ? "play" : o.metric?.includes("like") ? "heart" : "eye"} size={17} />
                <span>
                  {o.label}
                  <small className="muted"> · 单帖</small>
                </span>
                <strong>{compact(numValue(o)) + unitSuffix(o.unit)}</strong>
              </div>
            ))}
          </div>

          {works.length > 0 ? (
            <div className="sov-works">
              <h2>作品</h2>
              {works.map((w, i) => (
                <a key={w.id || i} className="sov-work" href={w.url} target="_blank" rel="noreferrer">
                  <span className="sov-worktitle">{w.title || w.id}</span>
                  <span className="muted sov-workdate">{w.episode || (w.published_at || "").slice(0, 10)}</span>
                  <Ico name="external" size={14} />
                </a>
              ))}
            </div>
          ) : null}
        </>
      )}

      <div className="sov-detailfoot">
        {p.account?.url ? (
          <a className="sov-account" href={p.account.url} target="_blank" rel="noreferrer">
            <Ico name="external" size={16} />
            查看账号
          </a>
        ) : (
          <span className="dim">暂无账号链接</span>
        )}
      </div>
    </div>
  );
}

/* 单作品指标的每日柱状图：x 轴为业务日，y 为当日最新读数。
 * 真实数据往往只有 1-2 天，柱体稀疏是如实呈现，不插造缺日。 */
/* 单作品指标图：序列身份是 metric+label+unit+surface（区分同名/共享 metric 的不同指标），再按 work_id 分组，每个作品独立一条线/一组柱，绝不把不同作品或不同单位读数串成一条假趋势。
 * 读数串成一条假趋势。单作品时用柱状（读数是快照量），多作品时用分色折线并在
 * 图注标明各自标题/ID，同日其他作品不会挤掉本帖。 */
const WORK_COLORS = ["#3188ff", "#f08519", "#20bf53", "#e43137", "#8e5cf0", "#0e9fd8"];

function DailyBars({obs, metricKey, label, p, works}: {obs: WorkObservation[]; metricKey: string; label: string; p: Platform; works: WorkItem[]}) {
  const seriesList = useMemo(() => workSeriesByMetric(obs, metricKey, works), [obs, metricKey, works]);
  const [measureRef, boxWidth] = useMeasureWidth();
  if (seriesList.length === 0) {
    return (
      <div className="sov-plot">
        <div className="sov-plottitle">{p.name} {label}·单帖</div>
        <div className="sov-plot-empty">该指标暂无按日记录。</div>
      </div>
    );
  }
  // 宽度跟随容器：减去 y 轴刻度区（55px），至少保持 240 可读宽度
  const w = Math.max(240, Math.round((boxWidth || 400) - 55));
  const y0 = 232;
  const h = 195;
  const x0 = 50;
  const multi = seriesList.length > 1;
  // 全部作品的所有日，作为统一 x 轴（不插造缺日，只对齐刻度）。
  const allDays = [...new Set(seriesList.flatMap(s => s.points.map(pt => pt.day)))].sort();
  const allVals = seriesList.flatMap(s => s.points.map(pt => pt.value));
  const hi = Math.max(...allVals);
  const span = Math.max(1, hi);
  const n = allDays.length;
  const slot = w / Math.max(1, n);
  const dayIndex = new Map(allDays.map((d, i) => [d, i]));
  const y = (v: number) => y0 - (v / span) * h;
  const x = (day: string) => x0 + slot * (dayIndex.get(day) ?? 0) + slot / 2;
  const workName = (s: WorkSeries) => s.title || `作品 ${s.workId.slice(-6)}`;
  return (
    <div className="sov-plot" ref={measureRef}>
      <div className="sov-plottitle">{p.name} {label}·单帖</div>
      <svg viewBox={`0 0 ${w + 55} ${y0 + 30}`} role="group" aria-label={`${p.name}${label}按作品`}>
        {[0, 1, 2, 3, 4].map(j => {
          const yy = y0 - (j * h) / 4;
          const val = Math.round((span * j) / 4);
          return (
            <g key={j}>
              <line x1={x0} x2={x0 + w} y1={yy} y2={yy} stroke="#e0e0e4" />
              <text x={39} y={yy + 5} textAnchor="end" fontSize="12" fill="#555">
                {compact(val)}
              </text>
            </g>
          );
        })}
        {seriesList.map((s, si) => {
          const color = WORK_COLORS[si % WORK_COLORS.length];
          if (multi) {
            // 多作品：每作品一条折线，跨日连读数，明确归属。
            const pts = s.points.map(pt => `${x(pt.day)},${y(pt.value)}`).join(" ");
            return (
              <g key={s.workId}>
                {s.points.length > 1 ? (
                  <polyline fill="none" stroke={color} strokeWidth="2.2" points={pts} strokeLinecap="round" strokeLinejoin="round" />
                ) : null}
                {s.points.map((pt, i) => (
                  <circle key={i} cx={x(pt.day)} cy={y(pt.value)} r={3.6} fill={color}>
                    <title>{`${workName(s)} · ${pt.day}${pt.label ? ` · ${pt.label}` : ""} · ${fmt(pt.value)}${unitSuffix(pt.unit)}`}</title>
                  </circle>
                ))}
              </g>
            );
          }
          // 单作品：柱状（读数快照量）。
          const barW = Math.max(8, Math.min(30, slot * 0.55));
          return (
            <g key={s.workId}>
              {s.points.map((pt, i) => {
                const bh = Math.max(2, (pt.value / span) * h);
                return (
                  <rect key={i} x={x(pt.day) - barW / 2} y={y0 - bh} width={barW} height={bh} rx={3} fill={color}>
                    <title>{`${workName(s)} · ${pt.day}${pt.label ? ` · ${pt.label}` : ""} · ${fmt(pt.value)}${unitSuffix(pt.unit)}`}</title>
                  </rect>
                );
              })}
            </g>
          );
        })}
        {allDays.map((d, i) => {
          const stride = Math.max(1, Math.ceil((allDays.length * 34) / w));
          if (i % stride !== 0 && i !== allDays.length - 1) return null;
          return (
            <text key={d} x={x0 + slot * i + slot / 2} y={y0 + 20} textAnchor="middle" fontSize="11.5" fill="#555">
              {d.slice(5)}
            </text>
          );
        })}
      </svg>
      {multi ? (
        <div className="sov-legend">
          {seriesList.map((s, si) => (
            <span key={s.workId} className="sov-legenditem">
              <i style={{background: WORK_COLORS[si % WORK_COLORS.length]}} />
              {s.url ? (
                <a href={s.url} target="_blank" rel="noreferrer">{workName(s)}</a>
              ) : (
                workName(s)
              )}
            </span>
          ))}
        </div>
      ) : null}
      <p className="sov-plotnote dim">
        {multi ? "各作品独立成线，读数为单帖快照非账号总量，仅显示有记录的业务日。" : "单帖读数非账号总量，仅显示有记录的业务日。"}
      </p>
    </div>
  );
}

/* 粉丝趋势图：用 account_metrics.points 真实观察点，不插造缺日。
 * 少于 2 笔时显示「暂无趋势」。折线（非柱状），因为粉丝是累计量。 */
function FansChart({p, days}: {p: Platform; days: number}) {
  const [measureRef, boxWidth] = useMeasureWidth();
  const points = (accountMetricsOf(p)?.points || []).filter(pt => typeof pt?.value === "number");
  const title = `${p.name} 粉丝趋势`;
  if (p.integration === "not_integrated") {
    return (
      <div className="sov-plot">
        <div className="sov-plottitle">{title}</div>
        <div className="sov-plot-empty">该平台未接入，暂无趋势数据。</div>
      </div>
    );
  }
  if (points.length < 2) {
    return (
      <div className="sov-plot">
        <div className="sov-plottitle">{title}</div>
        <div className="sov-plot-empty">观察样本不足，暂无趋势。</div>
      </div>
    );
  }
  const w = Math.max(240, Math.round((boxWidth || 400) - 55));
  const y0 = 232;
  const h = 195;
  const x0 = 50;
  const vals = points.map(pt => pt.value);
  const lo = Math.min(...vals);
  const hi = Math.max(...vals);
  const span = Math.max(1, hi - lo);
  const loPad = Math.max(0, lo - Math.max(1, Math.round(span * 0.18)));
  const hiPad = hi + Math.max(1, Math.round(span * 0.12));
  const spanPad = Math.max(1, hiPad - loPad);
  const step = w / Math.max(1, points.length - 1);
  const y = (v: number) => y0 - ((v - loPad) / spanPad) * h;
  const linePts = points.map((pt, i) => `${x0 + step * i},${y(pt.value)}`).join(" ");
  return (
    <div className="sov-plot" ref={measureRef}>
      <div className="sov-plottitle">{title}</div>
      <svg viewBox={`0 0 ${w + 55} ${y0 + 30}`} role="group" aria-label={`${p.name}粉丝趋势`}>
        {[0, 1, 2, 3, 4, 5].map(j => {
          const yy = y0 - (j * h) / 5;
          const val = Math.round(loPad + (spanPad * j) / 5);
          return (
            <g key={j}>
              <line x1={x0} x2={x0 + w} y1={yy} y2={yy} stroke="#e0e0e4" />
              <text x={39} y={yy + 5} textAnchor="end" fontSize="12" fill="#555">
                {compact(val)}
              </text>
            </g>
          );
        })}
        <polyline fill="none" stroke="#2477ed" strokeWidth="2.5" points={linePts} />
        {points.map((pt, i) => (
          <circle key={i} cx={x0 + step * i} cy={y(pt.value)} r={3.4} fill="#367ff0">
            <title>{`${pt.day || pt.observed_at || ""} · ${fmt(pt.value)}`}</title>
          </circle>
        ))}
        {points.map((pt, i) =>
          i === 0 || i === points.length - 1 ? (
            <text key={"d" + i} x={Math.min(x0 + w - 10, Math.max(58, x0 + step * i))} y={y0 + 22} textAnchor="middle" fontSize="12" fill="#555">
              {(pt.day || "").slice(5)}
            </text>
          ) : null
        )}
      </svg>
    </div>
  );
}
