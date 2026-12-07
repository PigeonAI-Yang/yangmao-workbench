import React, {useEffect, useMemo, useRef, useState} from "react";
import {jsonRequest} from "./operations";

/*
 * X 六名单交接派单 · 窄入口，挂在「X 六名单 · 只读采集」任务卡内。
 *
 * 契约：
 * - GET /api/days/:date/x-list-intake → day/channel_enabled/lane_hold/lists[]
 *   每列 list_id/url/execution_owner/reservation/job（state、visibility_wait、receipt、prior_attempts）。
 * - POST /api/x-list-intake {action:'grant_reserved',day,actor}：只授已登记交接的列，
 *   服务器决定哪几列可授（重复名单 already_granted 跳过，绝不加任务）。
 * - 原件链接复用 GET /api/days/:date/morning-x-lists → lists[].originals[].receipt，
 *   按文件名+散列匹配；匹配不到只显示文件名（源文件 SHA 不是 /native-material 的 id）。
 */

type VisibilityWait = {observed_at?: string; phase?: string; since?: string; status?: string};
type JobReceipt = {
  boundary_reached?: boolean; file?: string; received_at?: string; source_sha256?: string;
  stop?: string; stop_scope?: string; window_count?: number; reason?: string; detail?: string;
};
type PriorAttempt = {attempt?: number; reason?: string; finished_at?: string; receipt?: JobReceipt | null};
type Job = {
  id: number; state: string; attempt?: number;
  claimed_at?: string | null; due_at?: string; deadline?: string; finished_at?: string | null;
  visibility_wait?: VisibilityWait | null; receipt?: JobReceipt | null;
  prior_attempts?: PriorAttempt[]; continuation_eligible?: boolean;
};
type ListRow = {
  list_id: string; url?: string; execution_owner?: string;
  proven_until?: string | null; receipt_file?: string | null;
  reservation?: {actor?: string; reason?: string; recorded_at?: string} | null;
  job?: Job | null;
};
type IntakeView = {
  day: string; channel_enabled?: boolean;
  lane_hold?: {reason?: string; hold_until?: string} | null;
  lists: ListRow[];
};
type MorningOriginal = {file?: string; source_sha256?: string; receipt?: string};
type MorningLedger = {lists?: {list_id?: string; originals?: MorningOriginal[]}[]};
type Continuation = {day: string; listId: string; id: number; attempt: number; sha: string};

// 与后端 x_list_handoff.business_day 一致：北京时间减 7.5 小时落自然日。
function businessDay() {
  const shifted = new Date(Date.now() - 450 * 60 * 1000);
  const parts = new Intl.DateTimeFormat("en-CA", {timeZone: "Asia/Shanghai", year: "numeric", month: "2-digit", day: "2-digit"})
    .formatToParts(shifted);
  return ["year", "month", "day"].map(key => parts.find(part => part.type === key)?.value).join("-");
}

function beijingTime(value?: string | null, fallback = "未记录") {
  if (!value) return fallback;
  const ms = Date.parse(value);
  if (!Number.isFinite(ms)) return value;
  return new Date(ms).toLocaleString("zh-CN", {
    timeZone: "Asia/Shanghai", hour12: false,
    month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit",
  });
}

const STOP_LABEL: Record<string, string> = {
  timeline_gap: "时间线有缺口",
  scroll_stalled: "滚动停滞",
  boundary_reached: "已到边界",
  window_closed_before_claim: "窗口关闭前未领取",
  window_closed_while_waiting_for_visibility: "等待可见时窗口关闭",
  claim_expired_without_receipt: "领取后未交回",
  operator_revoked: "操作岗撤销",
};

// 六分法状态：已预留未派 / 已排队 / 已领取·等待窗口 / 已到账到界 / 未到界 / 停点或异常。
function rowState(row: ListRow): {label: string; tone: string} {
  const job = row.job;
  if (!job) {
    if (row.reservation) return {label: "已预留未派", tone: "queued"};
    return {label: "未交接 · 原班办理", tone: "missing"};
  }
  if (job.state === "queued") return {label: "已排队", tone: "queued"};
  if (job.state === "claimed" || job.state === "capturing") {
    const wait = job.visibility_wait;
    if (wait && (wait.status === "waiting" || wait.status === "resumed")) {
      return {label: wait.status === "waiting" ? "已领取 · 等待窗口" : "已领取 · 已恢复读取", tone: "partial"};
    }
    return {label: "已领取", tone: "partial"};
  }
  if (job.state === "received") {
    if (job.receipt?.boundary_reached) return {label: "已到账 · 到界", tone: "success"};
    return {label: "已到账 · 未到界", tone: "partial"};
  }
  if (job.state === "undelivered") return {label: "未交回", tone: "failed"};
  if (job.state === "failed") return {label: "失败", tone: "failed"};
  return {label: job.state, tone: "missing"};
}

export function XListIntake({selectedDay}: {selectedDay?: string | null}) {
  const [currentDay, setCurrentDay] = useState(businessDay);
  const [day, setDay] = useState(selectedDay || currentDay);
  // 已核读回按业务日缓存：切日期不拼别的班的数据，刷新失败不丢本日已核。
  const [cache, setCache] = useState<Record<string, {intake: IntakeView; ledger: MorningLedger | null}>>({});
  const [error, setError] = useState("");
  const [note, setNote] = useState("");
  const [actor, setActor] = useState("");
  const [busy, setBusy] = useState(false);
  const [continuation, setContinuation] = useState<Continuation | null>(null);
  const [reason, setReason] = useState("");
  const seqRef = useRef(0);
  const dayRef = useRef(day);
  const currentDayRef = useRef(currentDay);
  const selectedRef = useRef(selectedDay ?? null);
  useEffect(() => { dayRef.current = day; }, [day]);
  useEffect(() => { currentDayRef.current = currentDay; }, [currentDay]);
  useEffect(() => { selectedRef.current = selectedDay ?? null; }, [selectedDay]);

  // 顶部/深链显式选日优先：有 selectedDay 时卡内跟随所选（开班前只读）；
  // 顶部切换到另一日（包括当前日）时，卡内独立浏览的选择被让位，避免两个来源互相覆盖。
  useEffect(() => {
    if (!selectedDay) return;
    setDay(current => current === selectedDay ? current : selectedDay);
  }, [selectedDay]);

  async function read(d = day) {
    const seq = ++seqRef.current;
    try {
      const [intake, morning] = await Promise.all([
        jsonRequest<IntakeView>(`/api/days/${d}/x-list-intake`),
        jsonRequest<MorningLedger>(`/api/days/${d}/morning-x-lists`).catch(() => null),
      ]);
      // 后到或过期的响应一律丢弃；服务端返回的 day 与请求日一致才入账，
      // 保证缓存里的每一份读回都归属它自己的业务日。
      if (seq !== seqRef.current) return;
      if (intake.day && intake.day !== d) return;
      setCache(previous => ({...previous, [d]: {intake, ledger: morning}}));
      setError("");
    } catch (e) {
      if (seq === seqRef.current) setError((e as Error).message);
    }
  }
  useEffect(() => { setError(""); void read(day); }, [day]);

  // 重算业务日并回读：跨北京 07:30 时，未手动选看历史日的页面自动进入新班
  // （新班出现派单入口）；已选定某日查看的保持所选。跟随新班时由 [day] 的
  // effect 发出唯一一次 GET，这里不再重发，避免双请求。
  function syncClockAndRead() {
    const fresh = businessDay();
    const stale = currentDayRef.current;
    if (fresh !== stale) {
      setCurrentDay(fresh);
      // 顶部显式选日存在时不自动过班（所选日锁定）；没有显式选日仍跟 07:30 自动过班。
      if (!selectedRef.current && dayRef.current === stale) {
        setDay(fresh);
        return;
      }
    }
    void read(dayRef.current);
  }
  useEffect(() => {
    const timer = window.setInterval(syncClockAndRead, 30000);
    window.addEventListener("focus", syncClockAndRead);
    document.addEventListener("visibilitychange", syncClockAndRead);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("focus", syncClockAndRead);
      document.removeEventListener("visibilitychange", syncClockAndRead);
    };
  }, []);

  const entry = cache[day];
  const view = entry?.intake ?? null;
  const ledger = entry?.ledger ?? null;

  // 文件名+散列双匹配找原件链接；只用服务端返回的本机 receipt。
  const receiptLink = useMemo(() => {
    const map = new Map<string, string>();
    for (const list of ledger?.lists ?? []) {
      for (const original of list.originals ?? []) {
        if (original.file && original.source_sha256 && original.receipt) {
          map.set(`${original.file}|${original.source_sha256}`, original.receipt);
        }
      }
    }
    return (receipt?: JobReceipt | null) => {
      if (!receipt?.file || !receipt.source_sha256) return null;
      return map.get(`${receipt.file}|${receipt.source_sha256}`) ?? null;
    };
  }, [ledger]);

  const isCurrentDay = day === currentDay;
  const undispatched = (view?.lists ?? []).filter(row => row.reservation && !row.job);
  const laneOpen = Boolean(view && view.day === day && isCurrentDay && view.channel_enabled && !view.lane_hold);
  const canDispatch = laneOpen && undispatched.length > 0;

  function continuationOf(row: ListRow): Continuation | null {
    const job = row.job;
    const sha = job?.receipt?.source_sha256;
    if (!laneOpen || job?.state !== "received" || !job.continuation_eligible || !sha || !/^[a-f0-9]{64}$/.test(sha)) return null;
    return {day, listId: row.list_id, id: job.id, attempt: job.attempt ?? 1, sha};
  }

  function sameContinuation(a: Continuation | null, b: Continuation | null) {
    return !!a && !!b && a.day === b.day && a.listId === b.listId && a.id === b.id && a.attempt === b.attempt && a.sha === b.sha;
  }

  async function continueList(chosen: Continuation) {
    const current = view?.lists.find(row => row.list_id === chosen.listId);
    const who = actor.trim(), why = reason.trim();
    if (businessDay() !== chosen.day || !current || !sameContinuation(chosen, continuationOf(current))) {
      setNote("原单或业务日已变更，请刷新后核对。");
      return;
    }
    if (!who || !why || busy) return;
    setBusy(true);
    setNote("");
    try {
      const result = await jsonRequest<{id: number; list_id: string; state: string; attempt: number}>(
        "/api/x-list-intake", "POST", {
          action: "continue", id: chosen.id, actor: who, reason: why, expected_source_sha256: chosen.sha,
        },
      );
      if (result.id !== chosen.id || result.list_id !== chosen.listId || result.state !== "queued" || result.attempt !== chosen.attempt + 1) {
        throw new Error("补缺回执与原单不一致，请先核对当前队列。");
      }
      setContinuation(null);
      setReason("");
      setNote(`${chosen.day} 原单 #${result.id} 已排第 ${result.attempt} 次采集，早前原件保留。`);
    } catch (e) {
      setNote((e as Error).message);
    } finally {
      await read(dayRef.current);
      setBusy(false);
    }
  }

  async function grant() {
    if (!view) return;
    const who = actor.trim();
    if (!who) { setNote("请先填写实际办理人。"); return; }
    if (!window.confirm(`按已登记交接为 ${undispatched.length} 份名单派单？办理人：${who}。服务器只授已预留且未派单的列。`)) return;
    setBusy(true); setNote("");
    try {
      const result = await jsonRequest<{granted?: {job_id: number; list_id: string; due_at?: string}[]; skipped?: {list_id: string; reason: string; note?: string}[]}>(
        "/api/x-list-intake", "POST", {action: "grant_reserved", day, actor: who});
      const parts: string[] = [];
      if (result.granted?.length) {
        parts.push(`已派 ${result.granted.length} 份：${result.granted.map(g => `#${g.job_id}`).join("、")}`);
      }
      for (const skip of result.skipped ?? []) {
        const reason = skip.reason === "already_granted" ? "已有采集单，未重复派"
          : skip.reason === "not_handed_over" ? "本批未交接"
          : skip.reason === "boundary_reached" ? "已到边界，无需再采"
          : skip.reason;
        parts.push(`名单 …${skip.list_id.slice(-6)}：${reason}`);
      }
      setNote(parts.join("；") || "服务器未授出任何单。");
    } catch (e) {
      setNote((e as Error).message);
    } finally {
      // 派单后只回读用户此刻仍在看的业务日；若已切走，不给旧日期发请求。
      await read(dayRef.current);
      setBusy(false);
    }
  }

  return <div className="ta-xlist" aria-label="X 六名单交接派单">
    <div className="ta-xlist__head">
      <span className="ta-field__label">名单采集 · 业务日 {day}{isCurrentDay ? "" : "（非当前班，只读）"}</span>
      <span className="ta-xlist__tools">
        <input type="date" value={day} onChange={event => event.target.value && setDay(event.target.value)} aria-label="查看业务日" />
        <button type="button" disabled={busy} onClick={() => void read()}>刷新回执</button>
      </span>
    </div>
    {error && <p role="alert" className="ta-xlist__error">{error}</p>}
    {view && <>
      <p className="dim ta-xlist__gate">
        {view.channel_enabled ? "名单采集车道开" : "名单采集车道已关闭，不能派单"}
        {view.lane_hold && <> · 账号级停点：{STOP_LABEL[view.lane_hold.reason ?? ""] ?? view.lane_hold.reason ?? "未说明"}
          {view.lane_hold.hold_until && <>，持有到 {beijingTime(view.lane_hold.hold_until)}</>}</>}
      </p>
      <ul className="ta-xlist__rows">
        {(view.lists ?? []).map(row => {
          const state = rowState(row);
          const job = row.job;
          const receipt = job?.receipt;
          const link = receiptLink(receipt);
          const eligible = continuationOf(row);
          const editingContinuation = sameContinuation(eligible, continuation);
          const fragments: React.ReactNode[] = [];
          if (!job && row.reservation) fragments.push(<>交接登记 {beijingTime(row.reservation.recorded_at)} · {row.reservation.actor}</>);
          if (job?.due_at && (job.state === "queued" || job.state === "claimed")) fragments.push(<>应办 {beijingTime(job.due_at)}</>);
          if (job?.visibility_wait && (job.state === "claimed" || job.state === "capturing")) {
            const wait = job.visibility_wait;
            fragments.push(wait.status === "resumed"
              ? <>等待可见自 {beijingTime(wait.since)} · 已恢复于 {beijingTime(wait.observed_at)}（{wait.phase ?? "阶段未知"}）</>
              : <>等待可见自 {beijingTime(wait.since)}（{wait.phase ?? "阶段未知"}）</>);
          }
          if (receipt) {
            fragments.push(<>
              交回 {beijingTime(receipt.received_at ?? job?.finished_at)}
              {receipt.window_count != null && <> · 窗口 {receipt.window_count}</>}
              {receipt.stop && receipt.stop !== "boundary_reached" && <> · {STOP_LABEL[receipt.stop] ?? receipt.stop}</>}
              {" · "}
              {link
                ? <a href={link} target="_blank" rel="noreferrer">{receipt.file ?? "原件"} ↗</a>
                : <span>{receipt.file ?? "原件未归档"}</span>}
            </>);
          }
          if (job?.state === "undelivered" && receipt?.reason) {
            fragments.push(<>原因：{STOP_LABEL[receipt.reason] ?? receipt.reason}{receipt.detail ? ` · ${receipt.detail}` : ""}</>);
          }
          if (job?.state === "failed" && receipt?.reason) fragments.push(<>失败原因：{receipt.reason}</>);
          if (job?.continuation_eligible) fragments.push(<>可按已验原件补缺</>);
          if ((job?.prior_attempts?.length ?? 0) > 0) {
            fragments.push(<>早前 {job!.prior_attempts!.length} 次：
              {job!.prior_attempts!.map((a, i) => {
                const priorLink = receiptLink(a.receipt);
                return <React.Fragment key={a.attempt ?? i}>{i > 0 ? "，" : ""}#{a.attempt} {a.receipt?.stop ? (STOP_LABEL[a.receipt.stop] ?? a.receipt.stop) : (a.reason ?? "未交回")}
                  {priorLink && <> <a href={priorLink} target="_blank" rel="noreferrer" aria-label={`查看第 ${a.attempt} 次原件`}>原件 ↗</a></>}
                </React.Fragment>;
              })}
            </>);
          }
          return <li key={row.list_id} className="ta-xlist__row">
            <div className="ta-xlist__rowhead">
              {row.url
                ? <a href={row.url} target="_blank" rel="noreferrer" className="ta-xlist__listlink">名单 …{row.list_id.slice(-6)} ↗</a>
                : <span>名单 …{row.list_id.slice(-6)}</span>}
              <span className={`ta-badge ta-tone--${state.tone}`}>{state.label}</span>
              {job && <span className="dim">#{job.id}{job.attempt && job.attempt > 1 ? ` · 第 ${job.attempt} 次` : ""}</span>}
              {eligible && !editingContinuation && <span className="ta-xlist__tools">
                <button type="button" disabled={busy} onClick={() => { setContinuation(eligible); setReason(""); setNote(""); }}>
                  补缺
                </button>
              </span>}
            </div>
            <div className="ta-xlist__rowdetail dim">
              {fragments.map((fragment, index) => <React.Fragment key={index}>{index > 0 && " · "}{fragment}</React.Fragment>)}
            </div>
            {eligible && editingContinuation && <form className="ta-xlist__grant" onSubmit={event => {
              event.preventDefault(); void continueList(eligible);
            }}>
              <label>办理人<input required maxLength={64} value={actor} onChange={event => setActor(event.target.value)} /></label>
              <label>补缺原因<input required maxLength={300} value={reason} onChange={event => setReason(event.target.value)} /></label>
              <button type="submit" disabled={busy || !actor.trim() || !reason.trim()}>原单 #{eligible.id} 补缺</button>
              <button type="button" disabled={busy} onClick={() => { setContinuation(null); setReason(""); }}>取消</button>
            </form>}
          </li>;
        })}
      </ul>
      {canDispatch && (
        <form className="ta-xlist__grant" onSubmit={event => { event.preventDefault(); void grant(); }}>
          <label>办理人
            <input required maxLength={64} value={actor} onChange={event => setActor(event.target.value)} placeholder="实际办理人" />
          </label>
          <button type="submit" disabled={busy}>按已登记交接派单（{undispatched.length} 份）</button>
        </form>
      )}
      {view && !canDispatch && isCurrentDay && undispatched.length === 0 && !view.lane_hold && view.channel_enabled !== false &&
        (view.lists ?? []).some(row => row.reservation) && (
        <p className="dim">本班已登记交接的名单都已派单。</p>
      )}
      {note && <p role="status" className="ta-xlist__note">{note}</p>}
    </>}
    {!view && !error && <p className="dim">正在读取名单交接状态…</p>}
  </div>;
}
