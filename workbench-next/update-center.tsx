/* 版本更新中心：非阻塞启动检查、手动检查、升级提醒与一键升级。
 * 契约见 update-client.ts（2026-12-07 冻结）。要点：
 * - 桌面壳（Tauri WebView）加载时自动检查一次；纯浏览器预览只读状态，不提供升级操作。
 * - 检查/下载中短轮询；ready 且用户明确确认才请求 restart（确认前提醒保存编辑）。
 * - 409 冲突把服务端原因原文显示；失败不伪装成功，旧版继续使用。
 * - unconfigured / 端点缺失（旧宿主）不弹任何提醒，只在卡片如实说明。
 */
import React, { useEffect, useRef, useState } from "react";
import { parseConflictError, parseSnapshot, type UpdateSnapshot, type UpdateStatus } from "./update-client";
import { Sheet } from "./controls";

/** Tauri WebView 运行时注入 __TAURI_INTERNALS__；纯浏览器预览没有。 */
export function desktopShell(): boolean {
  const w = window as any;
  return Boolean(w.__TAURI_INTERNALS__ || w.__TAURI__);
}

interface Store {
  snapshot: UpdateSnapshot | null;
  loaded: boolean;           // 首次 GET 已完成（无论成败）
  endpointMissing: boolean;  // GET /api/update 404：宿主尚无更新接口
  actionError: string;       // 最近一次操作的失败原因（409 原文或网络错误）
  actionBusy: string;        // 进行中的操作名：check/download/later/restart/rollback
  autoChecked: boolean;      // 本次会话已自动检查过
  engagedVersion: string;    // 用户在提醒条上点了「升级」的版本：失败时提醒条保持可见
  restartConfirmed: boolean; // 已确认重启：轮询失败视为正常关机
  rollbackActive: string;    // 本会话内已确认提交的回退目标版本（重启后进程替换，勿持久化）
}

const store: Store = {
  snapshot: null, loaded: false, endpointMissing: false,
  actionError: "", actionBusy: "", autoChecked: false,
  engagedVersion: "", restartConfirmed: false, rollbackActive: "",
};
const listeners = new Set<() => void>();
let pollTimer = 0;
let started = false;

function emit() { listeners.forEach((fn) => fn()); }

function isTransient(s: UpdateStatus | undefined): boolean {
  return s === "checking" || s === "downloading" || s === "restarting";
}

async function readJson(res: Response): Promise<any> {
  try { return await res.json(); } catch { return null; }
}

async function refresh(): Promise<void> {
  try {
    const res = await fetch("/api/update");
    if (res.status === 404) {
      if (!store.endpointMissing) { store.endpointMissing = true; store.loaded = true; emit(); }
    } else if (res.ok) {
      const snap = parseSnapshot(await readJson(res));
      if (snap) { store.endpointMissing = false; store.snapshot = snap; }
    } else if (!store.snapshot && !store.restartConfirmed) {
      store.actionError = `读取更新状态失败：接口返回 ${res.status}`;
    }
  } catch {
    // 已确认重启后接口断开是预期的关机过程；否则提示连接问题但不抹掉旧快照。
    if (!store.restartConfirmed && !store.snapshot) store.actionError = "无法连接工作台服务，更新状态未知";
  }
  store.loaded = true;
  emit();
  schedulePoll();
  maybeAutoCheck();
}

function schedulePoll() {
  window.clearTimeout(pollTimer);
  if (isTransient(store.snapshot?.status)) {
    pollTimer = window.setTimeout(() => { void refresh(); }, 1500);
  }
}

/** 安装版桌面壳启动时非阻塞检查一次；浏览器预览与不可检查状态都跳过。 */
function maybeAutoCheck() {
  if (store.autoChecked || store.endpointMissing || !desktopShell()) return;
  const s = store.snapshot?.status;
  if (s === "idle" || s === "current" || s === "deferred") {
    store.autoChecked = true;
    void act("check");
  }
}

async function act(kind: "check" | "download" | "later" | "restart" | "rollback", version = ""): Promise<boolean> {
  if (store.actionBusy) return false;
  store.actionBusy = kind;
  store.actionError = "";
  emit();
  const url = kind === "check" ? "/api/update/check" : `/api/update/${kind}`;
  const body = kind === "check" ? {} : { version };
  let ok = false;
  try {
    const res = await fetch(url, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const raw = await readJson(res);
    if (res.status === 404) {
      store.endpointMissing = true;
    } else if (res.status === 409) {
      const issue = parseConflictError(raw);
      store.actionError = issue?.message || "操作被拒绝：更新版本或状态已变化";
    } else if (res.ok) {
      const snap = parseSnapshot(raw);
      if (snap) {
        store.snapshot = snap;
        ok = true;
        if (kind === "restart") store.restartConfirmed = true;
        if (kind === "rollback") { store.rollbackActive = version; store.restartConfirmed = true; }
      } else {
        store.actionError = "更新接口返回了无法识别的内容";
      }
    } else {
      store.actionError = `更新接口返回 ${res.status}`;
    }
  } catch {
    store.actionError = kind === "restart" && store.restartConfirmed ? "" : "无法连接工作台服务，操作未完成";
  }
  store.actionBusy = "";
  emit();
  schedulePoll();
  return ok;
}

export interface WorkbenchUpdate {
  store: Store;
  check: () => void;
  download: (version: string) => void;
  later: (version: string) => void;
  restart: (version: string) => Promise<boolean>;
  rollback: (version: string) => Promise<boolean>;
  engage: (version: string) => void;
}

export function useWorkbenchUpdate(): WorkbenchUpdate {
  const [, bump] = useState(0);
  useEffect(() => {
    const fn = () => bump((n) => n + 1);
    listeners.add(fn);
    if (!started) { started = true; void refresh(); }
    return () => { listeners.delete(fn); };
  }, []);
  return {
    store,
    check: () => { void act("check"); },
    download: (v) => { void act("download", v); },
    later: (v) => { void act("later", v); },
    restart: (v) => act("restart", v),
    rollback: (v) => act("rollback", v),
    engage: (v) => { store.engagedVersion = v; emit(); },
  };
}

const statusText: Record<UpdateStatus, string> = {
  unconfigured: "未配置更新源",
  idle: "尚未检查",
  checking: "正在检查更新…",
  current: "当前已是最新版本",
  available: "发现新版本",
  downloading: "正在下载并校验安装包…",
  ready: "下载完成，可以升级",
  deferred: "已选择稍后",
  restarting: "正在重启应用更新…",
  error: "更新过程出错",
};

function fmtSize(bytes: number): string {
  if (!bytes) return "";
  if (bytes >= 1024 * 1024) return (bytes / 1024 / 1024).toFixed(1) + " MB";
  return Math.ceil(bytes / 1024) + " KB";
}

/** 升级确认前的最后一步：提醒保存编辑，明确确认才请求 restart。
 * 409 被拒（版本已变/有在途任务）时对话框保持打开并原文显示服务端原因。 */
function RestartConfirm({ version, busy, error, cancel, confirm }: {
  version: string; busy: boolean; error: string; cancel: () => void; confirm: () => Promise<boolean>;
}) {
  return <Sheet title={`确认升级到 ${version}`} close={cancel}>
    <p>升级会重启工作台并应用新版本。请先保存正在编辑的稿件和配置，未保存的输入会丢失。</p>
    <p className="dim">重启期间工作台短暂不可用；升级失败时当前版本仍可继续使用。</p>
    {error && <p role="alert" className="upd-error">{error}</p>}
    <div className="upd-actions">
      <button className="button" disabled={busy} onClick={() => { void confirm(); }}>{busy ? "正在确认…" : "保存完毕，确认重启升级"}</button>
      <button className="link-button" disabled={busy} onClick={cancel}>取消</button>
    </div>
  </Sheet>;
}

/** 回退确认：显示目标版本与数据影响，用户明确确认才提交 rollback。
 * 文案承诺范围照契约：工作台程序回到旧版、业务数据保留；Reader 不承诺降级。
 * 只影响本机，不是全体撤版。 */
function RollbackConfirm({ version, current, busy, error, cancel, confirm }: {
  version: string; current: string; busy: boolean; error: string;
  cancel: () => void; confirm: () => Promise<boolean>;
}) {
  return <Sheet title={`确认回退到 ${version}`} close={cancel}>
    <p>本机工作台程序将回到上一稳定版 <strong>{version}</strong>{current ? `（当前 ${current}）` : ""}，重启后生效。</p>
    <p>稿件、配置、插件与素材等业务数据原样保留，不做迁移或清理。回退只作用于本机，不影响其他机器或远端发行。</p>
    <p className="dim">Reader 及其专用浏览器组件可能保持较新版本，不影响使用。回退后若更新源再次提供 {current || "新版本"}，仍可在本卡片手动检查升级。请先保存正在编辑的内容，未保存的输入会丢失。</p>
    {error && <p role="alert" className="upd-error">{error}</p>}
    <div className="upd-actions">
      <button className="button" disabled={busy} onClick={() => { void confirm(); }}>{busy ? "正在确认…" : "保存完毕，确认回退"}</button>
      <button className="link-button" disabled={busy} onClick={cancel}>取消</button>
    </div>
  </Sheet>;
}

/** 全局非阻塞提醒条：只在桌面壳、发现可用版本且用户未「稍后」时出现。 */
export function UpdateBanner() {
  const { store, download, later, restart, engage } = useWorkbenchUpdate();
  const [confirming, setConfirming] = useState(false);
  const snap = store.snapshot;
  // 回退与升级的重启过程中 target 已被清空，必须在此之前放行。
  if (!desktopShell() || !snap) return null;
  if (snap.status === "restarting" && store.restartConfirmed) {
    return <div className="upd-banner" role="status">
      <span className="upd-banner-text">
        {store.rollbackActive
          ? <>正在重启并回退到 <strong>{store.rollbackActive}</strong>，请稍候…</>
          : <>正在重启并应用更新，请稍候…</>}
      </span>
    </div>;
  }
  if (!snap.target) return null;
  const v = snap.target.version;
  const engaged = store.engagedVersion === v;
  const busy = Boolean(store.actionBusy);

  let body: React.ReactNode = null;
  if (snap.status === "available" || (snap.status === "error" && engaged)) {
    if (snap.status === "error" && !engaged) return null;
    body = <>
      <span className="upd-banner-text">新版本 <strong>{v}</strong> 可用{fmtSize(snap.target.size) ? `（${fmtSize(snap.target.size)}）` : ""}</span>
      {snap.status === "error" && <span className="upd-error" role="alert">{snap.error?.message || store.actionError || "下载失败"}，当前版本仍可继续使用。</span>}
      <span className="upd-actions">
        <a href="?view=settings&tab=update" className="link-button">详情</a>
        <button className="link-button" disabled={busy} onClick={() => { engage(v); download(v); }}>{snap.status === "error" ? "重试升级" : "升级"}</button>
        {snap.status !== "error" && <button className="link-button" disabled={busy} onClick={() => later(v)}>稍后</button>}
      </span>
    </>;
  } else if (snap.status === "downloading" && engaged) {
    body = <span className="upd-banner-text">正在下载并校验 <strong>{v}</strong>，完成后会提示重启…</span>;
  } else if (snap.status === "ready") {
    body = <>
      <span className="upd-banner-text"><strong>{v}</strong> 已下载并校验完成，重启后生效。</span>
      <span className="upd-actions">
        <button className="link-button" disabled={busy} onClick={() => setConfirming(true)}>重启升级</button>
        <button className="link-button" disabled={busy} onClick={() => later(v)}>稍后</button>
      </span>
    </>;
  } else if (snap.status === "restarting") {
    body = <span className="upd-banner-text">正在重启并应用 <strong>{v}</strong>，请稍候…</span>;
  }
  if (!body) return null;
  return <>
    <div className="upd-banner" role="status">{body}</div>
    {confirming && <RestartConfirm version={v} busy={busy} error={store.actionError}
      cancel={() => setConfirming(false)}
      confirm={async () => { const ok = await restart(v); if (ok) setConfirming(false); return ok; }} />}
  </>;
}

/** 设置页「版本更新」卡：状态总览、手动检查、升级操作与失败原因。 */
export function UpdateCard() {
  const { store, check, download, later, restart, rollback, engage } = useWorkbenchUpdate();
  const [confirming, setConfirming] = useState(false);
  const [confirmingRollback, setConfirmingRollback] = useState(false);
  const snap = store.snapshot;
  const desktop = desktopShell();
  const busy = Boolean(store.actionBusy);
  const target = snap?.target;
  const rollbackTarget = snap?.rollback_target?.version || "";

  let detail: React.ReactNode = null;
  if (store.endpointMissing) {
    detail = <p className="dim">当前宿主没有更新接口（接口返回 404），无法检查或安装更新。宿主升级后此卡片可用。</p>;
  } else if (!store.loaded) {
    detail = <p className="dim">正在读取更新状态…</p>;
  } else if (!snap) {
    detail = <p className="dim" role="alert">{store.actionError || "更新状态读取失败。"}</p>;
  } else if (snap.status === "unconfigured") {
    detail = <p className="dim">未配置更新源：当前不是安装版桌面运行，或发行包未附带更新配置。安装版桌面壳启动时会自动检查更新。</p>;
  } else if (snap.status === "error") {
    detail = <p className="upd-error" role="alert">{snap.error?.message || "未知错误"}。当前版本{snap.current_version ? ` ${snap.current_version}` : ""}仍可继续使用。</p>;
  } else if (snap.status === "available" || snap.status === "deferred") {
    detail = null; // 由下方版本块呈现
  } else {
    detail = <p className="dim">{
      snap.status === "restarting" && store.rollbackActive
        ? `正在重启并回退到 ${store.rollbackActive}…`
        : statusText[snap.status]
    }</p>;
  }

  const showTarget = target && snap && (snap.status === "available" || snap.status === "deferred"
    || snap.status === "downloading" || snap.status === "ready" || snap.status === "restarting");

  return <section className="panel upd-card" aria-label="版本更新">
    <h2>版本更新</h2>
    <div className="pref-row">
      <span>当前版本</span>
      <strong>{snap?.current_version || "—"}</strong>
    </div>
    {snap && <div className="pref-row"><span>状态</span><strong>{
      snap.status === "restarting" && store.rollbackActive
        ? `正在重启并回退到 ${store.rollbackActive}…`
        : statusText[snap.status]
    }</strong></div>}
    {showTarget && <>
      <div className="pref-row"><span>新版本</span><strong>{target!.version}{fmtSize(target!.size) ? ` · ${fmtSize(target!.size)}` : ""}</strong></div>
      {target!.notes && <p className="upd-notes">{target!.notes}</p>}
    </>}
    {detail}
    {store.actionError && snap && <p className="upd-error" role="alert">{store.actionError}。当前版本仍可继续使用。</p>}
    {!desktop && !store.endpointMissing && (
      <p className="dim">当前是纯浏览器预览：可以查看状态和手动检查，下载与重启升级只能在安装版桌面壳中进行。</p>
    )}
    <div className="upd-actions">
      <button className="link-button" disabled={busy || store.endpointMissing} onClick={check}>
        {store.actionBusy === "check" || snap?.status === "checking" ? "正在检查…" : "检查更新"}
      </button>
      {desktop && target && (snap!.status === "available" || snap!.status === "deferred" || (snap!.status === "error" && target)) && (
        <button className="link-button" disabled={busy} onClick={() => { engage(target.version); download(target.version); }}>
          {snap!.status === "error" ? "重试下载升级" : "下载并升级"}
        </button>
      )}
      {desktop && target && snap!.status === "ready" && (
        <button className="link-button" disabled={busy} onClick={() => setConfirming(true)}>重启升级</button>
      )}
      {desktop && target && (snap!.status === "available" || snap!.status === "ready") && (
        <button className="link-button" disabled={busy} onClick={() => later(target.version)}>稍后</button>
      )}
    </div>
    {confirming && target && <RestartConfirm version={target.version} busy={busy} error={store.actionError}
      cancel={() => setConfirming(false)}
      confirm={async () => { const ok = await restart(target.version); if (ok) setConfirming(false); return ok; }} />}
    {desktop && snap && !store.endpointMissing && (
      <div className="upd-rollback">
        <h3>回到上一稳定版</h3>
        {rollbackTarget ? (
          <>
            <p className="dim">
              不满意当前版本时，可把<strong>本机</strong>工作台程序回退到已核验的 <strong>{rollbackTarget}</strong>，
              稿件与配置等业务数据原样保留。Reader 及其浏览器组件可能保持较新版本，不影响使用。
            </p>
            <div className="upd-actions">
              <button className="link-button" disabled={busy || snap.status === "restarting"}
                onClick={() => setConfirmingRollback(true)}>
                {store.actionBusy === "rollback" ? "正在提交…" : `回退到 ${rollbackTarget}`}
              </button>
            </div>
          </>
        ) : (
          <p className="dim">
            {snap.status === "unconfigured"
              ? "安装版桌面壳运行并核验旧版后，这里会提供可用的回退版本。"
              : "当前没有可用的回退版本。升级后旧版程序与数据库结构兼容时才会提供；业务库结构一旦变化，就不再允许回退到该旧版。"}
          </p>
        )}
      </div>
    )}
    {confirmingRollback && rollbackTarget && <RollbackConfirm version={rollbackTarget}
      current={snap?.current_version || ""} busy={busy} error={store.actionError}
      cancel={() => setConfirmingRollback(false)}
      confirm={async () => { const ok = await rollback(rollbackTarget); if (ok) setConfirmingRollback(false); return ok; }} />}
  </section>;
}
