import React, {useEffect, useMemo, useState} from "react";

/*
 * 浏览器与窗口分配设置（前端）
 *
 * 数据契约：GET/POST /api/browser-routing。
 * - POST body {lane,engine,strategy,profile_lane?,group?}；engine 当前仅 auto/firefox。
 * - shared 需同组同 profile：统计业务共用统计组（video-metrics）；站主最新裁定发布类（x-short/
 *   x-article）也可加入共享组（共同已登记 profile，推荐组 yangmao-work）。是否允许由后端校验，
 *   409 原样显示原因，前端不预置假限制。exclusive 用本业务 profile，不传 group。
 * - 窗口分配（strategy）与一次操作锁什么（lock_scope）是两件事：不新增 strategy、不 POST lock_scope。
 *   GET 的 recommended.lock_scope（draft_tab/platform_tab/window）只是目标提示，不是生效能力。
 *   发布行因此分开「当前：专窗」与「目标：只锁本稿标签，尚未接入」，不提供假开关。
 * - 冲突不排队、保存失败保留原配置；仅占用冲突（在办窗口）提示「使用中，请空闲后重新保存」，
 *   其他 409 按服务端具体原因原样显示，不都写成占用。
 * - configured 为空时区分「沿用原专窗」（existing_profile_registered）与「未配置」；有配置不等于跑通。
 */

export type Discovered = {
  engine: string;
  installed: boolean;
  executable?: string | null;
  can_launch_managed?: boolean;
  managed_adapter?: string | null;
};

/*
 * 三浏览器桌面契约（GET/PUT /api/browser-routing/desktop）：
 * - default 是全局默认（缺省 chrome）；overrides 按业务 lane 覆盖；engine null 恢复默认。
 * - 打开只发生在「生效浏览器」上：所选浏览器未安装/未找到时不会静默改用其他浏览器，
 *   前端因此明确显示「未安装/未找到」并禁止打开，而不是悄悄换引擎。
 * - recent_open_requests 只是「已发出打开请求」的回执，不代表已登录账号或已看到编辑框；
 *   已核对的账号/编辑框来自人工具名回读（desktop_observations），两处分开显示。
 */
export type DesktopAvailable = {engine: string; installed: boolean};
export type DesktopOpenRequest = {
  id: number;
  task: number | null;
  lane: string;
  engine: string;
  requested_at: string;
  state: string;
  page_verified?: boolean;
  account_verified?: boolean;
};
export type DesktopSettings = {
  default: string;
  overrides: Record<string, string>;
  available: DesktopAvailable[];
  recent_open_requests: DesktopOpenRequest[];
};

export type RouteRow = {
  lane: string;
  label: string;
  platform_tab?: {key?: string; entry?: string} | null;
  recommended?: {engine?: string; strategy?: string; group?: string | null; lock_scope?: string} | null;
  configured?: {engine?: string; strategy?: string; group?: string | null; profile_lane?: string; updated_at?: string} | null;
  operational_status?: string | null;
  existing_profile_registered?: boolean;
  active_original_slot?: boolean;
  effective?: string;
  manual_targets?: {id:string;label:string}[];
  desktop_open?: {engine?: string; available?: boolean} | null;
};

export type BrowserRoutingData = {
  discovered: Discovered[];
  routes: RouteRow[];
  scope?: string;
  existing_profile_migration?: boolean;
  desktop?: DesktopSettings;
};

/*
 * 共享组的 owner（组凭据绑定的业务 lane）。
 * 同一组内各成员 configured.profile_lane 指向同一条 lane——那就是组的 owner，
 * 其受控 profile 承载整组的登录态。新成员加入既有组时，POST 的 profile_lane 必须
 * 提交 owner 的 lane（后端据此复用组凭据），而不是提交自己的 lane；否则后端会因
 * 「该 lane 未在组内登记」而拒绝。组内还没有任何已配置成员时为空组，由操作者从
 * 已登记 profile 的业务里挑一个当 owner（不复制凭据，凭据本就在后端）。
 */
function groupOwner(routes: RouteRow[], group: string): string | null {
  if (!group) return null;
  const members = routes.filter(r => r.configured?.strategy === "shared" && r.configured?.group === group);
  if (!members.length) return null;
  // 取成员配置的 profile_lane 的众数；正常情况下全组一致。
  const counts = new Map<string, number>();
  for (const m of members) {
    const pl = m.configured?.profile_lane;
    if (pl) counts.set(pl, (counts.get(pl) || 0) + 1);
  }
  let best: string | null = null;
  let bestN = 0;
  for (const [pl, n] of counts) {
    if (n > bestN) {
      best = pl;
      bestN = n;
    }
  }
  return best;
}

// 组内已登记受控 profile 的业务 lane 列表（空组选 owner 用）。
function registeredLanes(routes: RouteRow[]): string[] {
  return routes.filter(r => r.existing_profile_registered).map(r => r.lane);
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
    const err: any = new Error(value?.error || `接口返回 ${response.status}`);
    err.status = response.status;
    throw err;
  }
  return value as T;
}

const ENGINE_LABEL: Record<string, string> = {
  firefox: "Firefox",
  edge: "Edge",
  chrome: "Chrome",
  brave: "Brave",
};

/*
 * 业务页面手动打开入口。
 * 生效浏览器来自 desktop_open（业务覆盖 → 全局默认，后端已解析）；
 * 操作者可为本次打开另选 Chrome/Edge/Firefox（POST 带 engine，优先于设置）。
 * 生效浏览器未安装/未找到时禁止打开并明说——后端同样不做静默回退。
 * 打开回执（open_requested/launch_failed）只表示「已发出打开请求」，
 * 不代表已登录账号或已看到目标页面。
 */
function ManualBusinessTargets({row,disabled,installed}:{row:RouteRow;disabled:boolean;installed:Record<string,boolean>}){
  const targets=row.manual_targets||[];
  const effective=row.desktop_open?.engine||"";
  const [selected,select]=useState(targets[0]?.id||"");
  const [engineChoice,setEngineChoice]=useState("");
  useEffect(()=>{setEngineChoice(effective)},[effective]);
  const [busy,setBusy]=useState(false);
  const [status,setStatus]=useState("");
  const [failed,setFailed]=useState(false);
  if(!targets.length)return null;
  const engineMissing=effective?installed[effective]===false:false;
  const noEngine=!effective;
  const cannotOpen=disabled||busy||!selected||noEngine||engineMissing;
  async function open(){
    setBusy(true);setStatus("");setFailed(false);
    try {
      const reply=await requestJson<{state?:string;engine?:string}>("/api/browser-routing/open",{method:"POST",headers:{"Content-Type":"application/json"},
        body:JSON.stringify({lane:row.lane,target:selected,engine:engineChoice||undefined})});
      const engineLabel=ENGINE_LABEL[reply.engine||engineChoice]||reply.engine||engineChoice;
      setStatus(reply.state==="open_requested"
        ?`已请求 ${engineLabel} 打开，请在浏览器里核对页面和登录账号。这只是打开请求，不代表已登录或已看到目标页面。`
        :"打开请求未发出成功，请核对浏览器状态后重试。");
    } catch(e){setFailed(true);setStatus((e as Error).message)}
    finally{setBusy(false)}
  }
  return <div className="br-row__form">
    {targets.length>1&&<label className="br-field"><span>业务来源</span>
      <select value={selected} onChange={e=>select(e.target.value)} disabled={disabled||busy}>
        {targets.map(t=><option key={t.id} value={t.id}>{t.label}</option>)}
      </select>
    </label>}
    <label className="br-field"><span>本次浏览器</span>
      <select value={engineChoice} onChange={e=>setEngineChoice(e.target.value)} disabled={disabled||busy||!effective}>
        {["chrome","edge","firefox"].map(engine=>
          <option key={engine} value={engine}>{ENGINE_LABEL[engine]}{engine===effective?"（生效）":""}{installed[engine]===false?" · 未安装":""}</option>)}
      </select>
    </label>
    <div className="br-field br-field--action">
      <span>打开</span>
      <button type="button" disabled={cannotOpen} onClick={()=>void open()}>
        {engineMissing?`${ENGINE_LABEL[effective]} 未找到`:`用 ${ENGINE_LABEL[engineChoice]||engineChoice||"默认浏览器"} 打开`}
      </button>
    </div>
    {noEngine&&<small className="dim">该业务未提供桌面打开入口。</small>}
    {engineMissing&&<small className="br-warn">生效浏览器 {ENGINE_LABEL[effective]} 未安装或未找到；不会静默改用其他浏览器，可在上方改业务指定后重试。</small>}
    {status&&<small role={failed?"alert":"status"}>{status}</small>}
  </div>;
}

// 是否为统计业务（platform_tab 存在即统计专窗）。
function isMetrics(row: RouteRow) {
  return Boolean(row.platform_tab);
}

// 是否为发布类业务（short/article）。发布行需要「当前专窗 / 目标只锁本稿标签」的区分。
function isPublishLane(lane: string) {
  return lane === "x-short" || lane === "x-article";
}

// 占用冲突识别：仅当服务端文案指在办窗口占用时，才显示「使用中，请空闲后重新保存」。
function isOccupiedConflict(message: string) {
  return /原占用|在办|占用|释放后再保存/.test(message);
}

// 行的当前生效状态（展示用，决定徽标与是否可编辑）。
type RowState =
  | "occupied"          // 占用中（在办窗口），不可编辑
  | "configured"        // 已配置
  | "existing_profile"  // 沿用原专窗（有登记 profile 但未配置路由）
  | "not_configured";   // 未配置

function rowState(row: RouteRow): RowState {
  if (row.active_original_slot) return "occupied";
  if (row.configured) return "configured";
  if (row.existing_profile_registered) return "existing_profile";
  return "not_configured";
}

const STATE_LABEL: Record<RowState, string> = {
  occupied: "占用中",
  configured: "已配置",
  existing_profile: "沿用原专窗",
  not_configured: "未配置",
};

// 编辑草稿：每行本地的待保存值。
type Draft = {
  engine: string;
  strategy: "shared" | "exclusive" | "normal";
  group: string;
  dirty: boolean;
};

function initialDraft(row: RouteRow): Draft {
  const cfg = row.configured;
  const rec = row.recommended;
  const metrics = isMetrics(row);
  return {
    engine: cfg?.engine || rec?.engine || "auto",
    strategy: (cfg?.strategy as Draft["strategy"]) || (rec?.strategy as Draft["strategy"]) || (metrics ? "shared" : "exclusive"),
    group: cfg?.group || rec?.group || (metrics ? "video-metrics" : ""),
    dirty: false,
  };
}

/*
 * 发布行的「当前」实际状态文案。按 effective/configured/operational_status/active_original_slot
 * 如实推导，不写死「专窗」：
 * - 在办原单占用（active_original_slot）：在办原单沿用其当前形态（看 configured）。
 * - 已配置共享组：共享业务窗（组名），锁粒度按 operational_status 是否真接管区分。
 * - 已配置独占：独占专窗。
 * - 有登记 profile 但未配置：已登记受控窗口，尚未分配。
 * - 否则未配置。
 * 「目标」来自 recommended（lock_scope/strategy/group），仅为后端给出的建议，不是已生效能力，
 * 因此单独标注「目标（推荐，未生效）」避免与当前状态混淆。
 */
function publishCurrentState(row: RouteRow): string {
  const cfg = row.configured;
  const sharedCandidate = row.operational_status === "shared_workbench_candidate";
  const sharedLocalOnly = row.operational_status === "shared_local_verification_only";
  if (row.active_original_slot) {
    if (cfg?.strategy === "shared") {
      return `在办原单沿用共享业务窗（组 ${cfg.group || "?"}）`;
    }
    return "在办原单沿用专窗";
  }
  if (cfg?.strategy === "shared") {
    if (sharedCandidate) return `共享业务窗，只锁本稿标签（组 ${cfg.group || "?"}，候选已接入）`;
    if (sharedLocalOnly) return `共享业务窗（组 ${cfg.group || "?"}），仅本机样页验证`;
    return `共享业务窗（组 ${cfg.group || "?"}）`;
  }
  if (cfg?.strategy === "exclusive") return "独占专窗";
  if (row.existing_profile_registered) return "已登记受控窗口，尚未分配";
  return "未配置";
}

function lockScopeLabel(lockScope?: string): string {
  if (lockScope === "platform_tab") return "只锁平台标签";
  if (lockScope === "draft_tab") return "只锁本稿标签";
  if (lockScope === "window") return "整窗独占";
  return "只锁本稿标签";
}

/*
 * 「默认浏览器与业务指定」区块（PUT /api/browser-routing/desktop）。
 * 生效规则：业务指定（override）优先于全局默认；没有业务指定就用全局默认；
 * 「跟随全局」即删除该业务的指定（engine: null）。保存后核对回读再报成功。
 */
function DesktopSettingsPanel({
  desktop,
  lanes,
  laneLabels,
  onSaved,
  preview,
}: {
  desktop: DesktopSettings;
  lanes: string[];
  laneLabels: Record<string, string>;
  onSaved: (updated: DesktopSettings) => void;
  preview?: boolean;
}) {
  const installed: Record<string, boolean> = {};
  for (const entry of desktop.available || []) installed[entry.engine] = entry.installed;
  const engineOptions = ["chrome", "edge", "firefox"];

  async function savePreference(scope: string, engine: string | null): Promise<string> {
    if (preview) throw new Error("预览模式不写入，仅演示。");
    const result = await requestJson<DesktopSettings>("/api/browser-routing/desktop", {
      method: "PUT",
      headers: {"Content-Type": "application/json"},
      body: JSON.stringify({scope, engine}),
    });
    // 保存后核回读：删指定要真的消失，改默认/指定要真的等于所选，否则不算成功。
    const applied = scope === "global"
      ? result.default === engine
      : engine === null
        ? !(scope in (result.overrides || {}))
        : (result.overrides || {})[scope] === engine;
    onSaved(result);
    if (!applied) throw new Error("保存后回读与预期不一致，请重新读取核对实际生效浏览器。");
    return engine === null ? "已恢复跟随全局默认。" : `已保存，${ENGINE_LABEL[engine] || engine} 即刻生效。`;
  }

  function PreferenceRow({scope, label, current}: {scope: string; label: string; current: string}) {
    const isOverrideRow = scope !== "global";
    // 无指定的业务行初始显示「跟随全局默认」；全局行直接显示当前默认浏览器。
    const initial = isOverrideRow ? (current || "default") : current;
    const [choice, setChoice] = useState(initial);
    const [busy, setBusy] = useState(false);
    const [message, setMessage] = useState<{kind: "ok" | "err"; text: string} | null>(null);
    useEffect(() => { setChoice(initial); }, [initial]);
    const value = isOverrideRow ? (choice === "default" ? "default" : choice) : choice;
    const dirty = value !== initial;
    async function save() {
      setBusy(true); setMessage(null);
      try {
        const text = await savePreference(scope, isOverrideRow && value === "default" ? null : value);
        setMessage({kind: "ok", text});
      } catch (e) {
        setMessage({kind: "err", text: (e as Error).message});
      } finally {
        setBusy(false);
      }
    }
    return (
      <div className="br-prefrow">
        <div className="br-prefrow__name">
          <b>{label}</b>
          {scope !== "global" && <code>{scope}</code>}
        </div>
        <select value={value} disabled={busy} onChange={e => { setChoice(e.target.value); setMessage(null); }}>
          {isOverrideRow && <option value="default">跟随全局默认</option>}
          {engineOptions.map(engine => (
            <option key={engine} value={engine}>
              {ENGINE_LABEL[engine]}{installed[engine] === false ? " · 未安装" : ""}
            </option>
          ))}
        </select>
        <button type="button" className="br-save" disabled={busy || !dirty || Boolean(preview)} onClick={() => void save()}>
          {busy ? "保存中…" : "保存"}
        </button>
        {message && <small role={message.kind === "err" ? "alert" : "status"}>{message.text}</small>}
      </div>
    );
  }

  // 展示所有支持桌面打开入口的业务（X 短帖/长文/采集、X 关系复核、四个统计平台），
  // 未指定的显示「跟随全局默认」，可以直接下拉改成指定浏览器。
  const present = lanes.map(lane => ({lane, current: (desktop.overrides || {})[lane] || ""}));

  const stateLabel = (state: string) =>
    state === "open_requested" ? "已发出打开请求" :
    state === "launch_failed" ? "启动失败" :
    state === "dispatching" ? "正在请求" : state;

  return (
    <section className="br-group" aria-label="默认浏览器与业务指定">
      <h2>默认浏览器与业务指定</h2>
      <p className="dim">
        打开业务页面只用生效浏览器：业务指定优先于全局默认，未指定的业务跟随全局。
        所选浏览器未安装时不会改用其他浏览器，需要重新指定或先安装。
      </p>
      <PreferenceRow scope="global" label="全局默认浏览器" current={desktop.default || "chrome"} />
      {present.map(row => (
        <PreferenceRow key={row.lane} scope={row.lane} label={laneLabels[row.lane] || row.lane} current={row.current} />
      ))}

      <div className="br-opens">
        <h3>最近打开请求</h3>
        <p className="dim">只是「已发出打开请求」的回执，不代表已登录账号或已看到编辑框；已核对的账号与编辑框以具名回读为准。</p>
        {(desktop.recent_open_requests || []).length === 0 && <p className="dim">还没有打开请求。</p>}
        {(desktop.recent_open_requests || []).length > 0 && (
          <table className="br-openstable">
            <thead>
              <tr><th>时间</th><th>业务</th><th>浏览器</th><th>请求状态</th><th>账号/页面核实</th></tr>
            </thead>
            <tbody>
              {desktop.recent_open_requests.map(req => (
                <tr key={req.id}>
                  <td>{new Date(req.requested_at).toLocaleString("zh-CN", {timeZone: "Asia/Shanghai", hour12: false})}</td>
                  <td>{laneLabels[req.lane] || req.lane}{req.task ? ` · 单 #${req.task}` : ""}</td>
                  <td>{ENGINE_LABEL[req.engine] || req.engine}</td>
                  <td>{stateLabel(req.state)}</td>
                  <td>{req.account_verified || req.page_verified ? "有已核回读" : "未核实"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}

function DiscoveredBar({discovered}: {discovered: Discovered[]}) {
  return (
    <div className="br-engines" aria-label="已安装浏览器">
      {discovered.map(d => {
        const usable = d.installed && d.can_launch_managed;
        const found = d.installed;
        return (
          <div key={d.engine} className={`br-engine ${usable ? "br-engine--usable" : ""}`}>
            <b>{ENGINE_LABEL[d.engine] || d.engine}</b>
            {usable
              ? <span className="br-badge br-badge--use">可用于分配</span>
              : found
                ? <span className="br-badge br-badge--found">仅发现，不可分配</span>
                : <span className="br-badge br-badge--missing">未安装</span>}
            {usable && d.managed_adapter && <small>{d.managed_adapter}</small>}
          </div>
        );
      })}
    </div>
  );
}

function RowCard({
  row,
  draft,
  occupied,
  routes,
  onChange,
  onSave,
  saving,
  preview,
  message,
  installed,
}: {
  row: RouteRow;
  draft: Draft;
  occupied: boolean;
  routes: RouteRow[];
  onChange: (patch: Partial<Draft>) => void;
  onSave: () => void;
  saving: boolean;
  preview?: boolean;
  message?: {kind: "ok" | "err"; text: string} | null;
  installed: Record<string,boolean>;
}) {
  const state = rowState(row);
  const publish = isPublishLane(row.lane);
  const disabled = occupied || saving;
  // shared 是否可行由后端校验（同组同 profile、登记等），不在前端预置业务限制；
  // 不可行时后端 409，原样显示原因。这样发布类在站主新裁定下也能加入共享组。
  const lockScope = row.recommended?.lock_scope;
  const recGroup = row.recommended?.group || null;
  // 当前 draft 目标组的 owner；空组（无已配置成员）时提示可从已登记 profile 挑 owner。
  const targetGroup = draft.strategy === "shared" ? draft.group.trim() : "";
  const owner = targetGroup ? groupOwner(routes, targetGroup) : null;
  const groupHasMembers = targetGroup
    ? routes.some(r => r.configured?.strategy === "shared" && r.configured?.group === targetGroup)
    : false;
  if(row.operational_status==="normal_firefox") {
    const available=row.effective==="normal_firefox";
    return <div className="br-row" data-lane={row.lane}>
      <div className="br-row__head"><b>{row.label}</b><span className="br-state">{available?"默认使用":"未找到 Firefox"}</span></div>
      <p>平时使用的 Firefox · 默认配置 · 新标签</p>
      <p className="dim">{publish?"从发布单打开具体稿件。":row.lane==="x-follow"||row.lane==="x-unfollow"?"从复核单打开具体对象。":row.lane==="x-nightly"?"夜审查本地台账，不打开浏览器。":"打开已登记的业务页面，在 Firefox 核对。"}</p>
      <ManualBusinessTargets row={row} disabled={Boolean(preview)||!available||saving} installed={installed}/>
      <button type="button" className="br-save" disabled={saving||!available||row.configured?.strategy==="normal"}
        onClick={onSave}>{row.configured?.strategy==="normal"?"已选择":saving?"保存中…":"使用平时的 Firefox"}</button>
      {message&&<p role={message.kind==="err"?"alert":"status"}>{message.text}</p>}
    </div>;
  }
  return (
    <div className={`br-row ${occupied ? "br-row--occupied" : ""}`} data-lane={row.lane}>
      <div className="br-row__head">
        <div className="br-row__name">
          <b>{row.label}</b>
          <code>{row.lane}</code>
        </div>
        <span className={`br-state br-state--${state}`}>{STATE_LABEL[state]}</span>
      </div>

      {publish && (
        <div className="br-publish-note">
          <span><b>当前：</b>{publishCurrentState(row)}</span>
          <span className="dim">
            <b>目标（推荐，未生效）：</b>
            {lockScopeLabel(lockScope)}
            {row.recommended?.strategy === "shared" && recGroup ? `，共享组 ${recGroup}` : ""}
          </span>
        </div>
      )}

      <div className="br-row__form">
        <label className="br-field">
          <span>浏览器</span>
          <select
            value={draft.engine}
            disabled={disabled}
            onChange={e => onChange({engine: e.target.value, dirty: true})}
          >
            <option value="auto">自动匹配</option>
            <option value="firefox">Firefox</option>
          </select>
        </label>

        <div className="br-field">
          <span>窗口策略</span>
          <div className="br-seg" role="group" aria-label={`${row.label}窗口策略`}>
            <button
              type="button"
              aria-pressed={draft.strategy === "shared"}
              disabled={disabled}
              onClick={() => onChange({strategy: "shared", dirty: true})}
            >共享窗口</button>
            <button
              type="button"
              aria-pressed={draft.strategy === "exclusive"}
              disabled={disabled}
              onClick={() => onChange({strategy: "exclusive", dirty: true})}
            >独占窗口</button>
          </div>
        </div>

        <label className="br-field">
          <span>共享组</span>
          <input
            value={draft.group}
            disabled={disabled || draft.strategy !== "shared"}
            placeholder={draft.strategy === "shared" ? "如 video-metrics" : "独占无需组"}
            onChange={e => onChange({group: e.target.value, dirty: true})}
          />
          {draft.strategy === "shared" && targetGroup && (
            <small className="br-group-hint dim">
              {owner
                ? `该组已绑定 ${owner} 的受控窗口，加入即复用其登录态`
                : groupHasMembers
                  ? "该组已有成员但未解析出绑定窗口"
                  : "空组：保存时以本业务已登记 profile 作为组凭据（不复制凭据）"}
            </small>
          )}
        </label>

        <div className="br-field br-field--action">
          <span>生效</span>
          {occupied ? (
            <em className="br-warn">使用中，请空闲后重新保存</em>
          ) : (
            <button type="button" className="br-save" disabled={!draft.dirty || saving} onClick={onSave}>
              {saving ? "保存中…" : "保存"}
            </button>
          )}
        </div>
      </div>

      {row.configured && (
        <p className="br-current dim">
          当前配置：{row.configured.strategy === "shared" ? "共享窗口" : "独占窗口"} · {ENGINE_LABEL[row.configured.engine || ""] || row.configured.engine || "自动"}
          {row.configured.group ? ` · 组 ${row.configured.group}` : ""}
          {row.configured.profile_lane ? ` · 配置 ${row.configured.profile_lane}` : ""}
          {row.operational_status === "shared_workbench_candidate"
            ? " · 发布/统计候选已接入"
            : row.operational_status === "shared_local_verification_only"
              ? " · 仅本机样页验证，未正式接管"
              : ""}
        </p>
      )}
      {!row.configured && row.existing_profile_registered && !occupied && (
        <p className="br-current dim">已登记受控窗口，尚未配置分配；登记不等于已跑通。</p>
      )}
      {!row.configured && !row.existing_profile_registered && (
        <p className="br-current dim">未配置；需先由原入口登记受控 Firefox profile 才能保存分配。</p>
      )}

      <ManualBusinessTargets row={row} disabled={Boolean(preview)||saving||!row.desktop_open?.engine} installed={installed}/>

      {message && (
        <p className={`br-msg br-msg--${message.kind}`} role={message.kind === "err" ? "alert" : "status"}>{message.text}</p>
      )}
    </div>
  );
}

export function BrowserRouting({initialData, preview, focus, apiBase = "/api/browser-routing"}: {
  focus?:string;
  initialData?: BrowserRoutingData;
  preview?: boolean;
  apiBase?: string;
}) {
  const [data, setData] = useState<BrowserRoutingData | undefined>(initialData);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(!initialData);
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const [saving, setSaving] = useState<Record<string, boolean>>({});
  const [messages, setMessages] = useState<Record<string, {kind: "ok" | "err"; text: string}>>({});

  async function reload() {
    if (preview) return;
    try {
      const d = await requestJson<BrowserRoutingData>(apiBase);
      setData(d);
      setError("");
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    if (!preview) void reload();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [preview]);

  // 数据到位后为每行初始化草稿；保留用户已改（dirty）的行不被覆盖。
  useEffect(() => {
    if (!data) return;
    setDrafts(current => {
      const next: Record<string, Draft> = {};
      for (const row of data.routes) {
        const existing = current[row.lane];
        next[row.lane] = existing && existing.dirty ? existing : initialDraft(row);
      }
      return next;
    });
  }, [data]);

  const routes = useMemo(() => data?.routes || [], [data]);
  const metricsRows = routes.filter(isMetrics);
  const publishRows = routes.filter(r => isPublishLane(r.lane));
  const otherRows = routes.filter(r => !isMetrics(r) && !isPublishLane(r.lane));
  const installed = useMemo(() => {
    const map: Record<string,boolean> = {};
    for (const entry of data?.desktop?.available || []) map[entry.engine] = entry.installed;
    // 发现的浏览器（含托管能力）里已安装的，同样视为本机可用。
    for (const entry of data?.discovered || []) if (entry.installed) map[entry.engine] = true;
    return map;
  }, [data]);

  function patchDraft(lane: string, patch: Partial<Draft>) {
    setDrafts(cur => ({...cur, [lane]: {...cur[lane], ...patch}}));
    setMessages(cur => {
      const next = {...cur};
      delete next[lane];
      return next;
    });
  }

  async function save(row: RouteRow) {
    const draft = drafts[row.lane];
    if (!draft) return;
    if (preview) {
      setMessages(cur => ({...cur, [row.lane]: {kind: "err", text: "预览模式不写入，仅演示。"}}));
      return;
    }
    setSaving(cur => ({...cur, [row.lane]: true}));
    setMessages(cur => {
      const next = {...cur};
      delete next[row.lane];
      return next;
    });
    try {
      const body: Record<string, unknown> = {
        lane: row.lane,
        engine: row.operational_status==="normal_firefox"?"firefox":draft.engine,
        strategy: row.operational_status==="normal_firefox"?"normal":draft.strategy,
      };
      // 本次提交预期的 profile_lane（仅 shared 时有意义），与 POST body 一致，用于回读核对。
      let expectedProfileLane: string | null = null;
      if (body.strategy === "shared") {
        body.group = draft.group || undefined;
        /*
         * 加入共享组的 profile_lane 必须是「组凭据 owner」的 lane，不是本 lane：
         * 后端按组绑定同一条受控 profile（同组同 profile），新成员若提交自己的 lane，
         * 后端会因它不在组内登记而拒绝（如 x-article 提交 x-article 而非组 owner bilibili-metrics）。
         * 解析顺序：目标组既有 owner → 本行已配置的 profile_lane（重存同组时保持）→ 本 lane（空组，
         * 以本业务已登记 profile 作为组凭据，不复制凭据，凭据本就在后端）。
         */
        const targetGroup = (draft.group || "").trim();
        const owner = targetGroup ? groupOwner(routes, targetGroup) : null;
        expectedProfileLane = owner || row.configured?.profile_lane || row.lane;
        body.profile_lane = expectedProfileLane;
      }
      const result = await requestJson<BrowserRoutingData>(apiBase, {
        method: "POST",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify(body),
      });
      // 用返回的最新 read 替换本地数据（与 GET 同构），并核对该行实际返回值再报成功——
      // 不把 HTTP 200 本身当作已生效，避免后端返回结构里该行其实未落配置时误报。
      // shared 还要核对回读的 profile_lane 确为本次预期的组凭据 owner（而非本 lane 或他组），
      // 防止误加进错组凭据却被当成成功。
      setData(result);
      const after = result.routes?.find(r => r.lane === row.lane);
      const applied =
        after &&
        after.configured &&
        after.configured.strategy === body.strategy &&
        (body.strategy !== "shared" ||
          ((after.configured.group || "") === (draft.group || "").trim() &&
            (after.configured.profile_lane || "") === (expectedProfileLane || "")));
      if (applied) {
        setDrafts(cur => ({...cur, [row.lane]: {...cur[row.lane], dirty: false}}));
        setMessages(cur => ({...cur, [row.lane]: {kind: "ok", text: "已保存，重新读取与实际值一致。"}}));
      } else {
        setMessages(cur => ({...cur, [row.lane]: {kind: "err", text: "保存后回读与预期不一致，请点「重新读取」核对实际状态。"}}));
      }
    } catch (e) {
      const raw = (e as Error).message;
      // 冲突不排队、保留原配置；仅占用冲突提示「使用中，请空闲后重新保存」，其余按服务端原因原样显示。
      const text = isOccupiedConflict(raw) ? `使用中，请空闲后重新保存（${raw}）` : raw;
      setMessages(cur => ({...cur, [row.lane]: {kind: "err", text}}));
    } finally {
      setSaving(cur => ({...cur, [row.lane]: false}));
    }
  }

  function renderGroup(title: string, rows: RouteRow[], note?: string) {
    if(focus)rows=rows.filter(r=>r.lane===focus);
    if (!rows.length) return null;
    return (
      <section className="br-group">
        <h2>{title}</h2>
        {note && <p className="dim">{note}</p>}
        <div className="br-rows">
          {rows.map(row => (
            <RowCard
              key={row.lane}
              row={row}
              draft={drafts[row.lane] || initialDraft(row)}
              occupied={Boolean(row.active_original_slot)}
              routes={routes}
              saving={Boolean(saving[row.lane])}
              preview={preview}
              message={messages[row.lane] || null}
              installed={installed}
              onChange={patch => patchDraft(row.lane, patch)}
              onSave={() => void save(row)}
            />
          ))}
        </div>
      </section>
    );
  }

  return (
    <div className="br-page">
      <header className="br-top">
        <div>
          <h1>浏览器与窗口分配</h1>
          <p className="dim">业务网页在指定的 Chrome、Edge 或 Firefox 打开；工作台不能直接读取或操作这些窗口内的页面。</p>
        </div>
        {!preview && (
          <button type="button" className="br-reload" onClick={() => void reload()} disabled={loading}>
            {loading ? "读取中…" : "重新读取"}
          </button>
        )}
      </header>

      {error && <p role="alert" className="br-msg br-msg--err">{error}</p>}
      {loading && !data && <p className="dim">正在读取浏览器分配…</p>}

      {data && (
        <>
          <DiscoveredBar discovered={data.discovered || []} />
          {data.desktop && (!focus||focus==="desktop") && (
            <DesktopSettingsPanel
              desktop={data.desktop}
              lanes={routes.filter(row => row.desktop_open).map(row => row.lane)}
              laneLabels={Object.fromEntries(routes.map(row => [row.lane, row.label]))}
              preview={preview}
              onSaved={updated => setData(current => current ? {...current, desktop: updated} : current)}
            />
          )}
          {renderGroup("平台统计", metricsRows)}
          {renderGroup("发布类业务", publishRows)}
          {renderGroup("其他业务", otherRows)}
        </>
      )}
    </div>
  );
}
