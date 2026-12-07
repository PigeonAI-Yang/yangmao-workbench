/*
 * X 短帖批量队列 · 数据源层（Chrome 扩展通道总览接口 + 人工链路放行层）。
 *
 * 契约（Swe2.1 定型，正式 8877 已上线）：
 *   GET /api/browser-extension/jobs（?terminal_after=<id> 翻终态页）
 *   - jobs：在途单全量无窗口（queued/preparing/unknown），按 due_at 升序。
 *     unknown 不是终态——它在 jobs 段，绝不能藏进终态历史页，也绝不可重发。
 *   - terminal：终态单分页（每页 50 条按 id 倒序），terminal_next_after 是翻页游标。
 *   - grantable：可放行单（SQL 层筛 x 短帖包）。already_granted=本版已入队；
 *     target_elapsed_unqueued=已放行未入队且目标已过——直接用后端布尔，不重算。
 *
 * 分层（四层严格分开）：放行≠入队≠提交≠证实。
 *   入队=jobs 里有对应 task 的 publish 单或 grantable.already_granted；
 *   提交进行中=intent_at 非空；证实=state=confirmed。
 *
 * 严格分开的维度（CTO）：
 *   - 按业务日/任务/稿版/purpose 分开：migration_short 是迁移试投（如正式 #1），
 *     永远单列「迁移试投」，不能算作对应发布单已入队或已发布；
 *   - 旧 x-dispatch（Firefox 旧队列）保留原含义，与扩展通道不混读。
 *
 * 人工链路（x-handoff 放行层）继续读：草稿未交付签收的行靠它呈现
 * 已写/待放行/已放行未入队；扩展通道入队后 job 行权威，两者键不同不合并。
 *
 * 独立稿号方向已变（不透明写稿键），字段未定型，编辑器不动。
 * 只做读取与展示，不做任何发布/入队/对账动作。
 */

import {jsonRequest} from "./operations";
import type {Task} from "./role-work";

/* ---------- 后端读数类型 ---------- */

export type QueueDraft = {fact: string; title: string; revision: number};

export type ExtensionJob = {
  id: number;
  day: string;
  task: number;
  purpose: "publish" | "prepare_only" | "migration_short" | string;
  engine: "chrome" | "edge" | string;
  due_at: string | null;
  state: string;
  granted_at: string;
  deadline: string;
  claimed_at: string | null;
  intent_at: string | null;
  receipt: Record<string, unknown> | null;
  actor: string;
  diagnostic: Record<string, unknown> | null;
  last_preparation_resume: Record<string, unknown> | null;
  retry_at: string | null;
  retry_fired_at: string | null;
  terminal?: boolean;
  /* 入队冻结字段（Swe 契约定型）：冻结的是入队那一刻的稿版，
   * 与当前 grantable/草稿的新版严格分开，绝不从当前稿猜。 */
  fact?: string | null;
  revision?: number | null;
  package?: {
    body?: string;
    media?: {id?: string; mime?: string}[];
    source_task?: number;
    fingerprint?: string;
  } | null;
};

export type GrantableRow = {
  day: string;
  task: number;
  actor: string;
  title: string;
  revision: number;
  body: string;
  has_media: boolean;
  already_granted: boolean;
  schedule_authorization: {target_at: string; state: string; authorized_at: string} | null;
  target_elapsed_unqueued: boolean;
};

export type HandoffReceipt = {
  state:
    | "prepared"
    | "platform_schedule_reported"
    | "reported"
    | "verified"
    | "text_verified_media_pending"
    | "schedule_authorized"
    | "schedule_reconciliation_required";
  url?: string;
  post_id?: string;
  planned_at?: string;
  published_at?: string;
  schedule_authorization?: {
    role_task: number;
    target_at: string;
    actor: string;
    state: string;
    platform_evidence?: string;
  };
  local_target_elapsed_without_platform_receipt?: boolean;
};
export type HandoffState = {channel: string; revision: number; receipt: HandoffReceipt | null; post_relation?: unknown};

const HANDOFF_BASE = (date: string, fact: string, revision: number) =>
  `/api/days/${date}/drafts/${fact}/x/x-handoff/${revision}`;

async function readHandoff(date: string, fact: string, revision: number) {
  try {
    if (!fact) throw new Error("发布原单缺少关联稿号");
    const handoff = await jsonRequest<HandoffState>(HANDOFF_BASE(date, fact, revision));
    if (handoff?.channel !== "x" || handoff.revision !== revision || handoff.receipt === undefined)
      throw new Error("未读到本版交接回执");
    return {handoff, handoffError: undefined};
  } catch (e) {
    return {handoff: null, handoffError: (e as Error).message || "无法读取本版交接回执"};
  }
}

export const handoffHref = (date: string, fact: string, revision: number) =>
  `/?date=${date}&fact=${fact}&channel=x&view=handoff&revision=${revision}`;

/* ---------- 状态模型 ---------- */

export type QueueStatus =
  | "draft_only"               // 已写，未交付签收（不在可放行单内）
  | "prepared"                 // 已写，待放行排期
  | "queue_unverified"         // 队列读取失败：不得据此重排
  | "authorized_unqueued"      // 已放行，未入队
  | "authorized_elapsed"       // 已放行，未入队，目标时间已过（不自动补发）
  | "reconcile_manual_schedule"// 人工排期待对账（提交中/结果未知）
  | "manual_scheduled"         // 人工 X 原生排期已登记
  | "manual_published"         // 已发有原帖（人工链路）
  | "queued_scheduled"         // 已定时（扩展通道队列，到点自动提交）
  | "queued_due"               // 已入队，等待提交
  | "preparing"                // 扩展已领取，正在准备
  | "intent"                   // 提交进行中（提交意图已记录）
  | "awaiting_reconciliation"  // 提交已发出，回读未证实——只能对账，绝不可重发
  | "access_stopped"           // 平台停点（登录/核查/拒绝/限流）
  | "not_submitted"            // 未投出（过窗未提交等），终态
  | "published"                // 已发有原帖（扩展通道已证实）
  | "published_deleted"        // 发出后经发后核验不符已删除（可重新排队）
  | "delete_failed"            // 核验不符且删除失败——错内容可能仍在线，禁止自动重发
  | "migration"                // 迁移试投（migration_short），不代表发布单已入队/已发布
  | "unknown";

export type QueueRow = {
  key: string;
  fact: string;
  revision: number;
  title: string;
  status: QueueStatus;
  /* 扩展通道：在途或终态的 publish job；grantable 行无 job 时为 null。 */
  job: ExtensionJob | null;
  /* job 入队时冻结的选题与稿版（新版读口）；缺失=旧版读口，冻结信息未知 */
  frozenFact?: string;
  frozenRevision?: number;
  migration?: boolean;
  /* 人工链路放行层；grantable 行用 grantable.gate 覆盖展示，草稿行用 x-handoff。 */
  handoff: HandoffState | null;
  grantable?: GrantableRow | null;
  handoffError?: string;
  queueUnverified?: boolean;
  /* 旧版/他日队列记录：只读列出，不与本日当前稿行混合 */
  orphan?: boolean;
  publishTaskId?: number;
  publishTaskMatches?: number;
  handoffHref?: string;
  taskHref?: string;
};

function parseTime(value?: string | null): number | null {
  if (!value) return null;
  const t = Date.parse(value);
  return Number.isNaN(t) ? null : t;
}

function jobStatus(job: ExtensionJob, now: number): QueueStatus {
  if (job.purpose === "migration_short") return "migration";
  switch (job.state) {
    case "confirmed":
      return "published";
    case "access_stop":
      return "access_stopped";
    case "not_submitted":
      return "not_submitted";
    case "published_deleted":
      return "published_deleted";
    case "published_unverified_delete_failed":
      return "delete_failed";
    case "prepared":
      return "prepared";
    case "queued": {
      const due = parseTime(job.due_at);
      if (due !== null && due > now) return "queued_scheduled";
      return "queued_due";
    }
    case "preparing":
      return job.intent_at ? "intent" : "preparing";
    case "unknown":
      return "awaiting_reconciliation";
    default:
      return "unknown";
  }
}

/* ---------- 总览接口读取（终态分页，最多 3 页防失控） ---------- */

type JobsSummary = {
  extension_protocol: string;
  jobs: ExtensionJob[];
  terminal: ExtensionJob[];
  terminal_next_after: number | null;
  grantable: GrantableRow[];
  /* 短帖投递开关（契约定型）：false 时不派发/领取/提交，队列页只读显示 */
  channel_enabled?: boolean;
};

async function fetchJobsSummary(): Promise<JobsSummary> {
  const first = await jsonRequest<JobsSummary>("/api/browser-extension/jobs");
  const terminal = [...(first.terminal || [])];
  let after = first.terminal_next_after ?? null;
  for (let page = 0; page < 2 && after !== null; page++) {
    const next = await jsonRequest<JobsSummary>(`/api/browser-extension/jobs?terminal_after=${after}`);
    terminal.push(...(next.terminal || []));
    after = next.terminal_next_after ?? null;
  }
  return {...first, terminal, grantable: first.grantable || []};
}

/*
 * 组装业务日短帖队列。
 * 行来源三类，键不同不合并：
 *   A. 扩展通道 job（publish/migration_short/prepare_only）——队列与终态权威；
 *   B. grantable 可放行单（签收就绪，未必已入队）——放行层权威；
 *   C. 纯草稿行（x 短帖草稿未交付签收）——人工链路放行层。
 */
export async function composeShortQueue(
  date: string,
  drafts: QueueDraft[],
): Promise<{rows: QueueRow[]; warnings: string[]; tasks?: Task[]}> {
  const now = Date.now();
  const warnings: string[] = [];
  const rows: QueueRow[] = [];

  /* 1) 发布任务表：fact 链接与 task 反查 */
  let taskFacts = new Map<number, string>();
  let publishTasks: Task[] = [];
  let tasks: Task[] | undefined;
  try {
    const roleWork = await jsonRequest<{tasks: Task[]}>(`/api/days/${date}/role-work`);
    tasks = roleWork.tasks;
    publishTasks = (tasks || []).filter(t => t.kind === "publish");
    for (const t of publishTasks) if (t.fact) taskFacts.set(t.id, t.fact);
  } catch (e) {
    warnings.push(`岗位回执暂不可读，原稿链接可能不完整：${(e as Error).message}`);
  }
  const tasksByFact = new Map<string, number[]>();
  for (const t of publishTasks) {
    if (!t.fact) continue;
    tasksByFact.set(t.fact, [...(tasksByFact.get(t.fact) || []), t.id]);
  }

  /* 2) 扩展通道总览 */
  let summary: JobsSummary | null = null;
  try {
    summary = await fetchJobsSummary();
  } catch (e) {
    warnings.push(`扩展通道队列读取失败（${(e as Error).message}）：是否已入队未知，核实前不要据此重新安排或重发。`);
  }

  const jobsForDay = (summary?.jobs || []).filter(j => j.day === date);
  const terminalAll = (summary?.terminal || []).map(j => ({...j, terminal: true}));
  const terminalForDay = terminalAll.filter(j => j.day === date);
  const grantableForDay = (summary?.grantable || []).filter(g => g.day === date);

  /* 3) A：job 行。真实反例（CTO 从正式库核出）：job#2 冻结的是发布单 #16 的第 1 版，
   * 而 grantable #16 已是第 2 版且 already_granted=false。只按 task 合并会把第 1 版的
   * 时刻错挂到第 2 版行上，并把新版待办吞掉。规则因此严格化：
   *   - 只有 already_granted=true 才是「同版」的现成证明——job 与 grantable 可合并；
   *   - already_granted=false 时 job 属于另一稿版（冻结旧版），必须保留两行：
   *     job 行冻结版次未知，如实标「冻结版次待核」，不猜、不借用当前 rev；
   *     grantable 行照常显示本版状态。
    *   - 终态 job 与在途同规则（见下方最新一条合并规则）；migration_short/prepare_only 永不合并（不是发布单进度）。
   *   - job 的 rev 不在读口字段表内；Swe 补齐冻结字段前一律不猜。 */
  const coveredGrantable = new Set<GrantableRow>();
  /* 同任务多条 job 时，already_granted 证明只适用于最新一条：
   * 旧 job 冻结的是更早稿版（已被消耗），只有最新 job 可能与当前已放行版同源。
   * 终态 job 不例外——终态 #3 是发布单 #18 实际第 1 版（already_granted=true 现成证明），
   * 合并后能正确回到该版交接；拿不到证明的旧 job 一律保持冻结版次待核。 */
  const allPublishJobs = [...jobsForDay, ...terminalForDay].filter(j => j.purpose === "publish");
  const latestJobByTask = new Map<number, number>();
  for (const j of allPublishJobs) {
    if ((latestJobByTask.get(j.task) ?? -1) < j.id) latestJobByTask.set(j.task, j.id);
  }
  for (const job of [...jobsForDay, ...terminalForDay]) {
    const fact = (job.purpose === "publish" ? job.fact : null) || taskFacts.get(job.task) || "";
    if (job.purpose !== "publish") {
      // migration_short / prepare_only：单列，绝不合并进发布单进度。
      const label = job.purpose === "migration_short" ? "迁移试投" : "预填办理";
      rows.push({
        key: `job|${job.id}`,
        fact,
        revision: 0,
        title: fact ? (drafts.find(d => d.fact === fact)?.title || `${label} · 任务 #${job.task}`) : `${label} · 任务 #${job.task}`,
        status: jobStatus(job, now),
        job,
        migration: job.purpose === "migration_short",
        handoff: null,
        publishTaskId: job.task,
        taskHref: `/?date=${date}&view=work&task=${job.task}`,
      });
      continue;
    }
    // 仅当 grantable 自己证明 already_granted（同版已入队）且本 job 是该任务最新一条时才合并；
    // 否则 job 冻结的是另一稿版（或未走放行直接入队），grantable 行必须独立保留。
    const grant = latestJobByTask.get(job.task) === job.id
      ? grantableForDay.find(g => g.task === job.task && g.already_granted && (!job.revision || g.revision === job.revision))
      : undefined;
    if (grant) coveredGrantable.add(grant);
    const revision = job.revision || grant?.revision || 0;
    const matchingTasks = fact ? (tasksByFact.get(fact) || []) : [];
    rows.push({
      key: `job|${job.id}`,
      fact,
      revision,
      title: grant?.title || drafts.find(d => d.fact === fact && d.revision === revision)?.title
        || publishTasks.find(t=>t.id===job.task)?.title || fact || `发布任务 #${job.task}`,
      status: jobStatus(job, now),
      job,
      handoff: null,
      grantable: grant || null,
      publishTaskId: job.task,
      publishTaskMatches: matchingTasks.length,
      handoffHref: fact && revision ? handoffHref(date, fact, revision) : undefined,
      taskHref: `/?date=${date}&view=work&task=${job.task}`,
    });
  }

  /* 4) B：未被在途 job 覆盖的 grantable——已签收就绪/已放行未入队。
   * 例外：already_granted=true 而对应 job 已到终态（不在在途段）时，该可放行单
   * 已被本次入队消耗——它的队列事实由终态 job 行承担。再显示一行「待放行」
   * 会引导读者把已消耗的稿版重新安排。 */
  const grantHandoffs = await Promise.all(grantableForDay.map(async grant => {
    if (grant.already_granted || grant.schedule_authorization?.state === "authorized") return;
    return readHandoff(date, taskFacts.get(grant.task) || "", grant.revision);
  }));
  for (const [i,grant] of grantableForDay.entries()) {
    if (coveredGrantable.has(grant)) continue;
    if (grant.already_granted) continue;
    const fact = taskFacts.get(grant.task) || "";
    const gate = grant.schedule_authorization;
    const {handoff, handoffError} = grantHandoffs[i] || {};
    let status: QueueStatus = "unknown";
    if (!summary) status = "queue_unverified";
    else if (gate?.state === "authorized") {
      status = grant.target_elapsed_unqueued ? "authorized_elapsed" : "authorized_unqueued";
    } else if (handoff?.receipt === null || handoff?.receipt?.state === "prepared") status = "prepared";
    const matchingTasks = fact ? (tasksByFact.get(fact) || []) : [];
    rows.push({
      key: `grant|${grant.task}|${grant.revision}`,
      fact,
      revision: grant.revision,
      title: grant.title || (fact || `发布任务 #${grant.task}`),
      status,
      job: null,
      grantable: grant,
      handoff: handoff || null,
      handoffError,
      queueUnverified: !summary || undefined,
      publishTaskId: grant.task,
      publishTaskMatches: matchingTasks.length,
      handoffHref: fact && !handoffError ? handoffHref(date, fact, grant.revision) : undefined,
      taskHref: `/?date=${date}&view=work&task=${grant.task}`,
    });
  }

  /* 5) C：纯草稿行——未交付签收的 x 短帖草稿，人工链路放行层 */
  const draftsWithPackage = new Set(grantableForDay.map(g => JSON.stringify([taskFacts.get(g.task),g.revision])));
  const draftRows = drafts.filter(d => !draftsWithPackage.has(JSON.stringify([d.fact,d.revision])));
  const handoffs = await Promise.all(
    draftRows.map(async draft => ({draft, ...await readHandoff(date, draft.fact, draft.revision)})),
  );
  for (const {draft, handoff, handoffError} of handoffs) {
    if (handoff?.post_relation) continue;
    const receipt = handoff?.receipt;
    const matchingTasks = tasksByFact.get(draft.fact) || [];
    const uniqueTask = matchingTasks.length === 1 ? matchingTasks[0] : undefined;
    let status: QueueStatus;
    if (!receipt) {
      status = handoffError ? "unknown" : "draft_only";
    } else {
      switch (receipt.state) {
        case "verified":
        case "text_verified_media_pending":
        case "reported":
          status = receipt.url || receipt.post_id ? "manual_published" : "unknown";
          break;
        case "platform_schedule_reported":
          status = "manual_scheduled";
          break;
        case "schedule_reconciliation_required":
          status = "reconcile_manual_schedule";
          break;
        case "schedule_authorized":
          if (!summary) status = "queue_unverified";
          else if (receipt.local_target_elapsed_without_platform_receipt) status = "authorized_elapsed";
          else status = "authorized_unqueued";
          break;
        case "prepared":
          status = "prepared";
          break;
        default:
          status = "unknown";
      }
    }
    rows.push({
      key: `draft|${draft.fact}|${draft.revision}`,
      fact: draft.fact,
      revision: draft.revision,
      title: draft.title,
      status,
      job: null,
      handoff,
      handoffError,
      queueUnverified: !summary && status !== "manual_published" && status !== "manual_scheduled" ? true : undefined,
      publishTaskId: uniqueTask,
      publishTaskMatches: matchingTasks.length,
      handoffHref: handoffError ? undefined : handoffHref(date, draft.fact, draft.revision),
      taskHref: uniqueTask !== undefined ? `/?date=${date}&view=work&task=${uniqueTask}` : undefined,
    });
  }

  /* 6) 他日在途 job：只读列出（跨日队列记录区）。unknown 在途不能藏；
   * 他日终态属于那一业务日的历史，不堆进本日面板。 */
  for (const job of (summary?.jobs || []).filter(j => j.day !== date)) {
    rows.push({
      key: `xday|${job.id}`,
      fact: "",
      revision: 0,
      title: `${job.day} · ${job.purpose === "migration_short" ? "迁移试投" : "发布任务"} #${job.task}`,
      status: jobStatus(job, now),
      job,
      migration: job.purpose === "migration_short",
      handoff: null,
      orphan: true,
      publishTaskId: job.task,
      taskHref: `/?date=${job.day}&view=work&task=${job.task}`,
    });
  }

  return {rows, warnings, tasks};
}

/* ---------- 展示文案 ---------- */

export const statusLabel: Record<QueueStatus, string> = {
  draft_only: "已写，未交付签收",
  prepared: "已写，待放行",
  queue_unverified: "队列待核",
  authorized_unqueued: "已放行，未入队",
  authorized_elapsed: "已放行，未入队，目标时间已过",
  reconcile_manual_schedule: "人工排期待对账",
  manual_scheduled: "人工原生排期",
  manual_published: "已发有原帖",
  queued_scheduled: "已定时",
  queued_due: "已入队，等待提交",
  preparing: "准备中",
  intent: "提交进行中",
  awaiting_reconciliation: "已提交，回读未证实",
  access_stopped: "平台停点",
  not_submitted: "未投出",
  published: "已发有原帖",
  published_deleted: "已发出后删除（核验不符）",
  delete_failed: "核验不符，删除失败——禁止重发",
  migration: "迁移试投",
  unknown: "状态待核",
};

export const ACTIONABLE: QueueStatus[] = [
  "draft_only",
  "prepared",
  "queue_unverified",
  "authorized_unqueued",
  "authorized_elapsed",
  "reconcile_manual_schedule",
  "not_submitted",
  "access_stopped",
  "awaiting_reconciliation",
  "published_deleted",
  "delete_failed",
  "unknown",
];
export const IN_QUEUE: QueueStatus[] = ["queued_scheduled", "queued_due", "preparing", "intent"];
export const DONE: QueueStatus[] = ["published", "manual_published", "manual_scheduled"];

export function parseStamp(value?: string | null): number | null {
  return parseTime(value);
}

export function beijingMinute(value?: string | null): string {
  const t = parseTime(value);
  if (t === null) return "—";
  return new Date(t).toLocaleString("zh-CN", {
    timeZone: "Asia/Shanghai",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

const stopReasons: Record<string, string> = {
  login: "需要登录",
  challenge: "平台核查",
  forbidden: "访问被拒",
  rate_limit: "平台限流",
};
const notSubmittedReasons: Record<string, string> = {
  expired_before_claim: "过窗时还没有浏览器领取",
  expired_after_claim: "已领取但在窗口内未完成提交",
  expired_without_submit_intent: "窗口关闭前未形成提交意图",
  schedule_withdrawn: "原负责人已撤销排期",
};

export function statusDetail(row: QueueRow): string {
  if (row.handoffError) return `交接回执读取失败：${row.handoffError}`;
  const job = row.job;
  if (job) {
    const receipt = job.receipt as Record<string, unknown> | null;
    const permalink = typeof receipt?.permalink === "string" ? receipt.permalink : "";
    // 冻结版次未知：读口未给 job 的稿版号，不能猜成当前版。
    // 改稿后 grantable 指向新版，job 冻结的是旧版时刻，绝不能显示给新版。
    const frozen = job.purpose === "publish" && row.revision === 0
      ? "冻结稿版待核（读口未给稿版号，不等于当前稿版） · "
      : "";
    switch (row.status) {
      case "migration":
        return `迁移通道试投对账单 · 只属于本次迁移办理，不代表发布单 #${job.task} 已入队或已发布${
          job.state === "unknown" ? " · 结果待核，只允许对账" : ""}`;
      case "published": {
        const published = typeof receipt?.published_at === "string" ? receipt.published_at : null;
        return `${frozen}扩展通道已证实${published ? ` · 实发 ${beijingMinute(published)}` : ""}`;
      }
      case "awaiting_reconciliation":
        return `${frozen}提交意图 ${beijingMinute(job.intent_at)} 已记录，回读未证实；只能对账核实，绝不可重发`;
      case "access_stopped": {
        const reason = typeof receipt?.reason === "string" ? stopReasons[receipt.reason] || receipt.reason : "平台停点";
        const retry = job.retry_at ? ` · 限流对账重试约 ${beijingMinute(job.retry_at)}` : "";
        return `${frozen}${reason}${retry} · 停点解除前不再动作`;
      }
      case "not_submitted": {
        const reason = typeof receipt?.reason === "string" ? notSubmittedReasons[receipt.reason] || receipt.reason : "未投出";
        return `${frozen}${reason} · ${job.intent_at?"有提交意图，沿原单对账，不得重发":"不会自动补发；授权退回后可在原稿版放行新时刻"}`;
      }
      case "published_deleted": {
        // 发后核验不符已删除闭环:授权已退回,可以走新授权重新排队;
        // 原帖已不存在,permalink 只是审计证据。
        const reason = typeof receipt?.reason === "string" ? receipt.reason.replace(/^postverify_/, "核验不符：") : "发后核验不符";
        return `${frozen}${reason} · 原帖已删除,不会自动补发;重新排队须走新授权与新预算`;
      }
      case "delete_failed": {
        const failStep = typeof receipt?.fail_step === "string" ? receipt.fail_step : "未知环节";
        return `${frozen}发后核验不符且删除失败（${failStep}）· 错误内容可能仍在线,绝不自动重发——必须先人工处置原帖`;
      }
      case "preparing":
        return `${frozen}浏览器已领取 ${beijingMinute(job.claimed_at)}，正在准备（核对账号与稿件）`;
      case "intent":
        return `${frozen}提交意图 ${beijingMinute(job.intent_at)} · 正在执行`;
      case "queued_due":
        return `${frozen}到点 ${beijingMinute(job.due_at)}，等待浏览器领取提交`;
      case "queued_scheduled":
        return `${frozen}队列到点 ${beijingMinute(job.due_at)} 自动提交`;
      case "prepared":
        return "预填办理完成（非发布）";
      default:
        return permalink ? "回执已存，状态待核" : "";
    }
  }
  const gate = row.grantable?.schedule_authorization;
  if (row.grantable) {
    if (row.status === "queue_unverified")
      return `${gate ? `放行目标 ${beijingMinute(gate.target_at)}` : "已签收就绪"} · 队列读取失败，是否已入队未知；核实前不要据此重新安排或重发`;
    if (row.status === "authorized_elapsed")
      return `放行目标 ${beijingMinute(gate?.target_at)} 已过，从未入队；工作台不会自动补发，需人工重新安排`;
    if (row.status === "authorized_unqueued")
      return `已放行 · 目标 ${beijingMinute(gate?.target_at)} · 尚未入队，入队前不会自动发出`;
    return row.handoff?.receipt?.state==="prepared"?"本版交接已登记，待负责人放行排期":"已签收就绪，请核对本版交接是否已登记";
  }
  const receipt = row.handoff?.receipt;
  if (!receipt) return "保存后尚未交付签收；派单交付并签收后进入可放行单";
  switch (row.status) {
    case "manual_published":
      return receipt.state === "reported"
        ? "人工链路登记了原帖，尚未回读核实"
        : receipt.state === "text_verified_media_pending"
          ? "人工链路：正文与实发时间已核，配图待核"
          : "人工链路：原帖已核实";
    case "manual_scheduled":
      return `人工 X 原生排期（旧链路）· 排期 ${beijingMinute(receipt.planned_at)}`;
    case "reconcile_manual_schedule":
      return "人工排期结果未知，需先在 X 核对，不得重排";
    case "authorized_elapsed": {
      const g = receipt.schedule_authorization;
      return `放行目标 ${beijingMinute(g?.target_at)} 已过，从未入队，也没有平台排期或原帖；工作台不会自动补发`;
    }
    case "authorized_unqueued": {
      const g = receipt.schedule_authorization;
      return `已放行 · 目标 ${beijingMinute(g?.target_at)} · 尚未入队，入队前不会自动发出`;
    }
    case "prepared":
      return "本版交接已登记，待负责人放行排期";
    case "queue_unverified":
      return "扩展通道队列读取失败，是否已入队未知；核实前不要据此重新安排或重发";
    default:
      return "";
  }
}
