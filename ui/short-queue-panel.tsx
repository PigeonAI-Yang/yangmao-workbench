/*
 * X 短帖批量队列面板：办理入口 + 队列读回。
 *
 * 读者要核对的：这批普通短帖里，每篇现在处于「已写 / 已放行未入队 / 已定时 /
 * 已发有原帖 / 未发或待核」哪一层。放行≠入队≠提交≠证实，四层分行展示。
 * 队列与终态权威是扩展通道总览接口（/api/browser-extension/jobs）：
 * unknown（已提交回读未证实）在在途段展示，绝不藏进历史，也绝不可重发；
 * migration_short 迁移试投单列，不代表发布单已入队或已发布；
 * 人工 X 原生排期是旧链路，明确标注不与扩展通道混为一谈。
 *
 * 本组件只读展示队列；有提交意图的未决单另可发起原帖只读对账。
 * 每行的办理入口：
 *   - 「稿件与交接」：回到原稿版（含登记交接、放行排期的 XHandoff 流程）；
 *   - 「去发布单 #N」：跳到新任务页的对应发稿交接任务卡（领取、签收、后续办理）。
 */
import React, {useEffect, useLayoutEffect, useRef, useState} from "react";
import {ShortReconcile, ShortWriteoff} from "./short-reconcile";
import {
  ACTIONABLE,
  DONE,
  IN_QUEUE,
  beijingMinute,
  composeShortQueue,
  statusDetail,
  statusLabel,
  type QueueRow,
  type QueueStatus,
} from "./short-queue";

type Filter = "all" | "actionable" | "queued" | "done";

const filterLabel: Record<Filter, string> = {
  all: "全部",
  actionable: "待办理",
  queued: "队列接管中",
  done: "已发/已排",
};

const filterSet: Record<Filter, QueueStatus[] | null> = {
  all: null,
  actionable: ACTIONABLE,
  queued: IN_QUEUE,
  done: DONE,
};

function statusClass(status: QueueStatus): string {
  if (status === "delete_failed") return "sq-status--alarm";
  if (status === "published" || status === "manual_published") return "sq-status--good";
  if (status === "authorized_elapsed" || status === "not_submitted" || status === "access_stopped" || status === "awaiting_reconciliation" || status === "published_deleted")
    return "sq-status--bad";
  if (IN_QUEUE.includes(status)) return "sq-status--info";
  if (status === "manual_scheduled" || status === "migration") return "sq-status--neutral";
  return "sq-status--wait";
}

function sortKey(row: QueueRow): number {
  // 紧急优先：放行已过期 > 待核/停点 > 未投出 > 待放行/未入队 > 队列接管中 > 人工排期 > 已发 > 迁移试投 > 其余
  const rank: Record<QueueStatus, number> = {
    delete_failed: -1,
    authorized_elapsed: 0,
    queue_unverified: 0,
    access_stopped: 1,
    awaiting_reconciliation: 1,
    reconcile_manual_schedule: 1,
    not_submitted: 2,
    published_deleted: 2,
    unknown: 2,
    prepared: 3,
    authorized_unqueued: 3,
    draft_only: 4,
    queued_due: 5,
    intent: 5,
    preparing: 5,
    queued_scheduled: 6,
    manual_scheduled: 7,
    manual_published: 8,
    published: 8,
    migration: 9,
  };
  return rank[row.status] ?? 9;
}

export function ShortQueuePanel({date, drafts}: {date: string; drafts: {fact: string; title: string; revision: number}[]}) {
  const [rows, setRows] = useState<QueueRow[]>([]);
  const [warnings, setWarnings] = useState<string[]>([]);
  const [loading, setLoading] = useState(true);
  const [problem, setProblem] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const loadingRef = useRef(false);
  const refreshQueue = useRef<null|(()=>Promise<void>)>(null);

  useEffect(() => {
    let active = true;
    async function refresh() {
      if (loadingRef.current) return;
      loadingRef.current = true;
      try {
        const result = await composeShortQueue(date, drafts);
        if (!active) return;
        setRows(result.rows);
        setWarnings(result.warnings);
        setProblem("");
      } catch (e) {
        if (active) setProblem((e as Error).message);
      } finally {
        loadingRef.current = false;
        if (active) setLoading(false);
      }
    }
    refreshQueue.current=refresh;
    refresh();
    const timer = window.setInterval(refresh, 30_000);
    return () => {
      active = false;
      if(refreshQueue.current===refresh)refreshQueue.current=null;
      window.clearInterval(timer);
    };
    // drafts 引用随父级 15 秒刷新变化；这里以内容键为准，避免不必要的整组重读。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [date, drafts.map(d => `${d.fact}|${d.revision}`).join(",")]);

  const sorted = [...rows].sort((a, b) => sortKey(a) - sortKey(b) || a.title.localeCompare(b.title, "zh-CN"));
  // 跨日在途记录与当前业务日行分开：只读核对，不参与筛选计数。
  const current = sorted.filter(r => !r.orphan);
  const orphans = sorted.filter(r => r.orphan);
  const visible = filterSet[filter] ? current.filter(r => filterSet[filter]!.includes(r.status)) : current;
  // 行级分页：不内部滚动（站主要求）。高度自适应（站主 2026-12-06）：
  // 布局链 flex 约束后表格容器高度就是真值，直接量容器 clientHeight；
  // 每页行数 = (容器高 − 表头高) / 第一行实高。行高随内容（告警行长文案更高），
  // 用实际第一行量，不假设固定行高。筛选变化自动回到第一页；
  // 行数不足一页时不显示翻页条。
  const panelRef = useRef<HTMLElement>(null);
  const tableWrapRef = useRef<HTMLDivElement>(null);
  const [rowHeights, setRowHeights] = useState<Record<string, number>>({});
  const [wrapH, setWrapH] = useState(0);
  const [qpage, setQpage] = useState(0);
  useLayoutEffect(() => {
    const el = tableWrapRef.current;
    if (el) {
      const v = el.clientHeight;
      setWrapH(prev => (Math.abs(v - prev) > 1 ? v : prev));
    }
    // 行高参差（告警行带处置文案、link 行带原帖链接），按第一行一刀切会浪费
    // 半页或溢出。按行 key 记录实高：未测量的行先全部渲染（useLayoutEffect
    // 在绘制前完成测量并触发隐藏，用户看不到闪动），量过的行按页 display:none。
    const trs = tableWrapRef.current?.querySelectorAll<HTMLTableRowElement>("tbody tr");
    if (trs && trs.length) {
      const updates: Record<string, number> = {};
      trs.forEach(tr => {
        const key = tr.dataset.rowkey;
        if (key && tr.offsetHeight > 0) updates[key] = tr.offsetHeight;
      });
      if (Object.keys(updates).length) {
        setRowHeights(prev => {
          let changed = false;
          const next = {...prev};
          for (const [k, h] of Object.entries(updates)) {
            if (Math.abs((next[k] || 0) - h) > 1) { next[k] = h; changed = true; }
          }
          return changed ? next : prev;
        });
      }
    }
  });
  useEffect(() => { setQpage(0); }, [filter, visible.length]);
  // 按真实行高贪心装填：一页装到容器高(−表头)为止，装不下翻页。
  // 行高未知时用保守估高 120（宁少勿溢）；容器未知时给 480 兜底。
  const usableH = Math.max(60, (wrapH || 480) - 34);
  const heights = visible.map(row => rowHeights[row.key] || 120);
  const rowPage: number[] = [];
  let pageFill = 0;
  let curPage = 0;
  for (const h of heights) {
    if (pageFill > 0 && pageFill + h > usableH) {
      curPage += 1;
      pageFill = 0;
    }
    rowPage.push(curPage);
    pageFill += h;
  }
  const pageCountByPack = curPage + 1;
  const pgByPack = Math.min(qpage, pageCountByPack - 1);
  const pageCount = pageCountByPack;
  const pg = pgByPack;
  const counts = {
    actionable: current.filter(r => ACTIONABLE.includes(r.status)).length,
    queued: current.filter(r => IN_QUEUE.includes(r.status)).length,
    done: current.filter(r => DONE.includes(r.status)).length,
  };

  return <section className="short-queue" aria-label="X 短帖批量队列" ref={panelRef as React.RefObject<HTMLElement>}>
    <div className="ops-title">
      <h2>X 短帖队列 <small>· 本业务日 {current.length} 篇{orphans.length ? ` · 另有 ${orphans.length} 条跨日在途记录` : ""}</small></h2>
    </div>
    <p className="dim">
      放行 ≠ 入队 ≠ 提交 ≠ 证实，四层分行核对；「已定时」指扩展通道队列接管后到点自动提交，
      人工 X 原生排期单独标注。数据每 30 秒按真实后台状态刷新，不从目标时间猜测已定时。
    </p>
    {warnings.map((w, i) => <p key={i} className="dim" role="note">{w}</p>)}
    {problem && <p role="alert">{problem}</p>}
    {/* 核验不符且删除失败是高危终态:错误内容可能仍在线。告警不受行筛选
        影响,只要本日队列里有这类单就置顶响亮提示,附 permalink、失败环节
        与禁止自动重发的处置要求(2026-12-05 CTO 验收闸门)。 */}
    {rows.filter(r => r.job?.state === "published_unverified_delete_failed").map(r => {
      const rc = r.job?.receipt as {permalink?: string; fail_step?: string; reason?: string} | null;
      return <div key={`alert-${r.key}`} className="sq-delete-failed" role="alert">

        <strong>⚠ 错误内容可能仍在线，禁止自动重发：</strong>
        {r.title}（{r.fact || `任务 #${r.publishTaskId}`}）发后核验不符，删除失败于「{rc?.fail_step || "未知环节"}」。
        {rc?.permalink && <a href={rc.permalink} target="_blank" rel="noreferrer"> 在线原帖 ↗</a>}
        必须先人工处置原帖并销账核实，工作台绝不自动重发这一版。
      </div>;
    })}
    {rows.length > 0 && <div className="tabs sq-filters" role="group" aria-label="按办理状态筛选">
      {(Object.keys(filterLabel) as Filter[]).map(f => (
        <button key={f} type="button" aria-pressed={filter === f} onClick={() => setFilter(f)}>
          {filterLabel[f]}{f === "all" ? ` ${current.length}` : ` ${counts[f as Exclude<Filter, "all">]}`}
        </button>
      ))}
    </div>}
    {loading && rows.length === 0 && <p className="dim">正在读取队列状态…</p>}
    {!loading && rows.length === 0 && !problem &&
      <p className="dim">本业务日还没有已保存的 X 短帖草稿。</p>}
    {visible.length > 0 && <div ref={tableWrapRef} className="sq-tablewrap">
      <table className="sq-table">
      <thead>
        <tr><th>稿件</th><th>状态</th><th>放行目标</th><th>队列/排期</th><th>实发</th><th>办理</th></tr>
      </thead>
      <tbody>
        {visible.map((row, rowIdx) => {
          const receipt = row.handoff?.receipt;
          const gateTarget = row.grantable?.schedule_authorization?.target_at || receipt?.schedule_authorization?.target_at;
          const queueAt = row.job?.due_at || receipt?.planned_at;
          const jobReceipt = row.job?.receipt as {permalink?: string; published_at?: string} | null;
          const confirmed = row.job?.state === "confirmed";
          const publishedAt = confirmed && typeof jobReceipt?.published_at === "string" ? jobReceipt.published_at : receipt?.published_at;
          // 删除两态的 permalink 是审计/处置入口(已删除的打不开、删除失败的
          // 必须能点开人工处置),与已证实原帖同一栏位呈现。
          const jobState = row.job?.state;
          const postUrl = (confirmed || jobState === "published_deleted" || jobState === "published_unverified_delete_failed")
            && typeof jobReceipt?.permalink === "string" ? jobReceipt.permalink : receipt?.url;
          return <tr key={row.key} data-rowkey={row.key}
            style={rowPage[rowIdx] === pg || rowHeights[row.key] === undefined ? undefined : {display: "none"}}
            className={`sq-row sq-row--${row.status}`}>
            <td className="sq-title">
              <strong>{row.title}</strong>
              <small className="dim"> {row.fact ? `${row.fact} · ` : ""}{row.revision > 0 ? `第 ${row.revision} 版` : row.migration ? "迁移对账" : "冻结版次待核"}</small>
              <div className="sq-detail dim">{statusDetail(row)}</div>
            </td>
            <td><span className={`sq-status ${statusClass(row.status)}`}>{statusLabel[row.status]}</span></td>
            <td className="sq-time">{beijingMinute(gateTarget)}</td>
            <td className="sq-time">{beijingMinute(queueAt)}</td>
            <td className="sq-time">
              {beijingMinute(publishedAt)}
              {postUrl && <div><a href={postUrl} target="_blank" rel="noreferrer">{jobState === "published_deleted" ? "原帖（已删）↗" : jobState === "published_unverified_delete_failed" ? "⚠ 在线原帖 ↗" : "原帖 ↗"}</a></div>}
            </td>
            <td className="sq-actions">
              {location.origin==="http://127.0.0.1:8877"&&row.job?.state==="unknown"&&row.job.intent_at&&row.job.purpose==="publish"&&
                <ShortReconcile id={row.job.id} knownUrl={jobReceipt?.permalink} onSettled={()=>void refreshQueue.current?.()} />}
              {location.origin==="http://127.0.0.1:8877"&&row.job?.state==="unknown"&&row.job.intent_at&&row.job.purpose==="publish"&&
                <ShortWriteoff id={row.job.id} onSettled={()=>void refreshQueue.current?.()} />}
              {row.handoffHref && <a href={row.handoffHref}>稿件与交接</a>}
              {row.job && row.job.purpose === "publish" && row.revision === 0 &&
                <span className="dim sq-multitask">冻结旧版原文暂不可读（历史版读口未接），请从发布单核对</span>}
              {row.taskHref && <a href={row.taskHref}>去发布单 #{row.publishTaskId}</a>}
              {!row.taskHref && (row.publishTaskMatches || 0) > 1 &&
                <span className="dim sq-multitask">多张发布单共用此稿，请在下方任务列表确认原单</span>}
            </td>
          </tr>;
        })}
      </tbody>
    </table>
    </div>}
    {visible.length > 0 && pageCount > 1 && (
      <div className="sq-pagenav" aria-label="队列分页">
        <button type="button" disabled={pg <= 0} onClick={() => setQpage(pg - 1)}>上一页</button>
        <span>{pg + 1} / {pageCount} · 共 {visible.length} 篇</span>
        <button type="button" disabled={pg >= pageCount - 1} onClick={() => setQpage(pg + 1)}>下一页</button>
      </div>
    )}
    {visible.length === 0 && rows.length > 0 && <p className="dim">该状态下没有稿件。</p>}
    {orphans.length > 0 && (
      <div className="sq-orphans" aria-label="跨日在途记录">
        <h3>跨日在途记录 <small>· {orphans.length} 条 · 只读</small></h3>
        <p className="dim">
          以下队列单属于其他业务日但仍在途（含已提交未证实的 unknown），在途单不能被窗口吞掉，
          此处只读核对；终态历史请切换到对应业务日查看。
        </p>
        <table className="sq-table">
          <thead>
            <tr><th>队列单</th><th>状态</th><th>到点</th><th>实发/结果</th><th>核对</th></tr>
          </thead>
          <tbody>
            {orphans.map(row => {
              const jobReceipt = row.job?.receipt as {permalink?: string; published_at?: string} | null;
              const publishedAt = row.job?.state === "confirmed" && typeof jobReceipt?.published_at === "string" ? jobReceipt.published_at : null;
              return <tr key={row.key} className={`sq-row sq-row--${row.status}`}>
                <td className="sq-title">
                  <strong>{row.title}</strong>
                  <div className="sq-detail dim">{statusDetail(row)}</div>
                </td>
                <td><span className={`sq-status ${statusClass(row.status)}`}>{statusLabel[row.status]}</span></td>
                <td className="sq-time">{beijingMinute(row.job?.due_at)}</td>
                <td className="sq-time">
                  {beijingMinute(publishedAt)}
                  {publishedAt && typeof jobReceipt?.permalink === "string" && <div><a href={jobReceipt.permalink} target="_blank" rel="noreferrer">原帖 ↗</a></div>}
                </td>
                <td className="sq-actions">
                  {row.taskHref && <a href={row.taskHref}>发布单 #{row.publishTaskId}</a>}
                </td>
              </tr>;
            })}
          </tbody>
        </table>
      </div>
    )}
  </section>;
}
