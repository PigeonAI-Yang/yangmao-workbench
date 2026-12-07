use crate::{
    article_delivery, browser_work, connection,
    firefox_observer::{DraftCommand, Observer},
    invalid, same_host, ApiError, ApiResult, App,
};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Path as RoutePath, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};

const ACCOUNT: &str = "@example_workbench_account";
const CHANNEL: &str = "x_article";
const SHORT: &str = "x";
const ARTICLE_BROWSER: &str = "article_workbench";

fn lane(channel: &str) -> &str {
    if channel == SHORT {
        "x-short"
    } else {
        "x-article"
    }
}

enum Approved {
    Article(article_delivery::Pack),
    Short(Value),
}
impl Approved {
    fn version(&self) -> i64 {
        match self {
            Self::Article(p) => p.revision,
            Self::Short(p) => p["revision"].as_i64().unwrap(),
        }
    }
    fn fact(&self) -> &str {
        match self {
            Self::Article(p) => &p.fact,
            Self::Short(p) => p["fact"].as_str().unwrap(),
        }
    }
    fn digest(&self) -> &str {
        match self {
            Self::Article(p) => &p.fingerprint,
            Self::Short(p) => p["fingerprint"].as_str().unwrap(),
        }
    }
}

fn approved(
    db: &Connection,
    day: &str,
    task: i64,
    actor: &str,
    channel: &str,
) -> ApiResult<Approved> {
    match channel {
        CHANNEL => article_delivery::package(db, day, task, actor).map(Approved::Article),
        SHORT => article_delivery::short_package(db, day, task, actor).map(Approved::Short),
        _ => Err(no("未接入此发稿渠道")),
    }
}

fn work_claimed(db: &Connection, task: i64, day: &str, actor: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_work
        WHERE id=?1 AND day=?2 AND assignee=?3 AND kind='publish' AND state='claimed')",
        params![task, day, actor],
        |r| r.get(0),
    )
}

fn external(db: &Connection, day: &str, fact: &str, channel: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM manual_x_handoffs WHERE day=?1 AND fact=?2 AND channel=?3
        AND (planned_at IS NOT NULL OR post_id IS NOT NULL))
        OR (?3='x' AND EXISTS(SELECT 1 FROM short_schedule_authorizations WHERE day=?1 AND fact=?2 AND state<>'local_dispatch'))
        OR (?3='x_article' AND EXISTS(SELECT 1 FROM firefox_article_work WHERE day=?1 AND fact=?2
        AND (release_at IS NOT NULL OR public_url IS NOT NULL)))",
        params![day, fact, channel],
        |r| r.get(0),
    )
}

pub(crate) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS x_local_dispatch(
        task INTEGER PRIMARY KEY, day TEXT NOT NULL, fact TEXT NOT NULL, channel TEXT NOT NULL,
        rev INTEGER NOT NULL, digest TEXT NOT NULL, actor TEXT NOT NULL, account TEXT NOT NULL,
        object TEXT NOT NULL, profile TEXT NOT NULL, origin TEXT NOT NULL, due TEXT NOT NULL,
        granted TEXT NOT NULL, state TEXT NOT NULL, intent TEXT, payload TEXT, post TEXT,
        outcome TEXT, updated TEXT NOT NULL, UNIQUE(day,fact,channel));
        CREATE TABLE IF NOT EXISTS x_dispatch_windows(
          task INTEGER PRIMARY KEY REFERENCES x_local_dispatch(task),
          closes TEXT NOT NULL, catchup_closes TEXT, catchup_approved_at TEXT)",
    )?;
    let has_carrier: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('x_local_dispatch') WHERE name='carrier')",
        [],
        |r| r.get(0),
    )?;
    if !has_carrier {
        db.execute(
            "ALTER TABLE x_local_dispatch ADD COLUMN carrier TEXT NOT NULL DEFAULT 'observer'",
            [],
        )?;
    }
    Ok(())
}

#[derive(Debug)]
struct Entry {
    task: i64,
    day: String,
    fact: String,
    channel: String,
    rev: i64,
    digest: String,
    actor: String,
    account: String,
    object: String,
    profile: String,
    origin: String,
    due: String,
    granted: String,
    state: String,
    intent: Option<String>,
    payload: Option<String>,
    post: Option<String>,
    outcome: Option<String>,
    updated: String,
    closes: Option<String>,
    catchup_closes: Option<String>,
    catchup_approved: Option<String>,
    carrier: String,
}
impl Entry {
    fn view(&self) -> Value {
        json!({"scope":if self.carrier==ARTICLE_BROWSER{"browser_handoff"}else if self.origin=="https://x.com"{"live_approved_dispatch"}else{"loopback_fixture"},"task":self.task,"day":self.day,"fact":self.fact,
            "channel":self.channel,"revision":self.rev,"fingerprint":self.digest,"actor":self.actor,
            "account":self.account,"object":self.object,"due_at":self.due,"target_at":self.due,"granted_at":self.granted,
            "deadline_at":self.closes,"catchup_until":self.catchup_closes,"catchup_approved_at":self.catchup_approved,
            "intent_at":self.intent,"state":self.state,"updated_at":self.updated,
            "public_url":self.post.as_ref().map(|post|format!("{}/example_workbench_account/status/{post}",self.origin)),
            "outcome":self.outcome.as_deref().and_then(|v|serde_json::from_str::<Value>(v).ok())})
    }
    fn deadline(&self) -> Result<DateTime<Utc>> {
        let value = self.catchup_closes.as_ref().or(self.closes.as_ref());
        Ok(if let Some(value) = value {
            DateTime::parse_from_rfc3339(value)?.with_timezone(&Utc)
        } else {
            DateTime::parse_from_rfc3339(&self.due)?.with_timezone(&Utc) + Duration::minutes(5)
        })
    }
    fn catchup(&self, at: DateTime<Utc>) -> bool {
        self.closes
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|limit| at >= limit)
    }
}

fn load(db: &Connection, task: i64) -> Result<Option<Entry>> {
    Ok(db
        .query_row(
            "SELECT task,day,fact,channel,rev,digest,actor,account,object,profile,origin,due,
        granted,state,intent,payload,post,outcome,updated,closes,catchup_closes,catchup_approved_at,carrier
        FROM x_local_dispatch LEFT JOIN x_dispatch_windows USING(task) WHERE task=?1",
            [task],
            |r| {
                Ok(Entry {
                    task: r.get(0)?,
                    day: r.get(1)?,
                    fact: r.get(2)?,
                    channel: r.get(3)?,
                    rev: r.get(4)?,
                    digest: r.get(5)?,
                    actor: r.get(6)?,
                    account: r.get(7)?,
                    object: r.get(8)?,
                    profile: r.get(9)?,
                    origin: r.get(10)?,
                    due: r.get(11)?,
                    granted: r.get(12)?,
                    state: r.get(13)?,
                    intent: r.get(14)?,
                    payload: r.get(15)?,
                    post: r.get(16)?,
                    outcome: r.get(17)?,
                    updated: r.get(18)?,
                    closes: r.get(19)?,
                    catchup_closes: r.get(20)?,
                    catchup_approved: r.get(21)?,
                    carrier: r.get(22)?,
                })
            },
        )
        .optional()?)
}
const ARTICLE_GUARD: &str = "SELECT CASE
    WHEN EXISTS(SELECT 1 FROM x_local_dispatch WHERE origin=?1 AND account=?2 AND task<>?3
      AND channel='x_article' AND intent IS NOT NULL AND state<>'published') THEN 'article_unresolved'
    WHEN ?1='https://x.com' AND EXISTS(SELECT 1 FROM firefox_article_work w
      LEFT JOIN article_workbench_receipts b USING(task)
      WHERE w.task<>?3 AND w.public_url IS NULL AND
        (b.intent_at IS NOT NULL OR (b.task IS NULL AND w.release_at IS NOT NULL))) THEN 'article_unresolved'
    WHEN EXISTS(SELECT 1 FROM x_local_dispatch WHERE origin=?1 AND account=?2 AND task<>?3
      AND channel='x_article' AND julianday(intent)>julianday('now','-1 hour')) THEN 'article_last_hour'
    WHEN ?1='https://x.com' AND EXISTS(SELECT 1 FROM firefox_article_work w
      LEFT JOIN article_workbench_receipts b USING(task)
      WHERE w.task<>?3 AND julianday(CASE WHEN b.task IS NULL THEN w.release_at ELSE b.intent_at END)
        >julianday('now','-1 hour')) THEN 'article_last_hour'
    END";
pub(crate) fn live_article_gate(
    db: &Connection,
    account: &str,
    task: i64,
) -> Result<Option<String>> {
    Ok(db.query_row(
        ARTICLE_GUARD,
        params!["https://x.com", account, task],
        |r| r.get(0),
    )?)
}
fn article_gate(db: &Connection, e: &Entry) -> Result<Option<String>> {
    if e.channel != CHANNEL {
        return Ok(None);
    }
    Ok(
        db.query_row(ARTICLE_GUARD, params![e.origin, e.account, e.task], |r| {
            r.get(0)
        })?,
    )
}
fn now() -> String {
    Utc::now().to_rfc3339()
}
fn no(msg: &str) -> ApiError {
    invalid(StatusCode::CONFLICT, msg)
}
fn sql(e: rusqlite::Error) -> ApiError {
    anyhow::Error::from(e).into()
}

pub(crate) fn saved_cover(
    db: &Connection,
    task: i64,
    fingerprint: &str,
    object: &str,
) -> Result<Option<String>> {
    Ok(db.query_row("SELECT json_extract(evidence,'$.steps.preview_readback.cover_media_id')
        FROM firefox_slot_events WHERE task=?1 AND action='article-layout-result' AND json_valid(evidence)
        AND json_extract(evidence,'$.fingerprint')=?2 AND json_extract(evidence,'$.object')=?3
        AND json_extract(evidence,'$.steps.saved_confirmed')=1 ORDER BY number DESC LIMIT 1",
        params![task,fingerprint,object],|r|r.get::<_,Option<String>>(0)).optional()?.flatten())
}

fn enabled(app: &App) -> ApiResult<&str> {
    if app.x_short_live {
        return Ok("https://x.com");
    }
    app.firefox_observer
        .as_ref()
        .and_then(|cfg| cfg.fixture_origin())
        .filter(|_| app.x_dispatch_fixture && !crate::daily_database(&app.db))
        .ok_or_else(|| no("本入口仅用于隔离站点；真实 X 仍由发布岗人工确认"))
}

pub async fn read(
    State(app): State<Arc<App>>,
    RoutePath((day, task)): RoutePath<(String, i64)>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    crate::valid_day(&day)?;
    let db = connection(&app.db)?;
    Ok(Json(dispatch_view(&db, &day, task, false)?))
}

pub(crate) fn dispatch_view(
    db: &Connection,
    day: &str,
    task: i64,
    article_only: bool,
) -> ApiResult<Value> {
    let Some(row) = load(db, task)?
        .filter(|row| row.day == day && (!article_only || row.carrier == ARTICLE_BROWSER))
    else {
        return Ok(Value::Null);
    };
    let mut out = row.view();
    if row.carrier == ARTICLE_BROWSER {
        out["effective_deadline_at"] = row.deadline()?.to_rfc3339().into();
        out["schedule_type"] = "local".into();
    }
    if matches!(row.state.as_str(), "queued" | "ready_for_browser")
        && DateTime::parse_from_rfc3339(&row.due).is_ok_and(|v| v <= Utc::now())
    {
        out["wait_reason"] = json!(if Utc::now() >= row.deadline()? {
            Some("window_elapsed_before_submit".to_owned())
        } else if !crate::task_admin::dispatch_enabled(db, &row.channel)? {
            Some("channel_disabled".to_owned())
        } else if row.carrier == ARTICLE_BROWSER
            && browser_work::held_for(db, &row.account, lane(&row.channel))?.is_some()
        {
            Some("account_stop".to_owned())
        } else {
            article_gate(db, &row)?.or_else(|| {
                (row.state == "ready_for_browser").then(|| "browser_adapter_required".to_owned())
            })
        });
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishWindow {
    due_at: String,
    deadline_at: Option<String>,
    catchup_until: Option<String>,
    #[serde(default)]
    catchup_confirmed: bool,
}

struct Window {
    due: DateTime<chrono::FixedOffset>,
    closes: Option<DateTime<chrono::FixedOffset>>,
    catchup: Option<DateTime<chrono::FixedOffset>>,
}
impl Window {
    fn parse(
        input: PublishWindow,
        channel: &str,
        default_window: Option<Duration>,
    ) -> ApiResult<Self> {
        let due = DateTime::parse_from_rfc3339(&input.due_at)
            .map_err(|_| no("请输入带时区的到期时刻"))?;
        let parse = |raw: &str| {
            DateTime::parse_from_rfc3339(raw)
                .ok()
                .filter(|v| {
                    v.offset().local_minus_utc() == 28800 && v.date_naive() == due.date_naive()
                })
                .ok_or_else(|| no("发布截止须为本业务日内的北京时间"))
        };
        let closes = match (input.deadline_at.as_deref(), default_window) {
            (Some(raw), _) => Some(parse(raw)?),
            (None, Some(span)) => Some(
                due.checked_add_signed(span)
                    .filter(|v| v.date_naive() == due.date_naive())
                    .ok_or_else(|| no("默认截止会跨日，请填写同日的明确截止时刻"))?,
            ),
            (None, None) => None,
        };
        let catchup = input.catchup_until.as_deref().map(parse).transpose()?;
        if closes.is_some_and(|v| v <= due)
            || catchup.is_some() != input.catchup_confirmed
            || catchup
                .is_some_and(|v| channel != CHANNEL || closes.is_none_or(|closes| v <= closes))
        {
            return Err(no("常规截止须晚于到期；长文补发须另行确认且晚于常规截止"));
        }
        Ok(Self {
            due,
            closes,
            catchup,
        })
    }
    fn check_due(&self, day: &str) -> ApiResult<()> {
        let now = Utc::now();
        if self.due.offset().local_minus_utc() != 28800
            || self.due.format("%Y-%m-%d").to_string().as_str() < day
            || self.due <= now
            || self.due > now + Duration::hours(4)
        {
            return Err(no("到期时刻须为本业务日内未来四小时的北京时间"));
        }
        Ok(())
    }
    fn unchanged(&self, row: &Entry) -> bool {
        row.due == self.due.to_rfc3339()
            && row.closes == self.closes.map(|v| v.to_rfc3339())
            && row.catchup_closes == self.catchup.map(|v| v.to_rfc3339())
    }
    fn save(&self, db: &Connection, task: i64) -> ApiResult<()> {
        if let Some(closes) = self.closes {
            db.execute("INSERT INTO x_dispatch_windows(task,closes,catchup_closes,catchup_approved_at) VALUES(?1,?2,?3,?4)",
                params![task,closes.to_rfc3339(),self.catchup.map(|v|v.to_rfc3339()),self.catchup.is_some().then(now)]).map_err(sql)?;
        }
        Ok(())
    }
}

pub(crate) fn grant_article_browser(
    db: &Connection,
    day: &str,
    task: i64,
    actor: &str,
    pack: &article_delivery::Pack,
    object: &str,
    input: PublishWindow,
) -> ApiResult<()> {
    let window = Window::parse(input, CHANNEL, Some(Duration::minutes(30)))?;
    if let Some(old) = load(db, task)? {
        if old.carrier == ARTICLE_BROWSER
            && old.day == day
            && old.actor == actor
            && old.fact == pack.fact
            && old.rev == pack.revision
            && old.digest == pack.fingerprint
            && old.object == object
            && window.unchanged(&old)
        {
            return Ok(());
        }
        return Err(no("原发布单已有排期，不能换稿或重复放行"));
    }
    window.check_due(day)?;
    let other:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM manual_x_handoffs
        WHERE day=?1 AND fact=?2 AND channel='x_article' AND (planned_at IS NOT NULL OR post_id IS NOT NULL))",
        params![day,pack.fact],|r|r.get(0)).map_err(sql)?;
    if other {
        return Err(no("原稿已有平台排期或原帖"));
    }
    let at = now();
    let inserted = db
        .execute(
            "INSERT OR IGNORE INTO x_local_dispatch(task,day,fact,channel,rev,digest,actor,account,
        object,profile,origin,due,granted,state,updated,carrier)
        VALUES(?1,?2,?3,'x_article',?4,?5,?6,?7,?8,'','https://x.com',?9,?10,'queued',?10,?11)",
            params![
                task,
                day,
                pack.fact,
                pack.revision,
                pack.fingerprint,
                actor,
                ACCOUNT,
                object,
                window.due.to_rfc3339(),
                at,
                ARTICLE_BROWSER
            ],
        )
        .map_err(sql)?;
    if inserted != 1 {
        return Err(no("本选题已有同渠道到点记录"));
    }
    window.save(db, task)?;
    let saved = load(db, task)?.context("未读回本单排期")?;
    browser_work::event(db, task, "x-dispatch-granted", &saved.view().to_string())
}

fn browser_article_outside(db: &Connection, e: &Entry) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM manual_x_handoffs WHERE day=?1 AND fact=?2
        AND channel='x_article' AND (planned_at IS NOT NULL OR post_id IS NOT NULL))
        OR NOT EXISTS(SELECT 1 FROM article_workbench_receipts b JOIN firefox_article_work w USING(task)
          WHERE b.task=?3 AND w.day=?1 AND w.fact=?2 AND w.rev=?4 AND w.digest=?5 AND w.object=?6
            AND b.reopened IS NOT NULL AND b.intent_at IS NULL AND w.release_at IS NOT NULL AND w.public_url IS NULL)",
        params![e.day,e.fact,e.task,e.rev,e.digest,e.object],|r|r.get(0))
}

pub(crate) fn claim_article_browser(
    db: &Connection,
    day: &str,
    task: i64,
    actor: &str,
    pack: &article_delivery::Pack,
    object: &str,
    checked_at: DateTime<chrono::FixedOffset>,
    proof: &Value,
) -> ApiResult<Value> {
    let row = load(db, task)?
        .filter(|r| r.carrier == ARTICLE_BROWSER && r.day == day && r.actor == actor)
        .ok_or_else(|| no("没有本单的长文排期放行"))?;
    let at = Utc::now();
    let due = DateTime::parse_from_rfc3339(&row.due).map_err(anyhow::Error::from)?;
    if row.intent.is_some() {
        return Err(no("本单已有提交意图，只能对账"));
    }
    if row.state != "ready_for_browser"
        || at < due
        || at >= row.deadline()?
        || !crate::task_admin::dispatch_enabled(db, CHANNEL)?
    {
        return Err(no("本机时钟还未放行到点领取、已过窗口或长文排期已关闭"));
    }
    if row.fact != pack.fact
        || row.rev != pack.revision
        || row.digest != pack.fingerprint
        || row.object != object
        || checked_at < due
        || checked_at < at - Duration::minutes(2)
        || browser_article_outside(db, &row).map_err(sql)?
        || browser_work::held_for(db, &row.account, lane(CHANNEL))?.is_some()
        || article_gate(db, &row)?.is_some()
    {
        return Err(no("本单的稿版、草稿、到点观察或账号放行条件已变化"));
    }
    let stamp = at.to_rfc3339();
    let deadline = row.deadline()?.to_rfc3339();
    let payload = json!({"task":task,"day":day,"channel":CHANNEL,"fact":pack.fact,"revision":row.rev,
        "fingerprint":row.digest,"account":row.account,"editor":object,
        "draft_id":object.strip_prefix("https://x.com/compose/articles/edit/"),"due_at":row.due,
        "intent_at":stamp,"expires_at":deadline,"window":if row.catchup(at){"catchup"}else{"regular"},
        "material":pack.browser_packet(day),"editor_readback":proof});
    let n = db
        .execute(
            "UPDATE x_local_dispatch SET state='intent',intent=?2,payload=?3,updated=?2
        WHERE task=?1 AND carrier=?4 AND state='ready_for_browser' AND intent IS NULL",
            params![task, stamp, payload.to_string(), ARTICLE_BROWSER],
        )
        .map_err(sql)?;
    if n != 1 {
        return Err(no("本单已有提交意图，只能对账"));
    }
    browser_work::event(db,task,"x-dispatch-submit-intent",&json!({"at":stamp,"due":row.due,
        "window":payload["window"],"channel":CHANNEL,"revision":row.rev,"digest":row.digest,"object":object}).to_string())?;
    Ok(payload)
}

pub(crate) fn finish_article_browser(
    db: &Connection,
    task: i64,
    post: &str,
    proof: &Value,
) -> ApiResult<()> {
    let Some(row) = load(db, task)?.filter(|r| r.carrier == ARTICLE_BROWSER) else {
        return Ok(());
    };
    if row.intent.is_none()
        || row.post.as_deref().is_some_and(|p| p != post)
        || !matches!(row.state.as_str(), "intent" | "published")
    {
        return Err(no("原长文到点意图或原帖不一致，未覆盖排期回执"));
    }
    outcome(db, &row, "published", Some(post), proof)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Grant {
        actor: String,
        account: String,
        channel: String,
        revision: i64,
        due_at: String,
        confirmed: bool,
        deadline_at: Option<String>,
        catchup_until: Option<String>,
        #[serde(default)]
        catchup_confirmed: bool,
    },
    Reconcile {
        actor: String,
    },
}

pub async fn apply(
    State(app): State<Arc<App>>,
    RoutePath((day, task)): RoutePath<(String, i64)>,
    h: HeaderMap,
    Json(action): Json<Action>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    crate::valid_day(&day)?;
    let origin = enabled(&app)?;
    let mut conn = connection(&app.db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    match action {
        Action::Grant {
            actor,
            account,
            channel,
            revision,
            due_at,
            confirmed,
            deadline_at,
            catchup_until,
            catchup_confirmed,
        } => {
            if !confirmed
                || account != ACCOUNT
                || !matches!(channel.as_str(), CHANNEL | SHORT)
                || (origin == "https://x.com" && channel != SHORT)
            {
                return Err(no("需单独确认本账号、本渠道及本版到点放行"));
            }
            let window = Window::parse(
                PublishWindow {
                    due_at,
                    deadline_at,
                    catchup_until,
                    catchup_confirmed,
                },
                &channel,
                None,
            )?;
            let (due, closes, catchup) = (window.due, window.closes, window.catchup);
            if let Some(old) = load(&tx, task)? {
                if old.day == day
                    && old.actor == actor
                    && old.rev == revision
                    && old.account == account
                    && old.origin == origin
                    && old.channel == channel
                    && old.carrier == "observer"
                    && window.unchanged(&old)
                {
                    return Ok(Json(old.view()));
                }
                return Err(no("原发布单已有到点记录，不能换稿或重复放行"));
            }
            window.check_due(&day)?;
            if !work_claimed(&tx, task, &day, &actor).map_err(sql)? {
                return Err(no("只可由本单领取的发布岗放行"));
            }
            if browser_work::held_for(&tx, &account, lane(&channel))?.is_some() {
                return Err(no("账号有访问停点"));
            }
            let pack = approved(&tx, &day, task, &actor, &channel)?;
            if pack.version() != revision {
                return Err(no("待放行版本不是本单当前审定稿"));
            }
            let slot = browser_work::slot(&tx, task)?;
            let (Some(object), Some(profile)) = (slot["object"].as_str(), slot["profile"].as_str())
            else {
                return Err(no("未绑定本单 Firefox 发稿标签"));
            };
            let cfg = app.firefox_observer.as_ref().unwrap();
            if slot["actor"] != actor
                || slot["account"] != account
                || slot["lane"] != lane(&channel)
                || slot["state"] != "attached"
                || if channel == SHORT {
                    object != cfg.short_home()
                } else {
                    object == cfg.home() || !cfg.valid_object(object)
                }
            {
                return Err(no("本单发稿标签、账号或稿件不匹配"));
            }
            cfg.check_profile(Path::new(profile), &app.db)?;
            let eligible:bool=match &pack {
                Approved::Short(p)=>tx.query_row("SELECT EXISTS(SELECT 1 FROM firefox_short_prefill
                    WHERE task=?1 AND revision=?2 AND digest=?3 AND object=?4 AND
                    (?5=0 OR media_attempted_at IS NOT NULL))",
                    params![task,revision,pack.digest(),object,p["media"].is_object()],|r|r.get(0)).map_err(sql)?,
                Approved::Article(_)=>tx.query_row("SELECT EXISTS(SELECT 1 FROM firefox_article_work
                WHERE task=?1 AND day=?2 AND fact=?3 AND rev=?4 AND digest=?5 AND object=?6
                  AND attempted_at IS NOT NULL AND release_at IS NULL AND public_url IS NULL)
                AND EXISTS(SELECT 1 FROM firefox_slot_events WHERE task=?1 AND action='article-layout-result'
                  AND json_valid(evidence) AND json_extract(evidence,'$.fingerprint')=?5
                  AND json_extract(evidence,'$.object')=?6 AND json_extract(evidence,'$.steps.saved_confirmed')=1)",
                params![task,day,pack.fact(),revision,pack.digest(),object],|r|r.get(0)).map_err(sql)?,
            };
            if origin == "https://x.com" {
                let count=tx.execute("UPDATE short_schedule_authorizations SET state='local_dispatch' WHERE day=?1 AND fact=?2 AND rev=?3
                    AND digest=?4 AND actor=?5 AND julianday(target_at)=julianday(?6) AND state='authorized' AND platform_evidence IS NULL",
                    params![day,pack.fact(),revision,pack.digest(),actor,due.to_rfc3339()],).map_err(sql)?;
                if count != 1 {
                    return Err(no("本版没有相同时刻的有效原放行，或已交平台办理"));
                }
            }
            if !eligible || external(&tx, &day, pack.fact(), &channel).map_err(sql)? {
                return Err(no(
                    "先核对原稿的准备回执；已有人工放行、排期或原帖的稿件不能重复办理",
                ));
            }
            let count = tx
                .execute(
                    "INSERT OR IGNORE INTO x_local_dispatch(task,day,fact,channel,rev,digest,actor,
                account,object,profile,origin,due,granted,state,updated)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'queued',?13)",
                    params![
                        task,
                        day,
                        pack.fact(),
                        channel,
                        revision,
                        pack.digest(),
                        actor,
                        account,
                        object,
                        profile,
                        origin,
                        due.to_rfc3339(),
                        now()
                    ],
                )
                .map_err(sql)?;
            if count != 1 {
                return Err(no("本选题已有同渠道到点记录"));
            }
            window.save(&tx, task)?;
            browser_work::event(
                &tx,
                task,
                "x-dispatch-granted",
                &json!({"channel":channel,"rev":revision,
                "due_at":due.to_rfc3339(),"deadline_at":closes.map(|v|v.to_rfc3339()),
                "catchup_until":catchup.map(|v|v.to_rfc3339()),"account":account,"actor":actor})
                .to_string(),
            )?;
        }
        Action::Reconcile { actor } => {
            let old = load(&tx, task)?
                .filter(|r| {
                    r.day == day
                        && r.actor == actor
                        && r.origin == origin
                        && r.intent.is_some()
                        && r.carrier == "observer"
                })
                .ok_or_else(|| no("没有本发布岗可对账的提交意图"))?;
            if browser_work::held_for(&tx, &old.account, lane(&old.channel))?.is_some() {
                return Err(no("账号有访问停点"));
            }
            if matches!(
                old.state.as_str(),
                "published" | "awaiting_reconciliation" | "account_stopped_after_intent"
            ) {
                tx.execute(
                    "UPDATE x_local_dispatch SET state='intent',updated=?2 WHERE task=?1",
                    params![task, now()],
                )
                .map_err(sql)?;
            }
        }
    }
    tx.commit().map_err(sql)?;
    Ok(Json(load(&conn, task)?.unwrap().view()))
}

fn outcome(
    db: &Connection,
    e: &Entry,
    state: &str,
    post: Option<&str>,
    data: &Value,
) -> Result<()> {
    db.execute("UPDATE x_local_dispatch SET state=?2,post=coalesce(?3,post),outcome=?4,updated=?5 WHERE task=?1",
        params![e.task,state,post,data.to_string(),now()])?;
    browser_work::event(
        db,
        e.task,
        "x-dispatch-result",
        &json!({"state":state,"detail":data}).to_string(),
    )
    .map_err(|e| anyhow::anyhow!("{}", e.1))?;
    Ok(())
}

fn record_stop(db: &Connection, e: &Entry, page: &Value) -> Result<()> {
    let Some(reason) = page["stop"].as_str() else {
        return Ok(());
    };
    browser_work::record_observed_stop(
        db,
        &e.account,
        e.task,
        reason,
        lane(&e.channel),
        "x_dispatch",
        "本单投递观察停点",
        page,
    )
}

pub(crate) fn media_check(page: &Value, pack: &Value) -> Value {
    let observed = &page["public_media"];
    if pack["dispatch_channel"] == SHORT {
        let wanted = pack["media"]["id"].as_str();
        let count = observed["short_count"].as_u64();
        let current = observed["short_id"].as_str();
        let status = match (wanted, count, current) {
            (None, Some(0), _) => "not_required",
            (Some(_), Some(0), _) => "missing",
            (Some(expected), Some(1), Some(actual)) if expected == actual => "matched",
            (Some(_), Some(1), None) | (_, None, _) => "unknown",
            _ => "mismatch",
        };
        return json!({"status":status,"observed_count":count,"observed_id":current});
    }
    let want = pack["images"].as_array().map_or(0, Vec::len);
    let needed = pack["cover"].is_object();
    if !needed && want == 0 {
        return json!({"status":"not_required"});
    }
    let Some(inline) = observed["inline"].as_array() else {
        return json!({"status":"unknown"});
    };
    let expected = pack["expected_inline"]
        .as_array()
        .filter(|rows| rows.len() == want);
    let expected_cover = pack["expected_cover_media_id"].as_str();
    let known_renderer = observed["fixture"] == true;
    let inline_state = if want == 0 && inline.is_empty() {
        "not_required"
    } else if expected.is_none() || inline.iter().any(|r| r["id"].is_null()) {
        "unknown"
    } else if inline.len() < want {
        if known_renderer {
            "missing"
        } else {
            "not_all_visible"
        }
    } else if inline.len() > want || Some(inline) != expected {
        "wrong_order_or_identity"
    } else {
        "matched"
    };
    let cover_state = if !needed {
        "not_required"
    } else if expected_cover.is_none() {
        "unknown"
    } else if observed["cover_count"] == 0 {
        if known_renderer {
            "missing"
        } else {
            "not_visible"
        }
    } else if observed["cover_id"].is_null() {
        "unknown"
    } else if observed["cover_id"].as_str() != expected_cover {
        "wrong_identity"
    } else {
        "matched"
    };
    let status = if matches!(inline_state, "matched" | "not_required")
        && matches!(cover_state, "matched" | "not_required")
    {
        "matched"
    } else if [inline_state, cover_state].contains(&"missing") {
        "missing"
    } else if inline_state == "wrong_order_or_identity" || cover_state == "wrong_identity" {
        "mismatch"
    } else {
        "unknown"
    };
    json!({"status":status,"inline":inline_state,"cover":cover_state,"expected_inline_count":want,
        "observed_inline":inline,"observed_cover_count":observed["cover_count"]})
}

fn reconcile(db: &Connection, e: &Entry, observer: &Observer, mut pack: Value) -> Result<()> {
    pack["receipt_post"] = json!(e.post);
    let result = observer.perform(
        DraftCommand::FixtureReceipt { pack: pack.clone() },
        &e.object,
    );
    let Ok(result) = result else {
        return outcome(
            db,
            e,
            "awaiting_reconciliation",
            None,
            &json!({"reason":"public_page_unconfirmed"}),
        );
    };
    let page = &result["page"];
    if page["stop"].is_string() {
        record_stop(db, e, page)?;
        return outcome(
            db,
            e,
            "account_stopped_after_intent",
            None,
            &json!({"stop":page["stop"]}),
        );
    }
    let observed_at = Utc::now();
    let post = page["post_id"]
        .as_str()
        .filter(|p| e.post.as_deref().is_none_or(|old| old == *p));
    let published = page["published_at"]
        .as_str()
        .and_then(|v| DateTime::parse_from_rfc3339(v).ok());
    let intent = DateTime::parse_from_rfc3339(e.intent.as_deref().context("缺提交意图")?)?;
    if page["type"]
        != if e.channel == SHORT {
            "public_short"
        } else {
            "public_article"
        }
        || page["author"] != "example_workbench_account"
        || page["text_matches"] != true
        || post.is_none()
        || published.is_none_or(|p| p < intent || p > observed_at)
    {
        return outcome(
            db,
            e,
            "awaiting_reconciliation",
            None,
            &json!({"reason":"same_account_text_time_not_proven"}),
        );
    }
    outcome(
        db,
        e,
        "published",
        post,
        &json!({"author":page["author"],"text_matched":true,"post_id":post,
            "window":if e.catchup(intent.with_timezone(&Utc)){"catchup"}else{"regular"},
        "published_at":published,"observed_at":observed_at.to_rfc3339(),"media":media_check(page,&pack)}),
    )
}

fn tick_article_browser(db: &mut Connection) -> Result<()> {
    let ids = {
        let mut q=db.prepare("SELECT task FROM x_local_dispatch WHERE carrier=?1
            AND state IN ('queued','ready_for_browser') AND julianday(due)<=julianday('now') ORDER BY due,task")?;
        let rows = q
            .query_map([ARTICLE_BROWSER], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for task in ids {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(e) = load(&tx, task)?.filter(|r| {
            r.intent.is_none()
                && r.carrier == ARTICLE_BROWSER
                && matches!(r.state.as_str(), "queued" | "ready_for_browser")
        }) else {
            continue;
        };
        let enabled = crate::task_admin::dispatch_enabled(&tx, CHANNEL)?;
        if Utc::now() >= e.deadline()? {
            outcome(
                &tx,
                &e,
                "missed",
                None,
                &json!({"reason":"window_elapsed_before_submit","channel_enabled":enabled}),
            )?;
        } else if enabled
            && e.state == "queued"
            && browser_work::held_for(&tx, &e.account, lane(CHANNEL))
                .map_err(|err| anyhow::anyhow!("{}", err.1))?
                .is_none()
            && article_gate(&tx, &e)?.is_none()
        {
            let current = work_claimed(&tx, task, &e.day, &e.actor)?
                && approved(&tx, &e.day, task, &e.actor, CHANNEL)
                    .is_ok_and(|p| p.version() == e.rev && p.digest() == e.digest)
                && !browser_article_outside(&tx, &e)?;
            if current {
                outcome(
                    &tx,
                    &e,
                    "ready_for_browser",
                    None,
                    &json!({"reason":"due_for_browser_handoff","due_at":e.due,
                    "window":if e.catchup(Utc::now()){"catchup"}else{"regular"}}),
                )?;
            } else {
                outcome(
                    &tx,
                    &e,
                    "blocked",
                    None,
                    &json!({"reason":"release_guard_changed"}),
                )?;
            }
        }
        tx.commit()?;
    }
    Ok(())
}

pub(crate) fn tick(app: &App) -> Result<()> {
    let mut db = connection(&app.db)?;
    if let Err(err) = tick_article_browser(&mut db) {
        eprintln!("X 长文本机排期：{err:#}");
    }
    let Ok(origin) = enabled(app) else {
        return Ok(());
    };
    let ids = {
        let mut q = db.prepare(
            "SELECT task FROM x_local_dispatch WHERE origin=?1 AND carrier='observer' AND
            (state='intent' OR (state='queued' AND julianday(due)<=julianday('now')))
            ORDER BY (state='intent') DESC,due,task",
        )?;
        let rows = q
            .query_map([origin], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut next = None;
    for task in ids {
        let row = load(&db, task)?.context("未找到原放行记录")?;
        if row.state == "queued" && Utc::now() >= row.deadline()? {
            outcome(
                &db,
                &row,
                "missed",
                None,
                &json!({"reason":"window_elapsed_before_submit",
                    "channel_enabled":crate::task_admin::dispatch_enabled(&db, &row.channel)?}),
            )?;
            continue;
        }
        if row.state == "intent"
            || (crate::task_admin::dispatch_enabled(&db, &row.channel)?
                && article_gate(&db, &row)?.is_none())
        {
            next = Some(row);
            break;
        }
    }
    let Some(e) = next else { return Ok(()) };
    let task = e.task;
    let cfg = app.firefox_observer.as_ref().unwrap();
    let slot = browser_work::slot(&db, task).map_err(|e| anyhow::anyhow!("{}", e.1))?;
    let hold = |c: &Connection| {
        browser_work::held_for(c, &e.account, lane(&e.channel))
            .map_err(|e| anyhow::anyhow!("{}", e.1))
    };
    if hold(&db)?.is_some() {
        return outcome(
            &db,
            &e,
            if e.intent.is_some() {
                "account_stopped_after_intent"
            } else {
                "blocked"
            },
            None,
            &json!({"reason":"account_stop","stop":hold(&db)?}),
        );
    }
    let matching_slot = slot["object"] == e.object
        && slot["profile"] == e.profile
        && slot["actor"] == e.actor
        && slot["account"] == e.account
        && slot["lane"] == lane(&e.channel);
    let observers = app
        .observed_firefox
        .lock()
        .map_err(|_| anyhow::anyhow!("Firefox 管理器不可用"))?;
    let owner = observers.get(&task).filter(|o| {
        slot["pid"] == o.pid && slot["birth"] == o.birth && slot["window"] == o.hwnd.to_string()
    });
    if let Some(payload) = &e.payload {
        let pack = serde_json::from_str(payload)?;
        if let Some(observer) = owner.filter(|_| matching_slot) {
            return reconcile(&db, &e, observer, pack);
        }
        let still_running = slot["pid"]
            .as_u64()
            .map(|pid| crate::process::inspect(pid as u32))
            .transpose()?
            .is_some_and(|p| !p.is_null() && p["born"] == slot["birth"]);
        if !matching_slot || still_running {
            return outcome(
                &db,
                &e,
                "awaiting_reconciliation",
                None,
                &json!({"reason":"original_window_not_released"}),
            );
        }
        cfg.check_profile(Path::new(&e.profile), &app.db)?;
        let observer = match Observer::start(cfg.clone(), e.profile.clone().into()) {
            Ok(observer) => observer,
            Err(_) => {
                return outcome(
                    &db,
                    &e,
                    "awaiting_reconciliation",
                    None,
                    &json!({"reason":"fixture_window_unavailable"}),
                )
            }
        };
        return reconcile(&db, &e, &observer, pack);
    }
    ensure!(
        e.intent.is_none() && e.state == "queued",
        "未决意图缺快照，不可提交"
    );
    let due = DateTime::parse_from_rfc3339(&e.due)?;
    if Utc::now() < due {
        return Ok(());
    }
    if Utc::now() >= e.deadline()? {
        return outcome(
            &db,
            &e,
            "missed",
            None,
            &json!({"reason":"window_elapsed_before_submit"}),
        );
    }
    let pack = match approved(&db, &e.day, task, &e.actor, &e.channel) {
        Ok(pack) if pack.version() == e.rev && pack.digest() == e.digest => pack,
        _ => {
            return outcome(
                &db,
                &e,
                "blocked",
                None,
                &json!({"reason":"approved_revision_changed"}),
            )
        }
    };
    let Some(observer) = owner.filter(|_| {
        matching_slot && slot["state"] == "attached" && browser_work::window_identity(&slot).is_ok()
    }) else {
        return outcome(
            &db,
            &e,
            "blocked",
            None,
            &json!({"reason":"original_editor_unavailable"}),
        );
    };
    let mut input = match pack {
        Approved::Article(pack) => {
            let mut input = pack.input(false);
            let mut inline = vec![];
            let mut q = db.prepare(
                "SELECT ordinal,media,after_block,platform_id FROM firefox_article_inline_attempt
            WHERE task=?1 ORDER BY ordinal",
            )?;
            let rows = q.query_map([task], |r| {
                Ok((
                    r.get::<_, usize>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, usize>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?;
            for row in rows {
                let (i, media, after, id) = row?;
                if i != inline.len()
                    || pack
                        .images
                        .get(i)
                        .is_none_or(|expected| expected.id != media || expected.after != after)
                    || id.is_none()
                {
                    return outcome(
                        &db,
                        &e,
                        "blocked",
                        None,
                        &json!({"reason":"inline_media_unconfirmed"}),
                    );
                }
                inline.push(json!({"id":id,"after":after}));
            }
            if inline.len() != pack.images.len() {
                return outcome(
                    &db,
                    &e,
                    "blocked",
                    None,
                    &json!({"reason":"inline_media_unconfirmed"}),
                );
            }
            input["expected_inline"] = json!(inline);
            input
        }
        Approved::Short(mut p) => {
            if let Some(media) = p["media"].as_object_mut() {
                media.remove("data");
            }
            p["fixture_receipt_key"] = format!("short:{task}").into();
            p
        }
    };
    input["dispatch_channel"] = e.channel.clone().into();
    let preflight = if e.channel == SHORT {
        DraftCommand::FixtureSubmit {
            pack: input.clone(),
            dispatch: false,
        }
    } else {
        DraftCommand::CheckLayout {
            pack: input.clone(),
        }
    };
    let check = match observer.perform(preflight, &e.object) {
        Ok(v) => v,
        Err(_) => {
            return outcome(
                &db,
                &e,
                "blocked",
                None,
                &json!({"reason":"editor_readback_failed"}),
            )
        }
    };
    if check["page"]["stop"].is_string() {
        record_stop(&db, &e, &check["page"])?;
        return outcome(
            &db,
            &e,
            "blocked",
            None,
            &json!({"reason":"account_stop","stop":check["page"]["stop"]}),
        );
    }
    if if e.channel == SHORT {
        check["page"]["fixture_submit"] != "ready"
    } else {
        check["layout"] != "page_matches" || check["page"]["platform_account"] != ACCOUNT
    } {
        return outcome(
            &db,
            &e,
            "blocked",
            None,
            &json!({"reason":"editor_differs_from_approved"}),
        );
    }
    if e.channel == CHANNEL {
        input["expected_cover_media_id"] = json!(saved_cover(&db, task, &e.digest, &e.object)?);
    }
    if e.channel == CHANNEL
        && input["cover"].is_object()
        && (input["expected_cover_media_id"].is_null()
            || check["page"]["cover_media_id"] != input["expected_cover_media_id"])
    {
        return outcome(
            &db,
            &e,
            "blocked",
            None,
            &json!({"reason":"cover_differs_from_saved_preview"}),
        );
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !crate::task_admin::dispatch_enabled(&tx, &e.channel)? {
        tx.commit()?;
        return Ok(());
    }
    let fresh = approved(&tx, &e.day, task, &e.actor, &e.channel).ok();
    if fresh.as_ref().is_none_or(|p| p.digest() != e.digest)
        || hold(&tx)?.is_some()
        || !work_claimed(&tx, task, &e.day, &e.actor)?
        || external(&tx, &e.day, &e.fact, &e.channel)?
        || browser_work::slot(&tx, task).map_err(|err| anyhow::anyhow!("{}", err.1))? != slot
        || Utc::now() >= e.deadline()?
        || article_gate(&tx, &e)?.is_some()
    {
        outcome(
            &tx,
            &e,
            "blocked",
            None,
            &json!({"reason":"release_guard_changed"}),
        )?;
        tx.commit()?;
        return Ok(());
    }
    let timestamp = now();
    ensure!(
        tx.execute(
            "UPDATE x_local_dispatch SET state='intent',intent=?2,payload=?3,updated=?2
        WHERE task=?1 AND state='queued' AND intent IS NULL",
            params![task, timestamp, input.to_string()]
        )? == 1,
        "本稿已有提交意图"
    );
    browser_work::event(
        &tx,
        task,
        "x-dispatch-submit-intent",
        &json!({"at":timestamp,"due":e.due,"window":if e.catchup(DateTime::parse_from_rfc3339(&timestamp)?.with_timezone(&Utc)){"catchup"}else{"regular"},
        "revision":e.rev,"digest":e.digest,"object":e.object})
        .to_string(),
    )
    .map_err(|e| anyhow::anyhow!("{}", e.1))?;
    tx.commit()?;
    let fresh = load(&db, task)?.context("提交意图未读回")?;
    let dispatch_guard = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if hold(&dispatch_guard)?.is_some() {
        return outcome(
            &dispatch_guard,
            &fresh,
            "account_stopped_after_intent",
            None,
            &json!({"reason":"account_stop"}),
        )
        .and_then(|_| dispatch_guard.commit().map_err(Into::into));
    }
    if !crate::task_admin::dispatch_enabled(&dispatch_guard, &e.channel)? {
        dispatch_guard.commit()?;
        return reconcile(&db, &fresh, observer, input);
    }
    if approved(&dispatch_guard, &e.day, task, &e.actor, &e.channel)
        .ok()
        .is_none_or(|p| p.digest() != e.digest)
        || Utc::now() >= e.deadline()?
    {
        outcome(
            &dispatch_guard,
            &fresh,
            "awaiting_reconciliation",
            None,
            &json!({"reason":"final_guard_before_click"}),
        )?;
        dispatch_guard.commit()?;
        return Ok(());
    }
    let result = observer.perform(
        DraftCommand::FixtureSubmit {
            pack: input.clone(),
            dispatch: true,
        },
        &e.object,
    );
    dispatch_guard.commit()?;
    match result {
        Ok(result) if result["page"]["stop"].is_string() => {
            record_stop(&db, &fresh, &result["page"])?;
            outcome(
                &db,
                &fresh,
                "account_stopped_after_intent",
                None,
                &json!({"stop":result["page"]["stop"]}),
            )
        }
        Ok(result) if result["page"]["fixture_submit"] == "not_dispatched" => outcome(
            &db,
            &fresh,
            "awaiting_reconciliation",
            None,
            &json!({"reason":"submit_control_not_dispatched"}),
        ),
        _ => reconcile(&db, &fresh, observer, input),
    }
}
