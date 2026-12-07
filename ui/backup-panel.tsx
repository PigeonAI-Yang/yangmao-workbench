/*
 * 内置备份 · 任务管理卡面板（备份原负责人契约，Sol 正在接后端）。
 *
 * 契约（row.backup）：
 *   owner: 'legacy' | 'workbench'
 *   pending_ownership: null | {owner, effective_day, actor, reason}
 *   policy: {scopes: string[], retention_count: number, minimum_free_gib: number}
 *   default_policy: 同构
 *   available_scopes: [{id, label, kind: 'directory' | 'database'}]
 *   space: {available_bytes: number | null, minimum_free_bytes: number, warning: boolean | null}
 *   configurable: boolean
 * scopes 固定 ID：site_workspace、material_files、video_projects、
 * material_sqlite、offers_sqlite、workbench_sqlite、production_d1。
 *
 * 写入走既有配置模式：
 *   POST /api/task-admin/backup  {action:'set_backup_policy',scopes,retention_count,minimum_free_gib,expected_version}
 *   POST /api/task-admin/backup  {action:'restore_backup_defaults',expected_version}
 * 时刻用现有 set_schedule（weekday:null）、开关用 set_enabled（均带 expected_version）。
 * 成功与失败班次及可恢复范围在原班次字段分列，这里不重复解释。
 *
 * 边界（按契约如实呈现）：
 * - 归属移交只由有权协调人确认旧班已停且无在途后登记；UI 只展示现归属与待生效日，不代切。
 * - 没有工作台归属时能预配但不可启新班。
 * - 留存仅工作台自有快照，至少保留两份。
 * - 接口缺失（row.backup 为空）时面板不渲染，卡片保持原只读。
 */
import React, {useEffect, useMemo, useState} from "react";

export type BackupScopeOption = {id: string; label: string; kind: "directory" | "database" | string};
export type BackupPolicy = {scopes: string[]; retention_count: number; minimum_free_gib: number};
export type BackupInfo = {
  owner?: "legacy" | "workbench" | string;
  pending_ownership?: null | {owner?: string; effective_day?: string; actor?: string; reason?: string};
  policy?: BackupPolicy;
  default_policy?: BackupPolicy;
  available_scopes?: BackupScopeOption[];
  space?: {available_bytes?: number | null; minimum_free_bytes?: number; warning?: boolean | null};
  configurable?: boolean;
};

const ownerLabel: Record<string, string> = {
  workbench: "工作台内置备份",
  legacy: "原备份作业（外部）",
};

const kindLabel: Record<string, string> = {
  directory: "备份目录",
  database: "数据库",
};

function formatGiB(bytes?: number | null): string {
  if (bytes == null || !Number.isFinite(bytes)) return "未知";
  return `${(bytes / (1024 ** 3)).toFixed(1)} GiB`;
}

function policyLine(policy?: BackupPolicy, options: BackupScopeOption[] = []): string {
  if (!policy) return "未登记";
  const names = (policy.scopes || []).map(id => options.find(o => o.id === id)?.label || id);
  return `${names.length ? names.join("、") : "未选择范围"} · 保留 ${policy.retention_count} 份 · 空余低于 ${policy.minimum_free_gib} GiB 告警`;
}

export function BackupPanel({
  taskId,
  backup,
  version,
  busy,
  preview,
  onDone,
}: {
  taskId: string;
  backup: BackupInfo;
  version?: number | string | null;
  busy: boolean;
  preview?: boolean;
  onDone: (message: string) => void;
}) {
  const owner = backup.owner || "";
  const isWorkbench = owner === "workbench";
  const configurable = backup.configurable === true;
  const options = useMemo(() => backup.available_scopes || [], [backup.available_scopes]);
  const [editing, setEditing] = useState(false);
  const [scopes, setScopes] = useState<string[]>(backup.policy?.scopes || []);
  const [retention, setRetention] = useState(String(backup.policy?.retention_count ?? ""));
  const [freeGiB, setFreeGiB] = useState(String(backup.policy?.minimum_free_gib ?? ""));
  const [error, setError] = useState("");
  const [localBusy, setLocalBusy] = useState(false);

  // 保存后父级整体 reload，policy/version 变化时同步表单，避免残留旧值。
  useEffect(() => {
    setScopes(backup.policy?.scopes || []);
    setRetention(String(backup.policy?.retention_count ?? ""));
    setFreeGiB(String(backup.policy?.minimum_free_gib ?? ""));
  }, [backup.policy?.scopes?.join(","), backup.policy?.retention_count, backup.policy?.minimum_free_gib, version]);

  async function post(payload: Record<string, unknown>) {
    const response = await fetch(`/api/task-admin/${encodeURIComponent(taskId)}`, {
      method: "POST",
      headers: {"Content-Type": "application/json"},
      body: JSON.stringify(payload),
    });
    const value = await response.json().catch(() => null);
    if (!response.ok) throw new Error(value?.error || `接口返回 ${response.status}`);
    return value;
  }

  async function savePolicy(event: React.FormEvent) {
    event.preventDefault();
    setError("");
    const retentionCount = Number(retention);
    const minimumFree = Number(freeGiB);
    if (!Array.isArray(scopes) || scopes.length === 0) {
      setError("请至少选择一个备份范围");
      return;
    }
    if (!Number.isInteger(retentionCount) || retentionCount < 2) {
      setError("工作台自有快照至少保留两份");
      return;
    }
    if (!Number.isFinite(minimumFree) || minimumFree < 0) {
      setError("请填写有效的空间告警阈值（GiB）");
      return;
    }
    if (preview) {
      setError("预览模式不写入备份配置。");
      return;
    }
    setLocalBusy(true);
    try {
      await post({
        action: "set_backup_policy",
        scopes,
        retention_count: retentionCount,
        minimum_free_gib: minimumFree,
        expected_version: version,
      });
      setEditing(false);
      onDone("备份范围、留存与空间告警已保存，并按接口回读确认。");
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setLocalBusy(false);
    }
  }

  async function restoreDefaults() {
    setError("");
    if (!window.confirm("恢复备份范围、时刻、留存与空间告警为默认？归属和开关保持不变。")) return;
    if (preview) {
      setError("预览模式不写入备份配置。");
      return;
    }
    setLocalBusy(true);
    try {
      await post({action: "restore_backup_defaults", expected_version: version});
      setEditing(false);
      onDone("已恢复默认备份配置（归属与开关不变），并按接口回读确认。");
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setLocalBusy(false);
    }
  }

  const pending = backup.pending_ownership || null;
  const space = backup.space || {};
  const disabled = busy || localBusy;

  return (
    <div className="ta-backup" aria-label="内置备份配置">
      <div className="ta-backup__head">
        <span className="ta-field__label">内置备份</span>
        <span className={`ta-badge ${isWorkbench ? "ta-tone--success" : "ta-tone--missing"}`}>
          {ownerLabel[owner] || (owner ? `归属 ${owner}` : "归属未登记")}
        </span>
        {pending && (
          <span className="ta-badge ta-tone--queued">
            移交{pending.owner === "workbench" ? "至工作台" : "至原作业"} · {pending.effective_day || "生效日未登记"}生效
          </span>
        )}
      </div>
      {pending && (
        <p className="dim ta-backup__pending">
          归属移交由有权协调人确认旧班已停且无在途后登记
          {pending.actor ? `（${pending.actor} 登记${pending.reason ? `：${pending.reason}` : ""}）` : ""}，本页不代切。
        </p>
      )}
      {!isWorkbench && (
        <p className="dim ta-backup__pending">
          当前备份由原作业执行。可以预先配置工作台方案，但没有工作台归属时不能开启新班；最近成功与失败班次仍按下方外部回执分列。
        </p>
      )}

      <div className="ta-backup__grid">
        <div>
          <span className="ta-field__label">备份范围与留存</span>
          <p>{policyLine(backup.policy, options)}</p>
          {backup.default_policy && (
            <p className="dim">默认：{policyLine(backup.default_policy, options)}</p>
          )}
        </div>
        <div>
          <span className="ta-field__label">磁盘空间</span>
          <p>
            可用 {formatGiB(space.available_bytes)}
            {space.minimum_free_bytes != null && ` · 告警阈值 ${formatGiB(space.minimum_free_bytes)}`}
          </p>
          {space.warning === true && <p className="ta-backup__warn" role="alert">空间低于告警阈值，请清理旧快照或调整范围。</p>}
          {space.warning === false && <p className="dim">空间高于告警阈值。</p>}
          {space.warning == null && <p className="dim">空间告警状态未读取到。</p>}
        </div>
      </div>

      {options.length > 0 && (
        <div className="ta-backup__scopes">
          <span className="ta-field__label">可备份对象</span>
          <ul>
            {options.map(option => (
              <li key={option.id}>
                <span className={`ta-backup__scope${(backup.policy?.scopes || []).includes(option.id) ? " is-on" : ""}`}>
                  {option.label}
                  <small className="dim"> {kindLabel[option.kind] || option.kind}</small>
                  {(backup.policy?.scopes || []).includes(option.id) ? " · 已选" : ""}
                </span>
              </li>
            ))}
          </ul>
        </div>
      )}

      {error && <p role="alert">{error}</p>}

      {!configurable ? (
        <p className="dim">此实例不可配置备份；正式工作台接入后此处可编辑。</p>
      ) : !editing ? (
        <div className="tabs">
          <button type="button" disabled={disabled} onClick={() => setEditing(true)}>配置备份范围与告警</button>
          <button type="button" disabled={disabled} onClick={restoreDefaults}>恢复默认</button>
        </div>
      ) : (
        <form className="ops-form ta-backup__form" onSubmit={savePolicy}>
          <fieldset>
            <legend>备份范围</legend>
            {options.map(option => (
              <label key={option.id} className="ta-backup__check">
                <input
                  type="checkbox"
                  checked={scopes.includes(option.id)}
                  onChange={event => {
                    setScopes(current =>
                      event.target.checked
                        ? [...new Set([...current, option.id])]
                        : current.filter(id => id !== option.id),
                    );
                  }}
                />
                {option.label}
                <small className="dim"> {kindLabel[option.kind] || option.kind}</small>
              </label>
            ))}
          </fieldset>
          <label>
            保留份数（至少 2 份）
            <input required type="number" min={2} step={1} value={retention} onChange={e => setRetention(e.target.value)} />
          </label>
          <label>
            空间告警阈值（GiB）
            <input required type="number" min={0} step={1} value={freeGiB} onChange={e => setFreeGiB(e.target.value)} />
          </label>
          <div className="tabs">
            <button type="submit" disabled={disabled}>保存备份配置</button>
            <button type="button" disabled={disabled} onClick={() => {setEditing(false); setError("");}}>取消</button>
            <button type="button" disabled={disabled} onClick={restoreDefaults}>恢复默认</button>
          </div>
        </form>
      )}
    </div>
  );
}
