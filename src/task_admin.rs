use crate::{connection, invalid, same_host, valid_day, ApiResult, App};
use anyhow::{Context, Result};
use axum::{
    extract::{Path as Route, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    path::Path,
    sync::Arc,
};

const TZ: &str = "Asia/Shanghai";
const TICK_WINDOW: i64 = 15;
#[path = "backup_task.rs"]
mod backup_task;
#[path = "offers_task.rs"]
mod offers_task;
fn beijing() -> FixedOffset {
    FixedOffset::east_opt(28800).unwrap()
}
fn stamp(t: DateTime<Utc>) -> String {
    t.with_timezone(&beijing()).to_rfc3339()
}
fn parse(s: &str) -> Result<DateTime<FixedOffset>> {
    Ok(DateTime::parse_from_rfc3339(s)?)
}
fn clock(s: &str) -> Result<NaiveTime> {
    let time = NaiveTime::parse_from_str(s, "%H:%M")?;
    anyhow::ensure!(time.format("%H:%M").to_string() == s, "时刻须为 HH:MM");
    Ok(time)
}

struct Task {
    id: &'static str,
    name: &'static str,
    entry: &'static str,
    category: &'static str,
    owner: &'static str,
    time: &'static str,
    weekday: Option<u32>,
    integration: &'static str,
    reason: &'static str,
    relationship: Option<&'static str>,
}
impl Task {
    fn video_slot(&self) -> Option<&'static str> {
        match self.id {
            "video_evening" => Some("evening"),
            "video_late" => Some("late"),
            _ => None,
        }
    }
    fn dispatch_channel(&self) -> Option<&'static str> {
        match self.id {
            "x_short_local_dispatch" => Some("x"),
            "x_article_local_dispatch" => Some("x_article"),
            "x_list_intake" => Some("x-intake"),
            _ => None,
        }
    }
    fn active(&self, app: &App) -> bool {
        app.task_clock
            && (self.id!=crate::w1_control::TASK || app.w1==crate::morning_w1::Execution::Native)
            && (self.video_slot().is_none() || app.video_clock)
            // x 短帖的正式履行通道是已配对的本机 Chrome/Edge 扩展+服务端业务时钟,
            // 不再依赖受管 Firefox 旧线:正式后台装着任务时钟,这张卡就能启停。
            // 卡可控、扩展当前已连接、单稿实际履行是三件事——这里只决定第一件;
            // 扩展连接状态在 describe 里单独读回,履行由队列单自己证明。
            // x-intake 只读名单采集同一条已配对扩展线路,同一判定。
            && (self.dispatch_channel().is_none() || app.x_dispatch_fixture ||
                self.dispatch_channel()==Some("x_article") || self.dispatch_channel()==Some("x")
                || self.dispatch_channel()==Some("x-intake"))
    }
}
const CONNECTED: &str = "connected";
const READONLY: &str = "readonly";
const MISSING: &str = "not_integrated";
macro_rules! task {
    ($id:literal, $name:literal, $entry:literal, $category:literal, $owner:literal, $at:literal, $day:expr, $state:ident, $reason:literal) => {
        Task {
            id: $id,
            name: $name,
            entry: $entry,
            category: $category,
            owner: $owner,
            time: $at,
            weekday: $day,
            integration: $state,
            reason: $reason,
            relationship: None,
        }
    };
}
const TASKS: &[Task] = &[
    Task {
        id: "relationship_review",
        name: "到期关系复核",
        entry: "新任务",
        category: "互动",
        owner: "采集",
        time: "00:00",
        weekday: None,
        integration: CONNECTED,
        reason: "",
        relationship: Some("unfollow_review"),
    },
    Task {
        id: "relationship_follow",
        name: "增长候选复核",
        entry: "新任务",
        category: "互动",
        owner: "采集",
        time: "09:30",
        weekday: None,
        integration: CONNECTED,
        reason: "",
        relationship: Some("follow_candidate"),
    },
    task!(
        "backup",
        "项目备份",
        "台账",
        "归档",
        "统筹",
        "03:40",
        None,
        CONNECTED,
        "备份归属与配置见本卡"
    ),
    task!(
        "morning",
        "资讯晨采",
        "今天",
        "采集",
        "采集",
        "07:30",
        None,
        MISSING,
        "尚未接入正式整班读取器及执行权"
    ),
    task!(
        "morning_w1", "W1 官网晨采", "今天", "采集", "采集",
        "07:30", None, CONNECTED, "只控制 W1，不控制论坛和 W2"
    ),
    task!(
        "offers",
        "专项权益与中转站扫描",
        "今天",
        "采集",
        "权益岗（Swe2-执行-中转站收录）",
        "07:30",
        None,
        CONNECTED,
        "八路目录观察与原权益岗人工核验分开"
    ),
    task!(
        "github_stars",
        "GitHub 星标扫描",
        "资讯晨采",
        "采集",
        "工具栏目编辑",
        "09:00",
        None,
        READONLY,
        "由现有 Windows 作业执行"
    ),
    task!(
        "github_candidates",
        "GitHub 工具候选",
        "资讯晨采",
        "采集",
        "工具栏目编辑",
        "09:30",
        None,
        READONLY,
        "由现有 Windows 作业执行"
    ),
    task!(
        "writing",
        "首批交稿与加更",
        "选题与草稿",
        "编辑",
        "写手",
        "09:30",
        None,
        READONLY,
        "沿原角色工作流交接"
    ),
    task!(
        "editing",
        "网站内容与工具更新",
        "选题与草稿",
        "编辑",
        "编辑",
        "13:00",
        None,
        READONLY,
        "沿站点审批与原编辑安排"
    ),
    task!(
        "production",
        "视频制作",
        "日报审定与留存稿",
        "制作",
        "制作",
        "",
        None,
        READONLY,
        "按已审稿件交接，由制作岗执行"
    ),
    task!(
        "oversight_morning",
        "晨间巡检",
        "今天",
        "经营",
        "统筹",
        "10:30",
        None,
        READONLY,
        "原统筹班次"
    ),
    task!(
        "oversight_review",
        "看片巡检",
        "今天",
        "经营",
        "统筹",
        "14:30",
        None,
        READONLY,
        "原统筹班次"
    ),
    task!(
        "oversight_delivery",
        "交付巡检",
        "今天",
        "经营",
        "统筹",
        "16:30",
        None,
        READONLY,
        "原统筹班次"
    ),
    task!(
        "oversight_evening",
        "傍晚巡检",
        "今天",
        "经营",
        "统筹",
        "17:30",
        None,
        READONLY,
        "原统筹班次"
    ),
    task!(
        "oversight_night",
        "夜间巡检",
        "今天",
        "经营",
        "统筹",
        "21:30",
        None,
        READONLY,
        "原统筹班次"
    ),
    task!(
        "search",
        "搜索数据巡检",
        "经营",
        "经营",
        "统筹",
        "16:00",
        None,
        READONLY,
        "原统筹班次；新台可查既有记录"
    ),
    task!(
        "video_evening",
        "视频与长文归集 · 晚班",
        "经营",
        "经营",
        "采集",
        "19:00",
        None,
        CONNECTED,
        "B 站可按已核作品采样；其他渠道保留缺口"
    ),
    task!(
        "video_late",
        "视频与长文归集 · 夜班",
        "经营",
        "经营",
        "采集",
        "23:45",
        None,
        CONNECTED,
        "B 站可按已核作品采样；其他渠道保留缺口"
    ),
    task!(
        "daily_review",
        "业务日复盘",
        "经营",
        "经营",
        "统筹",
        "00:00",
        None,
        READONLY,
        "原统筹班次，与到期关系复核分开"
    ),
    task!(
        "weekly_review",
        "周经营复盘",
        "经营",
        "经营",
        "统筹",
        "12:00",
        Some(7),
        READONLY,
        "原数据岗交周报、统筹复查；新台可查既有报告"
    ),
    task!(
        "x_article_delivery",
        "X Articles 发稿",
        "新任务",
        "发布",
        "发布岗",
        "",
        None,
        MISSING,
        "从原发布单准备稿件和排期放行；到点由本机时钟交给浏览器，真实长文投递器尚未接入"
    ),
    task!(
        "legacy_x_article_schedule",
        "旧 X 长文排期",
        "排期",
        "发布",
        "统筹",
        "",
        None,
        READONLY,
        "仅留档，不转成新任务"
    ),
    task!(
        "x_short_schedule",
        "X 短帖原生排期",
        "排期",
        "发布",
        "统筹",
        "",
        None,
        READONLY,
        "逐稿放行、发布岗人工在 X 排期"
    ),
    task!(
        "x_short_local_dispatch",
        "X 短帖 · 本机到点演练",
        "新任务",
        "发布",
        "发布岗",
        "",
        None,
        CONNECTED,
        "仅隔离站点"
    ),
    task!(
        "x_article_local_dispatch",
        "X 长文 · 本机排期",
        "新任务",
        "发布",
        "发布岗",
        "",
        None,
        CONNECTED,
        "本机时钟到点交件；未接入日常浏览器长文投递，不会自行发帖"
    ),
    task!(
        "x_list_intake",
        "X 六名单 · 只读采集",
        "新任务",
        "采集",
        "采集岗",
        "",
        None,
        CONNECTED,
        "只读名单时间线；服务端串行派单给已配对扩展，不发帖不写平台"
    ),
    task!(
        "simulation_calendar",
        "发布排期演练",
        "排期",
        "发布",
        "统筹",
        "",
        None,
        READONLY,
        "只在隔离库演练，不能启动正式发稿"
    ),
];
fn task(id: &str) -> ApiResult<&'static Task> {
    TASKS
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "没有该任务"))
}

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS task_configs(
        task TEXT PRIMARY KEY, enabled INTEGER NOT NULL, at TEXT NOT NULL, weekday INTEGER,
        version INTEGER NOT NULL, effective_at TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS task_config_events(
        task TEXT NOT NULL,version INTEGER NOT NULL,at TEXT NOT NULL,body TEXT NOT NULL,
        PRIMARY KEY(task,version));
      CREATE TABLE IF NOT EXISTS task_runs(
        id INTEGER PRIMARY KEY, task TEXT NOT NULL, slot_day TEXT NOT NULL, business_day TEXT NOT NULL,
        due TEXT NOT NULL, version INTEGER NOT NULL, enabled INTEGER NOT NULL, status TEXT NOT NULL,
        started TEXT, finished TEXT, reason TEXT NOT NULL, body TEXT NOT NULL,
        UNIQUE(task,slot_day,version));
      CREATE INDEX IF NOT EXISTS task_runs_by_day ON task_runs(task,business_day,id);
      CREATE TABLE IF NOT EXISTS task_run_events(
        seq INTEGER PRIMARY KEY,run INTEGER NOT NULL,at TEXT NOT NULL,phase TEXT NOT NULL,body TEXT NOT NULL,
        FOREIGN KEY(run) REFERENCES task_runs(id));
      CREATE INDEX IF NOT EXISTS task_run_events_by_run ON task_run_events(run,seq);")?;
    Ok(())
}

#[derive(Clone, Deserialize)]
struct Config {
    enabled: bool,
    at: String,
    weekday: Option<u32>,
    version: i64,
    #[serde(rename = "effective_at")]
    effective: String,
}
fn config(c: &Connection, t: &Task) -> Result<Config> {
    Ok(c.query_row(
        "SELECT enabled,at,weekday,version,effective_at FROM task_configs WHERE task=?1",
        [t.id],
        |r| {
            Ok(Config {
                enabled: r.get(0)?,
                at: r.get(1)?,
                weekday: r.get(2)?,
                version: r.get(3)?,
                effective: r.get(4)?,
            })
        },
    )
    .optional()?
    .unwrap_or_else(|| Config {
        enabled: false,
        at: t.time.into(),
        weekday: t.weekday,
        version: 0,
        effective: String::new(),
    }))
}
pub(crate) fn dispatch_enabled(c: &Connection, channel: &str) -> Result<bool> {
    let t = TASKS.iter().find(|t| t.dispatch_channel() == Some(channel))
        .context("投递渠道没有对应任务开关")?;
    Ok(config(c, t)?.enabled)
}
fn config_json(cfg: &Config) -> Value {
    json!({"enabled":cfg.enabled,"at":cfg.at,"weekday":cfg.weekday,"version":cfg.version,"effective_at":cfg.effective})
}
fn set(
    c: &Connection,
    t: &Task,
    prev: &Config,
    next: &Config,
    saved: &str,
    source: &str,
) -> Result<()> {
    set_with_detail(c,t,prev,next,saved,source,json!({}))
}
fn set_with_detail(c: &Connection,t: &Task,prev: &Config,next: &Config,saved: &str,source: &str,mut body: Value) -> Result<()> {
    c.execute("INSERT INTO task_configs VALUES(?1,?2,?3,?4,?5,?6)
      ON CONFLICT(task) DO UPDATE SET enabled=excluded.enabled,at=excluded.at,weekday=excluded.weekday,
        version=excluded.version,effective_at=excluded.effective_at",params![t.id,next.enabled,next.at,next.weekday,next.version,next.effective])?;
    body["source"]=source.into();
    body["owner"]=t.owner.into();
    body["timezone"]=TZ.into();
    body["previous"]=config_json(prev);
    body["current"]=config_json(next);
    c.execute("INSERT INTO task_config_events VALUES(?1,?2,?3,?4)",params![t.id,next.version,saved,body.to_string()])?;
    Ok(())
}
fn event(c: &Connection, id: i64, when: &str, phase: &str, body: Value) -> Result<()> {
    c.execute(
        "INSERT INTO task_run_events(run,at,phase,body) VALUES(?1,?2,?3,?4)",
        params![id, when, phase, body.to_string()],
    )?;
    Ok(())
}

pub(crate) fn start(db: &Path, inherit_from: Option<NaiveDate>) -> Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(db.canonicalize()?.with_extension("task-clock.lock"))?;
    lock.try_lock().context("同一工作台数据库已有任务时钟")?;
    let mut c = connection(db)?;
    let mut tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = stamp(Utc::now());
    let today = parse(&now)?.date_naive();
    if let Some(date) = inherit_from {
        for t in TASKS.iter().filter(|t| t.relationship.is_some()) {
            let prev = config(&tx, t)?;
            if prev.version == 0 {
                let inherited = Config {
                    enabled: true,
                    version: 1,
                    effective: format!("{date}T00:00:00+08:00"),
                    ..prev.clone()
                };
                set(
                    &tx,
                    t,
                    &prev,
                    &inherited,
                    &now,
                    "existing_relationship_clock",
                )?;
                if today >= date {
                    inherit_completed_round(&tx, t, &inherited, today, &now)?;
                }
            }
        }
    }
    let unfinished = {
        let mut q =
            tx.prepare("SELECT id,task,business_day FROM task_runs WHERE status='running' AND task<>?1")?;
        let rows = q.query_map([crate::w1_control::TASK], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, task, day) in unfinished {
        if task==offers_task::ID {
            offers_task::reconcile(&tx,db,id,&day,&now)?;
            continue;
        }
        if task == backup_task::ID {
            backup_task::reconcile(&tx,id,&day,&now)?;
            continue;
        }
        if let Some(slot) = TASKS
            .iter()
            .find(|t| t.id == task)
            .and_then(Task::video_slot)
        {
            if settle_chrome_video_parent(&mut tx, id, &day, slot, &now, true)? {
                continue;
            }
            let last = crate::video_metrics::reconcile_scheduled(&tx, &day, slot, &now)?;
            let mut aggregate = if last.is_some() {
                video_result(&day, slot, Ok(last))
            } else {
                video_result(&day, slot, Ok(Some(json!({"state":"interrupted"}))))
            };
            merge_video_x(
                &mut aggregate,
                crate::video_x::reconcile(&tx, &day, slot, &now),
            );
            for platform in crate::video_creator::PLATFORMS {
                merge_creator_video(&mut aggregate,platform,crate::video_creator::reconcile(&tx,platform,&day,slot,&now));
            }
            let (status, reason, mut body) = aggregate;
            body["recovery"] = "read_existing_child_only".into();
            body["replayed"] = false.into();
            event(
                &tx,
                id,
                &now,
                "reconcile",
                json!({"replayed":false,"previous_status":"running"}),
            )?;
            finish(&tx, id, &now, status, &reason, body)?;
            continue;
        }
        finish(
            &tx,
            id,
            &now,
            "interrupted",
            "clock_restarted",
            json!({"step":"execute","reason":"上次运行中断，未确认结果；同一班次不自动重跑","recovery":"keep_previous_run"}),
        )?;
    }
    record_missed_days(&tx, parse(&now)?)?;
    tx.commit()?;
    Ok(lock)
}

fn inherit_completed_round(
    c: &Connection,
    t: &Task,
    cfg: &Config,
    slot: NaiveDate,
    now: &str,
) -> Result<()> {
    let Some(at) = due(cfg, slot)? else {
        return Ok(());
    };
    let plan = at.to_rfc3339();
    let day = business_date(t, slot)?.to_string();
    let raw:Option<String>=c.query_row("SELECT body FROM relationship_rounds WHERE kind=?1 AND day=?2 AND due=?3
      AND state IN ('assigned','no_eligible','source_incomplete') ORDER BY snapshot_rev DESC LIMIT 1",
      params![t.relationship,day,plan],|r|r.get(0)).optional()?;
    let Some(raw) = raw else { return Ok(()) };
    let note: Value = serde_json::from_str(&raw)?;
    let started = note["checked_at"]
        .as_str()
        .context("原班回执缺实际检查时间")?;
    anyhow::ensure!(parse(started)? >= at, "原班回执实际时间早于计划");
    let (status, reason, mut body) = assignment_result(&day, &note);
    body["source"] = json!("existing_relationship_clock");
    let written=c.execute("INSERT OR IGNORE INTO task_runs(task,slot_day,business_day,due,version,enabled,status,started,reason,body)
      VALUES(?1,?2,?3,?4,?5,1,?6,?7,?8,?9)",
      params![t.id,slot.to_string(),day,plan,cfg.version,status,started,reason,body.to_string()])?;
    if written == 1 {
        event(
            c,
            c.last_insert_rowid(),
            now,
            "existing_receipt",
            json!({"source":"existing_relationship_clock","replayed":false,
            "business_day":day,"planned_at":plan,"original_checked_at":started,"timezone":TZ,"owner":t.owner,
            "config":config_json(cfg),"result":body}),
        )?;
    }
    Ok(())
}

fn due(c: &Config, day: NaiveDate) -> Result<Option<DateTime<FixedOffset>>> {
    if c.at.is_empty()
        || c.weekday
            .is_some_and(|n| day.weekday().number_from_monday() != n)
    {
        return Ok(None);
    }
    Ok(beijing()
        .from_local_datetime(&day.and_time(clock(&c.at)?))
        .single())
}

fn business_date(t: &Task, slot: NaiveDate) -> Result<NaiveDate> {
    if t.relationship == Some("unfollow_review") {
        slot.pred_opt().context("日期没有前一天")
    } else {
        Ok(slot)
    }
}

fn record_missed_days(c: &Connection, now: DateTime<FixedOffset>) -> Result<()> {
    let today = now.date_naive();
    let when = now.to_rfc3339();
    for t in TASKS.iter().filter(|t| t.integration == CONNECTED && t.dispatch_channel().is_none()
        && t.id!=crate::w1_control::TASK) {
        let history = {
            let mut q =
                c.prepare("SELECT at,body FROM task_config_events WHERE task=?1 ORDER BY version")?;
            let rows = q.query_map([t.id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            rows.map(|row| -> Result<(Config, Option<DateTime<FixedOffset>>)> {
                let (saved, raw) = row?;
                let body: Value = serde_json::from_str(&raw)?;
                Ok((
                    serde_json::from_value(body["current"].clone())?,
                    (body["source"] == "existing_relationship_clock")
                        .then(|| parse(&saved))
                        .transpose()?,
                ))
            })
            .collect::<Result<Vec<_>>>()?
        };
        for (i, (cfg, legacy)) in history.iter().enumerate() {
            // The migration flag describes the old scheduler, not workbench ownership before the first start.
            let from = parse(&cfg.effective)?
                .max(legacy.unwrap_or(DateTime::UNIX_EPOCH.with_timezone(&beijing())));
            let to = history
                .get(i + 1)
                .map(|(c, _)| parse(&c.effective))
                .transpose()?
                .unwrap_or(now);
            let mut slot = from.date_naive().max(today - Duration::days(30));
            while slot < today && slot <= to.date_naive() {
                if let Some(at) = due(cfg, slot)?.filter(|at| *at >= from && *at < to) {
                    if (t.id==backup_task::ID && !backup_task::owns(c,slot)?)
                        || (t.id==offers_task::ID && !offers_task::owns(c,slot)?) {
                        slot+=Duration::days(1);
                        continue;
                    }
                    let day = business_date(t, slot)?.to_string();
                    let status = if cfg.enabled { "skipped" } else { "disabled" };
                    let (reason, message) = if cfg.enabled {
                        (
                            "no_run_record",
                            "该班未留下领取记录；重开后只登记缺口，不补做",
                        )
                    } else {
                        ("disabled", "计划时刻开关关闭；未执行")
                    };
                    let count=c.execute("INSERT OR IGNORE INTO task_runs(task,slot_day,business_day,due,version,enabled,status,reason,body)
                        SELECT ?1,?2,?3,?4,?5,?6,?7,'','{}' WHERE NOT EXISTS(
                          SELECT 1 FROM task_runs WHERE task=?1 AND slot_day=?2 AND started IS NOT NULL)",
                        params![t.id,slot.to_string(),day,at.to_rfc3339(),cfg.version,cfg.enabled,status])?;
                    if count == 1 {
                        let id = c.last_insert_rowid();
                        event(
                            c,
                            id,
                            &when,
                            "reconcile",
                            json!({"trigger":"startup_reconciliation","timezone":TZ,"owner":t.owner,
                            "config":config_json(cfg),"business_day":day,"planned_at":at.to_rfc3339(),"start_at":null}),
                        )?;
                        finish(
                            c,
                            id,
                            &when,
                            status,
                            reason,
                            json!({"step":"startup_reconciliation","summary":message,"replayed":false}),
                        )?;
                    }
                }
                slot += Duration::days(1);
            }
        }
    }
    Ok(())
}
fn next(c: &Connection, t: &Task, cfg: &Config, now: DateTime<Utc>) -> Result<Option<String>> {
    if !cfg.enabled {
        return Ok(None);
    }
    let day = now.with_timezone(&beijing()).date_naive();
    for days in 0..=7 {
        let date = day + Duration::days(days);
        if let Some(at) = due(cfg, date)? {
            let exists: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM task_runs WHERE task=?1 AND slot_day=?2
                AND (started IS NOT NULL OR version=?3))",
                params![t.id, date.to_string(), cfg.version],
                |r| r.get(0),
            )?;
        if !exists && at >= now && at >= parse(&cfg.effective)?
            && (t.id!=backup_task::ID || backup_task::owns(c,date)?)
            && (t.id!=offers_task::ID || offers_task::owns(c,date)?) {
                return Ok(Some(at.to_rfc3339()));
            }
        }
    }
    Ok(None)
}

fn finish(
    c: &Connection,
    id: i64,
    now: &str,
    status: &str,
    reason: &str,
    body: Value,
) -> Result<()> {
    c.execute(
        "UPDATE task_runs SET status=?2,finished=?3,reason=?4,body=?5 WHERE id=?1",
        params![id, status, now, reason, body.to_string()],
    )?;
    event(c, id, now, status, json!({"reason":reason,"result":body}))?;
    Ok(())
}
fn assignment_result(day: &str, note: &Value) -> (&'static str, &'static str, Value) {
    let state = note["state"].as_str().unwrap_or_default();
    let (status, reason, summary) = match state {
        _ if note["prior_slot"] == true => (
            "skipped",
            "previous_slot",
            "该业务日已有原班回执，沿用，没有再次派单",
        ),
        "assigned" => ("success", "assigned", "已生成待人工复核的关系单"),
        "no_eligible" => ("empty", "no_eligible", "本轮没有合格对象"),
        "source_incomplete" => ("partial", "source_incomplete", "已核当前材料；来源覆盖不足"),
        "growth_assigned_partial" => (
            "partial",
            "growth_assigned_partial",
            "已派有依据的增长复核单；其余来源或样本仍欠缺",
        ),
        "growth_evidence_incomplete" => (
            "partial",
            "growth_source_missing",
            "当日回复证据不足；未派增长单",
        ),
        "source_not_connected" => (
            "partial",
            "growth_source_missing",
            "没有经正式专窗核实的最新评论、认证回复者和活跃样本；没有派增长单",
        ),
        "awaiting_material" => (
            "waiting",
            "awaiting_material",
            "当日材料未入台；同一班次等材料",
        ),
        "account_held" => ("waiting", "account_held", "账号停点仍生效；尚未派单"),
        _ => ("failed", "unknown_executor_status", "执行器返回了未知结果"),
    };
    let assigned = note["assigned"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["task"].as_i64())
        .collect::<Vec<_>>();
    let mut dedup = std::collections::BTreeMap::<String, usize>::new();
    for item in note["skipped"].as_array().into_iter().flatten() {
        if let Some(code) = item["reason"].as_str() {
            *dedup.entry(code.into()).or_default() += 1;
        }
    }
    (
        status,
        reason,
        json!({"step":"relationship_dispatch","summary":summary,
        "snapshot_revision":note["snapshot_revision"],"candidate_source_complete":note["candidate_source_complete"],
        "strategy_version":note["strategy_version"],
        "growth_evidence":note["growth_evidence"],"legacy_follow_baseline":note["legacy_follow_baseline"],
        "new_task_ids":note["newly_assigned"].as_array().into_iter().flatten()
            .filter_map(|item|item["task"].as_i64()).collect::<Vec<_>>(),
        "screened":note["screened"],"skipped":note["skipped"],
        "browser_observation":note["browser_observation"],
        "counts":{"considered":note["eligible_before_dedup"],"assigned":assigned.len(),"platform_actions":0},
        "dedup":dedup,"task_ids":assigned,"evidence":[{"label":"关系派单回执","url":format!("/api/days/{day}/role-work")}]}),
    )
}

fn video_result(
    day: &str,
    slot: &str,
    capture: Result<Option<Value>>,
) -> (&'static str, String, Value) {
    let mut bili = json!({"platform":"bilibili","samples":[]});
    let (status, reason, summary) = match capture {
        Ok(None) => (
            "partial",
            "no_bound_work".to_owned(),
            "发布助手没有可核的已发布 B 站作品，未访问后台",
        ),
        Err(error) => {
            bili["error"] = error.to_string().into();
            (
                "partial",
                "bilibili_capture_not_completed".to_owned(),
                "B 站采样未完成；其他平台仍未接入",
            )
        }
        Ok(Some(capture)) if capture["target_resolution"].is_object() => {
            bili["target_resolution"] = capture["target_resolution"].clone();
            (
                "partial",
                "target_unconfirmed".to_owned(),
                "发布助手记录无法唯一确认本班作品，未访问后台",
            )
        }
        Ok(Some(capture)) => {
            let receipt = &capture["receipt"];
            if let Some(record) = receipt["platforms"].as_array().and_then(|p| p.first()) {
                bili = record.clone();
            } else {
                bili["status"] = receipt["result"]["status"].clone();
            }
            bili["probe_status"] = receipt["result"]["status"].clone();
            bili["stop_reason"] = receipt["result"]["reason"].clone();
            bili["job_slot"] = receipt["slot"].clone();
            bili["scope"] = receipt["scope"].clone();
            bili["target"] = receipt["target"].clone();
            if capture["state"] == "interrupted" || capture["state"] == "running" {
                (
                    "interrupted",
                    "clock_restarted".to_owned(),
                    "上次 B 站采样结果待核，同班未重试",
                )
            } else if bili["samples"].as_array().is_some_and(|a| !a.is_empty()) {
                (
                    "partial",
                    "bilibili_sampled_other_platforms_pending".to_owned(),
                    if receipt["scope"] == "bilibili_creator_fixture_storage" {
                        "B 站样页已采样；未取得真实平台读数"
                    } else {
                        "B 站已有样本；其他平台后台尚未接入"
                    },
                )
            } else {
                (
                    "partial",
                    bili["probe_status"]
                        .as_str()
                        .unwrap_or("bilibili_capture_not_completed")
                        .to_owned(),
                    "本班没有可核 B 站后台样本",
                )
            }
        }
    };
    if bili["status"].is_null() {
        bili["status"] = reason.clone().into();
    }
    let count = bili["samples"].as_array().map_or(0, Vec::len);
    (
        status,
        reason,
        json!({"step":"video_creator_capture","summary":summary,"slot":slot,
        "counts":{"bilibili_samples":count},"platforms":[
            {"platform":"x","status":"not_integrated","samples":[]},bili,
            {"platform":"youtube","status":"not_integrated","samples":[]},
            {"platform":"wechat","status":"not_integrated","samples":[]}],
        "evidence":if bili["job_slot"].is_string() {json!([{"label":"查看本班经营回执","url":format!("/?date={day}&view=insights")}])} else {json!([])}}),
    )
}

fn merge_video_x(aggregate: &mut (&'static str, String, Value), capture: Result<Option<Value>>) {
    let mut x = json!({"platform":"x","samples":[]});
    match capture {
        Ok(None) => return,
        Err(error) => {
            x["status"] = "capture_not_completed".into();
            x["error"] = error.to_string().into();
        }
        Ok(Some(value)) if value["no_target"] == true => {
            x["status"] = if value["hold"].is_object() {
                "account_stop"
            } else {
                "no_bound_work"
            }
            .into();
            x["hold"] = value["hold"].clone();
            x["target_resolution"] = value.clone();
        }
        Ok(Some(value)) => {
            let receipt = &value["receipt"];
            if let Some(p) = receipt["platforms"].as_array().and_then(|a| a.first()) {
                x = p.clone();
            }
            x["probe_status"] = receipt["result"]["status"].clone();
            x["stop_reason"] = receipt["result"]["reason"].clone();
            x["job_slot"] = receipt["slot"].clone();
            x["target"] = receipt["target"].clone();
            x["hold"] = receipt["result"]["stop"].clone();
            x["scope"] = receipt["scope"].clone();
            if x["samples"].as_array().is_none_or(|a| a.is_empty()) {
                x["status"] = receipt["result"]["status"].clone();
            }
            if value["state"] == "interrupted" {
                aggregate.0 = "interrupted";
                aggregate.1 = "clock_restarted".into();
            }
        }
    }
    let samples = x["samples"].as_array().map_or(0, Vec::len);
    let bili = aggregate.2["counts"]["bilibili_samples"]
        .as_u64()
        .unwrap_or(0);
    if aggregate.0 != "interrupted" && samples > 0 {
        aggregate.1 = if bili > 0 {
            "x_bilibili_sampled_other_platforms_pending"
        } else {
            "x_sampled_other_platforms_pending"
        }
        .into();
    }
    aggregate.2["counts"]["x_samples"] = samples.into();
    aggregate.2["platforms"][0] = x;
    aggregate.2["platforms"][2]["reason"] = "尚无本期已核 YouTube 作品与后台样本".into();
    aggregate.2["platforms"][3]["reason"] = "尚无本期已核视频号作品与后台样本".into();
    aggregate.2["summary"] = if aggregate.0 == "interrupted" {
        "上次采样结果有未决；同班不重采"
    } else if samples > 0 && bili > 0 {
        "X 与 B 站各有同班样本；YouTube、视频号仍缺证据"
    } else if samples > 0 {
        "已有本班 X 样本；其他平台按各自回执处置"
    } else if bili > 0 {
        "已有本班 B 站样本；X 与其他平台按各自停因处置"
    } else {
        "本班没有可核后台样本；各平台停因见分项"
    }
    .into();
}

fn merge_creator_video(aggregate:&mut (&'static str,String,Value),p:crate::video_creator::Platform,capture:Result<Option<Value>>) {
    let index=if p.id()=="youtube" {2}else{3};
    let entry=match capture {
        Ok(None)=>return,
        Err(e)=>json!({"platform":p.id(),"status":"capture_not_completed","reason":e.to_string(),"samples":[]}),
        Ok(Some(v)) if v["no_target"]==true=>json!({"platform":p.id(),"status":v["status"],
            "navigation_sent":false,"hold":v["hold"],"samples":[]}),
        Ok(Some(v))=>{
            if v["state"]=="interrupted" {aggregate.0="interrupted";aggregate.1="clock_restarted".into();}
            let receipt=&v["receipt"];
            let mut item=receipt["platforms"][0].clone();
            if item.is_null() {
                item=json!({"platform":p.id(),"status":receipt["result"]["status"],"samples":[]});
            }
            item["job_slot"]=receipt["slot"].clone();
            item["scope"]=receipt["scope"].clone();
            item["target"]=receipt["target"].clone();
            item["stop_reason"]=receipt["result"]["reason"].clone();
            item["navigation_sent"]=receipt["result"]["navigation_sent"].clone();
            item
        }
    };
    let count=entry["samples"].as_array().map_or(0,Vec::len);
    aggregate.2["counts"][format!("{}_samples",p.id())]=count.into();
    aggregate.2["platforms"][index]=entry;
    let sampled=aggregate.2["platforms"].as_array().unwrap().iter()
        .filter(|row|row["samples"].as_array().is_some_and(|samples|!samples.is_empty())).count();
    if aggregate.0!="interrupted" {
        if sampled==4 {
            let fixture=aggregate.2["platforms"].as_array().unwrap().iter().any(|row|
                row["scope"].as_str().is_some_and(|s|s.contains("fixture")));
            aggregate.0=if fixture {"partial"}else{"success"};
            aggregate.1=if fixture {"fixture_only"}else{"four_platforms_sampled"}.into();
            aggregate.2["summary"]=if fixture {"四个平台样页均有回执；不是实站采样"}else{"本班四个平台均有后台样本"}.into();
        } else if sampled>0 {
            aggregate.0="partial";
            aggregate.1="platform_samples_partial".into();
            aggregate.2["summary"]=format!("本班有 {sampled} 个平台取得样本；来源和缺口见各平台回执").into();
        }
    }
}

fn settle_chrome_video_parent(
    tx: &mut rusqlite::Transaction<'_>, id: i64, day: &str, slot: &str, when: &str,
    recovering: bool,
) -> Result<bool> {
    use crate::video_metrics::bili_chrome::{self, Parent};
    match bili_chrome::parent(tx, id, parse(when)?.with_timezone(&Utc), recovering)? {
        Parent::NotChrome => Ok(false),
        Parent::Waiting => Ok(true),
        Parent::Ready { bili, siblings } => {
            let mut aggregate = video_result(day, slot, Ok(Some(bili)));
            if let Some(siblings) = siblings {
                merge_video_x(&mut aggregate, siblings.x.into_result());
                merge_creator_video(&mut aggregate, crate::video_creator::Platform::Youtube, siblings.youtube.into_result());
                merge_creator_video(&mut aggregate, crate::video_creator::Platform::Wechat, siblings.wechat.into_result());
            } else {
                // The host stopped before saving sibling results. Use only original receipts.
                merge_video_x(&mut aggregate, crate::video_x::reconcile(tx, day, slot, when));
                for platform in crate::video_creator::PLATFORMS {
                    merge_creator_video(&mut aggregate, platform, crate::video_creator::reconcile(tx, platform, day, slot, when));
                }
            }
            let (status, reason, mut body) = aggregate;
            body["bilibili_executor"] = "chrome".into();
            if recovering { body["recovery"] = "read_existing_child_only".into(); }
            event(tx, id, when, "bilibili_chrome_finished", json!({"replayed":false}))?;
            finish(tx, id, when, status, &reason, body)?;
            Ok(true)
        }
    }
}

fn settle_waiting_chrome_video(c: &mut Connection, now: DateTime<Utc>) -> Result<()> {
    for id in crate::video_metrics::bili_chrome::running_ids(c)? {
        let tx_result = (|| -> Result<()> {
            let mut tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (task, day): (String, String) = tx.query_row(
                "SELECT task,business_day FROM task_runs WHERE id=?1 AND status='running'", [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let slot = TASKS.iter().find(|t| t.id == task).and_then(Task::video_slot)
                .context("Chrome B 站回执不属于原视频班")?;
            settle_chrome_video_parent(&mut tx, id, &day, slot, &stamp(now), false)?;
            tx.commit()?;
            Ok(())
        })();
        if let Err(error) = tx_result { eprintln!("B 站原班 {id} 回执尚未结算：{error:#}"); }
    }
    Ok(())
}

pub(crate) fn tick(app: &App) -> Result<()> {
    let now = Utc::now();
    let wall = now.with_timezone(&beijing());
    let date = wall.date_naive();
    let mut c = connection(&app.db)?;
    // Settle already-owned work even if a new host no longer selects Chrome.
    if let Err(error) = settle_waiting_chrome_video(&mut c, now) {
        eprintln!("B 站原班回执读取失败：{error:#}");
    }
    for t in TASKS.iter().filter(|t| t.integration == CONNECTED&&t.id!=crate::w1_control::TASK) {
        let video_slot = t.video_slot();
        if video_slot.is_some() && !app.video_clock {
            continue;
        }
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if t.id==backup_task::ID && (!app.daily || !backup_task::owns(&tx,date)?) {
            tx.commit()?;
            continue;
        }
        if t.id==offers_task::ID && (!app.daily || !offers_task::owns(&tx,date)?) {
            tx.commit()?;
            continue;
        }
        let cfg = config(&tx, t)?;
        if cfg.version == 0 {
            continue;
        }
        let when = stamp(now);
        let stale = {
            let mut q = tx.prepare(
                "SELECT id,reason FROM task_runs WHERE task=?1 AND status='waiting'
                AND (slot_day<?2 OR ?3=0)",
            )?;
            let rows = q.query_map(params![t.id, date.to_string(), cfg.enabled], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, old) in stale {
            finish(
                &tx,
                id,
                &when,
                "skipped",
                "wait_ended",
                json!({"step":"waiting","previous_reason":old,
                "summary":if !cfg.enabled {"配置已关闭，未继续等待"} else {"当天已结束，未继续等待"}}),
            )?;
        }
        let Some(at) = due(&cfg, date)? else {
            tx.commit()?;
            continue;
        };
        let mut growth_update = None;
        let old:Option<(i64,String,String,String,String,bool)>=tx.query_row(
            "SELECT id,status,reason,business_day,due,json_type(body,'$.growth_evidence') IS 'object'
             FROM task_runs WHERE task=?1 AND slot_day=?2
             AND (started IS NOT NULL OR version=?3 OR task IN ('backup','offers')) ORDER BY (started IS NOT NULL) DESC LIMIT 1",
            params![t.id,date.to_string(),cfg.version],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?;
        let (id, day, at) = if let Some((id, status, reason, day, original_due, growth_evidence)) =
            old
        {
            if !cfg.enabled {
                tx.commit()?;
                continue;
            }
            if t.relationship == Some("follow_candidate")
                && (growth_evidence || reason == "growth_source_missing")
                && matches!(status.as_str(), "success" | "partial" | "empty")
            {
                let input =
                    crate::relationship_parity::load_dispatch_capture(&app.reader.join(".scratch"));
                if let Some(sha) = input.sha.as_deref() {
                    let seen:bool=tx.query_row("SELECT EXISTS(
                        SELECT 1 FROM task_runs WHERE id=?1 AND json_extract(body,'$.growth_evidence.sha256')=?2
                        UNION ALL SELECT 1 FROM task_run_events WHERE run=?1
                          AND json_extract(body,'$.result.growth_evidence.sha256')=?2)",
                        params![id,sha],|r|r.get(0))?;
                    if !seen {
                        growth_update = Some(input);
                    }
                }
            }
            let increment: Option<(i64, i64)> = if t.relationship == Some("follow_candidate")
                && !growth_evidence
                && reason != "growth_source_missing"
                && matches!(status.as_str(), "success" | "partial" | "empty")
            {
                tx.query_row(
                    "SELECT rev,coalesce((SELECT max(snapshot_rev) FROM relationship_rounds
                       WHERE day=?1 AND kind='follow_candidate' AND state NOT IN ('awaiting_material','account_held')),0)
                     FROM snapshots WHERE day=?1",[&day],|r|Ok((r.get(0)?,r.get(1)?))).optional()?
                    .filter(|(current,previous)|current>previous)
            } else {
                None
            };
            if status != "waiting" && increment.is_none() && growth_update.is_none() {
                tx.commit()?;
                if t.relationship == Some("follow_candidate")
                    && growth_evidence
                    && matches!(status.as_str(), "success" | "partial" | "empty")
                    && app.growth_observer
                {
                    if let Err(error) = crate::growth_observation::continue_scheduled(app,&day) {
                        eprintln!("增长班次接续未领取：{error:#}");
                    }
                }
                continue;
            }
            let local_review = reason=="account_held" && t.relationship.is_some();
            let ready: bool = if growth_update.is_some() || increment.is_some() || local_review {
                true
            } else if reason == "awaiting_material" {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM snapshots WHERE day=?1)",
                    [&day],
                    |r| r.get(0),
                )?
            } else {
                true
            };
            if !ready {
                tx.commit()?;
                continue;
            }
            tx.execute(
                "UPDATE task_runs SET status='running',finished=NULL WHERE id=?1",
                [id],
            )?;
            let event_info = if let Some(input) = &growth_update {
                json!({"trigger":"growth_capture_changed","capture_sha256":input.sha,
                    "previous_status":status,"same_run":true,"config":config_json(&cfg),"owner":t.owner,"timezone":TZ})
            } else if let Some((current, previous)) = increment {
                json!({"trigger":"new_snapshot","previous_revision":previous,"snapshot_revision":current,
                    "previous_status":status,"same_run":true,"config":config_json(&cfg),"owner":t.owner,"timezone":TZ})
            } else {
                json!({"trigger":if local_review {"online_hold_does_not_block_local_review"} else {"waiting_condition_cleared"},
                    "previous_reason":reason,
                    "retry":"resume_same_slot_no_platform_request","config":config_json(&cfg),"owner":t.owner,"timezone":TZ})
            };
            event(
                &tx,
                id,
                &when,
                if increment.is_some() || growth_update.is_some() {
                    "addendum"
                } else {
                    "resume"
                },
                event_info,
            )?;
            (id, day, parse(&original_due)?)
        } else {
            if at > wall {
                tx.commit()?;
                continue;
            }
            let day = business_date(t, date)?.to_string();
            let skip = if !cfg.enabled {
                Some(("disabled", "disabled", "班次到点时开关关闭"))
            } else if at < parse(&cfg.effective)? {
                Some((
                    "skipped",
                    "configuration_effective_after_slot",
                    "此排程版本在计划时刻后才生效，从下个档口起执行",
                ))
            } else if wall - at > Duration::minutes(TICK_WINDOW) {
                Some((
                    "skipped",
                    "missed_window",
                    "服务未在计划后 15 分钟内领取，不补跑旧班",
                ))
            } else {
                None
            };
            tx.execute("INSERT INTO task_runs(task,slot_day,business_day,due,version,enabled,status,started,reason,body)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'','{}')",
                params![t.id,date.to_string(),day,at.to_rfc3339(),cfg.version,cfg.enabled,
                    if skip.is_some(){"skipped"}else{"running"},if skip.is_some(){None}else{Some(&when)}])?;
            let id = tx.last_insert_rowid();
            event(
                &tx,
                id,
                &when,
                "decision",
                json!({"trigger":"wall_clock","timezone":TZ,"owner":t.owner,"config":config_json(&cfg),
                "business_day":day,"planned_at":at.to_rfc3339(),"start_at":if skip.is_some(){None}else{Some(&when)}}),
            )?;
            if let Some((status, reason, summary)) = skip {
                finish(
                    &tx,
                    id,
                    &when,
                    status,
                    reason,
                    json!({"step":"claim","summary":summary,"counts":{"assigned":0}}),
                )?;
                tx.commit()?;
                continue;
            }
            (id, day, at)
        };
        if t.id==offers_task::ID {
            tx.commit()?;
            offers_task::launch(app,id,day,at)?;
            continue;
        }
        if t.id==backup_task::ID {
            let settings=backup_task::policy(&tx)?;
            tx.commit()?;
            backup_task::launch(app,id,day,settings)?;
            continue;
        }
        if let Some(slot) = video_slot {
            let chrome = app.video_bili_chrome && crate::video_metrics::bili_chrome::selected(&tx)?;
            tx.commit()?;
            let planned = at.to_rfc3339();
            let x_before_bili = (!chrome).then(|| crate::video_x::scheduled(app, &day, slot, &planned));
            let capture = if chrome {
                use crate::video_metrics::bili_chrome::{self, SavedCapture, Siblings, Start};
                match bili_chrome::prepare(app, id, &day, slot, &planned, TICK_WINDOW) {
                    Ok(Start::ParkRequired) => {
                        let siblings = Siblings {
                            x: SavedCapture::freeze(crate::video_x::scheduled(app, &day, slot, &planned)),
                            youtube: SavedCapture::freeze(crate::video_creator::scheduled(app, crate::video_creator::Platform::Youtube, &day, slot, &planned)),
                            wechat: SavedCapture::freeze(crate::video_creator::scheduled(app, crate::video_creator::Platform::Wechat, &day, slot, &planned)),
                        };
                        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                        bili_chrome::park(&tx, id, &siblings)?;
                        let when = stamp(Utc::now());
                        let body = json!({"step":"video_creator_capture","slot":slot,"summary":"等待原视频班的 Chrome B 站采样回执","bilibili_executor":"chrome"});
                        tx.execute("UPDATE task_runs SET body=?2 WHERE id=?1 AND status='running'", params![id,body.to_string()])?;
                        event(&tx, id, &when, "bilibili_chrome_waiting", json!({"scheduled_for":planned}))?;
                        tx.commit()?;
                        continue;
                    }
                    Ok(Start::Waiting) => continue,
                    Ok(Start::Immediate(receipt)) => Ok(receipt),
                    Err(error) => Err(error),
                }
            } else {
                crate::video_metrics::scheduled_capture(app, &day, slot, &planned)
            };
            let x = x_before_bili.unwrap_or_else(|| crate::video_x::scheduled(app, &day, slot, &planned));
            let mut aggregate = video_result(&day, slot, capture);
            merge_video_x(&mut aggregate, x);
            for platform in crate::video_creator::PLATFORMS {
                merge_creator_video(&mut aggregate,platform,crate::video_creator::scheduled(app,platform,&day,slot,&planned));
            }
            let (status, reason, body) = aggregate;
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            finish(&tx, id, &stamp(Utc::now()), status, &reason, body)?;
            tx.commit()?;
            continue;
        }
        let kind = t.relationship.context("任务没有配置执行器")?;
        let mut observation = None;
        let mut tx = if growth_update.is_some() {
            tx
        } else {
            tx.commit()?;
            if kind == "follow_candidate"
                && app.growth_observer
                && !crate::relationship_parity::has_current_growth_capture(
                    &app.reader.join(".scratch"),
                    &day,
                    Utc::now(),
                )
            {
                observation = Some(
                    crate::growth_observation::observe(app, &day).unwrap_or_else(
                        |e| json!({"status":"observer_unavailable","reason":e.to_string()}),
                    ),
                );
            }
            c.transaction_with_behavior(TransactionBehavior::Immediate)?
        };
        let mut save = tx.savepoint()?;
        let result = crate::relationship_schedule::run_managed(
            &save,
            &app.reader,
            NaiveDate::parse_from_str(&day, "%Y-%m-%d")?,
            kind,
            at,
            Utc::now(),
            growth_update,
            app.relationship_legacy_baseline,
        );
        let (status, reason, body) = match result {
            Ok(mut note) => {
                save.commit()?;
                if kind == "follow_candidate" {
                    note["browser_observation"] = observation
                        .or(crate::growth_observation::latest_status(&tx, &day,note["growth_evidence"]["sha256"].as_str())?)
                        .unwrap_or(Value::Null);
                }
                assignment_result(&day, &note)
            }
            Err(error) => {
                save.rollback()?;
                drop(save);
                let db_error = error
                    .downcast_ref::<rusqlite::Error>()
                    .and_then(|e| e.sqlite_error_code());
                let timed_out = matches!(
                    db_error,
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                );
                (
                    if timed_out { "timeout" } else { "failed" },
                    "relationship_executor_error",
                    json!({"step":"relationship_dispatch","summary":
                    "本地派单事务未完成，未写入新关系单；不会自动重复执行","sqlite_code":db_error.map(|e|format!("{e:?}"))}),
                )
            }
        };
        finish(&tx, id, &stamp(Utc::now()), status, reason, body)?;
        tx.commit()?;
    }
    Ok(())
}

fn summary(row: &rusqlite::Row<'_>, t: &Task) -> rusqlite::Result<Value> {
    let id = row.get::<_, i64>(0)?.to_string();
    let body: Value = serde_json::from_str(&row.get::<_, String>(10)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let mut result = json!({"run_id":id,"diagnostic_id":id,"task":t.id,"owner":t.owner,"entry":t.entry,"date":row.get::<_,String>(1)?,
        "slot_day":row.get::<_,String>(2)?,"planned_at":row.get::<_,String>(3)?,"schedule_version":row.get::<_,i64>(4)?,
        "enabled":row.get::<_,bool>(5)?,"status":row.get::<_,String>(6)?,"started_at":row.get::<_,Option<String>>(7)?,
        "finished_at":row.get::<_,Option<String>>(8)?,"reason":row.get::<_,String>(9)?,"timezone":TZ,
        "trigger":if body["source"]=="existing_relationship_clock" {"existing_relationship_clock"} else if body["step"]=="startup_reconciliation" {"startup_reconciliation"} else {"wall_clock"},
        "summary":body["summary"],"evidence":body["evidence"].as_array().cloned().unwrap_or_default(),"result":body});
    if t.id == "relationship_follow" {
        result["responsibilities"] = growth_responsibilities();
        let ready = body["candidate_source_complete"] == true;
        let source = match result["reason"].as_str() {
            Some("growth_source_missing") if body["growth_evidence"].is_null() => {
                ("source_not_connected", "增长观察来源未接")
            }
            Some("growth_source_missing") => ("missing_evidence", "缺本班可核增长证据"),
            Some("account_held") => ("account_stop", "账号暂停，未发在线请求"),
            _ if ready => ("verified", "本班来源有可核证据"),
            _ if result["started_at"].is_null() => ("not_run", "本班未实际启动"),
            _ => ("incomplete", "本班来源未核完整"),
        };
        result["growth_handoff"] = json!({"source_status":source.0,"source_label":source.1,
            "eligible":ready.then(||body["counts"]["considered"].as_u64()).flatten(),
            "assigned":body["counts"]["assigned"].as_u64(),"platform_actions":body["counts"]["platform_actions"].as_u64(),
            "started_at":result["started_at"],"diagnostic_href":format!("/api/task-admin/runs/{id}")});
    }
    Ok(result)
}

fn growth_responsibilities() -> Value {
    json!({"execution":{"owner":"采集","work":"取候选及初核"},
        "oversight":{"owner":"统筹","work":"增长异常巡检"},
        "recovery":{"owner":"统筹","work":"核实恢复后决定接续"}})
}
const RUN_COLUMNS: &str =
    "id,business_day,slot_day,due,version,enabled,status,started,finished,reason,body";

#[derive(Default, Deserialize)]
pub(crate) struct Filters {
    date: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
}
fn history(c: &Connection, t: &Task, f: &Filters) -> Result<Vec<Value>> {
    let mut q = c.prepare(&format!(
        "SELECT {RUN_COLUMNS} FROM task_runs WHERE task=?1
      AND (?2 IS NULL OR business_day=?2) AND (?3 IS NULL OR status=?3) ORDER BY id DESC LIMIT ?4"
    ))?;
    let rows = q.query_map(
        params![
            t.id,
            f.date,
            f.status.as_deref().filter(|s| !s.is_empty()),
            f.limit.unwrap_or(20).clamp(1, 100)
        ],
        |r| summary(r, t),
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
fn changes(c: &Connection, t: &Task) -> Result<Vec<Value>> {
    let mut q=c.prepare("SELECT version,at,body FROM task_config_events WHERE task=?1 ORDER BY version DESC LIMIT 100")?;
    let rows = q.query_map([t.id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    rows.map(|r| {
        let (version, at, body) = r?;
        Ok(json!({"version":version,"at":at,"change":serde_json::from_str::<Value>(&body)?}))
    })
    .collect()
}
fn describe(c: &Connection, t: &Task, active: bool, now: DateTime<Utc>) -> Result<Value> {
    let cfg = config(c, t)?;
    let managed = t.integration == CONNECTED && active;
    let dispatch = t.dispatch_channel();
    let runs = history(
        c,
        t,
        &Filters {
            limit: Some(3),
            ..Filters::default()
        },
    )?;
    let last_actual = if runs.first().is_some_and(|r| r["started_at"].is_string()) {
        runs.first().cloned()
    } else {
        let mut q=c.prepare(&format!("SELECT {RUN_COLUMNS} FROM task_runs WHERE task=?1 AND started IS NOT NULL ORDER BY id DESC LIMIT 1"))?;
        q.query_row([t.id], |r| summary(r, t)).optional()?
    };
    let mut result = json!({"id":t.id,"name":t.name,"owner":t.owner,"entry":t.entry,"category":t.category,
        "integration":if dispatch.is_some() && !active {MISSING} else {t.integration},
        "controllable":managed,"enabled":(t.integration==CONNECTED && (dispatch.is_none() || active)).then_some(cfg.enabled),"version":cfg.version,
        "reason":if dispatch.is_some() && !active {"自动提交只在隔离站点可用"} else if t.integration!=CONNECTED {t.reason} else if !active && t.video_slot().is_some() {"此实例未接管后台采样班次"} else if !active {"此实例没有运行工作台时钟"} else if !cfg.enabled {"已关闭"} else if dispatch.is_some() {t.reason} else {""},
        "schedule":{"kind":if dispatch.is_some() {"per_release"} else if cfg.at.is_empty() {"manual"}else {"fixed"},
            "text":if dispatch==Some("x-intake") {"采集岗交接后逐列执行".into()} else if dispatch.is_some() {"按每篇放行时间执行".into()} else if let Some(n)=cfg.weekday {format!("周{} {}",["","一","二","三","四","五","六","日"][n as usize],cfg.at)}else{cfg.at.clone()},
            "editable":dispatch.is_none(),"at":cfg.at,"weekday":cfg.weekday,"timezone":TZ,"next_at":if managed && dispatch.is_none() {next(c,t,&cfg,now)?}else{None}},
        "last_run":runs.first(),"last_actual_run":last_actual,"recent_runs":runs});
    match t.id {
        "github_stars" | "github_candidates" => result["entry_url"] = "/?view=task-admin&tab=morning".into(),
        "production" => result["entry_url"] = "/?view=write&tab=daily-script".into(),
        _ => (),
    }
    if t.id == "relationship_follow" {
        result["responsibilities"] = growth_responsibilities();
        result["growth_handoff"] = result["last_actual_run"]["growth_handoff"].clone();
    }
    if t.id == "x_short_local_dispatch" && active {
        // 卡可控、扩展连接、单稿履行是三件事:这张卡只管第一件。扩展连接
        // 状态如实读回本机配对台账(表可能尚未初始化,读不到就当未配对),
        // 不据此改变卡的可控性;单稿履行由队列单自身状态证明,不在此推测。
        let pairing:Option<(String,i64)>=c.query_row(
            "SELECT paired_at,(SELECT COUNT(*) FROM browser_extension_pairing_events) FROM browser_extension_pairing WHERE id=1",
            [],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).optional().unwrap_or(None);
        result["name"]="X 短帖 · 本机排期投递".into();
        result["reason"]=if !cfg.enabled {"已关闭".into()}
            else {"开启时由服务端时钟按每稿放行时刻派发给已配对扩展；暂停不毁排队单，有意图只对账，过窗不补发".into()};
        result["extension_connection"]=json!({
            "paired":pairing.is_some(),
            "paired_at":pairing.as_ref().map(|(at,_)|at.clone()),
            "pairing_events":pairing.map(|(_,n)|n).unwrap_or(0),
            "note":"配对只证明扩展曾与本机工作台配对；卡开关不依赖连接状态，履行由队列单证明"
        });
    }
    Ok(result)
}

fn describe_w1(c:&Connection,app:&App,t:&Task,now:DateTime<Utc>)->Result<Value> {
    let mut row=describe(c,t,t.active(app),now)?;
    let today=now.with_timezone(&beijing()).date_naive();
    let tomorrow=today.succ_opt().context("业务日期上限")?;
    let today=today.to_string();
    let tomorrow=tomorrow.to_string();
    let latest=crate::w1_control::latest(c)?;
    let current=crate::w1_control::decision(c,&today)?;
    let today_status=crate::morning_w1::automatic_status(c,&app.docs,&today)?;
    let next_status=crate::morning_w1::automatic_status(c,&app.docs,&tomorrow)?;
    row["controllable"]=app.daily.into();
    row["schedule"]["editable"]=false.into();
    row["entry_url"]=format!("/api/days/{today}/morning-w1").into();
    row["w1_control"]=json!({"current":current,"latest":latest,"engine_running":t.active(app),
        "today":today_status,"tomorrow":next_status});
    let state=today_status["state"].as_str().unwrap_or_default();
    let single_day=today_status["authority_kind"]=="single_day";
    let mut reason=match (state,single_day){
        ("authority_error"|"authority_changed",_)=>"今日授权待核",
        ("scheduled",true) if t.active(app) && crate::w1_control::due(&today)? > now =>
            "今日 W1 已单日移交工作台，待到点冻结队列，尚未运行",
        ("scheduled",true)=>"今日 W1 已单日移交工作台，队列尚未冻结",
        ("accepted",true)=>"今日 W1 已按单日授权冻结并接收队列",
        ("missed_opening",true)=>"今日 W1 已单日移交工作台，但未在开班窗口接收，不补跑",
        _ if current.as_ref().is_none_or(|v|v["owner"]=="legacy")=>"原采集持有日常执行权",
        _ if current.as_ref().is_some_and(|v|v["enabled"]==false)=>"已关闭工作台班次；执行权没有交还",
        _=>"持续归工作台；单日原件优先",
    }.to_owned();
    if let Some(plan)=latest.as_ref().filter(|v|v["owner"]=="workbench"){
        if let Some(day)=plan["effective_day"].as_str().filter(|d|*d>today.as_str()){
            reason.push_str(&format!("；{day} 起长期归工作台"));
            if plan["enabled"]==false{reason.push_str("（班次关闭）");}
        }
    }
    if !t.active(app){reason.push_str("；此实例未运行 W1 执行器");}
    row["reason"]=reason.into();
    let next=if t.active(app){
        let future=latest.as_ref().filter(|r|r["enabled"]==true)
            .and_then(|r|r["effective_day"].as_str()).filter(|d|*d>tomorrow.as_str());
        [Some(today.as_str()),Some(tomorrow.as_str()),future].into_iter().flatten()
            .filter_map(|d| {
                let at=crate::w1_control::due(d).ok()?;
                if at<=now{return None;}
                let status=crate::morning_w1::automatic_status(c,&app.docs,d).ok()?;
                (status["state"]=="scheduled").then(||at.to_rfc3339())
            }).next()
    }else{None};
    row["schedule"]["next_at"]=json!(next);
    Ok(row)
}

pub(crate) fn sync_w1_run(c:&Connection,day:&str,receipt:&Value)->Result<()> {
    let version=receipt["config_version"].as_i64().unwrap_or(0);
    let state=receipt["state"].as_str().unwrap_or_default();
    let started=receipt["accepted_at"].as_str();
    let (pending, read, reused, stopped, other):(i64,i64,i64,i64,i64)=if state=="accepted" {
        c.query_row("SELECT
            count(*) FILTER (WHERE state<>'settled'),
            count(*) FILTER (WHERE json_extract(result,'$.outcome')='read'),
            count(*) FILTER (WHERE json_extract(result,'$.outcome') IN ('already_read','reused_snapshot')),
            count(*) FILTER (WHERE json_extract(result,'$.outcome') IN ('protected_stop','access_denied','challenge','rate_limit','denied')),
            count(*) FILTER (WHERE state='settled' AND coalesce(json_extract(result,'$.outcome'),'') NOT IN
                ('read','already_read','reused_snapshot','protected_stop','access_denied','challenge','rate_limit','denied'))
            FROM w1_groups WHERE day=?1 AND queued_ids<>'[]'",[day],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?
    }else{(0,0,0,0,0)};
    let (status,reason,summary)=match state {
        "disabled"=>("disabled","ownership_retained","W1 已关闭，执行权仍在工作台"),
        "missed_opening"=>("skipped","missed_opening","W1 未在开班窗口接收；不补跑"),
        "accepted" if pending>0=>("running","accepted","已接收实际 W1 队列；网页读回逐组记录"),
        "accepted" if stopped+other>0=>("partial","source_gaps","W1 已收班，保留停点与未读项"),
        "accepted"=>("success","captured","冻结队列各组已有可用读回"),
        _=>return Ok(()),
    };
    let at=stamp(Utc::now());
    let existing:Option<(i64,String)>=c.query_row("SELECT id,status FROM task_runs WHERE task=?1 AND slot_day=?2 AND version=?3",
        params![crate::w1_control::TASK,day,version],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let body=json!({"step":if state=="missed_opening"{"startup_reconciliation"}else{"w1_ownership"},
        "summary":summary,"receipt":receipt,
        "counts":{"pending":pending,"read":read,"reused":reused,"stop":stopped,"other":other},
        "evidence":[{"label":"W1 原业务日逐组回执","url":format!("/api/days/{day}/morning-w1")}]});
    c.execute("INSERT INTO task_runs(task,slot_day,business_day,due,version,enabled,status,started,finished,reason,body)
      VALUES(?1,?2,?2,?3,?4,?5,?6,?7,?8,?9,?10)
      ON CONFLICT(task,slot_day,version) DO UPDATE SET status=excluded.status,reason=excluded.reason,body=excluded.body,
      finished=coalesce(task_runs.finished,excluded.finished)",
      params![crate::w1_control::TASK,day,receipt["planned_at"].as_str().context("W1 回执缺班次")?,version,
        state!="disabled",status,started,(status!="running").then_some(&at),reason,body.to_string()])?;
    if existing.as_ref().is_none_or(|(_,old)|old!=status){
        let id=existing.map_or_else(||c.last_insert_rowid(),|(id,_)|id);
        event(c,id,&at,if status=="running"{"accepted"}else{"settled"},body)?;
    }
    Ok(())
}

fn daily_review_path(docs: &Path, date: &str) -> Option<std::path::PathBuf> {
    let root = docs.join("runs").canonicalize().ok()?;
    let expected = root.join(date).join("daily-review.md");
    let file = expected.canonicalize().ok()?;
    (file == expected && file.is_file()).then_some(file)
}

fn last_daily_review(docs: &Path, now: DateTime<Utc>) -> Option<Value> {
    let yesterday = now.with_timezone(&beijing()).date_naive().pred_opt()?;
    (0..30).find_map(|i|{
        let date=(yesterday-Duration::days(i)).to_string();
        daily_review_path(docs,&date).map(|_|json!({"label":"打开业务日复盘原件","date":date,
            "href":format!("/api/task-admin/daily-review/{date}"),"source":"existing_daily_review","execution_verified":false}))
    })
}

pub(crate) async fn daily_review(
    State(app): State<Arc<App>>,
    Route(date): Route<String>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    valid_day(&date)?;
    let path = daily_review_path(&app.docs, &date)
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "该业务日暂无复盘原件"))?;
    let body = std::fs::read_to_string(path).map_err(anyhow::Error::from)?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response())
}
pub(crate) async fn weekly_review(
    State(app): State<Arc<App>>,
    Route((date, kind)): Route<(String, String)>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    valid_day(&date)?;
    let day = NaiveDate::parse_from_str(&date, "%Y-%m-%d").map_err(anyhow::Error::from)?;
    let body = crate::external_task_results::weekly_original(&app.docs, day, &kind)
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "该周报原件不存在"))?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response())
}

pub(crate) async fn morning_original(
    State(app): State<Arc<App>>,
    Route((date, kind)): Route<(String, String)>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    valid_day(&date)?;
    let day = NaiveDate::parse_from_str(&date, "%Y-%m-%d").map_err(anyhow::Error::from)?;
    let body = crate::external_task_results::morning_original(&app.docs, day, &kind)
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "该晨采原件不存在"))?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response())
}

pub(crate) async fn patrol_original(
    State(app): State<Arc<App>>,
    Route((date, task)): Route<(String, String)>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    valid_day(&date)?;
    let day=NaiveDate::parse_from_str(&date,"%Y-%m-%d").map_err(anyhow::Error::from)?;
    let body=crate::external_task_results::patrol_original(&app.docs,day,&task)
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND,"该业务日没有这班巡检原件"))?;
    Ok(([
        (header::CONTENT_TYPE,"text/plain; charset=utf-8"),
        (header::CACHE_CONTROL,"no-store"),
        (header::X_CONTENT_TYPE_OPTIONS,"nosniff"),
    ],body).into_response())
}

pub(crate) async fn read(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let c = connection(&app.db)?;
    let now = Utc::now();
    let mut tasks = TASKS
        .iter()
        .map(|t| {
            if t.id==crate::w1_control::TASK {return describe_w1(&c,&app,t,now);}
            if t.id==backup_task::ID {return backup_task::describe(&c,&app,t,now);}
            if t.id==offers_task::ID {return offers_task::describe(&c,&app,t,now);}
            describe(
                &c,
                t,
                t.active(&app),
                now,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    if let Some(task) = tasks.iter_mut().find(|t| t["id"] == "daily_review") {
        task["last_artifact"] = last_daily_review(&app.docs, now).unwrap_or(Value::Null);
    }
    let metric_profiles = crate::video_metrics::profiles(&c)?;
    let bili_hold = crate::browser_work::held_for(&c,crate::video_metrics::BILI_ACCOUNT,"bilibili-metrics")?;
    let x_hold=|scope:&str|->ApiResult<Option<Value>> {
        Ok(crate::browser_work::held_for(&c,crate::relationship::ACCOUNT,scope)?.map(|row|{
            let evidence=row["evidence"].as_str().unwrap_or_default();
            let status=[401,403,429].into_iter().find(|code|evidence.contains(&format!("HTTP {code}")));
            json!({"id":row["id"],"account":crate::relationship::ACCOUNT,"scope":row["scope"],"reason":row["reason"],
                "http_status":status,"observed_at":row["observed_at"],"not_before":row["not_before"],
                "source_task":row["source_task"],"source_day":row["source_day"],"network":row["network"],"recovery":"unconfirmed"})
        }))
    };
    let x_metrics_hold=x_hold("x-metrics")?;
    for task in &mut tasks {
        if task["id"]=="morning" {
            let today=now.with_timezone(&beijing()).date_naive();
            let today_status=crate::morning_w1::automatic_status(&c,&app.docs,&today.to_string())?;
            let tomorrow=today.succ_opt().unwrap_or(today);
            let next_status=crate::morning_w1::automatic_status(&c,&app.docs,&tomorrow.to_string())?;
            let recent={
                let mut stmt=c.prepare("SELECT body FROM w1_automatic_runs ORDER BY day DESC LIMIT 14").map_err(anyhow::Error::from)?;
                let rows=stmt.query_map([],|r|r.get::<_,String>(0)).map_err(anyhow::Error::from)?;
                let rows=rows.collect::<rusqlite::Result<Vec<_>>>().map_err(anyhow::Error::from)?;
                rows.iter().map(|s|serde_json::from_str::<Value>(s)).collect::<serde_json::Result<Vec<_>>>()
                    .map_err(anyhow::Error::from)?
            };
            task["w1_automatic"]=json!({"observer_enabled":app.w1==crate::morning_w1::Execution::Native,
                "today":today_status,"tomorrow":next_status,"recent_runs":recent});
            let day=today.to_string();
            task["forum_w2"]=json!({"engine_enabled":app.forum_w2_native,
                "today":crate::morning_round::native::release_status(&c,&app,&day)?,
                "accepted":crate::morning_round::native::available(&c,&day)?,
                "receipt_url":format!("/api/days/{day}/morning-round"),
                "parameters_url":"/api/task-admin/morning_forum_w2/parameters"});
        }
        if let Some((scope,affected))=match task["id"].as_str(){
            Some("morning")=>Some(("x-intake","X 列表在线读取")),
            Some("relationship_follow")=>Some(("x-follow","最新评论和候选账号在线核查；本地筛选照常")),
            Some("relationship_review")=>Some(("x-unfollow","回关在线核查与关系动作；本地到期派单照常")),
            Some("x_short_schedule")=>Some(("x-short","短帖专窗和平台排期")),
            Some("x_article_delivery")=>Some(("x-article","长文专窗与平台回读")),
            _=>None,
        } {
            if let Some(mut hold)=x_hold(scope)? {
                hold["affected"]=affected.into();
                task["online_hold"]=hold;
            }
        }
        if let Some(kind)=match task["id"].as_str() {
            Some("relationship_review")=>Some("unfollow_review"),
            Some("relationship_follow")=>Some("follow_candidate"),
            _=>None,
        } {
            let beijing_today=now.with_timezone(&beijing()).date_naive();
            let date=task["last_run"]["date"].as_str().and_then(|d|NaiveDate::parse_from_str(d,"%Y-%m-%d").ok())
                .unwrap_or_else(||if kind=="unfollow_review" {beijing_today.pred_opt().unwrap_or(beijing_today)} else {beijing_today});
            task["entry_url"]=format!("/?date={date}&view=work&relationship={kind}&actor=%E9%87%87%E9%9B%86").into();
        }
        if let Some(id) = task["id"].as_str() {
            if let Some(mut external) = crate::external_task_results::read(id, &app.docs) {
                let reason = format!(
                    "{}。{}",
                    task["reason"].as_str().unwrap_or_default(),
                    external["summary"].as_str().unwrap_or_default()
                );
                let fallback = format!("/api/task-admin/{id}/external-result");
                if id==backup_task::ID {external["artifact_href"]=fallback.clone().into();}
                if task["last_artifact"].is_null() && !external.get("latest_completed").is_some_and(Value::is_null) {
                    task["last_artifact"] = json!({"label":external["artifact_label"].as_str().unwrap_or("查看原作业结果"),
                        "date":external["artifact_date"],"href":external["artifact_href"].as_str().unwrap_or(&fallback),
                        "source":external["source"],"execution_verified":false});
                }
                task["external_result"] = external;
                task["reason"] = reason.into();
            } else if let Some(artifact)=crate::external_task_results::previous_patrol_artifact(
                &app.docs,now.with_timezone(&beijing()).date_naive(),id) {
                task["last_artifact"]=artifact;
            }
        }
        if matches!(task["id"].as_str(), Some("video_evening" | "video_late")) {
            let mut platforms = json!([
                {"id":"x","name":"X","integration":MISSING,"source":"账号 @example_workbench_account；上期原帖和历史后台原件可读",
                 "reason":"未配置正式 X 统计专窗；无人值守后台采样未接"},
                {"id":"bilibili","name":"B 站","integration":MISSING,"source":"作者 0；上期公开播放原件可读",
                 "reason":"未配置正式 B 站统计专窗；公开播放不能代替创作者后台数据"},
                {"id":"youtube","name":"YouTube","integration":MISSING,"source":"发布助手可回填作品链接",
                 "reason":"尚无已核可用的登录后台、节目作品 ID 与自动采样"},
                {"id":"wechat","name":"微信视频号","integration":MISSING,"source":"发布助手可回填发布结果",
                 "reason":"尚无已核可用的登录后台、稳定作品 ID 与自动采样"}
            ]);
            for p in platforms.as_array_mut().unwrap() {
                let lane=match p["id"].as_str(){
                    Some("x")=>"x-metrics",Some("bilibili")=>"bilibili-metrics",
                    Some("youtube")=>"youtube-metrics",Some("wechat")=>"wechat-video-metrics",
                    _=>continue,
                };
                let (desktop_engine,desktop_available)=crate::browser_routing::effective_desktop(&c,lane)?;
                let engine_enabled=app.video_clock&&match lane{
                    "x-metrics"=>app.video_x_live,
                    "bilibili-metrics"=>true,
                    _=>app.video_creator_live,
                };
                let bili_chrome = lane == "bilibili-metrics" && app.video_bili_chrome && crate::video_metrics::bili_chrome::selected(&c)?;
                p["browser_execution"]=json!({"desktop_open":{"engine":desktop_engine,"available":desktop_available},
                    "scheduled_reader":{"engine":if !engine_enabled{None}else if bili_chrome{Some("chrome")}else if app.firefox_observer.is_some(){Some("firefox")}else{None},
                        "state":if !engine_enabled{"disabled"}else if bili_chrome{"chrome_extension"}else if app.firefox_observer.is_none(){"reader_unavailable"}else{"managed_firefox"}}});
                let registered = metric_profiles.iter().find(|r| r["platform"] == p["id"]);
                let configured = registered.is_some_and(|r| r["configured"] == true);
                let verified = registered.is_some_and(|r| r["live_verified"] == true);
                p["configured"] = json!(configured);
                p["live_verified"] = json!(verified);
                if verified {
                    p["reason"] = "已取得真实创作后台样本；这条自动归集班次尚未接管".into();
                } else if configured {
                    p["reason"] = "已登记专用 Firefox 配置；登录、作品和后台采样仍待核".into();
                }
                if p["id"] == "bilibili" {
                    p["integration"] = CONNECTED.into();
                    p["scheduled_enabled"] = json!(app.video_clock && task["enabled"] == true);
                    p["reason"] = if !app.video_clock {
                        "后台执行器已接入；正式班次未接管"
                    } else if bili_chrome {
                        "已选日常 Chrome 处理定时采样；账号、作品与样本以本班回执为准"
                    } else if !configured {
                        "尚未登记 B 站统计专窗"
                    } else {
                        "从发布助手确认本班作品后采样；以本班回执为准"
                    }
                    .into();
                    if let Some(hold) = &bili_hold {
                        p["availability"]="account_stop".into();
                        p["online_hold"]=hold.clone();
                        p["reason"] = if matches!(
                            hold["reason"].as_str(),
                            Some("login" | "login_required")
                        ) {
                            "已登记统计专窗；创作中心要求登录，尚无后台样本"
                        } else {
                            "B 站统计账号有未恢复的访问停点"
                        }
                        .into();
                    }else if !configured{
                        p["availability"]="profile_unconfigured".into();
                    }else if !verified{
                        p["availability"]="creator_read_unverified".into();
                    }
                }
                if let Some(platform)=crate::video_creator::PLATFORMS.into_iter().find(|platform|p["id"]==platform.id()) {
                    let ready=crate::video_creator::readiness(&c,platform,&app)?;
                    p["integration"]=CONNECTED.into();
                    p["scheduled_enabled"]=json!(app.video_clock && app.video_creator_live && task["enabled"]==true);
                    p["availability"]=ready["status"].clone();
                    p["reason"]=match ready["status"].as_str() {
                        Some("account_unconfigured"|"account_identity_unconfirmed")=>"尚缺已核的统计账号",
                        Some("no_bound_work")=>"尚缺和交付期次对应的作品 ID 与实发时间",
                        Some("shared_profile_unconfigured")=>"尚缺受管共享窗口配置",
                        Some("account_stop")=>"该账号有未恢复的访问停点",
                        _ if !app.video_creator_live=>"已登记，但本实例未启用后台读取",
                        _ if verified=>"已有真实单作品后台样本；本班以回执为准",
                        _=>"已登记，登录和真实单作品后台读数待验",
                    }.into();
                }
                if let Some(hold) = x_metrics_hold.as_ref().filter(|_| p["id"] == "x") {
                    let mut specific = hold.clone();
                    specific["affected"] = "X 后台读数".into();
                    p["online_hold"] = specific;
                }
                if p["id"] == "x" {
                    p["integration"] = CONNECTED.into();
                    p["scheduled_enabled"] =
                        json!(app.video_clock && app.video_x_live && task["enabled"] == true);
                    p["availability"]=if x_metrics_hold.is_some(){"account_stop"}
                        else if !engine_enabled{"not_enabled"}
                        else if !configured{"profile_unconfigured"}
                        else if !verified{"creator_read_unverified"}
                        else{"bound"}.into();
                    p["reason"] = if x_metrics_hold.is_some() {
                        "X 后台读数有访问停点，导航前停止"
                    } else if !app.video_x_live || !app.video_clock {
                        "本实例未启用 X 到点后台读数；已有样本仍可回查"
                    } else if !configured {
                        "没有登记 X 统计专用 Firefox"
                    } else {
                        "只核已独立确认的原帖和作品；以本班回执为准"
                    }
                    .into();
                }
            }
            task["platforms"] = platforms;
        } else if task["id"] == "x_article_delivery" {
            task["entry_url"] = json!("/?view=work");
        }
    }
    Ok(Json(
        json!({"timezone":TZ,"generated_at":stamp(now),"tasks":tasks}),
    ))
}
#[derive(Deserialize)]
pub(crate) struct ExternalDate {
    date: Option<String>,
}

pub(crate) async fn external_result(
    State(app): State<Arc<App>>,
    Route(id): Route<String>,
    Query(filter): Query<ExternalDate>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let t = task(&id)?;
    let result=if let Some(date)=filter.date {
        valid_day(&date)?;
        if !crate::external_task_results::is_patrol(t.id) {
            return Err(invalid(StatusCode::BAD_REQUEST,"该回执不支持按业务日选择"));
        }
        let day=NaiveDate::parse_from_str(&date,"%Y-%m-%d").map_err(anyhow::Error::from)?;
        crate::external_task_results::patrol_result(&app.docs,day,t.id)
    } else {
        crate::external_task_results::read(t.id, &app.docs)
    };
    result.map(Json)
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "该原作业暂没有可核验的本机结果"))
}
pub(crate) async fn runs(
    State(app): State<Arc<App>>,
    Route(id): Route<String>,
    Query(f): Query<Filters>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    if let Some(d) = f.date.as_deref() {
        valid_day(d)?;
    }
    let c = connection(&app.db)?;
    Ok(Json(json!(history(&c, task(&id)?, &f)?)))
}
pub(crate) async fn config_history(
    State(app): State<Arc<App>>,
    Route(id): Route<String>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    Ok(Json(json!(changes(&connection(&app.db)?, task(&id)?)?)))
}
pub(crate) async fn detail(
    State(app): State<Arc<App>>,
    Route(id): Route<i64>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let c = connection(&app.db)?;
    let name = c
        .query_row("SELECT task FROM task_runs WHERE id=?1", [id], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .map_err(anyhow::Error::from)?
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "没有该次运行"))?;
    let t = task(&name)?;
    let mut row = c
        .query_row(
            &format!("SELECT {RUN_COLUMNS} FROM task_runs WHERE id=?1"),
            [id],
            |r| summary(r, t),
        )
        .map_err(anyhow::Error::from)?;
    let mut q = c
        .prepare("SELECT at,phase,body FROM task_run_events WHERE run=?1 ORDER BY seq")
        .map_err(anyhow::Error::from)?;
    let list = q
        .query_map([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(anyhow::Error::from)?;
    let events = list
        .map(|r| {
            let (at, phase, body) = r?;
            Ok(json!({"at":at,"phase":phase,"data":serde_json::from_str::<Value>(&body)?}))
        })
        .collect::<Result<Vec<_>>>()?;
    row["task_id"] = json!(t.id);
    row["task_name"] = json!(t.name);
    row["evidence_links"] = json!(row["evidence"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| json!({"label":e["label"],"href":e["url"]}))
        .collect::<Vec<_>>());
    row["diagnostics"] = json!({"events":events,"result":row["result"]});
    row["events"] = json!(events);
    Ok(Json(row))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    SetEnabled {
        enabled: bool,
        #[serde(default)]
        expected_version: Option<i64>,
        actor: Option<String>,
        reason: Option<String>,
        effective_day: Option<String>,
    },
    SetSchedule {
        at: String,
        weekday: Option<u32>,
        expected_version: i64,
    },
    SetW1Ownership {
        owner:String,
        confirmed_handoff:bool,
        actor:String,
        reason:String,
        effective_day:String,
        expected_version:i64,
    },
    SetBackupPolicy {scopes:Vec<String>,retention_count:u32,minimum_free_gib:u32,expected_version:i64},
    RestoreBackupDefaults {expected_version:i64},
    SetBackupOwnership {owner:String,confirmed_handoff:bool,actor:String,reason:String,effective_day:String,expected_version:i64},
    SetOffersOwnership {owner:String,confirmed_handoff:bool,actor:String,reason:String,effective_day:String,expected_version:i64},
    RecordOffersRecovery {origin:String,observed_at:String,actor:String,evidence:String,expected_version:i64},
}
pub(crate) async fn apply(
    State(app): State<Arc<App>>,
    Route(id): Route<String>,
    h: HeaderMap,
    Json(action): Json<Action>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let t = task(&id)?;
    if t.id==backup_task::ID {return backup_task::apply(&app,t,action);}
    if t.id==offers_task::ID {return offers_task::apply(&app,t,action);}
    if t.id==crate::w1_control::TASK {
        if !crate::daily_database(&app.db) {
            return Err(invalid(StatusCode::FORBIDDEN,"持续 W1 归属只登记在正式工作台"));
        }
        let (day,actor,reason,expected,change)=match action {
            Action::SetEnabled{enabled,expected_version:Some(v),actor:Some(actor),reason:Some(reason),effective_day:Some(day)}=>
                (day,actor,reason,v,crate::w1_control::Change::Switch(enabled)),
            Action::SetW1Ownership{owner,confirmed_handoff,actor,reason,effective_day,expected_version}=>
                (effective_day,actor,reason,expected_version,crate::w1_control::Change::Transfer{owner,confirmed:confirmed_handoff}),
            _=>return Err(invalid(StatusCode::BAD_REQUEST,"W1 固定 07:30；开关或交接须填写生效班次、版本、责任人和原因")),
        };
        valid_day(&day)?;
        let mut c=connection(&app.db)?;
        let tx=c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(anyhow::Error::from)?;
        crate::w1_control::save(&tx,&day,&actor,&reason,expected,change,t.active(&app))
            .map_err(|e|invalid(StatusCode::CONFLICT,&format!("{e:#}")))?;
        tx.commit().map_err(anyhow::Error::from)?;
        return Ok(Json(describe_w1(&c,&app,t,Utc::now())?));
    }
    if !t.active(&app) || t.integration != CONNECTED {
        return Err(invalid(
            StatusCode::CONFLICT,
            "这项任务尚不能由本工作台开关或改点",
        ));
    }
    let mut c = connection(&app.db)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(anyhow::Error::from)?;
    let prev = config(&tx, t)?;
    let mut next = prev.clone();
    let expected = match action {
        Action::SetEnabled {
            enabled,
            expected_version,
            ..
        } => {
            next.enabled = enabled;
            expected_version
        }
        Action::SetSchedule {
            at,
            weekday,
            expected_version,
        } => {
            if t.dispatch_channel().is_some() {
                return Err(invalid(StatusCode::BAD_REQUEST,"本机投递时刻由每篇稿件的放行单决定"));
            }
            if clock(&at).is_err()
                || (t.weekday.is_none() && weekday.is_some())
                || (t.weekday.is_some() && !weekday.is_some_and(|n| (1..=7).contains(&n)))
            {
                return Err(invalid(
                    StatusCode::BAD_REQUEST,
                    "填写北京时间 HH:MM，并使用本任务的日或周周期",
                ));
            }
            next.at = at;
            next.weekday = weekday;
            Some(expected_version)
        }
        Action::SetW1Ownership{..}=>return Err(invalid(StatusCode::BAD_REQUEST,"此操作只用于 W1")),
        Action::SetBackupPolicy{..}|Action::RestoreBackupDefaults{..}|Action::SetBackupOwnership{..}=>
            return Err(invalid(StatusCode::BAD_REQUEST,"此操作只用于项目备份")),
        Action::SetOffersOwnership{..}|Action::RecordOffersRecovery{..}=>
            return Err(invalid(StatusCode::BAD_REQUEST,"此操作只用于专项权益扫描")),
    };
    if expected.is_some_and(|v| v != prev.version) {
        return Err(invalid(
            StatusCode::CONFLICT,
            "任务配置已更新，请刷新后再改",
        ));
    }
    let now = Utc::now();
    if next.enabled != prev.enabled || next.at != prev.at || next.weekday != prev.weekday {
        next.version += 1;
        next.effective = stamp(now);
        set(&tx, t, &prev, &next, &next.effective, "workbench")?;
    }
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(Json(describe(&c, t, true, now)?))
}
