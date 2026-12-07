import React, {useEffect, useMemo, useState} from "react";

/*
 * 增长规则编辑面板（关系业务设置）
 *
 * 契约：GET /api/task-admin/relationship-growth-policy
 *   → {version, policy, defaults, updated_at}
 * POST 同路径：
 *   {action:"save", expected_version, policy}
 *   {action:"restore_defaults", expected_version}
 *
 * policy 是初始逐值来自旧 Bot 的唯一配置。本面板只读改这一项配置，
 * 不新建时钟、不覆盖原编辑信源。保存带 expected_version 做冲突保护，
 * 保存后重新 GET 回读确认，不做本地乐观假象。
 */

type Policy = {
  topic_words?: string[];
  topic_contains?: string[];
  verified_required?: boolean;
  short_reply_max?: number;
  marked_reply_max?: number;
  reply_markers?: string[];
  exclude_handle_parts?: string[];
  sample_limit?: number;
  min_samples?: number;
  min_reply_percent?: number;
  recent_days?: number;
  condition_join?: "any" | "all";
  frequency_by_days?: {replies?: number; distinct?: number};
  frequency_by_peers?: {replies?: number; distinct?: number};
};

type PolicyResponse = {
  version?: number | string;
  policy?: Policy;
  defaults?: Policy;
  updated_at?: string;
};

function listToText(list?: string[]) {
  return (list || []).join("\n");
}

function textToList(text: string) {
  return text.split("\n").map(line => line.trim()).filter(Boolean);
}

const wordGroups = [
  {key:"topic_words", label:"主题词 · 完整词", legacyLabel:"主题词 · 词边界", hint:"按完整词匹配主题"},
  {key:"topic_contains", label:"主题词 · 包含词", legacyLabel:"主题词 · 子串", hint:"只要文本包含就命中"},
  {key:"reply_markers", label:"回复标记", hint:"用于识别简短回复"},
  {key:"exclude_handle_parts", label:"排除账号名片段", hint:"账号名包含这些片段就排除"},
] as const;
type WordGroup = typeof wordGroups[number];

function WordLists({policy, disabled, onChange, onEditing}: {
  policy: Policy;
  disabled: boolean;
  onChange: (patch: Partial<Policy>) => void;
  onEditing: (editing: boolean) => void;
}) {
  const [editor, setEditor] = useState<{group: WordGroup; text: string} | null>(null);
  function finish(apply: boolean) {
    if (!editor) return;
    if (apply) {
      const words = textToList(editor.text);
      if (listToText(words) !== listToText(policy[editor.group.key])) onChange({[editor.group.key]: words});
    }
    setEditor(null);
    onEditing(false);
  }
  return <section className="gp-words" aria-label="关键词">
    <h3>关键词</h3>
    <div className="gp-word-list">
      {wordGroups.map(group => {
        const words = policy[group.key] || [];
        const active = editor?.group.key === group.key;
        return <div className="gp-word-row" key={group.key}>
          <div className="gp-word-label"><strong>{group.label}</strong><small className="dim">{group.hint}</small></div>
          <div className="gp-word-values">{words.length ? words.map((word, i) =>
            <span key={i}>{word}{i < words.length - 1 && <span className="gp-word-separator" aria-hidden="true"> · </span>}</span>
          ) : <span className="dim">未设置</span>}</div>
          <div className="gp-word-action"><small className="dim">{words.length} 条</small>
            <button type="button" className="link-button" aria-label={"编辑"+group.label} aria-expanded={active} disabled={disabled || !!editor} onClick={() => {setEditor({group,text:listToText(words)});onEditing(true)}}>编辑</button>
          </div>
          {active && <div className="gp-word-editor">
            <label>{group.label}<small className="dim">每行一条，可直接粘贴多行。</small>
              <textarea autoFocus spellCheck={false} rows={8} value={editor.text} onChange={event => setEditor({group,text:event.target.value})}/>
            </label>
            <div className="gp-actions"><button type="button" onClick={() => finish(true)}>应用到草稿</button><button type="button" onClick={() => finish(false)}>取消</button><small className="dim">应用后还需保存规则。</small></div>
          </div>}
        </div>;
      })}
    </div>
  </section>;
}

function num(value: string, fallback: number | undefined) {
  if (value.trim() === "") return fallback;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : fallback;
}

function zhTime(value?: string) {
  if (!value) return "—";
  const ms = Date.parse(value);
  if (!Number.isFinite(ms)) return value;
  return new Date(ms).toLocaleString("zh-CN", {
    timeZone: "Asia/Shanghai",
    hour12: false,
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function ListField({label, hint, value, onChange, disabled}: {
  label: string;
  hint?: string;
  value: string[];
  onChange: (next: string[]) => void;
  disabled?: boolean;
}) {
  const [editing,setEditing]=useState<string|null>(null);
  return (
    <label className="gp-field gp-field--list">
      <span className="gp-field__label">{label}</span>
      <textarea
        rows={Math.min(6, Math.max(2, value.length + 1))}
        value={editing??listToText(value)}
        disabled={disabled}
        onChange={event => {setEditing(event.target.value);onChange(textToList(event.target.value))}}
        onBlur={()=>setEditing(null)}
      />
      {hint && <small className="dim">{hint} · 每行一条</small>}
    </label>
  );
}

function NumField({label, accessibleLabel, unit, value, onChange, disabled, step, min}: {
  label: string;
  accessibleLabel?: string;
  unit?: string;
  value: number | undefined;
  onChange: (next: number | undefined) => void;
  disabled?: boolean;
  step?: number;
  min?: number;
}) {
  return (
    <label className="gp-field">
      <span className="gp-field__label">{label}</span>
      <span className="gp-field__value"><input
        type="number"
        aria-label={accessibleLabel}
        value={value ?? ""}
        step={step ?? 1}
        min={min}
        disabled={disabled}
        onChange={event => onChange(num(event.target.value, undefined))}
      />
      {unit && <small className="dim">{unit}</small>}</span>
    </label>
  );
}

export function GrowthPolicyPanel({preview, initialData, collapsible=true}: {preview?: boolean; initialData?: PolicyResponse; collapsible?: boolean}) {
  const [data, setData] = useState<PolicyResponse | undefined>(initialData);
  const [draft, setDraft] = useState<Policy>({});
  const [open, setOpen] = useState(false);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [dirty, setDirty] = useState(false);
  const [wordEditing, setWordEditing] = useState(false);

  function applyData(next: PolicyResponse) {
    setData(next);
    setDraft(JSON.parse(JSON.stringify(next.policy || {})));
    setDirty(false);
  }

  async function load() {
    if (preview) {
      if (initialData) applyData(initialData);
      return;
    }
    setLoading(true);
    setError("");
    try {
      const response = await fetch("/api/task-admin/relationship-growth-policy", {cache: "no-store"});
      if (!response.ok) throw new Error("接口返回 " + response.status);
      applyData(await response.json());
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [preview]);

  function update(patch: Partial<Policy>) {
    setDraft(current => ({...current, ...patch}));
    setDirty(true);
  }

  function updateNested(key: "frequency_by_days" | "frequency_by_peers", field: "replies" | "distinct", value: number | undefined) {
    setDraft(current => ({
      ...current,
      [key]: {...(current[key] || {}), [field]: value},
    }));
    setDirty(true);
  }

  async function post(body: any) {
    if (preview) {
      setMessage("预览模式不写入规则。");
      return;
    }
    setBusy(true);
    setMessage("");
    setError("");
    try {
      const response = await fetch("/api/task-admin/relationship-growth-policy", {
        method: "POST",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify(body),
      });
      const text = await response.text();
      let parsed: any = null;
      try { parsed = text ? JSON.parse(text) : null; } catch { parsed = null; }
      if (!response.ok) throw new Error(parsed?.error || `保存失败 ${response.status}`);
      await load();
    } catch (err) {
      setError((err as Error).message);
      throw err;
    } finally {
      setBusy(false);
    }
  }

  async function save() {
    try {
      await post({action: "save", expected_version: data?.version, policy: draft});
      setMessage("增长规则已保存，并已按接口回读确认。");
    } catch { /* error already set */ }
  }

  async function restoreDefaults() {
    try {
      await post({action: "restore_defaults", expected_version: data?.version});
      setMessage("已恢复旧 Bot 初始值，并已按接口回读确认。");
    } catch { /* error already set */ }
  }

  const version = data?.version;
  const join = draft.condition_join === "all" ? "all" : "any";
  const conditions: [string, React.ReactNode, React.ReactNode][] = [
    ["回复识别",
      <NumField label="短回复上限" unit="字符" value={draft.short_reply_max} disabled={busy} min={0} onChange={next => update({short_reply_max: next})} />,
      <NumField label="带标记回复上限" unit="字符" value={draft.marked_reply_max} disabled={busy} min={0} onChange={next => update({marked_reply_max: next})} />],
    ["采样规模",
      <NumField label="采样上限" unit="条" value={draft.sample_limit} disabled={busy} min={0} onChange={next => update({sample_limit: next})} />,
      <NumField label="最小样本数" unit="条" value={draft.min_samples} disabled={busy} min={0} onChange={next => update({min_samples: next})} />],
    ["回复活跃度",
      <NumField label="最小回复占比" unit="%" value={draft.min_reply_percent} disabled={busy} min={0} onChange={next => update({min_reply_percent: next})} />,
      <NumField label="最近天数" unit="天" value={draft.recent_days} disabled={busy} min={0} onChange={next => update({recent_days: next})} />],
    ["筛选逻辑",
      <label className="gp-check"><input type="checkbox" checked={draft.verified_required === true} disabled={busy}
        onChange={event => update({verified_required: event.target.checked})}/><span>需要验证账号</span></label>,
      <label className="gp-field gp-field--inline"><span className="gp-field__label">频控条件组合</span>
        <select aria-label="频控条件组合" value={join} disabled={busy} onChange={event => update({condition_join: event.target.value as "any" | "all"})}>
          <option value="any">任一命中</option><option value="all">全部满足</option>
        </select></label>],
    ["按天频控",
      <NumField label={collapsible?"按天频控 · 回复数":"回复数"} accessibleLabel="按天频控 · 回复数" unit="条" value={draft.frequency_by_days?.replies} disabled={busy} min={0} onChange={next => updateNested("frequency_by_days", "replies", next)} />,
      <NumField label={collapsible?"按天频控 · 去重天数":"去重天数"} accessibleLabel="按天频控 · 去重天数" unit="天" value={draft.frequency_by_days?.distinct} disabled={busy} min={0} onChange={next => updateNested("frequency_by_days", "distinct", next)} />],
    ["按对象频控",
      <NumField label={collapsible?"按对象频控 · 回复数":"回复数"} accessibleLabel="按对象频控 · 回复数" unit="条" value={draft.frequency_by_peers?.replies} disabled={busy} min={0} onChange={next => updateNested("frequency_by_peers", "replies", next)} />,
      <NumField label={collapsible?"按对象频控 · 去重对象数":"去重对象数"} accessibleLabel="按对象频控 · 去重对象数" unit="个" value={draft.frequency_by_peers?.distinct} disabled={busy} min={0} onChange={next => updateNested("frequency_by_peers", "distinct", next)} />],
  ];

  return (
    <section className="gp" aria-label="增长规则">
      <div className="gp__head">
        <div>
          <h2>增长规则</h2>
          <p className="dim">关系业务的关注/回复判定配置，初始逐值来自旧 Bot。修改会影响后续复核，不会改动历史回执。</p>
        </div>
        <div className="gp__meta">
          {version !== undefined && <span className="dim">版本 {String(version)}</span>}
          {data?.updated_at && <span className="dim">更新 {zhTime(data.updated_at)}</span>}
          {collapsible && <button type="button" className="ta-mini" aria-expanded={open} onClick={() => setOpen(current => !current)}>
            {open ? "收起" : "展开编辑"}
          </button>}
        </div>
      </div>

      {error && <p role="alert" className="ta-alert">{error}</p>}
      {message && <p role="status" className="ta-statusline">{message}</p>}
      {loading && <p className="dim">正在读取增长规则…</p>}
      {!loading && !data && !error && !preview && (
        <p className="dim">增长规则接口尚未接入；待后端就绪后此处可读写。</p>
      )}

      {(!collapsible || open) && data && (
        <div className="gp__body">
          {collapsible ? <div className="gp-grid">{wordGroups.map(group =>
            <ListField key={group.key} label={"legacyLabel" in group?group.legacyLabel:group.label} hint={group.hint} value={draft[group.key] || []} disabled={busy}
              onChange={next => update({[group.key]:next})}/>
          )}</div> : <WordLists policy={draft} disabled={busy} onChange={update} onEditing={setWordEditing}/>}

          {collapsible ? <div className="gp-grid gp-grid--nums">{conditions.map(([group,left,right]) =>
            <React.Fragment key={group}>{left}{right}</React.Fragment>
          )}</div> : <section aria-label="判定条件">
            <h3 className="gp-section-title">判定条件</h3>
            <table className="rel-grid gp-conditions" aria-label="判定条件">
              <colgroup><col/><col/><col/></colgroup>
              <thead><tr><th scope="col">类别</th><th colSpan={2}>条件与设置</th></tr></thead>
              <tbody>{conditions.map(([group,left,right]) => <tr key={group}>
                <th scope="row">{group}</th><td>{left}</td><td>{right}</td>
              </tr>)}</tbody>
            </table>
          </section>}

          <div className="gp-actions">
            <button type="button" className="gp-save" disabled={busy || wordEditing || !dirty || preview} onClick={save}>
              {busy ? "保存中…" : dirty ? "保存规则" : "已是最新"}
            </button>
            <button type="button" disabled={busy || wordEditing || !dirty} onClick={() => {if (data) applyData(data);}}>放弃改动</button>
            <button type="button" className="gp-restore" disabled={busy || wordEditing || preview} onClick={restoreDefaults}>恢复旧 Bot 初始值</button>
            {dirty && <span className="dim">有未保存的改动</span>}
          </div>
        </div>
      )}
    </section>
  );
}

export default GrowthPolicyPanel;
