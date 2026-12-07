// 视频平台作品登记与采样状态（经营页业务入口 + 台任务管理只读摘要）。
//
// 后端契约（README）：
// - GET/PUT /api/days/<交付期次>/video-metrics/<youtube|wechat>/target
//   登记 {account, work_id, title, published_at(带时区), studio_reference, evidence, actor(统筹|发布岗), confirmed:true}
//   服务端逐字段核对：YouTube 账号 UC 开头 24 位、作品 ID 11 位，studio_reference 必须等于
//   https://studio.youtube.com/video/<ID>/edit；视频号入口为 channels.weixin.qq.com/platform/post/list。
//   同一期次不允许覆盖成另一份证据（409）。
// - GET/PUT /api/days/<业务日>/video-metrics/bilibili/targets/<evening|late>
//   B 站目标正常由发布助手回执自动选定；PUT 仅用于异常且原班未领取时修正 {episode,url,delivery_receipt}。
//
// 原则：登记≠已采。卡片分清「已登记内容」「已真采结果」「缺哪一项」，不预填假数据。

import React, {useEffect, useMemo, useState} from "react";
import type {VideoMetrics} from "./video-stats";

type CreatorTarget = {
  account?: string;
  work_id?: string;
  published_at?: string;
  title?: string;
  studio_reference?: string;
  evidence?: string;
  actor?: string;
  confirmed?: boolean;
};

type CreatorTargetResponse = {
  episode?: string;
  platform?: string;
  target?: CreatorTarget | null;
};

type BiliTarget = {
  episode?: string;
  account?: string;
  work_id?: string;
  url?: string;
  receipt_sha256?: string;
  selection?: string;
};

type BiliTargetResponse = {
  business_day?: string;
  slot?: string;
  target?: BiliTarget | null;
};

async function readJson<T>(url: string, init?: RequestInit): Promise<T> {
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
  });
}

const platformNames: Record<string, string> = {
  x: "X",
  bilibili: "B 站",
  youtube: "YouTube",
  wechat: "微信视频号",
};

const availabilityLabel: Record<string, string> = {
  account_unconfigured: "尚缺已核的统计账号",
  account_identity_unconfirmed: "尚缺已核的统计账号",
  profile_unconfigured: "尚缺已登记的后台读取配置",
  no_bound_work: "尚无本期已核作品",
  shared_profile_unconfigured: "尚缺受管共享窗口配置",
  account_stop: "该账号有未恢复的访问停点",
  not_enabled: "本实例未启用后台读取",
  creator_read_unverified: "尚无已核的创作者后台样本",
  bound: "",
};

function CreatorRegistered({target}: {target: CreatorTarget}) {
  return (
    <div className="vr-target">
      <div className="vr-target__head">
        <span className="vr-badge vr-badge--ok">已登记</span>
        <b>{target.title || "未记录标题"}</b>
      </div>
      <dl className="vr-target__grid">
        <div><dt>统计账号</dt><dd className="vr-mono">{target.account || "未记录"}</dd></div>
        <div><dt>作品 ID</dt><dd className="vr-mono">{target.work_id || "未记录"}</dd></div>
        <div><dt>实发时间</dt><dd>{beijingTime(target.published_at)}</dd></div>
        <div><dt>登记人</dt><dd>{target.actor || "未记录"}</dd></div>
      </dl>
      {target.studio_reference && (
        <p className="vr-line">
          后台入口：<a href={target.studio_reference} target="_blank" rel="noreferrer">{target.studio_reference}</a>
        </p>
      )}
      {target.evidence && <p className="vr-line dim">登记依据：{target.evidence}</p>}
    </div>
  );
}

function CreatorBindForm({
  platform,
  episode,
  busy,
  onSubmit,
}: {
  platform: "youtube" | "wechat";
  episode: string;
  busy: boolean;
  onSubmit: (body: Record<string, unknown>) => void;
}) {
  const [account, setAccount] = useState("");
  const [workId, setWorkId] = useState("");
  const [title, setTitle] = useState("");
  const [publishedAt, setPublishedAt] = useState("");
  const [evidence, setEvidence] = useState("");
  const [actor, setActor] = useState("统筹");
  const [confirmed, setConfirmed] = useState(false);

  const studioReference = useMemo(() => {
    if (platform === "youtube") {
      return workId.trim() ? `https://studio.youtube.com/video/${workId.trim()}/edit` : "";
    }
    return account.trim() ? "https://channels.weixin.qq.com/platform/post/list" : "";
  }, [platform, account, workId]);

  const valid = account.trim().length > 0 && workId.trim().length > 0 && title.trim().length > 0
    && publishedAt.length >= 16 && evidence.trim().length > 0 && confirmed;

  return (
    <form
      className="vr-form"
      onSubmit={event => {
        event.preventDefault();
        if (!valid || busy) return;
        // 服务端要求带时区的 RFC3339；datetime-local 按北京时间解释。
        const published = publishedAt.length === 16 ? `${publishedAt}:00+08:00` : publishedAt;
        onSubmit({
          account: account.trim(),
          work_id: workId.trim(),
          title: title.trim(),
          published_at: published,
          studio_reference: studioReference,
          evidence: evidence.trim(),
          actor,
          confirmed: true,
        });
      }}
    >
      <h4>登记 {platformNames[platform]} 作品（期次 {episode}）</h4>
      <p className="dim">
        服务端逐字段核对，不接受标题猜配；登记后同一期次不能覆盖成另一份证据。
      </p>
      <div className="vr-form__grid">
        <label>
          统计账号{platform === "youtube" ? "（UC 开头 24 位 Studio 频道 ID，区分大小写）" : "（已核统计账号 ID）"}
          <input type="text" value={account} onChange={event => setAccount(event.target.value)} required />
        </label>
        <label>
          作品 ID{platform === "youtube" ? "（11 位）" : "（稳定作品 ID）"}
          <input type="text" value={workId} onChange={event => setWorkId(event.target.value)} required />
        </label>
        <label>
          作品标题
          <input type="text" maxLength={200} value={title} onChange={event => setTitle(event.target.value)} required />
        </label>
        <label>
          实际发布时间（北京时间）
          <input type="datetime-local" value={publishedAt} onChange={event => setPublishedAt(event.target.value)} required />
        </label>
        <label>
          登记人
          <select value={actor} onChange={event => setActor(event.target.value)}>
            <option value="统筹">统筹</option>
            <option value="发布岗">发布岗</option>
          </select>
        </label>
        <label>
          登记依据（后台核对过程，500 字内）
          <input type="text" maxLength={500} value={evidence} onChange={event => setEvidence(event.target.value)} required />
        </label>
      </div>
      <p className="vr-line dim">
        后台入口按服务端规则生成：{studioReference || "（填写账号与作品后生成）"}
      </p>
      <label className="vr-form__confirm">
        <input type="checkbox" checked={confirmed} onChange={event => setConfirmed(event.target.checked)} />
        已在 {platformNames[platform]} 创作后台核对账号、唯一作品与实际发布时间
      </label>
      <div className="vr-form__actions">
        <button type="submit" className="vr-btn" disabled={busy || !valid}>提交登记</button>
        <span className="dim">提交后按服务端回读确认；409 表示该期次已有另一份证据</span>
      </div>
    </form>
  );
}

function BiliCorrectionForm({
  day,
  slot,
  busy,
  onSubmit,
}: {
  day: string;
  slot: "evening" | "late";
  busy: boolean;
  onSubmit: (body: Record<string, unknown>) => void;
}) {
  const [episode, setEpisode] = useState(day);
  const [url, setUrl] = useState("");
  const [receipt, setReceipt] = useState("");
  const valid = /^\d{4}-\d{2}-\d{2}$/.test(episode) && url.trim().length > 0 && receipt.trim().length > 0;
  return (
    <form
      className="vr-form vr-form--warn"
      onSubmit={event => {
        event.preventDefault();
        if (!valid || busy) return;
        onSubmit({episode: episode.trim(), url: url.trim(), delivery_receipt: receipt.trim()});
      }}
    >
      <h4>修正 B 站{slot === "evening" ? " 19:00 班" : " 23:45 班"}目标（{day}）</h4>
      <p className="dim">
        仅用于异常且原班尚未领取时。服务端会核对发布回执原件确实证明该期、该 BV 及已发布时间；已领取、跨日或凭证不符一律拒绝。
      </p>
      <div className="vr-form__grid">
        <label>
          作品期次
          <input type="date" value={episode} onChange={event => setEpisode(event.target.value)} required />
        </label>
        <label>
          作品链接（须含有效 BV 编号）
          <input type="text" value={url} onChange={event => setUrl(event.target.value)} required placeholder="https://www.bilibili.com/video/BV…" />
        </label>
        <label>
          发布助手原件路径（本机路径，服务端核对原件内容）
          <input type="text" value={receipt} onChange={event => setReceipt(event.target.value)} required placeholder="J:\…\<期次>-daily\…json" />
        </label>
      </div>
      <div className="vr-form__actions">
        <button type="submit" className="vr-btn" disabled={busy || !valid}>提交修正</button>
        <span className="dim">回执在采样前变更、已知停点或账号无法核实时服务端会保留原因拒绝</span>
      </div>
    </form>
  );
}

function sampleCountByPlatform(metrics: VideoMetrics | undefined, platform: string): number {
  if (!metrics?.samples) return 0;
  return metrics.samples.filter(sample => sample.platform === platform).length;
}

export function VideoWorkRegistry({
  date,
  metrics,
  preview,
}: {
  date: string;
  metrics?: VideoMetrics;
  preview?: boolean;
}) {
  const [creatorTargets, setCreatorTargets] = useState<Record<string, CreatorTargetResponse | null>>({});
  const [biliTargets, setBiliTargets] = useState<Record<string, BiliTargetResponse | null>>({});
  const [loadError, setLoadError] = useState("");
  const [openForm, setOpenForm] = useState<string>("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");

  async function loadTargets() {
    if (preview) return;
    setLoadError("");
    const errors: string[] = [];
    const jobs: Promise<void>[] = [];
    for (const platform of ["youtube", "wechat"] as const) {
      jobs.push(
        readJson<CreatorTargetResponse>(`/api/days/${date}/video-metrics/${platform}/target`, {cache: "no-store"})
          .then(value => setCreatorTargets(current => ({...current, [platform]: value})))
          .catch(err => {
            errors.push(`${platformNames[platform]} ${(err as Error).message}`);
            setCreatorTargets(current => ({...current, [platform]: null}));
          }),
      );
    }
    for (const slot of ["evening", "late"] as const) {
      jobs.push(
        readJson<BiliTargetResponse>(`/api/days/${date}/video-metrics/bilibili/targets/${slot}`, {cache: "no-store"})
          .then(value => setBiliTargets(current => ({...current, [slot]: value})))
          .catch(err => {
            errors.push(`B 站 ${slot} ${(err as Error).message}`);
            setBiliTargets(current => ({...current, [slot]: null}));
          }),
      );
    }
    await Promise.all(jobs);
    if (errors.length) setLoadError(errors.join("；"));
  }

  useEffect(() => {
    setCreatorTargets({});
    setBiliTargets({});
    setOpenForm("");
    setMessage("");
    void loadTargets();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [date, preview]);

  async function submitCreator(platform: "youtube" | "wechat", body: Record<string, unknown>) {
    setBusy(true);
    setMessage("");
    try {
      await readJson(`/api/days/${date}/video-metrics/${platform}/target`, {
        method: "PUT",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify(body),
      });
      await loadTargets();
      setOpenForm("");
      setMessage(`${platformNames[platform]} 作品登记已按服务端回读确认（期次 ${date}）。`);
    } catch (err) {
      setMessage((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function submitBili(slot: "evening" | "late", body: Record<string, unknown>) {
    setBusy(true);
    setMessage("");
    try {
      await readJson(`/api/days/${date}/video-metrics/bilibili/targets/${slot}`, {
        method: "PUT",
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify(body),
      });
      await loadTargets();
      setOpenForm("");
      setMessage(`B 站 ${slot === "evening" ? "19:00" : "23:45"} 班目标修正已按服务端回读确认。`);
    } catch (err) {
      setMessage((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  const platforms = metrics?.platforms || [];
  const configuredOf = (id: string) => platforms.find(item => item.platform === id);

  return (
    <section className="vr" aria-label="视频作品登记与采样状态">
      <h2>作品登记与采样依据</h2>
      <p className="dim">
        登记的作品与统计账号是各班后台采样的唯一依据；登记不等于已采，采样结果以下方班次回执与入库样本为准。期次口径为交付日 {date}。
      </p>
      {preview && <p className="dim">预览模式不读取登记数据。</p>}
      {loadError && <p role="alert" className="vr-alert">登记数据部分不可读：{loadError}</p>}
      {message && <p role="status" className="vr-statusline">{message}</p>}

      <div className="vr-grid">
        {/* YouTube 与微信视频号：PUT target 登记入口 */}
        {(["youtube", "wechat"] as const).map(platform => {
          const response = creatorTargets[platform];
          const target = response?.target || null;
          const configured = configuredOf(platform)?.configured === true;
          const samples = sampleCountByPlatform(metrics, platform);
          return (
            <article className="vr-card" key={platform}>
              <div className="vr-card__head">
                <h3>{platformNames[platform]}</h3>
                <span className={`vr-badge ${configured ? "vr-badge--ok" : "vr-badge--missing"}`}>
                  {configured ? "统计账号已登记" : "统计账号未登记"}
                </span>
              </div>
              {!preview && response === undefined && <p className="dim">读取登记数据中…</p>}
              {target ? (
                <CreatorRegistered target={target} />
              ) : (
                !preview && response && (
                  <p className="vr-missing">
                    缺：期次 {date} 的已核作品登记。{!configured && "另缺已核统计账号。"}
                    未登记前班次不会发起后台读取。
                  </p>
                )
              )}
              <p className="vr-line dim">
                已真采样本：{samples > 0 ? `已入库 ${samples} 条（含往期，明细见下方）` : "本工作台尚无入库样本"}
              </p>
              {!preview && (
                <div className="vr-card__actions">
                  {!target && openForm !== platform && (
                    <button type="button" className="vr-btn" disabled={busy} onClick={() => setOpenForm(platform)}>
                      登记本期作品
                    </button>
                  )}
                  {target && <span className="dim">同一期次不可覆盖；新作品请在新交付期次登记</span>}
                </div>
              )}
              {!preview && openForm === platform && (
                <CreatorBindForm
                  platform={platform}
                  episode={date}
                  busy={busy}
                  onSubmit={body => void submitCreator(platform, body)}
                />
              )}
            </article>
          );
        })}

        {/* B 站：自动选定 + 异常修正 */}
        <article className="vr-card">
          <div className="vr-card__head">
            <h3>B 站</h3>
            <span className={`vr-badge ${configuredOf("bilibili")?.configured ? "vr-badge--ok" : "vr-badge--missing"}`}>
              {/* configured 只代表发布助手回执里的预期 UID 已登记，未在平台后台核成；
                  是否核到另按 live_verified/该班结果，不得写「已核」。 */}
              {configuredOf("bilibili")?.configured ? "预期账号已登记" : "预期账号未登记"}
            </span>
          </div>
          <p className="dim vr-line">目标正常由发布助手回执自动选定；异常时仅允许在原班未领取前修正。</p>
          <p className="vr-line dim">
            {configuredOf("bilibili")?.live_verified
              ? "后台读取已验证。"
              : "后台账号是否在平台核成暂无验证证据，以该班回执为准。"}
          </p>
          {(["evening", "late"] as const).map(slot => {
            const response = biliTargets[slot];
            const target = response?.target || null;
            const slotName = slot === "evening" ? "19:00 班" : "23:45 班";
            return (
              <div className="vr-slot" key={slot}>
                <span className="vr-field-label">{slotName}目标</span>
                {!preview && response === undefined && <p className="dim">读取中…</p>}
                {target ? (
                  <div className="vr-target">
                    <div className="vr-target__head">
                      <span className="vr-badge vr-badge--ok">{target.selection === "manual" ? "已登记（手动修正）" : "已选定（自动）"}</span>
                      <b className="vr-mono">{target.work_id}</b>
                    </div>
                    <dl className="vr-target__grid">
                      <div><dt>期次</dt><dd>{target.episode || "未记录"}</dd></div>
                      <div><dt>作者账号</dt><dd className="vr-mono">{target.account || "未记录"}</dd></div>
                    </dl>
                    {target.url && (
                      <p className="vr-line">
                        作品：<a href={target.url} target="_blank" rel="noreferrer">{target.url}</a>
                      </p>
                    )}
                    {target.receipt_sha256 && <p className="vr-line dim">回执指纹 {target.receipt_sha256.slice(0, 16)}…</p>}
                  </div>
                ) : (
                  !preview && response && <p className="vr-missing">缺：本班目标未选定。开班时从发布助手回执自动选；回执异常时不自动替换。</p>
                )}
              </div>
            );
          })}
          <p className="vr-line dim">
            已真采样本：{sampleCountByPlatform(metrics, "bilibili") > 0 ? `已入库 ${sampleCountByPlatform(metrics, "bilibili")} 条（含往期，明细见下方）` : "本工作台尚无入库样本"}
          </p>
          {!preview && (
            <div className="vr-card__actions">
              {openForm !== "bili" && (
                <button type="button" className="vr-btn vr-btn--ghost" disabled={busy} onClick={() => setOpenForm("bili")}>
                  异常修正目标
                </button>
              )}
            </div>
          )}
          {!preview && openForm === "bili" && (
            <div>
              <BiliCorrectionForm day={date} slot="late" busy={busy} onSubmit={body => void submitBili("late", body)} />
              <BiliCorrectionForm day={date} slot="evening" busy={busy} onSubmit={body => void submitBili("evening", body)} />
            </div>
          )}
        </article>

        {/* X：无需作品登记，状态照实显示 */}
        <article className="vr-card">
          <div className="vr-card__head">
            <h3>X</h3>
            <span className={`vr-badge ${configuredOf("x")?.configured ? "vr-badge--ok" : "vr-badge--missing"}`}>
              {configuredOf("x")?.configured ? "账号已登记" : "账号未登记"}
            </span>
          </div>
          <p className="vr-line">X 帖子后台读取按已发原帖自动定位，不需要单独登记作品。</p>
          <p className="vr-line dim">
            {configuredOf("x")?.live_verified
              ? "后台读取已验证。"
              : "同帖后台读取是否接通暂无验证证据；不宣称本实例已接，以实际班次回执与后台原件为准。"}
          </p>
          <p className="vr-line dim">
            已真采样本：{sampleCountByPlatform(metrics, "x") > 0 ? `已入库 ${sampleCountByPlatform(metrics, "x")} 条（含往期，明细见下方）` : "本工作台尚无入库样本"}
          </p>
        </article>
      </div>
    </section>
  );
}

export function videoAvailabilityText(availability?: string): string {
  return availabilityLabel[availability || ""] || "";
}

export default VideoWorkRegistry;
