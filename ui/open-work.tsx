import React, {useEffect, useState} from "react";
import {Ico} from "./proto-icons";
import {buildLegacyOpenWork} from "./compat-overview";

/*
 * 跨日未结原单 · GET /api/role-work/open。
 * 真实业务案例：今天可能没新派单，但前一业务日的任务仍未结（如 11/29 无派单、11/28 #8/#12 待交付）。
 * 这里按行展示原业务日、负责人、标题、当前状态与下一步，并给到 href 直达原单深链
 * （/?date=原日&view=work&task=原ID）——用原 ID 定位/聚焦对应卡片，不复制派单、不重新派发。
 * 没有可读记录时明确「没有读到未结原单」，绝不把无快照表达成无人有待办。
 */

export type OpenWorkTask = {
  id: number;
  day: string;
  title: string;
  state: string;
  kind?: string;
  assignee?: string;
  recipient?: string;
  next_role?: string;
  next_action?: string;
  href?: string;
  detail_url?: string;
};

const ACTION_LABEL: Record<string, string> = {
  claim: "待领取",
  deliver: "待交付",
  receive: "待签收",
  review: "待复核",
};

const STATE_LABEL: Record<string, string> = {
  assigned: "已派发",
  claimed: "进行中",
  delivered: "已交付",
  received: "已签收",
};

export function useOpenWork() {
  const [tasks, setTasks] = useState<OpenWorkTask[] | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    let active = true;
    fetch("/api/role-work/open")
      .then(async r => {
        if (!r.ok) {
          // 旧实例无此聚合接口（8877 404）。仅 404 时降级遍历各业务日 role-work
          // 的真实任务筛未结（用原 href 深链，不复制派单）；其他错误照实上报。
          if (r.status === 404) return {legacy: true as const};
          throw new Error(`接口返回 ${r.status}`);
        }
        return r.json();
      })
      .then(async d => {
        if ((d as {legacy?: boolean})?.legacy) {
          const legacy = await buildLegacyOpenWork();
          if (active) setTasks(legacy.tasks as OpenWorkTask[]);
          return;
        }
        if (active) setTasks(d?.tasks || []);
      })
      .catch(e => {
        if (active) setError(e.message || "读取失败");
      });
    return () => {
      active = false;
    };
  }, []);
  return {tasks,error};
}
export function OpenWorkList({compact = false}: {compact?: boolean}) {
  const {tasks,error}=useOpenWork();
  const [open, setOpen] = useState(false);

  if (error) {
    return (
      <section className="openwork openwork--compact openwork--err">
        <span className="openwork-compact-label">
          <Ico name="check" size={16} />
          跨日未结原单
        </span>
        <span className="dim openwork-compact-msg">读取失败（不知道是否还有待办，勿当作无待办）</span>
      </section>
    );
  }
  if (tasks === null) {
    return (
      <section className="openwork openwork--compact">
        <span className="openwork-compact-label">
          <Ico name="check" size={16} />
          跨日未结原单
        </span>
        <span className="dim openwork-compact-msg">正在读取…</span>
      </section>
    );
  }

  // 首屏主体是平台卡与数据图，跨日单只留醒目入口/数量，不挤占布局；点击展开看清单。
  const first = tasks[0];
  return (
    <section className="openwork openwork--compact">
      <div className="openwork-compact-bar">
        <span className="openwork-compact-label">
          <Ico name="check" size={16} />
          跨日未结原单
        </span>
        {tasks.length === 0 ? (
          <span className="dim openwork-compact-msg">没有读到未结原单</span>
        ) : (
          <>
            <span className="pbadge pbadge--wait openwork-count">{tasks.length} 项</span>
            {first ? (
              <span className="openwork-compact-latest dim">
                最近：#{first.id} {first.title}
              </span>
            ) : null}
            <button type="button" className="openwork-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
              {open ? "收起" : "展开"}
              <Ico name="next" size={14} className={open ? "openwork-toggle-ico is-open" : "openwork-toggle-ico"} />
            </button>
          </>
        )}
      </div>
      {open && tasks.length > 0 ? (
        <div className="openwork-list">
          {tasks.map(t => {
            const stateLabel = STATE_LABEL[t.state] || t.state;
            const actionLabel = ACTION_LABEL[t.next_action || ""] || t.next_action || "";
            return (
              <a key={`${t.day}-${t.id}`} className="openwork-row" href={t.href || t.detail_url || "#"}>
                <span className="ptile openwork-tile">
                  <Ico name={t.kind === "publish" ? "pen" : "check"} size={18} />
                </span>
                <span className="openwork-copy">
                  <strong>#{t.id} {t.title}</strong>
                  <small className="dim">
                    原业务日 {t.day}
                    {t.assignee ? ` · 负责 ${t.assignee}` : ""}
                    {t.recipient ? ` → ${t.recipient}` : ""}
                  </small>
                </span>
                <span className="openwork-badges">
                  <span className={`pbadge ${t.state === "claimed" ? "pbadge--wait" : ""}`}>{stateLabel}</span>
                  {actionLabel && <span className="pbadge pbadge--info">{t.next_role ? `${t.next_role}` : ""}{actionLabel}</span>}
                </span>
                <Ico name="next" size={16} className="openwork-chevron" />
              </a>
            );
          })}
        </div>
      ) : null}
    </section>
  );
}
