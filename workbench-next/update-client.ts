/* 更新接口契约类型（2026-12-07 与程序员冻结）。
 * GET /api/update 读状态；POST /api/update/check {} 触发检查；
 * POST /api/update/download|later|restart 均传 {version: 通知中的版本}；
 * POST /api/update/rollback 传 {version: 界面刚显示的 rollback_target 版本}。
 * 成功响应统一 {status,current_version,target,error,rollback_target}；
 * 状态冲突返回 409，响应体只有 {error:{code,message}}（不含快照）。
 * status: unconfigured|idle|checking|current|available|downloading|ready|deferred|restarting|error
 * rollback_target: null 或 {version}——宿主核验可恢复的上一稳定版，
 * 只有桌面安装版、数据库结构兼容、旧版程序完整时才出现。
 */
export type UpdateStatus =
  "unconfigured" | "idle" | "checking" | "current" | "available" | "downloading" | "ready" | "deferred" | "restarting" | "error";

export interface UpdateTarget { version: string; size: number; notes: string }
export interface UpdateIssue { code: string; message: string }
export interface UpdateSnapshot {
  status: UpdateStatus;
  current_version: string | null;
  target: UpdateTarget | null;
  error: UpdateIssue | null;
  rollback_target: { version: string } | null;
}

export function parseSnapshot(raw: any): UpdateSnapshot | null {
  if (!raw || typeof raw !== "object" || typeof raw.status !== "string") return null;
  return {
    status: raw.status as UpdateStatus,
    current_version: typeof raw.current_version === "string" ? raw.current_version : null,
    target: raw.target && typeof raw.target === "object" && typeof raw.target.version === "string"
      ? { version: String(raw.target.version), size: Number(raw.target.size) || 0, notes: typeof raw.target.notes === "string" ? raw.target.notes : "" }
      : null,
    error: raw.error && typeof raw.error === "object" && typeof raw.error.message === "string"
      ? { code: String(raw.error.code || ""), message: String(raw.error.message) }
      : null,
    rollback_target: raw.rollback_target && typeof raw.rollback_target === "object" && typeof raw.rollback_target.version === "string"
      ? { version: String(raw.rollback_target.version) }
      : null,
  };
}

/* 409 响应体只有 {error:{code,message}}；提取出来给调用方原文展示。 */
export function parseConflictError(raw: any): UpdateIssue | null {
  const e = raw?.error;
  if (e && typeof e === "object" && typeof e.message === "string") return { code: String(e.code || ""), message: String(e.message) };
  return null;
}
