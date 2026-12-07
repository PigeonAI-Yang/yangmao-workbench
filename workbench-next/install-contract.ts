/*
 * 插件宿主与安装向导 API 契约类型。
 * 唯一事实来源：docs/operations/2026-12-07-install-plugin-ui-api-contract.md（对齐稿）。
 * 前端只消费这些端点，不推导、不缓存业务真值、不伪造成功；
 * 服务端 error 原文原样展示，未知枚举值如实原样显示。
 */

export type PluginKind = "required-reader" | "platform-adapter" | "optional" | string;

export interface PluginManifest {
  schema_version: number;
  id: string;
  display_name: string;
  version: string;
  kind: PluginKind;
  entry: { command: string; args?: string[]; working_dir?: string | null };
  capabilities?: string[];
  dependencies?: Record<string, unknown>;
  routes?: string[];
  data_dir?: string | null;
  uninstall?: { mode?: string; preserve_data?: boolean };
}

export interface PluginRow {
  id: string;
  manifest: PluginManifest;
  state: string; // enabled | disabled（持久态）
  root: string;
}

export interface MissingDependency {
  dependency: string;
  required?: string | null;
  reason?: string | null;
}

export interface PluginHealth {
  id: string;
  state: string;
  status: string; // healthy | missing_dependency | sidecar_unavailable（计算态）
  capabilities: string[];
  missing: MissingDependency[];
  entry_exists: boolean;
  capability_href?: string | null; // 宿主给出的同源报告地址；停用或校验失败为 null
}

export interface ReaderHealth {
  reported: boolean;
  version?: string | null;
  can_read?: boolean | null;
  last_successful_read_at?: string | null;
  browser_provider?: string | null;
  profile_id?: string | null;
  reason?: string | null;
}

export interface PluginHealthDetail extends PluginHealth {
  last_error?: string | null;
  reader?: ReaderHealth | null;
}

export interface AuditRow {
  plugin_id: string;
  action: string;
  old_version: string | null;
  new_version: string | null;
  result: string; // success | blocked | failed | rolled_back
  error: string | null;
  actor: string;
  at: string;
}

export interface ScanItem {
  key: string;
  group: string; // core | browser | reader | network | plugins | database
  label: string;
  status: string; // pass | missing | degraded
  detail?: string | null;
  affects?: string[];
  required?: string | null;
  observed?: string | null;
}

export interface ScanBrowser {
  engine: string;
  installed: boolean;
  path?: string | null;
  version?: string | null;
}

export interface PreflightReport {
  generated_at: string;
  summary: { pass: number; missing: number; degraded: number };
  items: ScanItem[];
  browsers: ScanBrowser[];
}

export interface Capability {
  id: string;
  label: string;
  state: string; // available | degraded | unavailable
  plugin?: string | null;
  roles?: string[];
  reason?: string | null;
  since?: string | null;
}

export type PluginAction = "enable" | "disable" | "upgrade" | "rollback" | "uninstall";

export interface ActionReply {
  id: string;
  state?: string;
  status?: string;
  missing?: MissingDependency[];
  version?: string;
  data_preserved?: boolean;
}

/** 请求助手：非 2xx 抛错，message 为服务端 error 原文（带状态码）。 */
export async function apiJson<T>(url: string, init?: RequestInit): Promise<T> {
  const r = await fetch(url, init);
  const text = await r.text();
  let value: any = null;
  try { value = text ? JSON.parse(text) : null; } catch { value = null; }
  if (!r.ok) {
    const reason = value && typeof value.error === "string" ? value.error : "未说明原因";
    throw new Error(`接口返回 ${r.status}：${reason}`);
  }
  return value as T;
}

export async function apiGet<T>(url: string, signal?: AbortSignal): Promise<T> {
  const r = await fetch(url, { signal });
  const text = await r.text();
  let value: any = null;
  try { value = text ? JSON.parse(text) : null; } catch { value = null; }
  if (!r.ok) {
    const reason = value && typeof value.error === "string" ? value.error : "未说明原因";
    throw new Error(`接口返回 ${r.status}：${reason}`);
  }
  return value as T;
}

export function pluginAction(id: string, action: PluginAction, body: Record<string, unknown> = {}): Promise<ActionReply> {
  return apiJson<ActionReply>(`/api/plugins/${encodeURIComponent(id)}/${action}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
}