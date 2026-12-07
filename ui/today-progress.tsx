import React, {useEffect, useMemo, useState} from "react";

/*
 * 「今天」首屏业务进展（独立组件）
 *
 * 只复用现有只读接口：/api/days/:date 的 interaction/drafts/video_metrics/work/insights
 * 与 /api/timeline 的当天 publications。不新造数据表、不虚填动作。
 * 口径约定：
 * - 「实发」仅指 publications 带 published_at 与 url 的原帖；本地草稿、发布准备不算实发。
 * - 「增长」仅指当天 interaction.items 里的关注/取关记录；夜审复核/历史快照不算当天动作。
 * - 平台数据回收：configured/live_verified 仅说明专窗登记与后台验证能力，不证明本班收到数；
 *   本班样本以 video_metrics.samples 中带作品、时间、来源的记录为准，历史公开/归档不计入，未读到不显示估算数。
 */

type Publication = {
  platform?: string;
  kind?: string;
  published_at?: string | null;
  title?: string;
  url?: string;
  date_only?: boolean;
};

type TimelineDay = {
  date?: string;
  publications?: Publication[];
};

type InteractionItem = {
  at?: string;
  status?: string;
  kind?: string;
  topic?: string;
};

type Props = {
  date: string;
  day: any;
  publicationsOverride?: Publication[];
};

function zhTime(value?: string | null) {
  if (!value) return "—";
  const ms = Date.parse(value);
  if (!Number.isFinite(ms)) return value;
  return new Date(ms).toLocaleTimeString("zh-CN", {
    timeZone: "Asia/Shanghai",
    hour12: false,
    hour: "2-digit",
    minute: "2-digit",
  });
}

function kindLabel(kind?: string) {
  if (kind === "article") return "X 长文";
  if (kind === "post") return "X 短帖";
  if (kind === "video") return "视频";
  return kind || "帖子";
}

function platformLabel(platform?: string) {
  const map: Record<string, string> = {
    x: "X",
    bilibili: "B 站",
    youtube: "YouTube",
    wechat: "微信视频号",
    x_article: "X 长文",
    web: "网站",
  };
  return map[platform || ""] || platform || "平台";
}

export function TodayProgress({date, day, publicationsOverride}: Props) {
  const [publications, setPublications] = useState<Publication[] | null>(publicationsOverride ?? null);
  const [timelineError, setTimelineError] = useState("");

  useEffect(() => {
    if (publicationsOverride) {
      setPublications(publicationsOverride);
      return;
    }
    let cancelled = false;
    fetch("/api/timeline", {cache: "no-store"})
      .then(response => (response.ok ? response.json() : Promise.reject(new Error("时间线接口 " + response.status))))
      .then((data: any) => {
        if (cancelled) return;
        const days: TimelineDay[] = Array.isArray(data) ? data : (data?.days || []);
        const today = days.find(item => item?.date === date);
        setPublications(today?.publications || []);
      })
      .catch(err => {
        if (!cancelled) setTimelineError((err as Error).message);
      });
    return () => {
      cancelled = true;
    };
  }, [date, publicationsOverride]);

  const realPubs = useMemo(
    () => (publications || []).filter(p => p?.published_at && p?.url),
    [publications],
  );

  const drafts = useMemo(() => (Array.isArray(day?.drafts) ? day.drafts : []), [day]);

  const growth = useMemo(() => {
    const items: InteractionItem[] = day?.interaction?.items || [];
    const limit = day?.interaction?.limit;
    const rows = items.length;
    // 按北京业务日筛选：item.at 是 UTC，转成北京日历日后与当前业务日比对。
    const inBizDay = items.filter(item => {
      const ms = Date.parse(item.at || "");
      if (!Number.isFinite(ms)) return false;
      const bizDay = new Date(ms).toLocaleDateString("en-CA", {timeZone: "Asia/Shanghai"});
      return bizDay === date;
    });
    const sorted = inBizDay.slice().sort((a, b) => (b.at || "").localeCompare(a.at || ""));
    // 原台账限量明细（source 是 x_executor 表、带 limit），不是全天总量、也不是本台接管动作。
    // 只统计明确实动作 status===followed 且 kind 为关注记录的条数供参考，不用正则模糊匹配计取关。
    const followedInWindow = inBizDay.filter(i => i.status === "followed" && i.kind === "关注记录").length;
    // 本台是否接管互动：execution.interactions 为「互动只读」说明未接管，本台无可核动作。
    const workbenchManaged = day?.execution?.interactions && !/只读/.test(day.execution.interactions);
    return {
      workbenchManaged: workbenchManaged === true,
      limit: typeof limit === "number" ? limit : null,
      rows,
      bizDayRows: inBizDay.length,
      followedInWindow,
      latestAt: sorted[0]?.at || null,
      source: day?.interaction?.source || "",
      items: sorted.slice(0, 5),
    };
  }, [day, date]);

  const platforms = useMemo(() => {
    const rows = day?.video_metrics?.platforms || [];
    const samples = day?.video_metrics?.samples || [];
    const jobs = day?.video_metrics?.jobs || [];
    // 真实后台班次：archive_replayed / archived_* scope 是归档回放，不算本班实收。
    const liveJobs = jobs.filter((j: any) => {
      const scope = j?.result?.scope || "";
      return j?.state !== "archive_replayed" && !/archiv/i.test(scope);
    });
    // 可核本班样本：sample.original 必须出现在所选业务日某个真实后台班次的 checks.original 里，
    // 才能证明该样本与本班后台班次绑定。后端 view() 的 samples 查全库跨日历史（最近 200 条），
    // 与所选业务日无天然关联；没有可靠绑定时一律显示「尚无可核后台样本」，历史样本在经营页仍可看。
    const boundOriginals = new Set<string>();
    for (const job of liveJobs) {
      for (const check of job?.result?.checks || []) {
        if (check?.original) boundOriginals.add(check.original);
      }
    }
    return rows.map((p: any) => ({
      platform: p.platform,
      configured: p.configured === true,
      live: p.live_verified === true,
      sampleCount: samples.filter((s: any) => s.platform === p.platform && s.original && boundOriginals.has(s.original)).length,
      hasLiveJob: liveJobs.some((j: any) => (j?.result?.checks || []).some((c: any) => c.platform === p.platform)),
    }));
  }, [day]);

  const workItems = useMemo(() => {
    const rows: any[] = Array.isArray(day?.work) ? day.work : [];
    return rows.map(w => ({
      role: w.role || "未登记岗位",
      summary: w.summary || "",
    }));
  }, [day]);

  const roles = useMemo(() => {
    const seen = new Map<string, string[]>();
    for (const item of workItems) {
      if (!seen.has(item.role)) seen.set(item.role, []);
      const bucket = seen.get(item.role)!;
      const lines = item.summary.split("\n")
        .map((line: string) => line.replace(/^[-#\s*]+/, "").trim())
        .filter((line: string) => line.length > 6);
      for (const line of lines) {
        if (bucket.length >= 3) break;
        if (!bucket.includes(line)) bucket.push(line);
      }
    }
    return Array.from(seen.entries()).map(([role, items]) => ({role, items}));
  }, [workItems]);

  return (
    <section className="tp" aria-label="今日业务进展">
      <div className="tp__head">
        <h2>今日业务进展</h2>
        <span className="dim">{date} · 按现有回执与原件汇总，未接管的环节写明缺口</span>
      </div>

      <div className="tp__grid">
        <section className="tp-card" aria-label="发帖">
          <h3><span className="tp-card__owner">发布岗</span>发帖</h3>
          {timelineError && <p className="dim">时间线接口暂不可读：{timelineError}</p>}
          {!timelineError && publications === null && <p className="dim">正在读取实发记录…</p>}
          {publications !== null && (
            <>
              {realPubs.length > 0 ? (
                <ul className="tp-list">
                  {realPubs.map((pub, index) => (
                    <li key={pub.url || index}>
                      <span className="tp-badge tp-badge--done">已实发</span>
                      <span className="tp-time">{zhTime(pub.published_at)}</span>
                      <span className="tp-kind">{kindLabel(pub.kind)}</span>
                      {pub.url
                        ? <a href={pub.url} target="_blank" rel="noreferrer">{(pub.title || "查看原帖").slice(0, 34)}{(pub.title || "").length > 34 ? "…" : ""} ↗</a>
                        : <span>{pub.title || "原帖"}</span>}
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="dim">今日尚无核到的实发原帖。</p>
              )}
              {drafts.length > 0 && (
                <div className="tp-sub">
                  <b>本地草稿 {drafts.length} 条 · 未发布</b>
                  <ul className="tp-list tp-list--draft">
                    {drafts.map((draft: any, index: number) => (
                      <li key={index}>
                        <span className="tp-badge tp-badge--draft">草稿</span>
                        <span className="tp-kind">{platformLabel(draft.channel)}</span>
                        <span className="tp-draft-title">{(draft.title || "未命名草稿").slice(0, 30)}</span>
                        <small className="dim tp-owner-inline">{draft.owner || "未登记"}</small>
                      </li>
                    ))}
                  </ul>
                </div>
              )}
              <p className="dim tp-note">以上实发均非本台执行：自动发帖未接管，原帖由人工或原流程发布，这里只读已核回原帖与本台动作分开。</p>
            </>
          )}
        </section>

        <section className="tp-card" aria-label="增长">
          <h3><span className="tp-card__owner">采集</span>增长 · 关注与取关</h3>
          <p className="tp-mainline">
            {growth.workbenchManaged
              ? "本台已接管互动，动作见下方明细"
              : "本台无可核的关注/取关动作"}
          </p>
          {!growth.workbenchManaged && (
            <p className="dim">互动仍为原流程只读，本台未接管；全天关注/取关总量缺数据来源，不显示估算数。</p>
          )}
          {growth.rows > 0 && (
            <p className="dim">
              原台账可见样本：本业务日 {growth.bizDayRows} 条流水中有 {growth.followedInWindow} 条关注记录
              {growth.limit != null && growth.rows >= growth.limit ? "（已达限量，非全天总量）" : ""}
              ；取关数据未知，以原后台为准。
            </p>
          )}
          {growth.latestAt && <p className="dim">最近动作 {zhTime(growth.latestAt)}（北京时间）</p>}
          {growth.items.length > 0 && (
            <ul className="tp-list tp-list--compact">
              {growth.items.map((item, index) => (
                <li key={index}>
                  <span className="tp-time">{zhTime(item.at)}</span>
                  <span>{item.status === "followed" ? "关注" : item.status}</span>
                  <span className="dim">@{item.topic}</span>
                </li>
              ))}
            </ul>
          )}
          {growth.rows === 0 && <p className="dim">旧台账暂无可读流水。</p>}
          <p className="dim tp-note">只读原互动档案，复核决策与历史快照不计入动作；未决项不用状态模糊匹配估算。</p>
        </section>

        <section className="tp-card" aria-label="平台数据回收">
          <h3><span className="tp-card__owner">经营复盘</span>平台数据回收</h3>
          {platforms.length > 0 ? (
            <ul className="tp-list">
              {platforms.map((row, index) => (
                <li key={index} className="tp-platform">
                  <span className="tp-kind">{platformLabel(row.platform)}</span>
                  <span className={"tp-badge " + (row.live ? "tp-badge--done" : row.configured ? "tp-badge--draft" : "tp-badge--missing")}>
                    {row.live ? "后台已验证" : row.configured ? "专窗已登记，后台未验" : "专窗未登记"}
                  </span>
                  <span className={"tp-badge " + (row.sampleCount > 0 ? "tp-badge--done" : "tp-badge--missing")}>
                    {row.sampleCount > 0 ? `本班 ${row.sampleCount} 条样本` : "尚无可核后台样本"}
                  </span>
                </li>
              ))}
            </ul>
          ) : (
            <p className="dim">平台回收尚未登记。</p>
          )}
          <p className="dim tp-note">专窗/后台验证仅说明登记与能力，不证明本班收到数；本班样本只认与所选业务日真实后台班次（非归档回放）经平台与原件绑定的记录，全库跨日历史与归档回放不计入本班，历史样本在「经营」页仍可看，缺可靠关联不显示估算数。</p>
        </section>

        <section className="tp-card" aria-label="未完成下一步">
          <h3><span className="tp-card__owner">各岗位</span>未完成的下一步</h3>
          {roles.length > 0 ? (
            <ul className="tp-list tp-list--roles">
              {roles.map(role => (
                <li key={role.role} className="tp-role">
                  <b>{role.role}</b>
                  <ul>
                    {role.items.map((line, index) => <li key={index}>{line.slice(0, 80)}{line.length > 80 ? "…" : ""}</li>)}
                  </ul>
                </li>
              ))}
            </ul>
          ) : (
            <p className="dim">今日各岗位暂无登记的待办回执。</p>
          )}
          <p className="dim tp-note">按岗位回执整理；11/28 前的历史动作不计入今日。</p>
        </section>
      </div>
    </section>
  );
}

export default TodayProgress;
