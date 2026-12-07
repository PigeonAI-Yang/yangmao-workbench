import React, {useEffect, useMemo, useRef, useState} from "react";
import {GrowthPolicyPanel} from "./growth-policy";
import {GrowthChrome} from "./growth-chrome";
import {XListIntake} from "./x-list-intake";
import {videoAvailabilityText} from "./video-registry";
import {BackupPanel, type BackupInfo} from "./backup-panel";

/*
 * 台任务管理页（前端）
 *
 * 数据契约：见 GET /api/task-admin 与 /api/task-admin/runs/:run_id。
 * 关键原则：
 * - integration === "not_integrated" 或 controllable !== true 时，只显示真实接入状态；
 *   不渲染可操作假开关。
 * - 班次状态必须明显区分 disabled / not_integrated / queued / empty / failed / partial / success。
 * - 修改开关后重新读取接口，接口仍返回原状态才展示，避免本地乐观假象。
 */

export type TaskIntegration = "connected" | "readonly" | "not_integrated";
export type RunStatus =
  | "success"
  | "partial"
  | "failed"
  | "empty"
  | "queued"
  | "disabled"
  | "not_integrated"
  | "not_run";

// 工作台宿主服务状态：GET /api/workbench-host。
// 未记录的停机时间和原因保持未知，不作推断。
export type HostEvent = {
  event?: string;
  at?: string;
  pid?: number | null;
  exit_code?: number | null;
  retry_in_seconds?: number | null;
};

export type WorkbenchHost = {
  managed?: boolean;
  state?: string;
  service_pid?: number | null;
  started_at?: string | null;
  recent_events?: HostEvent[];
};

// W1 官网晨采的长期归属与班次控制（README.md W1 一节）。
export type W1Decision = {
  owner?: "workbench" | "legacy" | string;
  enabled?: boolean;
  version?: number;
  effective_day?: string;
  actor?: string;
  reason?: string;
  saved_at?: string;
  confirmed_handoff?: boolean;
  sha256?: string;
};

export type W1DayStatus = {
  state?: string;
  day?: string;
  planned_at?: string;
  signed_at?: string;
  owner?: string;
  authority_kind?: string;
  config_version?: number;
  reservation_sha256?: string;
  receipt?: string;
  accepted_at?: string;
  claimed_groups?: number;
  parked_groups?: number;
  request_sent?: boolean;
  legacy_may_dispatch?: boolean;
  control?: W1Decision;
  reason?: string;
  recorded?: W1DayStatus | null;
};

export type W1Control = {
  current?: W1Decision | null;
  latest?: W1Decision | null;
  engine_running?: boolean;
  today?: W1DayStatus | null;
  tomorrow?: W1DayStatus | null;
};

export type TaskRun = {
  run_id: string;
  date: string;
  started_at?: string | null;
  finished_at?: string | null;
  status: RunStatus | string;
  summary?: string;
  diagnostic_id?: string;
  owner?: string;
  entry?: string;
  evidence?: string;
  slot_day?: string;
  result?: {
    task_ids?: number[];
    evidence?: {label?: string; url?: string}[];
  };
  // 增长候选复核（relationship_follow）的责任区分与回执。
  responsibilities?: {
    execution?: {owner?: string; work?: string};
    oversight?: {owner?: string; work?: string};
    recovery?: {owner?: string; work?: string};
  };
  growth_handoff?: {
    assigned?: number | null;
    eligible?: number | null;
    platform_actions?: number | null;
    source_label?: string;
    source_status?: string;
    started_at?: string;
    diagnostic_href?: string;
  };
};

// 平台在线动作暂停（真实账号停点）。recovery 固定为 unconfirmed：
// 恢复时间未知；not_before 只是最早可复核时刻，不代表已恢复。
export type OnlineHold = {
  id?: string | number;
  account?: string;
  reason?: string;
  http_status?: number | null;
  observed_at?: string | null;
  not_before?: string | null;
  source_task?: number;
  source_day?: string | null;
  recovery?: string;
  affected?: string;
};

export type OpsTask = {
  id: string;
  name: string;
  entry: string;
  entry_url?: string | null;
  category?: string;
  owner: string;
  integration: TaskIntegration | string;
  controllable?: boolean;
  enabled?: boolean | null;
  version?: number | string;
  reason?: string;
  online_hold?: OnlineHold | null;
  external_result?: {
    status?: "success" | "failed" | "reported" | "partial" | string;
    summary?: string;
    source?: string;
    artifact_at?: string | null;
    artifact_date?: string | null;
    timestamp_note?: string;
    windows_schedule?: {enabled: boolean | null; next_at: string | null};
    [key: string]: unknown;
  } | null;
  last_actual_run?: TaskRun | null;
  last_artifact?: {label?: string; date?: string; href?: string; source?: string; execution_verified?: boolean} | null;
  platforms?: {
    id?: string;
    name?: string;
    integration?: TaskIntegration | string;
    source?: string;
    reason?: string;
    online_hold?: OnlineHold | null;
    configured?: boolean;
    live_verified?: boolean;
    scheduled_enabled?: boolean;
    availability?: string;
    browser_execution?: {
      desktop_open:{engine:string;available:boolean};
      scheduled_reader:{engine:string|null;state:"disabled"|"reader_unavailable"|"managed_firefox"|"chrome_extension"};
    };
  }[] | null;
  w1_control?: W1Control | null;
  backup?: BackupInfo | null;
  // 权益班（task id offers）：与备份同一套归属模式。
  // external_result 是原来料回执、last_actual_run 是本台班次，两者分列不混。
  offers?: {
    owner?: "legacy" | "workbench" | string;
    pending_ownership?: null | {owner?: string; effective_day?: string; actor?: string; reason?: string};
    configurable?: boolean;
    automated_source_count?: number;
    manual?: {owner?: string; summary?: string; automatic?: boolean} | null;
    online_holds?: {origin?: string; observed_at?: string; reason?: string; run_id?: string}[];
  } | null;
  schedule?: {
    kind?: string;
    text?: string;
    editable?: boolean;
    at?: string | null;
    weekday?: number | null;
    next_at?: string | null;
  } | null;
  last_run?: TaskRun | null;
  recent_runs?: TaskRun[];
};

export type TaskAdminIndex = {
  timezone?: string;
  generated_at?: string;
  tasks: OpsTask[];
};

export type RunDetail = TaskRun & {
  task_id?: string;
  task_name?: string;
  reason?: string;
  gaps?: string[];
  evidence_links?: {label: string; href?: string; evidence?: string}[];
  error?: string;
  diagnostics?: unknown;
  result?: TaskRun["result"] & {
    scanned_sources?: number;
    manual_review?: string;
    legacy_scan_exists?: boolean;
    sources?: {
      id?: string;
      url?: string;
      status?: string;
      http_status?: number | null;
      request_sent?: boolean;
      counts?: Record<string, number> | null;
    }[];
  };
};

type ConfigHistory = {
  at?: string;
  actor?: string;
  action?: string;
  enabled?: boolean | null;
  schedule?: {at?: string | null; weekday?: number | null; text?: string} | null;
  reason?: string;
  version?: number | string;
};

type RunFilter = {
  date: string;
  status: string;
};

export const statusLabel: Record<string, string> = {
  success: "成功",
  partial: "部分完成",
  failed: "失败",
  empty: "空班",
  queued: "待跑",
  running: "本班运行中",
  disabled: "已关闭",
  not_integrated: "未接入",
  not_run: "未运行",
  skipped: "本班跳过",
};

const integrationLabel: Record<string, string> = {
  connected: "已接入",
  readonly: "只读接入",
  not_integrated: "未接入",
};

const entryOrder = ["今天", "资讯晨采", "选题与草稿", "日报审定与留存稿", "新任务", "排期", "时间线", "经营", "台账"];
const weekdayNames = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

function weekdayLabel(weekday?: number | null) {
  if (weekday == null) return "每日";
  return weekdayNames[Math.max(0, Math.min(6, weekday - 1))] || `周${weekday}`;
}

function beijingTime(value?: string | null, fallback = "未记录") {
  if (!value) return fallback;
  const ms = Date.parse(value);
  if (!Number.isFinite(ms)) return value;
  return new Date(ms).toLocaleString("zh-CN", {
    timeZone: "Asia/Shanghai",
    hour12: false,
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function shortTime(value?: string | null) {
  if (!value) return "未记录";
  const ms = Date.parse(value);
  if (!Number.isFinite(ms)) return value;
  return new Date(ms).toLocaleTimeString("zh-CN", {
    timeZone: "Asia/Shanghai",
    hour12: false,
    hour: "2-digit",
    minute: "2-digit",
  });
}

async function requestJson<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, init);
  const text = await response.text();
  let value: any = null;
  try {
    value = text ? JSON.parse(text) : null;
  } catch {
    value = null;
  }
  if (!response.ok) {
    throw new Error(value?.error || `接口返回 ${response.status}`);
  }
  return value as T;
}

function runTone(status?: string) {
  if (status === "success") return "ta-tone--success";
  if (status === "failed") return "ta-tone--failed";
  if (status === "empty") return "ta-tone--empty";
  if (status === "partial") return "ta-tone--partial";
  if (status === "queued") return "ta-tone--queued";
  if (status === "disabled") return "ta-tone--disabled";
  if (status === "not_integrated" || status === "not_run") return "ta-tone--missing";
  return "ta-tone--missing";
}

function RunBadge({status}: {status?: string}) {
  const actual = status || "not_run";
  return <span className={`ta-badge ${runTone(actual)}`}>{statusLabel[actual] || actual}</span>;
}

function IntegrationBadge({integration}: {integration?: string}) {
  const actual = integration || "not_integrated";
  return <span className={`ta-integration ta-integration--${actual}`}>{integrationLabel[actual] || actual}</span>;
}

const externalStatusLabel: Record<string, string> = {
  success: "原作业成功",
  failed: "原作业失败",
  reported: "原作业结果可查",
  partial: "仅覆盖部分",
};

function externalTone(status?: string) {
  if (status === "success") return "ta-ext--success";
  if (status === "failed") return "ta-ext--failed";
  if (status === "reported") return "ta-ext--reported";
  if (status === "partial") return "ta-ext--partial";
  return "ta-ext--unknown";
}

function ExternalBadge({external}: {external?: OpsTask["external_result"]}) {
  if (!external || !external.status) return null;
  const status = external.status;
  return (
    <span className={`ta-ext ${externalTone(status)}`} title={external.source ? `来源：${external.source}` : undefined}>
      {externalStatusLabel[status] || `原作业${status}`}
    </span>
  );
}

function isExternalOnlyTask(task: OpsTask) {
  if (task.external_result) return true;
  return task.integration === "readonly" && /原|Windows 作业/.test(task.reason || "");
}

/* 下次先读本台调度；外部 Windows 的实时时刻与原班规则分开显示。 */
function nextRunLabel(task: OpsTask): string {
  const nextAt = task.schedule?.next_at;
  if (nextAt) return beijingTime(nextAt);
  const windowsSchedule = task.external_result?.windows_schedule;
  if (windowsSchedule?.enabled === false) return "Windows 作业已停用";
  if (windowsSchedule?.next_at) return `${beijingTime(windowsSchedule.next_at)} · Windows`;
  if (windowsSchedule?.enabled === true) return "Windows 已启用 · 无下一班时间";
  if (isExternalOnlyTask(task)) {
    const rule = task.schedule?.text || task.schedule?.at || "";
    if (rule) return `原班 ${rule} · 本台未读取`;
    return "仅规则 · 本台未读取";
  }
  return "未排期";
}

function isRelationshipTask(task: OpsTask) {
  return task.id === "relationship_follow" || task.id === "relationship_review";
}

function relationshipWorkUrl(date?: string, taskId?: number | null) {
  const params = new URLSearchParams({view: "work", actor: "采集"});
  if (date && /^\d{4}-\d{2}-\d{2}$/.test(date)) params.set("date", date);
  if (typeof taskId === "number" && Number.isFinite(taskId) && taskId > 0) params.set("task", String(taskId));
  return `/?${params.toString()}`;
}

export function migratedTaskEntry(task: OpsTask,date?:string|null) {
  const p=new URLSearchParams();
  if(task.id==="github_stars"||task.id==="github_candidates"){
    p.set("view","task-admin");p.set("tab","morning");
  }else if(task.id==="production"){
    p.set("view","write");p.set("tab","daily-script");
  }else return;
  if(date)p.set("date",date);
  return {href:`/?${p}`,label:task.id==="production"?"日报审定与留存稿":"资讯晨采"};
}

function effectiveEntryUrl(task: OpsTask) {
  if (task.entry_url) return task.entry_url;
  if (isRelationshipTask(task)) return relationshipWorkUrl();
  return null;
}

function relationshipEvidenceLinks(run?: TaskRun | null) {
  if (!run?.result?.evidence) return [];
  return run.result.evidence
    .map(item => {
      const url = item?.url || "";
      const match = url.match(/^\/api\/days\/(\d{4}-\d{2}-\d{2})\/role-work$/);
      if (!match) return null;
      const taskId = Array.isArray(run.result?.task_ids) ? run.result.task_ids[0] : null;
      return {
        label: item?.label || "关系派单回执",
        href: relationshipWorkUrl(match[1], taskId),
        date: match[1],
      };
    })
    .filter(Boolean) as {label: string; href: string; date: string}[];
}

// 平台暂停告警块：呈现原因/HTTP、北京观察起始、来源单号、恢复未知。
// 恢复时间一律显示「未知」；not_before 只是最早可复核时刻，不代表已恢复。
function OnlineHoldBlock({hold}: {hold?: OnlineHold | null}) {
  if (!hold) return null;
  return (
    <div className="ta-hold" role="status">
      <div className="ta-hold__head">
        <span className="ta-badge ta-tone--failed">平台暂停</span>
        {hold.account && <b>{hold.account}</b>}
        {hold.affected && <span className="dim">影响 {hold.affected}</span>}
      </div>
      <div className="ta-hold__body">
        {hold.reason && (
          <span>
            {hold.reason}
            {typeof hold.http_status === "number" ? `（HTTP ${hold.http_status}）` : ""}
          </span>
        )}
        {!hold.reason && typeof hold.http_status === "number" && <span>HTTP {hold.http_status}</span>}
        <span className="dim">观察起始 {beijingTime(hold.observed_at)}</span>
        {(hold.source_task != null || hold.source_day) && (
          <span className="dim">
            来源{hold.source_task != null ? ` #${hold.source_task}` : ""}
            {hold.source_day ? ` · ${hold.source_day}` : ""}
          </span>
        )}
        <span className="ta-hold__recovery">
          恢复时间未知
          {hold.not_before ? `（${beijingTime(hold.not_before)} 后才可复核，不代表已恢复）` : ""}
        </span>
      </div>
    </div>
  );
}

/* ---- 权益班面板（task id offers） ----
 * 与内置备份同一套归属模式：归属/待生效移交只读展示，移交由 CTO/原权益岗办理，
 * 普通 UI 不暴露切权动作。开关与定时走现有 set_enabled/set_schedule（weekday:null，
 * 均带 expected_version）；归属原作业且无移交时不启新班，配置只读。 */
function OffersPanel({offers}: {offers: NonNullable<OpsTask["offers"]>}) {
  const owner = offers.owner || "";
  const pending = offers.pending_ownership || null;
  const offersOwnerLabel: Record<string, string> = {
    workbench: "工作台权益班",
    legacy: "原权益作业（外部）",
  };
  return (
    <div className="ta-backup" aria-label="权益班状态">
      <div className="ta-backup__head">
        <span className="ta-field__label">权益班</span>
        <span className={`ta-badge ${owner === "workbench" ? "ta-tone--success" : "ta-tone--missing"}`}>
          {offersOwnerLabel[owner] || (owner ? `归属 ${owner}` : "归属未登记")}
        </span>
        {pending && (
          <span className="ta-badge ta-tone--queued">
            移交{pending.owner === "workbench" ? "至工作台" : "至原作业"} · {pending.effective_day || "生效日未登记"}生效
          </span>
        )}
      </div>
      {pending && (
        <p className="dim ta-backup__pending">
          归属移交由 CTO 与原权益岗确认后办理{pending.actor ? `（${pending.actor} 登记${pending.reason ? `：${pending.reason}` : ""}）` : ""}，本页不代切。
        </p>
      )}
      <div className="ta-backup__grid">
        <div>
          <span className="ta-field__label">采集入口</span>
          <p>自动来源 {offers.automated_source_count ?? "未登记"} 个 · 采后均需人工复核</p>
          {offers.manual && (
            <p className="dim">
              人工来料：{offers.manual.owner || "原权益岗"}{offers.manual.summary ? ` · ${offers.manual.summary}` : ""}
              {offers.manual.automatic === false ? "（不自动采集）" : ""}
            </p>
          )}
        </div>
        {offers.online_holds && offers.online_holds.length > 0 && (
          <div>
            <span className="ta-field__label">来源停点</span>
            {offers.online_holds.map((hold, index) => (
              <p key={index}>
                {hold.origin || "未登记来源"}
                {hold.reason ? ` · ${hold.reason}` : ""}
                <span className="dim"> · 观察 {beijingTime(hold.observed_at)}</span>
                {hold.run_id && <span className="dim"> · {hold.run_id}</span>}
              </p>
            ))}
          </div>
        )}
      </div>
      {owner !== "workbench" && !pending && (
        <p className="dim ta-backup__pending">
          当前由原作业执行。最近成功与失败班次按下方外部回执与本台班次分列；原目录已有采集记录不算本台采集。
        </p>
      )}
      {offers.configurable === false && (
        <p className="dim">此实例不可配置权益班；正式工作台接入后此处可操作。</p>
      )}
    </div>
  );
}

/* ---- 工作台宿主服务状态 ---- */

const hostStateLabel: Record<string, string> = {
  serving: "服务中",
  starting: "启动中",
  restarting: "重启中",
  stopped: "已停止",
  crashed: "异常停止",
};

const hostEventLabel: Record<string, string> = {
  supervisor_started: "宿主启动",
  child_started: "服务启动",
  unexpected_exit: "异常退出",
  planned_stop: "计划停止",
  child_exited: "服务退出",
};

function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "时长未知";
  if (seconds < 90) return `${Math.round(seconds)} 秒`;
  if (seconds < 5400) return `${Math.round(seconds / 60)} 分钟`;
  return `${(seconds / 3600).toFixed(1)} 小时`;
}

function exitLabel(code?: number | null): string {
  if (code == null) return "退出码未记录";
  return `退出码 ${code}`;
}

function ServiceHostPanel({host, loading, error}: {host?: WorkbenchHost; loading: boolean; error: string}) {
  if (loading && !host) {
    return <section className="ta-host" aria-label="服务运行状态"><p className="dim">正在读取服务运行状态…</p></section>;
  }
  if (!host) {
    return (
      <section className="ta-host" aria-label="服务运行状态">
        <p className="dim">服务宿主信息暂不可读{error ? `：${error}` : "（接口无记录）"}，停机时间与原因未知。</p>
      </section>
    );
  }
  const events = (host.recent_events || []).slice().reverse();
  // 用真实事件对出停机区间：异常退出 → 下一次服务启动。
  // 区间外、未记录到的原因一律标未知，不作推断。
  const outages: {from: string; to?: string; seconds?: number; exitCode?: number | null}[] = [];
  const chronological = (host.recent_events || []).slice();
  for (let i = 0; i < chronological.length; i += 1) {
    const ev = chronological[i];
    if (ev.event !== "unexpected_exit" || !ev.at) continue;
    const nextStart = chronological.slice(i + 1).find(item => item.event === "child_started" && item.at);
    if (nextStart?.at) {
      const seconds = (Date.parse(nextStart.at) - Date.parse(ev.at)) / 1000;
      outages.push({from: ev.at, to: nextStart.at, seconds, exitCode: ev.exit_code});
    } else {
      outages.push({from: ev.at, exitCode: ev.exit_code});
    }
  }
  const state = host.state || "";
  return (
    <section className="ta-host" aria-label="服务运行状态">
      <div className="ta-host__head">
        <span className={`ta-host__state ta-host__state--${state === "serving" ? "serving" : "other"}`}>
          {hostStateLabel[state] || (state ? `状态 ${state}` : "状态未知")}
        </span>
        {host.managed !== true && <span className="dim">服务未由宿主托管，以下信息可能不完整</span>}
      </div>
      <dl className="ta-host__grid">
        <div>
          <dt>服务进程</dt>
          <dd>{host.service_pid ? `PID ${host.service_pid}` : "未知"}</dd>
        </div>
        <div>
          <dt>本次启动</dt>
          <dd>{host.started_at ? beijingTime(host.started_at) : "未记录"}</dd>
        </div>
      </dl>
      {outages.length > 0 && (
        <div className="ta-host__outages">
          <span className="ta-field__label">记录的停机</span>
          {outages.map((outage, index) => (
            <p key={index}>
              {beijingTime(outage.from)}
              {outage.to
                ? ` 至 ${beijingTime(outage.to)}，约 ${formatDuration(outage.seconds ?? NaN)}`
                : "，恢复时间未记录"}
              {` · ${exitLabel(outage.exitCode)}`}
            </p>
          ))}
          <p className="dim">停机原因以事件记录为准；未记录的时段和原因保持未知。离线期间跨过的班次由宿主在启动时对账补记，逐项见各任务的最近班次。</p>
        </div>
      )}
      {events.length > 0 ? (
        <details className="ta-host__events">
          <summary>宿主事件记录（{events.length}）</summary>
          <ul>
            {events.map((ev, index) => (
              <li key={index}>
                <b>{hostEventLabel[ev.event || ""] || ev.event || "未知事件"}</b>
                <span className="dim">{beijingTime(ev.at)}</span>
                {ev.pid != null && <span>PID {ev.pid}</span>}
                {ev.exit_code != null && <span>退出码 {ev.exit_code}</span>}
                {ev.retry_in_seconds != null && <span className="dim">{ev.retry_in_seconds} 秒后重试</span>}
              </li>
            ))}
          </ul>
        </details>
      ) : (
        <p className="dim">宿主没有留下事件记录，停机时间与原因未知。</p>
      )}
    </section>
  );
}

/* ---- W1 官网晨采控制台 ---- */

const w1OwnerLabel: Record<string, string> = {
  workbench: "工作台",
  legacy: "原采集",
};

const w1StateMeta: Record<string, {label: string; tone: string}> = {
  scheduled: {label: "已安排", tone: "queued"},
  accepted: {label: "已接收", tone: "success"},
  disabled: {label: "本班关闭", tone: "disabled"},
  missed_opening: {label: "错过开班窗口", tone: "failed"},
  not_authorized: {label: "未获授权", tone: "missing"},
  authority_changed: {label: "授权已变化", tone: "partial"},
  authority_error: {label: "授权核对失败", tone: "failed"},
};

function W1DayChip({label, status}: {label: string; status?: W1DayStatus | null}) {
  if (!status || !status.state) {
    return (
      <div className="ta-w1day">
        <span className="ta-field__label">{label}</span>
        <span className="ta-badge ta-tone--missing">无记录</span>
        <span className="dim">该业务日没有可核的班次信息。</span>
      </div>
    );
  }
  const meta = w1StateMeta[status.state] || {label: status.state, tone: "missing"};
  return (
    <div className="ta-w1day">
      <span className="ta-field__label">{label}{status.day ? ` ${status.day.slice(5)}` : ""}</span>
      <span className={`ta-badge ta-tone--${meta.tone}`}>{meta.label}</span>
      <div className="ta-w1day__detail">
        {status.planned_at && <span className="dim">班次 {beijingTime(status.planned_at)}</span>}
        {status.state === "scheduled" && (
          <>
            {status.owner && <span>签署人 {status.owner}</span>}
            {status.signed_at && <span className="dim">签署 {beijingTime(status.signed_at)}</span>}
          </>
        )}
        {status.state === "accepted" && (
          <>
            <span>已领取 {status.claimed_groups ?? "—"} 组 · 留置 {status.parked_groups ?? "—"} 组</span>
            {status.accepted_at && <span className="dim">接收 {beijingTime(status.accepted_at)}</span>}
          </>
        )}
        {status.state === "disabled" && status.control?.actor && (
          <span className="dim">由 {status.control.actor} 关闭</span>
        )}
        {status.state === "missed_opening" && <span className="dim">未在开班窗口接收，不补跑</span>}
        {status.state === "authority_error" && status.reason && <span className="dim">{status.reason}</span>}
        {status.state === "authority_changed" && <span className="dim">授权文件与开班记录不一致，按记录待核</span>}
        {status.receipt && (
          <a href={status.receipt} target="_blank" rel="noreferrer">班次回执 ↗</a>
        )}
      </div>
    </div>
  );
}

type W1ActionPayload = {
  action: "set_enabled" | "set_w1_ownership";
  enabled?: boolean;
  owner?: string;
  confirmed_handoff?: boolean;
  actor: string;
  reason: string;
  effective_day: string;
  expected_version: number;
};

type W1Operation = "pause" | "resume" | "return_legacy" | "take_workbench";

const w1OperationMeta: Record<W1Operation, {button: string; title: string; note: string}> = {
  pause: {
    button: "暂停采集",
    title: "暂停工作台 W1 班次",
    note: "执行权仍归工作台，原采集即使在工作台服务下线时也不会自动补跑。到岗时间到时不再领取班次，直到恢复。",
  },
  resume: {
    button: "恢复采集",
    title: "恢复工作台 W1 班次",
    note: "工作台继续按 07:30 到点领取 W1 班；执行权归属不变。此实例未运行 W1 执行器时服务端会拒绝。",
  },
  return_legacy: {
    button: "交回原采集",
    title: "把执行权交还原采集",
    note: "这是真正的归属变更：生效日起由原采集派发，工作台不再自动开班。须确认唯一执行者、旧边或新边没有未决请求要在本班接手。此前业务日留史，同一天绝不重派。",
  },
  take_workbench: {
    button: "工作台接手",
    title: "由工作台接手长期执行",
    note: "须先确认原采集已停止派发且无本班未决；生效日起工作台到点领取。确认前服务端会拒绝登记。",
  },
};

function w1PayloadFor(operation: W1Operation, actor: string, reason: string, day: string, version: number): W1ActionPayload {
  switch (operation) {
    case "pause":
      return {action: "set_enabled", enabled: false, actor, reason, effective_day: day, expected_version: version};
    case "resume":
      return {action: "set_enabled", enabled: true, actor, reason, effective_day: day, expected_version: version};
    case "return_legacy":
      return {action: "set_w1_ownership", owner: "legacy", confirmed_handoff: true, actor, reason, effective_day: day, expected_version: version};
    case "take_workbench":
      return {action: "set_w1_ownership", owner: "workbench", confirmed_handoff: true, actor, reason, effective_day: day, expected_version: version};
  }
}

function W1Panel({
  task,
  busy,
  onOperate,
}: {
  task: OpsTask;
  busy: boolean;
  onOperate: (task: OpsTask, operation: W1Operation, form: {actor: string; reason: string; effectiveDay: string}) => void;
}) {
  const control = task.w1_control;
  const decision = control?.current || null;
  const latest = control?.latest || null;
  const engineRunning = control?.engine_running === true;
  const owner = decision?.owner || "legacy";
  const ownerText = w1OwnerLabel[owner] || owner;
  const [operation, setOperation] = useState<W1Operation | null>(null);
  const [actor, setActor] = useState("");
  const [reason, setReason] = useState("");
  const [effectiveDay, setEffectiveDay] = useState("");
  const [confirmed, setConfirmed] = useState(false);

  const defaultDay = useMemo(() => {
    // 北京时间的明天；生效班次必须是尚未开始的 07:30 班，明天永远合法。
    return new Date(Date.now() + 24 * 3600 * 1000).toLocaleDateString("en-CA", {timeZone: "Asia/Shanghai"});
  }, []);

  useEffect(() => {
    if (!effectiveDay) setEffectiveDay(defaultDay);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [defaultDay]);

  useEffect(() => {
    setOperation(null);
    setConfirmed(false);
  }, [task.version]);

  const isTransfer = operation === "return_legacy" || operation === "take_workbench";
  const canSubmit = Boolean(operation) && actor.trim().length > 0 && reason.trim().length > 0 && /^\d{4}-\d{2}-\d{2}$/.test(effectiveDay)
    && (!isTransfer || confirmed);

  const availableOps: W1Operation[] = useMemo(() => {
    if (!decision || owner === "legacy") return ["take_workbench"];
    const ops: W1Operation[] = decision.enabled === false ? ["resume"] : ["pause"];
    ops.push("return_legacy");
    return ops;
  }, [decision, owner]);

  return (
    <div className="ta-w1" aria-label="W1 官网晨采控制台">
      <div className="ta-w1__head">
        <span className="ta-field__label">W1 长期归属</span>
        <strong>
          {decision ? ownerText : "未配置 · 默认原采集"}
          {decision && decision.enabled === false && owner === "workbench" && (
            <span className="ta-badge ta-tone--disabled">已暂停采集 · 执行权未交还</span>
          )}
          {decision && decision.enabled === true && owner === "workbench" && (
            <span className="ta-badge ta-tone--success">到点自动领取</span>
          )}
        </strong>
      </div>
      <div className="ta-w1__meta">
        {/* 今天与明天分列（CTO 实点反例）：current 是已生效的长期归属，latest 可能只是
         * 明天才生效的登记——两者并存时不能混成一句「尚无长期归属」。 */}
        <div className="ta-w1__split">
          <div className="ta-w1__splitrow">
            <span className="ta-w1__splitlabel">今天</span>
            {control?.today?.authority_kind === "single_day" ? (
              <span>
                单日移交凭证：{control.today.owner || "未登记"} · 仅此一班，不代表长期归属
              </span>
            ) : decision ? (
              <span>
                长期归属生效中：{ownerText}（生效日 {decision.effective_day || "未知"} · 决定人 {decision.actor || "未登记"}）
              </span>
            ) : (
              <span className="dim">长期归属尚未生效，W1 归原采集</span>
            )}
          </div>
          <div className="ta-w1__splitrow">
            <span className="ta-w1__splitlabel">明天</span>
            {latest ? (
              <span>
                已登记：{latest.effective_day || "生效日未知"} 起由{w1OwnerLabel[latest.owner || ""] || latest.owner}
                {latest.enabled === false ? "（班次关闭）" : "（班次开启）"}执行 · 版本 {latest.version ?? "—"} · 登记人 {latest.actor || "未登记"}
              </span>
            ) : control?.tomorrow?.authority_kind ? (
              <span className="dim">
                未登记长期安排；{control.tomorrow.authority_kind === "single_day" ? "仅有单日凭证" : "按原采集规则"}
              </span>
            ) : (
              <span className="dim">未登记长期安排</span>
            )}
          </div>
        </div>
        {decision?.reason && <span className="dim">依据：{decision.reason}</span>}
        <span className={engineRunning ? "dim" : "ta-w1__warning"}>
          {engineRunning ? "W1 执行器运行中" : "此实例未运行 W1 执行器；账面归属仍有效，恢复或接手会被服务端拒绝"}
        </span>
      </div>
      <div className="ta-w1__days">
        <W1DayChip label="今天" status={control?.today} />
        <W1DayChip label="明天" status={control?.tomorrow} />
      </div>

      {task.controllable ? (
        <div className="ta-w1__ops">
          {!operation && (
            <div className="ta-w1__opbuttons">
              {availableOps.map(op => (
                <button
                  key={op}
                  type="button"
                  className={`ta-mini ${op === "return_legacy" ? "ta-mini--danger" : ""}`}
                  disabled={busy}
                  onClick={() => {setOperation(op); setConfirmed(false);}}
                >
                  {w1OperationMeta[op].button}
                </button>
              ))}
            </div>
          )}
          {operation && (
            <form
              className="ta-w1__form"
              onSubmit={event => {
                event.preventDefault();
                if (!canSubmit) return;
                onOperate(task, operation, {actor: actor.trim(), reason: reason.trim(), effectiveDay});
              }}
            >
              <h4>{w1OperationMeta[operation].title}</h4>
              <p className="dim">{w1OperationMeta[operation].note}</p>
              <label>
                生效班次（业务日）
                <input
                  type="date"
                  required
                  min={defaultDay}
                  value={effectiveDay}
                  onChange={event => setEffectiveDay(event.target.value)}
                />
              </label>
              <label>
                责任人
                <input
                  type="text"
                  required
                  maxLength={80}
                  placeholder="实际责任人"
                  value={actor}
                  onChange={event => setActor(event.target.value)}
                />
              </label>
              <label>
                变更原因
                <input
                  type="text"
                  required
                  maxLength={500}
                  placeholder="交接依据或暂停原因"
                  value={reason}
                  onChange={event => setReason(event.target.value)}
                />
              </label>
              {isTransfer && (
                <label className="ta-w1__confirm">
                  <input
                    type="checkbox"
                    checked={confirmed}
                    onChange={event => setConfirmed(event.target.checked)}
                  />
                  已确认唯一执行者，且旧边或新边没有未决请求要在本班接手
                </label>
              )}
              <div className="ta-w1__formactions">
                <button type="submit" className="ta-mini" disabled={busy || !canSubmit}>提交登记</button>
                <button type="button" className="ta-mini" disabled={busy} onClick={() => {setOperation(null); setConfirmed(false);}}>取消</button>
                <span className="dim">版本 {String(task.version ?? 0)} · 保存后按接口回读确认</span>
              </div>
            </form>
          )}
        </div>
      ) : (
        <p className="dim ta-w1__readonly">此实例只读，W1 归属与开关须在正式工作台登记。</p>
      )}
    </div>
  );
}

function EnabledControl({
  task,
  busy,
  onToggle,
}: {
  task: OpsTask;
  busy: boolean;
  onToggle: (task: OpsTask, enabled: boolean) => void;
}) {
  if (task.integration === "not_integrated") {
    return <span className="ta-switch-note">未接入，不可开关</span>;
  }
  if (!task.controllable) {
    return <span className="ta-switch-note">只读，不可开关</span>;
  }
  const enabled = task.enabled === true;
  return (
    <button
      type="button"
      className={`ta-switch ${enabled ? "is-on" : ""}`}
      role="switch"
      aria-checked={enabled}
      disabled={busy}
      onClick={() => onToggle(task, !enabled)}
    >
      <span className="ta-switch__track"><span className="ta-switch__thumb" /></span>
      <span>{enabled ? "开启" : "关闭"}</span>
    </button>
  );
}

function scheduleText(task: OpsTask) {
  const schedule = task.schedule || {};
  if (schedule.text) return schedule.text;
  if (schedule.at) {
    return `${weekdayLabel(schedule.weekday)} ${schedule.at}`;
  }
  if (schedule.kind === "manual") return "手动办理，无定时";
  return "未登记";
}

export function ScheduleControl({
  task,
  busy,
  onSave,
  preconfigurable,
}: {
  task: OpsTask;
  busy: boolean;
  onSave: (task: OpsTask, value: {at: string; weekday: number | null}) => void;
  /* 备份等支持「无归属也可预配」的任务：定时编辑只看 schedule.editable，
   * 不被 controllable（能否启班）卡住。其它不可控班不受影响（缺省 false）。 */
  preconfigurable?: boolean;
}) {
  const initialAt = task.schedule?.at || "";
  const initialWeekday = task.schedule?.weekday == null ? "" : String(task.schedule.weekday);
  const [editing, setEditing] = useState(false);
  const [at, setAt] = useState(initialAt);
  const [weekday, setWeekday] = useState(initialWeekday);
  useEffect(() => {
    setAt(initialAt);
    setWeekday(initialWeekday);
  }, [initialAt, initialWeekday, task.version]);
  if (task.external_result?.windows_schedule) {
    return <strong>{nextRunLabel(task)}</strong>;
  }
  if (task.integration === "not_integrated") {
    return <strong>{scheduleText(task)}</strong>;
  }
  if ((!task.controllable && !preconfigurable) || task.schedule?.editable === false) {
    return <strong>{scheduleText(task)}</strong>;
  }
  if (!editing) {
    return (
      <div className="ta-schedule-view">
        <strong>{scheduleText(task)}</strong>
        <button type="button" className="ta-mini" disabled={busy} onClick={() => setEditing(true)}>改定时</button>
      </div>
    );
  }
  return (
    <form className="ta-schedule-edit" onSubmit={event => {
      event.preventDefault();
      if (!at) return;
      onSave(task, {at, weekday: weekday ? Number(weekday) : null});
    }}>
      <input aria-label="执行时刻" required type="time" value={at} onChange={event => setAt(event.target.value)} />
      <select aria-label="星期" value={weekday} onChange={event => setWeekday(event.target.value)}>
        <option value="">每日</option>
        <option value="1">周一</option>
        <option value="2">周二</option>
        <option value="3">周三</option>
        <option value="4">周四</option>
        <option value="5">周五</option>
        <option value="6">周六</option>
        <option value="7">周日</option>
      </select>
      <button type="submit" disabled={busy || !at}>保存</button>
      <button type="button" disabled={busy} onClick={() => {setEditing(false); setAt(initialAt); setWeekday(initialWeekday);}}>取消</button>
    </form>
  );
}

function RunRow({
  run,
  selected,
  onOpen,
}: {
  run: TaskRun;
  selected: boolean;
  onOpen: (run: TaskRun) => void;
}) {
  return (
    <button
      type="button"
      className={`ta-run ${selected ? "is-selected" : ""}`}
      onClick={() => onOpen(run)}
    >
      <span className="ta-run__id">{run.run_id}</span>
      <span className="ta-run__time">{shortTime(run.started_at || run.finished_at)}</span>
      <RunBadge status={run.status} />
      <span className="ta-run__summary">{run.summary || "无摘要"}</span>
    </button>
  );
}

export function DiagnosticView({detail, loading, error}: {detail?: RunDetail; loading: boolean; error: string}) {
  if (loading) return <div className="ta-diagnostic"><p className="dim">正在读取诊断详情…</p></div>;
  if (error) return <div className="ta-diagnostic"><p role="alert">{error}</p></div>;
  if (!detail) {
    return (
      <div className="ta-diagnostic ta-diagnostic--empty">
        <h3>班次诊断</h3>
        <p className="dim">点击左侧最近班次，查看系统自动记录的诊断详情。</p>
      </div>
    );
  }
  const status = detail.status || "not_run";
  const gaps = Array.isArray(detail.gaps) ? detail.gaps.filter(Boolean) : [];
  const links = Array.isArray(detail.evidence_links) ? detail.evidence_links : [];
  const scanResult = detail.result;
  const sources = Array.isArray(scanResult?.sources) ? scanResult.sources : [];
  const sourceStatusLabel: Record<string, string> = {
    scanned: "已扫描",
    error: "读取失败",
    skipped: "未扫描",
    pending: "待扫描",
  };
  return (
    <div className="ta-diagnostic">
      <div className="ta-diagnostic__head">
        <div>
          <h3>{detail.task_name || detail.task_id || "班次诊断"}</h3>
          <p className="dim">{detail.run_id} · {detail.date || "未知日期"}</p>
        </div>
        <RunBadge status={status} />
      </div>
      <dl className="ta-detail-grid">
        <div><dt>开始</dt><dd>{beijingTime(detail.started_at)}</dd></div>
        <div><dt>结束</dt><dd>{beijingTime(detail.finished_at)}</dd></div>
        <div><dt>责任岗</dt><dd>{detail.owner || "未登记"}</dd></div>
        <div><dt>入口</dt><dd>{detail.entry || "未登记"}</dd></div>
      </dl>
      {detail.summary && <p className="ta-diagnostic__summary">{detail.summary}</p>}
      {detail.reason && <p><b>原因：</b>{detail.reason}</p>}
      {detail.error && <p role="alert"><b>错误：</b>{detail.error}</p>}
      {status === "empty" && !detail.reason && <p className="dim">本次班次实际执行，但没有合格事项或新增结果。</p>}
      {status === "disabled" && !detail.reason && <p className="dim">该任务在对应业务入口已关闭，系统没有执行本班。</p>}
      {status === "not_integrated" && <p className="dim">该任务还未接入可诊断的运行记录；页面不会伪造开关或班次。</p>}
      {(sources.length > 0 || scanResult?.scanned_sources != null) && (
        <div className="ta-sources">
          <h4>采集入口明细</h4>
          <p className="dim">
            扫描 {scanResult?.scanned_sources ?? sources.length} 个入口
            {scanResult?.manual_review === "required" && " · 采后需人工复核"}
            {scanResult?.legacy_scan_exists === true && " · 今日原目录已有采集记录（只代表原作业存在记录，不算本台采集）"}
          </p>
          {sources.length > 0 && (
            <table className="ta-source-table">
              <thead>
                <tr><th>入口</th><th>状态</th><th>HTTP</th><th>已请求</th><th>目录写回</th></tr>
              </thead>
              <tbody>
                {sources.map((source, index) => (
                  <tr key={source.id || index}>
                    <td>
                      {source.url
                        ? <a href={source.url} target="_blank" rel="noreferrer">{source.id || source.url}</a>
                        : (source.id || "未登记入口")}
                    </td>
                    <td>{sourceStatusLabel[source.status || ""] || source.status || "未知"}</td>
                    <td>{typeof source.http_status === "number" ? source.http_status : "—"}</td>
                    <td>{source.request_sent === true ? "是" : source.request_sent === false ? "否" : "—"}</td>
                    <td>
                      {source.counts && Object.keys(source.counts).length > 0
                        ? Object.entries(source.counts).map(([key, value]) => `${key} ${value}`).join(" · ")
                        : <span className="dim">无实际目录写回</span>}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      )}
      {gaps.length > 0 && (
        <div>
          <h4>缺口</h4>
          <ul className="ta-gap-list">
            {gaps.map((gap, index) => <li key={index}>{gap}</li>)}
          </ul>
        </div>
      )}
      {links.length > 0 && (
        <div>
          <h4>证据</h4>
          <ul className="ta-link-list">
            {links.map((link, index) => (
              <li key={index}>
                {link.href
                  ? <a href={link.href} target="_blank" rel="noreferrer">{link.label || "证据"} ↗</a>
                  : link.evidence
                    ? <span>{link.label || "证据"} · {link.evidence}</span>
                    : <span>{link.label || "证据"}</span>}
              </li>
            ))}
          </ul>
        </div>
      )}
      {detail.diagnostics !== undefined && detail.diagnostics !== null && (
        <details className="ta-raw">
          <summary>查看结构化诊断</summary>
          <pre>{JSON.stringify(detail.diagnostics, null, 2)}</pre>
        </details>
      )}
    </div>
  );
}

function matchesFilter(run: TaskRun, filter: RunFilter) {
  if (filter.date && run.date !== filter.date) return false;
  if (filter.status && run.status !== filter.status) return false;
  return true;
}

/* ---- 首屏「要管的班」聚焦分析 ----
 * 只从接口真实字段计算：上次结果、下次时刻 vs generated_at、在线暂停、原作业回执缺失。
 * 不推断接口没有给出的运行原因。 */
type AttentionKind = "failed" | "missed" | "hold" | "receipt";

type Attention = {
  task: OpsTask;
  kind: AttentionKind;
  text: string;
  action: string;
};

/* 运行中班次的简报：如实显示「本班运行中，自 HH:MM 开始」，
 * W1 等领取型班次附已领取/留置组数——领取≠已读，读数不在此显示。 */
function runningSummary(run: TaskRun | null | undefined): string | null {
  if (!run || run.status !== "running") return null;
  const since = shortTime(run.started_at);
  const receipt = (run.result as {receipt?: {claimed_groups?: number; parked_groups?: number}} | undefined)?.receipt;
  const counts = receipt && (typeof receipt.claimed_groups === "number" || typeof receipt.parked_groups === "number")
    ? ` · 已领取 ${receipt.claimed_groups ?? "—"} / 留置 ${receipt.parked_groups ?? "—"}`
    : "";
  return `本班运行中，自 ${since} 开始${counts}`;
}

function attentionFor(task: OpsTask, nowMs: number): Attention | null {
  const last = task.last_actual_run || task.last_run;
  if (last && (last.status === "failed" || last.status === "partial")) {
    const when = beijingTime(last.finished_at || last.started_at, "时刻未记录");
    const summary = last.summary ? `：${last.summary}` : "";
    return {
      task,
      kind: "failed",
      text: `上次${statusLabel[last.status] || last.status}${summary} · ${when}`,
      action: "点开最近班次查看诊断，按证据决定是否需要人工办理",
    };
  }
  // 外部作业有明确失败原件时必须上首屏（backup 11/30 capture_workspace 失败是实测反例）：
  // last_actual_run=null 不代表没事——外部结果与本台运行分列，失败原件按日期显示，
  // 提供回执链接与责任岗；但不加补跑按钮，已移交次日不代表当日补成功。
  if (task.external_result?.status === "failed") {
    const artifact = task.external_result.artifact_date || "";
    const summary = task.external_result.summary ? `：${task.external_result.summary}` : "";
    return {
      task,
      kind: "failed",
      text: `原作业失败${summary}${artifact ? ` · 原件 ${artifact}` : ""}`,
      action: `${task.owner || "责任岗未登记"}处理 · 展开查看回执链接与失败详情`,
    };
  }
  if (task.online_hold) {
    return {
      task,
      kind: "hold",
      text: `在线动作暂停${task.online_hold.reason ? `：${task.online_hold.reason}` : ""} · 恢复时间未知`,
      action: "平台停点未确认解除，等待恢复确认，不要在停点期间派发在线动作",
    };
  }
  if (task.enabled !== false && task.integration === "connected") {
    const nextAt = task.schedule?.next_at ? Date.parse(task.schedule.next_at) : NaN;
    if (Number.isFinite(nextAt) && nextAt < nowMs && !task.last_run) {
      return {
        task,
        kind: "missed",
        text: `应到 ${beijingTime(task.schedule?.next_at)} 还没有系统班次记录`,
        action: "点开该班确认是否漏跑，再按业务入口补办理",
      };
    }
  }
  // 外部巡检/原作业的「回执缺失」属于基线状态：接口拿到回执前照实列在卡片里，
  // 但不作为「要管的班」推上首屏，否则会淹没真正需要人办的失败与漏跑。
  return null;
}

function attentionRank(kind: AttentionKind) {
  return {failed: 0, missed: 1, hold: 2, receipt: 3}[kind];
}

/* ---- 短帖本机发布额度（SHORT-POST-BUDGET.md 契约） ----
 * 接口可能尚未接入：GET 失败时不渲染任何假面板。
 * 排队/待办/准备中的单不扣额度；used = confirmed + unresolved，只有 confirmed 是已核实发布。 */
type ShortPostBudgetData = {
  defaults?: Record<string, unknown>;
  latest?: {parameters?: {rolling_24h_limit?: number; rolling_1h_limit?: number; min_interval_seconds?: number}; version?: number; saved_at?: string; actor?: string; reason?: string};
  history?: unknown[];
  limits?: {rolling_24h_limit?: number; rolling_1h_limit?: number; min_interval_seconds?: number};
  budget?: {
    queued?: number;
    due?: number;
    preparing?: number;
    unresolved?: number | unknown[];
    next_allowed_at?: string | null;
    next_allowed_is_estimate?: boolean;
    last_applied?: {version?: number};
    windows?: {
      rolling_24h?: {limit?: number; used?: number; confirmed?: number; unresolved?: number};
      rolling_1h?: {limit?: number; used?: number; confirmed?: number; unresolved?: number};
    };
  };
};

function ShortPostBudgetPanel({preview}: {preview?: boolean}) {
  const [data, setData] = useState<ShortPostBudgetData | undefined>();
  const [missing, setMissing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [form, setForm] = useState({rolling_24h_limit: "", rolling_1h_limit: "", min_interval_seconds: "", actor: "", reason: ""});

  useEffect(() => {
    if (preview) return;
    let alive = true;
    fetch("/api/task-admin/x_short_local_dispatch/parameters", {cache: "no-store"})
      .then(async response => {
        if (!alive) return;
        if (!response.ok) {
          setMissing(true);
          return;
        }
        try {
          const value = await response.json();
          setData(value || {});
        } catch {
          setMissing(true);
        }
      })
      .catch(() => alive && setMissing(true));
    return () => { alive = false; };
  }, [preview]);

  if (preview || missing || !data) return null;

  const latest = data.latest?.parameters;
  const limits = {
    rolling_24h_limit: latest?.rolling_24h_limit ?? data.limits?.rolling_24h_limit,
    rolling_1h_limit: latest?.rolling_1h_limit ?? data.limits?.rolling_1h_limit,
    min_interval_seconds: latest?.min_interval_seconds ?? data.limits?.min_interval_seconds,
  };
  const budget = data.budget || {};
  const version = Number(data.latest?.version ?? 0);
  const unresolvedCount = Array.isArray(budget.unresolved) ? budget.unresolved.length : (typeof budget.unresolved === "number" ? budget.unresolved : 0);

  function openEdit() {
    setForm(current => ({
      ...current,
      rolling_24h_limit: String(limits.rolling_24h_limit ?? ""),
      rolling_1h_limit: String(limits.rolling_1h_limit ?? ""),
      min_interval_seconds: String(limits.min_interval_seconds ?? ""),
    }));
  }

  async function save(action: "save" | "restore_defaults") {
    setBusy(true);
    setMessage("");
    try {
      const body: Record<string, unknown> = {action, expected_version: version, actor: form.actor || "工作台办理人", reason: form.reason || (action === "save" ? "调整短帖本机发布额度" : "恢复短帖额度默认")};
      if (action === "save") {
        const h24 = Number(form.rolling_24h_limit);
        const h1 = Number(form.rolling_1h_limit);
        const gap = Number(form.min_interval_seconds);
        if (!Number.isFinite(h24) || !Number.isFinite(h1) || !Number.isFinite(gap) || h24 <= 0 || h1 <= 0 || gap <= 0) {
          setMessage("三个参数都要填正数。");
          setBusy(false);
          return;
        }
        if (h1 > h24) {
          setMessage("小时上限不能超过 24 小时上限。");
          setBusy(false);
          return;
        }
        body.parameters = {rolling_24h_limit: h24, rolling_1h_limit: h1, min_interval_seconds: gap};
      }
      const response = await fetch("/api/task-admin/x_short_local_dispatch/parameters", {
        method: "PUT",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify(body),
      });
      if (!response.ok) {
        let detail = `接口返回 ${response.status}`;
        try { detail = (await response.json())?.error || detail; } catch { /* 无正文 */ }
        setMessage(detail);
        setBusy(false);
        return;
      }
      const value = await response.json().catch(() => null);
      if (value) setData(value);
      setMessage(action === "save" ? "已保存并回读确认；新版本从下一次提交意图生效。" : "已恢复默认并回读确认。");
    } catch (err) {
      setMessage((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="ta-budget">
      <div className="ta-budget__head">
        <span className="ta-field__label">本机发布额度</span>
        <span className="dim">排队、到点、准备中的单不扣额度；占用 = 已核实 + 结果未明，两者分开</span>
      </div>
      <div className="ta-budget__grid">
        <div className="ta-budget__item">
          <span className="dim">滚动 24 小时</span>
          <strong>
            {budget.windows?.rolling_24h?.used ?? "—"} / {limits.rolling_24h_limit ?? "—"}
          </strong>
          <small className="dim">
            已核实 {budget.windows?.rolling_24h?.confirmed ?? "—"} · 未明占用 {budget.windows?.rolling_24h?.unresolved ?? "—"}
          </small>
        </div>
        <div className="ta-budget__item">
          <span className="dim">滚动 1 小时</span>
          <strong>
            {budget.windows?.rolling_1h?.used ?? "—"} / {limits.rolling_1h_limit ?? "—"}
          </strong>
          <small className="dim">
            已核实 {budget.windows?.rolling_1h?.confirmed ?? "—"} · 未明占用 {budget.windows?.rolling_1h?.unresolved ?? "—"}
          </small>
        </div>
        <div className="ta-budget__item">
          <span className="dim">最小间隔</span>
          <strong>{limits.min_interval_seconds != null ? `${limits.min_interval_seconds} 秒` : "—"}</strong>
          <small className="dim">队列 {budget.queued ?? 0} · 到点 {budget.due ?? 0} · 准备 {budget.preparing ?? 0}</small>
        </div>
        <div className="ta-budget__item">
          <span className="dim">最早可办</span>
          <strong>{budget.next_allowed_at ? beijingTime(budget.next_allowed_at) : "暂无限制"}</strong>
          <small className="dim">
            {budget.next_allowed_is_estimate ? "以现在领取估算" : "按领用时刻计算"}
            {unresolvedCount > 0 ? ` · 未明占用 ${unresolvedCount} 单只能对账，不能重投` : ""}
          </small>
        </div>
      </div>
      <details className="ta-budget__edit" onToggle={event => { if ((event.target as HTMLDetailsElement).open) openEdit(); }}>
        <summary>调整额度参数（版本 {version}）</summary>
        <div className="ta-budget__form">
          <label>24 小时上限<input inputMode="numeric" value={form.rolling_24h_limit} onChange={event => setForm({...form, rolling_24h_limit: event.target.value})} /></label>
          <label>1 小时上限<input inputMode="numeric" value={form.rolling_1h_limit} onChange={event => setForm({...form, rolling_1h_limit: event.target.value})} /></label>
          <label>最小间隔（秒）<input inputMode="numeric" value={form.min_interval_seconds} onChange={event => setForm({...form, min_interval_seconds: event.target.value})} /></label>
          <label>办理人<input value={form.actor} onChange={event => setForm({...form, actor: event.target.value})} placeholder="办理人" /></label>
          <label className="ta-budget__reason">原因<input value={form.reason} onChange={event => setForm({...form, reason: event.target.value})} placeholder="为什么调整" /></label>
        </div>
        <div className="ta-budget__actions">
          <button type="button" disabled={busy} onClick={() => void save("save")}>保存</button>
          <button type="button" disabled={busy} onClick={() => void save("restore_defaults")}>恢复默认</button>
        </div>
      </details>
      {message && <p role="status" className="ta-note">{message}</p>}
    </div>
  );
}

/* ---- 紧凑任务行（原型 .work-row 语言） ---- */
function CompactTaskRow({
  task,
  attention,
  active,
  onOpen,
}: {
  task: OpsTask;
  attention?: Attention | null;
  active: boolean;
  onOpen: () => void;
}) {
  const last = task.last_actual_run || task.last_run;
  const external = isExternalOnlyTask(task) ? task.external_result : null;
  // 上次结果徽章只表达运行状态：有真实班次用班次，外部任务用原作业回执状态；
  // 接入状态由 IntegrationBadge 独立表达，避免同一信息出现两个徽章。
  const lastStatus = last?.status || "not_run";
  return (
    <button type="button" className="ta-row" aria-pressed={active} onClick={onOpen}>
      <span className="ta-row__main">
        <span className="ta-row__title">
          <strong>{task.name}</strong>
          <span className="dim">{task.owner || "未登记责任岗"}</span>
        </span>
        <span className="ta-row__facts">
          <span>
            <i className="dim">下次</i>
            <b>{nextRunLabel(task)}</b>
          </span>
          <span>
            <i className="dim">上次</i>
            <b>
              {runningSummary(last) || (last
                ? `${statusLabel[last.status] || last.status} · ${shortTime(last.finished_at || last.started_at)}`
                : external
                  ? `${externalStatusLabel[external.status || ""] || "原作业有回执"} · ${shortTime(external.artifact_at)}`
                  : "尚无记录")}
            </b>
          </span>
          {attention && (
            <span className={`ta-row__flag ta-row__flag--${attention.kind}`}>
              需介入
            </span>
          )}
        </span>
      </span>
      <span className="ta-row__badges">
        {external && !last ? <ExternalBadge external={external} /> : <RunBadge status={lastStatus} />}
        <IntegrationBadge integration={task.integration} />
        <span className="ta-row__chev" aria-hidden>{active ? "▾" : "›"}</span>
      </span>
    </button>
  );
}

function TaskCard({
  task,
  selectedRun,
  filter,
  onFilter,
  onOpenRun,
  onToggle,
  onSaveSchedule,
  onBackupDone,
  onW1Operate,
  onLoadHistory,
  history,
  historyLoading,
  actionBusy,
  selectedDay,
  showRuns=true,
}: {
  task: OpsTask;
  selectedRun?: string;
  filter: RunFilter;
  onFilter: (taskId: string, filter: RunFilter) => void;
  onOpenRun: (task: OpsTask, run: TaskRun) => void;
  onToggle: (task: OpsTask, enabled: boolean) => void;
  onSaveSchedule: (task: OpsTask, value: {at: string; weekday: number | null}) => void;
  onBackupDone: (task: OpsTask, message: string) => void;
  onW1Operate: (task: OpsTask, operation: W1Operation, form: {actor: string; reason: string; effectiveDay: string}) => void;
  onLoadHistory: (task: OpsTask) => void;
  history?: ConfigHistory[];
  historyLoading?: boolean;
  actionBusy: boolean;
  selectedDay?: string | null;
  showRuns?: boolean;
}) {
  const allRuns = useMemo(() => {
    const rows = task.recent_runs?.length ? task.recent_runs : task.last_run ? [task.last_run] : [];
    return rows.filter(Boolean);
  }, [task.recent_runs, task.last_run]);
  const runs = allRuns.filter(run => matchesFilter(run, filter));
  const last = task.last_actual_run || task.last_run || allRuns[0];
  const migratedEntry=migratedTaskEntry(task,selectedDay);
  const entryUrl = migratedEntry?.href||effectiveEntryUrl(task);
  const entryLabel=migratedEntry?.label||task.entry;
  const businessLinks = relationshipEvidenceLinks(last);
  return (
    <section className="ta-card" aria-label={task.name}>
      <div className="ta-card__head">
        <div className="ta-card__title">
          <h2>{task.name}</h2>
          <p className="dim">
            {entryUrl
              ? <a className="ta-entry-link" href={entryUrl}>{entryLabel || "打开入口"}</a>
              : (entryLabel || "未登记入口")}
            {task.category ? ` · ${task.category}` : ""}
          </p>
          {task.reason && <p className="dim">{task.reason}</p>}
        </div>
        <div className="ta-card__badges">
          <IntegrationBadge integration={task.integration} />
          <ExternalBadge external={task.external_result} />
          {(() => {
            if (last?.status) return <RunBadge status={last.status} />;
            if (task.integration === "not_integrated") return <RunBadge status="not_integrated" />;
            if (isExternalOnlyTask(task) && !last) {
              return task.external_result
                ? null
                : <span className="ta-badge ta-tone--unknown">未取得原作业回执</span>;
            }
            return <RunBadge status="not_run" />;
          })()}
        </div>
      </div>

      {entryUrl && (
        <div className="ta-entrybar">
          <a className="ta-entrybar__link" href={entryUrl}>前往业务入口：{entryLabel || "打开"}</a>
          <span className="dim">{entryUrl}</span>
        </div>
      )}

      {businessLinks.length > 0 && (
        <div className="ta-entrybar">
          {businessLinks.map((link, index) => (
            <a key={`${link.href}-${index}`} className="ta-entrybar__link" href={link.href}>
              {link.label} · {link.date}
            </a>
          ))}
        </div>
      )}

      {task.online_hold && <OnlineHoldBlock hold={task.online_hold} />}

      {task.w1_control && <W1Panel task={task} busy={actionBusy} onOperate={onW1Operate} />}

      {task.backup && (
        <BackupPanel
          taskId={task.id}
          backup={task.backup}
          version={task.version}
          busy={actionBusy}
          onDone={message => onBackupDone(task, message)}
        />
      )}

      {task.offers && <OffersPanel offers={task.offers} />}

      <div className="ta-task-grid">
        {!task.w1_control && !task.backup && !task.offers && (
          <div className="ta-field ta-field--switch">
            <span className="ta-field__label">开关</span>
            <EnabledControl task={task} busy={actionBusy} onToggle={onToggle} />
          </div>
        )}
        {!task.w1_control && !task.backup && !task.offers && (
          <div className="ta-field">
            <span className="ta-field__label">定时</span>
            <ScheduleControl task={task} busy={actionBusy} onSave={onSaveSchedule} />
          </div>
        )}
        {task.backup && (
          <>
            <div className="ta-field ta-field--switch">
              <span className="ta-field__label">开关</span>
              {(() => {
                const backup = task.backup;
                const ownsNow = backup.owner === "workbench";
                const handedToWorkbench = backup.pending_ownership?.owner === "workbench";
                if (ownsNow) {
                  return <EnabledControl task={task} busy={actionBusy} onToggle={onToggle} />;
                }
                if (handedToWorkbench) {
                  // 服务端 backup_task.rs can_enable：今日归属 legacy、已登记移交生效日、
                  // controllable=true 时，必须能从今天启用移交生效日后的工作台班——
                  // 否则 12/1 首班无处开启。生效范围仅限移交生效日及之后，不影响今日原班。
                  if (task.controllable && task.integration !== "not_integrated") {
                    return (
                      <div className="ta-switch-pending">
                        <EnabledControl task={task} busy={actionBusy} onToggle={onToggle} />
                        <small className="dim">
                          仅对 {backup.pending_ownership?.effective_day || "移交生效日"} 起的工作台班生效，今日原班不受影响
                        </small>
                      </div>
                    );
                  }
                  return <span className="ta-switch-note">移交已登记，服务端尚未放开开关</span>;
                }
                return <span className="ta-switch-note">归属原作业，本页不启新班</span>;
              })()}
            </div>
            <div className="ta-field">
              <span className="ta-field__label">定时</span>
              <ScheduleControl task={task} busy={actionBusy} onSave={onSaveSchedule} preconfigurable />
            </div>
          </>
        )}
        {task.offers && (
          <>
            <div className="ta-field ta-field--switch">
              <span className="ta-field__label">开关</span>
              {(() => {
                const offers = task.offers;
                if (!offers) return null;
                const ownsNow = offers.owner === "workbench";
                const handedToWorkbench = offers.pending_ownership?.owner === "workbench";
                if (ownsNow) {
                  return <EnabledControl task={task} busy={actionBusy} onToggle={onToggle} />;
                }
                if (handedToWorkbench) {
                  if (task.controllable && task.integration !== "not_integrated") {
                    return (
                      <div className="ta-switch-pending">
                        <EnabledControl task={task} busy={actionBusy} onToggle={onToggle} />
                        <small className="dim">
                          仅对 {offers.pending_ownership?.effective_day || "移交生效日"} 起的工作台班生效，今日原班不受影响
                        </small>
                      </div>
                    );
                  }
                  return <span className="ta-switch-note">移交已登记，服务端尚未放开开关</span>;
                }
                return <span className="ta-switch-note">归属原作业，本页不启新班</span>;
              })()}
            </div>
            <div className="ta-field">
              <span className="ta-field__label">定时</span>
              <ScheduleControl task={task} busy={actionBusy} onSave={onSaveSchedule} preconfigurable />
            </div>
          </>
        )}
        {task.w1_control && (
          <div className="ta-field">
            <span className="ta-field__label">定时</span>
            <strong>每日 07:30（W1 固定班次，不可改点）</strong>
          </div>
        )}
        <div className="ta-field">
          <span className="ta-field__label">责任岗</span>
          <strong>{task.owner || "未登记"}</strong>
        </div>
        <div className="ta-field">
          <span className="ta-field__label">下次</span>
          <strong>{nextRunLabel(task)}</strong>
        </div>
        <div className="ta-field ta-field--wide">
          <span className="ta-field__label">上次实际结果</span>
          {isExternalOnlyTask(task) ? (
            <div className="ta-result-split">
              <div className="ta-result-row">
                <span className="ta-result-row__label">本台运行</span>
                <strong>{last ? `${statusLabel[last.status] || last.status} · ${beijingTime(last.finished_at || last.started_at)}` : "本台未执行"}</strong>
                {last?.summary && <span className="dim">{last.summary}</span>}
              </div>
              <div className="ta-result-row">
                <span className="ta-result-row__label">原作业结果</span>
                {task.external_result ? (
                  <>
                    <strong>
                      {(externalStatusLabel[task.external_result.status || ""] || "原作业有回执")}
                      {task.external_result.artifact_at ? ` · ${beijingTime(task.external_result.artifact_at)}` : ""}
                    </strong>
                    {task.external_result.summary && <span className="dim">{task.external_result.summary}</span>}
                    {task.external_result.timestamp_note && <span className="dim ta-note">{task.external_result.timestamp_note}</span>}
                  </>
                ) : (
                  <strong className="ta-missing-text">未取得原作业回执</strong>
                )}
                {task.last_artifact?.href && (
                  <span className="ta-artifact">
                    <a href={task.last_artifact.href} target="_blank" rel="noreferrer">{task.last_artifact.label || "查看原作业结果"} ↗</a>
                    {task.last_artifact.date && <small>{task.last_artifact.date}</small>}
                    {task.last_artifact.execution_verified === false && <small>只读原件，未证明由本任务执行</small>}
                  </span>
                )}
              </div>
            </div>
          ) : (
            <>
              {runningSummary(last)
                ? <strong>{runningSummary(last)}</strong>
                : <>
                    <strong>{last ? `${statusLabel[last.status] || last.status} · ${beijingTime(last.finished_at || last.started_at)}` : "尚无记录"}</strong>
                    {last?.summary && <span className="dim">{last.summary}</span>}
                  </>}
              {!last && task.last_artifact?.href && (
                <span className="ta-artifact">
                  <a href={task.last_artifact.href} target="_blank" rel="noreferrer">{task.last_artifact.label || "打开最近原件"} ↗</a>
                  {task.last_artifact.date && <small>{task.last_artifact.date}</small>}
                  {task.last_artifact.execution_verified === false && <small>只读原件，未证明由本任务执行</small>}
                </span>
              )}
            </>
          )}
        </div>
      </div>

      <div className="ta-configline">
        {task.integration !== "not_integrated" && <span className="dim">配置版本 {task.version ?? "未返回"}</span>}
        {task.integration !== "not_integrated" && (
          <button type="button" className="ta-mini" disabled={historyLoading} onClick={() => onLoadHistory(task)}>
            {historyLoading ? "读取中…" : history ? "刷新配置历史" : "查看配置历史"}
          </button>
        )}
      </div>
      {Array.isArray(task.platforms) && task.platforms.length > 0 && (
        <div className="ta-platforms" aria-label={`${task.name}平台接入状态`}>
          {task.platforms.map((platform, index) => (
            <div className="ta-platform" key={platform.id || platform.name || index}>
              <div className="ta-platform__head">
                <b>{platform.name || platform.id || "未命名平台"}</b>
                <IntegrationBadge integration={platform.integration} />
              </div>
              {(platform.configured !== undefined || platform.scheduled_enabled !== undefined) && (
                <div className="ta-platform__facts">
                  {platform.configured !== undefined && (
                    <span className={platform.configured ? "ta-tone-text--ok" : "ta-tone-text--warn"}>
                      {platform.configured ? "专窗/账号已登记" : "专窗/账号未登记"}
                    </span>
                  )}
                  {platform.configured === true && (
                    <span className={platform.live_verified ? "ta-tone-text--ok" : "dim"}>
                      {platform.live_verified ? "后台读取已验证" : "后台读取未验证"}
                    </span>
                  )}
                  {platform.scheduled_enabled !== undefined && (
                    <span className="dim">{platform.scheduled_enabled ? "到点读取开关已开" : "到点读取未启用"}</span>
                  )}
                </div>
              )}
              {platform.browser_execution && <p className="dim">
                手动打开：{({chrome:"Chrome",edge:"Edge",firefox:"Firefox"} as Record<string,string>)[platform.browser_execution.desktop_open.engine] || "未指定"}
                {!platform.browser_execution.desktop_open.available && "（本机不可用）"}
                {" · 到点后台读取："}
                {platform.browser_execution.scheduled_reader.state === "managed_firefox" ? "受管 Firefox" :
                  platform.browser_execution.scheduled_reader.state === "chrome_extension" ? "日常 Chrome 扩展" :
                  platform.browser_execution.scheduled_reader.state === "reader_unavailable" ? "本实例无浏览器执行器" : "未启用"}。
              </p>}
              {platform.availability && videoAvailabilityText(platform.availability) && (
                <p className="ta-platform__missing">缺：{videoAvailabilityText(platform.availability)}</p>
              )}
              {platform.availability && !videoAvailabilityText(platform.availability) && platform.availability !== "bound" && (
                <p className="ta-platform__missing">状态：{platform.availability}</p>
              )}
              {platform.source && <span className="dim">{platform.source}</span>}
              {platform.reason && <p>{platform.reason}</p>}
              {platform.online_hold && <OnlineHoldBlock hold={platform.online_hold} />}
            </div>
          ))}
          {(task.id === "video_evening" || task.id === "video_late") && (
            <p className="ta-platforms__entry">
              作品登记与采样状态在<a href="/?view=insights">「经营」页</a>办理；登记的作品与统计账号是本班后台读取的唯一依据。
            </p>
          )}
        </div>
      )}
      {last?.responsibilities&&(
        <div className="ta-responsibilities">
          <span className="ta-field__label">责任区分</span>
          <div className="ta-responsibilities__grid">
            {last.responsibilities.execution&&<div><strong>{last.responsibilities.execution.owner}</strong><span className="dim">{last.responsibilities.execution.work}</span></div>}
            {last.responsibilities.oversight&&<div><strong>{last.responsibilities.oversight.owner}</strong><span className="dim">{last.responsibilities.oversight.work}</span></div>}
            {last.responsibilities.recovery&&<div><strong>{last.responsibilities.recovery.owner}</strong><span className="dim">{last.responsibilities.recovery.work}</span></div>}
          </div>
        </div>
      )}
      {last?.growth_handoff&&(
        <div className="ta-growth-handoff">
          <span className="ta-field__label">增长回执</span>
          <p>
            {last.growth_handoff.source_label&&<span className="dim">{last.growth_handoff.source_label} · </span>}
            候选 {last.growth_handoff.eligible===null?"未知":last.growth_handoff.eligible??"—"}
            {" · 派单 "}{last.growth_handoff.assigned??0}
            {" · 平台动作 "}{last.growth_handoff.platform_actions??0}
            {last.growth_handoff.started_at&&<span className="dim"> · {beijingTime(last.growth_handoff.started_at)}</span>}
          </p>
          {showRuns&&last.growth_handoff.diagnostic_href&&
            <a href={last.growth_handoff.diagnostic_href} target="_blank" rel="noreferrer">查看诊断 ↗</a>}
        </div>
      )}
      {task.id==="relationship_follow"&&location.origin==="http://127.0.0.1:8877"&&<GrowthChrome />}
      {task.id==="x_list_intake"&&<XListIntake selectedDay={selectedDay} />}
      {history && (
        <div className="ta-history">
          {history.length ? history.map((row, index) => (
            <div className="ta-history__row" key={index}>
              <b>{beijingTime(row.at)}</b>
              <span>{row.actor || "系统"} · {row.action || "配置"}</span>
              <span>
                {row.enabled === true ? "开启" : row.enabled === false ? "关闭" : ""}
                {row.schedule?.text || (row.schedule?.at ? ` ${weekdayLabel(row.schedule.weekday)} ${row.schedule.at}` : "")}
                {row.reason ? ` · ${row.reason}` : ""}
              </span>
            </div>
          )) : <p className="dim">尚无配置历史。</p>}
        </div>
      )}

      {showRuns&&<div className="ta-runs">
        <div className="ta-runs__head">
          <h3>最近班次</h3>
          <div className="ta-filters" aria-label={`${task.name}班次筛选`}>
            <label>
              日期
              <input
                type="date"
                value={filter.date}
                onChange={event => onFilter(task.id, {...filter, date: event.target.value})}
              />
            </label>
            <label>
              状态
              <select value={filter.status} onChange={event => onFilter(task.id, {...filter, status: event.target.value})}>
                <option value="">全部</option>
                <option value="success">成功</option>
                <option value="partial">部分完成</option>
                <option value="failed">失败</option>
                <option value="empty">空班</option>
                <option value="queued">待跑</option>
                <option value="disabled">已关闭</option>
                <option value="not_integrated">未接入</option>
                <option value="not_run">未运行</option>
              </select>
            </label>
          </div>
        </div>
        {runs.length > 0 ? (
          <div className="ta-run-list">
            {runs.map(run => (
              <RunRow
                key={run.run_id}
                run={run}
                selected={selectedRun === run.run_id}
                onOpen={selected => onOpenRun(task, selected)}
              />
            ))}
          </div>
        ) : allRuns.length > 0 ? (
          <p className="dim">当前筛选没有班次。</p>
        ) : (
          <p className="dim">尚无系统班次记录。</p>
        )}
      </div>}
    </section>
  );
}

export type TaskLayoutProps = {
  tasks: OpsTask[]; issues: Attention[]; error:string; message:string; loading:boolean; busy:boolean;
  saveSchedule:(task:OpsTask,value:{at:string;weekday:number|null})=>void; toggle:(task:OpsTask,enabled:boolean)=>void; reload:()=>void; inspect:(id:string)=>void; close:()=>void;
  detail:React.ReactNode; host:React.ReactNode;
};
export function taskResult(task:OpsTask){
  const run=task.last_actual_run||task.last_run;
  if(run)return statusLabel[run.status]||run.status;
  const ext=isExternalOnlyTask(task)&&task.external_result;
  return ext?(externalStatusLabel[ext.status||""]||"原作业有回执"):"尚无记录";
}
export {nextRunLabel,scheduleText};
export function TaskAdmin({initialData, preview, selectedDay, Layout, diagnosticsInSettings=false}: {initialData?: TaskAdminIndex; preview?: boolean; selectedDay?: string | null; Layout?:React.ComponentType<TaskLayoutProps>; diagnosticsInSettings?:boolean}) {
  const [data, setData] = useState<TaskAdminIndex | undefined>(initialData);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(!initialData);
  const [selected, setSelected] = useState<{task: OpsTask; run: TaskRun} | null>(null);
  const [detail, setDetail] = useState<RunDetail | undefined>();
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState("");
  const [filters, setFilters] = useState<Record<string, RunFilter>>({});
  const [runCache, setRunCache] = useState<Record<string, TaskRun[]>>({});
  const [runErrors, setRunErrors] = useState<Record<string, string>>({});
  const [histories, setHistories] = useState<Record<string, ConfigHistory[]>>({});
  const [historyLoading, setHistoryLoading] = useState<Record<string, boolean>>({});
  const [actionBusy, setActionBusy] = useState(false);
  const [actionMessage, setActionMessage] = useState("");
  const [host, setHost] = useState<WorkbenchHost | undefined>();
  const [hostLoading, setHostLoading] = useState(!preview);
  const [hostError, setHostError] = useState("");

  async function reloadHost() {
    if (preview) return;
    setHostLoading(true);
    setHostError("");
    try {
      setHost(await requestJson<WorkbenchHost>("/api/workbench-host", {cache: "no-store"}));
    } catch (err) {
      setHost(undefined);
      setHostError((err as Error).message);
    } finally {
      setHostLoading(false);
    }
  }

  async function reload() {
    if (preview) return;
    setLoading(true);
    setError("");
    try {
      setData(await requestJson<TaskAdminIndex>("/api/task-admin", {cache: "no-store"}));
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    if (!preview) void reload();
    if (!preview) void reloadHost();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [preview]);

  const tasks = useMemo(() => {
    const rows = data?.tasks || [];
    const manageRank = (task: OpsTask) => {
      if (task.integration === "connected" && task.controllable) return 0;
      if (task.integration === "connected") return 1;
      if (task.integration === "readonly") return 2;
      return 3;
    };
    return rows.slice().sort((a, b) => {
      const rank = manageRank(a) - manageRank(b);
      if (rank) return rank;
      const ea = entryOrder.indexOf(a.entry || "");
      const eb = entryOrder.indexOf(b.entry || "");
      return (ea < 0 ? 99 : ea) - (eb < 0 ? 99 : eb) || a.name.localeCompare(b.name, "zh-CN");
    });
  }, [data]);

  const taskSignature = useMemo(
    () => tasks.map(task => task.id + ":" + String(task.version ?? "")).join("|"),
    [tasks],
  );

  function filterFor(taskId: string): RunFilter {
    return filters[taskId] || {date: "", status: ""};
  }

  function updateFilter(taskId: string, filter: RunFilter) {
    setFilters(current => ({...current, [taskId]: filter}));
  }

  async function loadRuns(task: OpsTask, filter?: RunFilter) {
    if (preview) return;
    const actual = filter || filterFor(task.id);
    const params = new URLSearchParams();
    if (actual.date) params.set("date", actual.date);
    if (actual.status) params.set("status", actual.status);
    params.set("limit", "30");
    try {
      const rows = await requestJson<TaskRun[]>(`/api/task-admin/${encodeURIComponent(task.id)}/runs?${params.toString()}`, {cache: "no-store"});
      setRunCache(current => ({...current, [task.id]: Array.isArray(rows) ? rows : []}));
      setRunErrors(current => ({...current, [task.id]: ""}));
    } catch (err) {
      setRunErrors(current => ({...current, [task.id]: (err as Error).message}));
    }
  }

  useEffect(() => {
    if (preview) return;
    const timer = window.setTimeout(() => {
      for (const task of tasks) {
        if (task.integration !== "not_integrated") void loadRuns(task, filterFor(task.id));
      }
    }, 250);
    return () => window.clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [JSON.stringify(filters), taskSignature]);

  function withServerRuns(task: OpsTask): OpsTask {
    const rows = runCache[task.id];
    if (!rows) return task;
    return {...task, recent_runs: rows, last_run: rows[0] || task.last_run};
  }

  async function loadHistory(task: OpsTask) {
    if (preview) {
      setHistories(current => ({...current, [task.id]: []}));
      return;
    }
    setHistoryLoading(current => ({...current, [task.id]: true}));
    try {
      const rows = await requestJson<ConfigHistory[]>(`/api/task-admin/${encodeURIComponent(task.id)}/config-history`, {cache: "no-store"});
      setHistories(current => ({...current, [task.id]: Array.isArray(rows) ? rows : []}));
    } catch (err) {
      setActionMessage((err as Error).message);
    } finally {
      setHistoryLoading(current => ({...current, [task.id]: false}));
    }
  }

  async function openRun(task: OpsTask, run: TaskRun) {
    setSelected({task, run});
    setDetail(undefined);
    setDetailError("");
    if (preview) {
      setDetail({...run, task_id: task.id, task_name: task.name});
      return;
    }
    setDetailLoading(true);
    try {
      setDetail(await requestJson<RunDetail>(`/api/task-admin/runs/${encodeURIComponent(run.run_id)}`, {cache: "no-store"}));
    } catch (err) {
      setDetailError((err as Error).message);
    } finally {
      setDetailLoading(false);
    }
  }

  async function toggleTask(task: OpsTask, enabled: boolean) {
    if (preview) {
      setActionMessage("预览模式不写入开关。");
      return;
    }
    if (!task.controllable || task.integration === "not_integrated") return;
    setActionBusy(true);
    setActionMessage("");
    try {
      await requestJson(`/api/task-admin/${encodeURIComponent(task.id)}`, {
        method: "POST",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify({action: "set_enabled", enabled, expected_version: task.version}),
      });
      await reload();
      setActionMessage(`${task.name}已${enabled ? "开启" : "关闭"}，并已按接口回读确认。`);
    } catch (err) {
      setActionMessage((err as Error).message);
    } finally {
      setActionBusy(false);
    }
  }

  async function saveSchedule(task: OpsTask, value: {at: string; weekday: number | null}) {
    if (preview) {
      setActionMessage("预览模式不写入定时。");
      return;
    }
    // 预配型任务（备份/权益等支持无归属预配的班）：定时沿 schedule.editable 独立于归属与 controllable，
    // 服务端 POST 自带守卫并按 expected_version 校验；其它不可控班照旧直接拒绝。
    const preconfigurable = Boolean(task.backup || task.offers);
    if ((!task.controllable && !preconfigurable) || task.integration === "not_integrated") return;
    setActionBusy(true);
    setActionMessage("");
    try {
      await requestJson(`/api/task-admin/${encodeURIComponent(task.id)}`, {
        method: "POST",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify({action: "set_schedule", at: value.at, weekday: value.weekday, expected_version: task.version}),
      });
      await reload();
      setActionMessage(`${task.name}定时已保存，并已按接口回读确认。`);
    } catch (err) {
      setActionMessage((err as Error).message);
    } finally {
      setActionBusy(false);
    }
  }

  async function operateW1(task: OpsTask, operation: W1Operation, form: {actor: string; reason: string; effectiveDay: string}) {
    if (preview) {
      setActionMessage("预览模式不写入 W1 归属。");
      return;
    }
    if (!task.controllable) {
      setActionMessage("此实例不可登记 W1 归属；请在正式工作台操作。");
      return;
    }
    const version = Number(task.version ?? 0);
    const payload = w1PayloadFor(operation, form.actor, form.reason, form.effectiveDay, version);
    setActionBusy(true);
    setActionMessage("");
    try {
      await requestJson(`/api/task-admin/${encodeURIComponent(task.id)}`, {
        method: "POST",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify(payload),
      });
      await reload();
      setActionMessage(`W1 「${w1OperationMeta[operation].button}」已按接口回读确认，生效班次 ${form.effectiveDay}。`);
    } catch (err) {
      setActionMessage((err as Error).message);
    } finally {
      setActionBusy(false);
    }
  }

  async function backupDone(_task: OpsTask, message: string) {
    // 备份配置写入成功后整体回读：展示的是接口确认后的状态，不是本地乐观值。
    await reload();
    setActionMessage(message);
  }

  const counts = useMemo(() => {
    const tally = {connected: 0, readonly: 0, not_integrated: 0, controllable: 0};
    for (const task of tasks) {
      if (task.integration === "connected") tally.connected += 1;
      else if (task.integration === "readonly") tally.readonly += 1;
      else tally.not_integrated += 1;
      if (task.controllable) tally.controllable += 1;
    }
    return tally;
  }, [tasks]);

  /* ---- 首屏注意力分析与业务域分页 ---- */
  const attentionMap = useMemo(() => {
    const nowMs = data?.generated_at ? Date.parse(data.generated_at) : Date.now();
    const map: Record<string, Attention> = {};
    for (const rawTask of tasks) {
      const item = attentionFor(withServerRuns(rawTask), nowMs);
      if (item) map[rawTask.id] = item;
    }
    return map;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tasks, data?.generated_at, runCache]);

  const attentionList = useMemo(
    () => Object.values(attentionMap).sort((a, b) => attentionRank(a.kind) - attentionRank(b.kind) || a.task.name.localeCompare(b.task.name, "zh-CN")),
    [attentionMap],
  );

  const categories = useMemo(() => {
    const order: string[] = [];
    for (const task of tasks) {
      const category = task.category || "未分组";
      if (!order.includes(category)) order.push(category);
    }
    return order;
  }, [tasks]);

  const [activeCategory, setActiveCategory] = useState("");
  const [expandedTask, setExpandedTask] = useState(()=>location.hash.startsWith("#ta-task-")?location.hash.slice(9):"");
  useEffect(()=>{
    const follow=()=>setExpandedTask(location.hash.startsWith("#ta-task-")?location.hash.slice(9):"");
    window.addEventListener("hashchange",follow);
    return ()=>window.removeEventListener("hashchange",follow);
  },[]);
  const [pageIndex, setPageIndex] = useState(0);
  const [attentionOpen, setAttentionOpen] = useState(false);
  const [rowsPerPage, setRowsPerPage] = useState(5);
  const pageRef = useRef<HTMLDivElement | null>(null);
  const firstRowRef = useRef<HTMLDivElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);

  // 按空间分页（站主硬要求一屏、不向下拖）：实测页面可用高度与行高，
  // 算出每页行数。换尺寸/缩放时重算；行数至少 2。
  useEffect(() => {
    function measure() {
      // 用列表容器顶而非页面顶：注意力条/技术概况/业务域 tab 的高度都被扣除，
      // 行才能真正不溢出首屏。「互动」域的增长规则面板占列表下方空间，一并扣除。
      const listEl = listRef.current;
      if (!listEl) return;
      const rowEl = firstRowRef.current;
      const vh = window.innerHeight;
      const rect = listEl.getBoundingClientRect();
      const gp = listEl.querySelector(".gp");
      const gpH = gp ? gp.getBoundingClientRect().height + 14 : 0;
      const rowH = rowEl ? rowEl.getBoundingClientRect().height + 10 : 86;
      const available = vh - rect.top - 16 - gpH;
      const fit = Math.max(2, Math.floor(available / rowH));
      setRowsPerPage(fit);
    }
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
    // rowsPerPage 变化会再次触发测量收敛到稳定值，属预期；类别/折叠变化改可用空间。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [attentionOpen, activeCategory]);

  const category = activeCategory && categories.includes(activeCategory) ? activeCategory : (categories[0] || "");
  const categoryTasks = useMemo(
    () => tasks.filter(task => (task.category || "未分组") === category),
    [tasks, category],
  );
  const pageCount = Math.max(1, Math.ceil(categoryTasks.length / rowsPerPage));
  const page = Math.min(pageIndex, pageCount - 1);
  const visibleTasks = categoryTasks.slice(page * rowsPerPage, (page + 1) * rowsPerPage);

  function pickCategory(next: string) {
    setActiveCategory(next);
    setExpandedTask("");
    setPageIndex(0);
  }

  function toggleExpand(taskId: string) {
    setExpandedTask(current => current === taskId ? "" : taskId);
  }

  function gotoTask(item: Attention) {
    const taskCategory = item.task.category || "未分组";
    setActiveCategory(taskCategory);
    const list = tasks.filter(task => (task.category || "未分组") === taskCategory);
    const index = list.findIndex(task => task.id === item.task.id);
    if (index >= 0) setPageIndex(Math.floor(index / rowsPerPage));
    setExpandedTask(item.task.id);
  }

  // 列表与详情是两个切换视图（站主要求一屏）：展开即进入详情视图，
  // 返回时回到列表原行位置；业务域/页码在详情期间保持不变。
  const detailTask = useMemo(
    () => {
      if (!expandedTask) return null;
      const found = tasks.find(t => t.id === expandedTask);
      return found ? withServerRuns(found) : null;
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [expandedTask, tasks, runCache],
  );

  function backToList() {
    setExpandedTask("");
    window.setTimeout(() => {
      document.getElementById(`ta-task-${expandedTask}`)?.scrollIntoView({block: "nearest"});
    }, 60);
  }

  // 详情视图占满首屏剩余高度：按实际顶位置测量并写入 CSS 变量，
  // 内容在栏内滚动，页面本身不溢出（站主要求打开态也是一屏）。
  const detailBodyRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (!detailTask) return;
    function fitDetail() {
      const el = detailBodyRef.current;
      if (!el) return;
      const top = el.getBoundingClientRect().top;
      // 主区有底内边距（surface.css 里 main padding-bottom），内边距也算入页高——
      // 不扣它详情视图打开时页面会多出几十像素滚动。动态读取，跟随后续样式调整。
      const main = el.closest("main");
      const bottomPad = main ? parseFloat(getComputedStyle(main).paddingBottom) || 0 : 0;
      el.style.setProperty("--ta-detail-h", `${Math.max(240, Math.floor(window.innerHeight - top - bottomPad - 4))}px`);
    }
    fitDetail();
    window.addEventListener("resize", fitDetail);
    return () => window.removeEventListener("resize", fitDetail);
  }, [detailTask]);

  const detailView=detailTask?(
        <div className="ta-detailview">
          <div className="ta-detailview__bar">
            {!Layout && <button type="button" className="ta-backbtn" onClick={backToList}>‹ 返回列表</button>}
            <strong>{detailTask.name}</strong>
            <span className="dim">{detailTask.category || "未分组"}</span>
            <span className="dim">下次 {nextRunLabel(detailTask)}</span>
          </div>
          <div className="ta-detailview__body" ref={detailBodyRef}>
            <div className="ta-detailview__main">
              {detailTask.id === "x_short_local_dispatch" && <ShortPostBudgetPanel preview={preview} />}
              <TaskCard
                task={detailTask}
                selectedRun={selected?.task.id === detailTask.id ? selected.run.run_id : undefined}
                filter={filterFor(detailTask.id)}
                onFilter={updateFilter}
                onOpenRun={openRun}
                onToggle={toggleTask}
                onSaveSchedule={saveSchedule}
                onBackupDone={backupDone}
                onW1Operate={operateW1}
                onLoadHistory={loadHistory}
                history={histories[detailTask.id]}
                historyLoading={historyLoading[detailTask.id]}
                actionBusy={actionBusy}
                selectedDay={selectedDay}
                showRuns={!diagnosticsInSettings}
              />
            </div>
            {!diagnosticsInSettings&&<aside className="ta-side">
              <DiagnosticView detail={detail} loading={detailLoading} error={detailError} />
            </aside>}
          </div>
        </div>
  ):null;
  if(Layout)return <Layout tasks={tasks.map(withServerRuns)} issues={attentionList} error={error} message={actionMessage} loading={loading} busy={actionBusy} toggle={toggleTask} saveSchedule={saveSchedule} reload={reload} inspect={id=>{setExpandedTask(id);setSelected(null);setDetail(undefined)}} close={()=>setExpandedTask("")} detail={detailView} host={<ServiceHostPanel host={host} loading={hostLoading} error={hostError}/>} />;
  return (
    <div className="ta-page" ref={pageRef}>
      <header className="ta-hero">
        <div>
          <h1>台任务管理</h1>
        </div>
        <div className="ta-hero__meta">
          <span>{data?.timezone || "Asia/Shanghai"}</span>
          {data?.generated_at && <span>回读 {beijingTime(data.generated_at)}</span>}
          {!preview && <button type="button" onClick={reload} disabled={loading}>刷新</button>}
        </div>
      </header>

      {error && <p role="alert" className="ta-alert">台任务接口暂不可读：{error}</p>}
      {actionMessage && <p role="status" className="ta-statusline">{actionMessage}</p>}

      {detailTask ? detailView : (
      <>
      {attentionList.length > 0 && (
        <section className="ta-attention" aria-label="要管的班">
          <div className="ta-attention__head" role="button" tabIndex={0}
            onClick={() => setAttentionOpen(o => !o)}
            onKeyDown={e => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setAttentionOpen(o => !o); } }}
          >
            <h2>要管的班</h2>
            {!attentionOpen && (
              <span className="ta-attention__peek">
                {attentionList.length} 项：{attentionList.slice(0, 3).map(item => item.task.name).join("、")}{attentionList.length > 3 ? " 等" : ""}
                <i className="ta-attention__hint">展开</i>
              </span>
            )}
            {attentionOpen && <span className="dim">{attentionList.length} 项 · 收起</span>}
          </div>
          {attentionOpen && (
          <div className="ta-attention__list">
            {attentionList.slice(0, 6).map(item => (
              <button type="button" key={item.task.id} className={`ta-attention__item ta-attention__item--${item.kind}`} onClick={() => gotoTask(item)}>
                <span className="ta-attention__name" title={item.task.name}>{item.task.name}</span>
                <span className="ta-attention__text" title={item.text}>{item.text}</span>
                <span className="ta-attention__action" title={`下一步 · ${item.action}`}>下一步 · {item.action}</span>
              </button>
            ))}
            {attentionList.length > 6 && (
              <span className="dim ta-attention__more">另有 {attentionList.length - 6} 项在各域分组中标注「需介入」。</span>
            )}
          </div>
          )}
        </section>
      )}

      <details className="ta-meta">
        <summary>服务运行与技术概况</summary>
        <ServiceHostPanel host={host} loading={hostLoading} error={hostError} />
        <section className="ta-summary" aria-label="接入概况">
          <article><b>{tasks.length}</b><span>登记任务</span></article>
          <article><b>{counts.connected}</b><span>已接入</span></article>
          <article><b>{counts.readonly}</b><span>只读接入</span></article>
          <article><b>{counts.not_integrated}</b><span>未接入</span></article>
          <article><b>{counts.controllable}</b><span>可开关</span></article>
        </section>
      </details>

      <div className="ta-domains">
        <div className="ta-domains__tabs pseg" role="tablist" aria-label="业务域">
          {categories.map(name => {
            const attentionCount = tasks.filter(task => (task.category || "未分组") === name && attentionMap[task.id]).length;
            return (
              <button
                type="button"
                role="tab"
                key={name}
                aria-pressed={category === name}
                onClick={() => pickCategory(name)}
              >
                {name}
                {attentionCount > 0 && <i className="ta-tab-flag">{attentionCount}</i>}
              </button>
            );
          })}
        </div>
        {pageCount > 1 && (
          <div className="ta-pager" aria-label="分页">
            <button type="button" disabled={page <= 0} onClick={() => { setPageIndex(page - 1); setExpandedTask(""); }}>‹ 上一页</button>
            <span className="dim">{page + 1} / {pageCount} · 本域 {categoryTasks.length} 班</span>
            <button type="button" disabled={page >= pageCount - 1} onClick={() => { setPageIndex(page + 1); setExpandedTask(""); }}>下一页 ›</button>
          </div>
        )}
      </div>

      {/* 列表视图整栏排列：诊断面板只存在于详情视图侧栏。
          旧版双栏把行挤到约六成宽，长文本换行拉高行高，直接破坏一屏分页。 */}
      <div className="ta-listview">
        <div className="ta-list" ref={listRef}>
          {loading && <p className="dim">正在读取台任务…</p>}
          {!loading && tasks.length === 0 && !error && <p className="dim">接口没有返回台任务。</p>}
          {visibleTasks.map(rawTask => {
            const task = withServerRuns(rawTask);
            const expanded = expandedTask === task.id;
            return (
              <div key={task.id} id={`ta-task-${task.id}`} className="ta-slot" ref={visibleTasks[0]?.id === task.id ? firstRowRef : undefined}>
                <CompactTaskRow
                  task={task}
                  attention={attentionMap[task.id]}
                  active={expanded}
                  onOpen={() => toggleExpand(task.id)}
                />
              </div>
            );
          })}
          {visibleTasks.length === 0 && !loading && <p className="dim">本域没有班次。</p>}
          {category === "互动" && <GrowthPolicyPanel preview={preview} />}
          {Object.entries(runErrors).filter(([,message]) => message).map(([taskId,message]) => (
            <p role="alert" className="ta-alert" key={taskId}>班次读取失败：{taskId} · {message}</p>
          ))}
        </div>
      </div>
      </>
      )}
    </div>
  );
}

export default TaskAdmin;
