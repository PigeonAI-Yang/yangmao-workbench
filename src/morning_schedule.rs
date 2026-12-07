use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS morning_triggers(
      day TEXT PRIMARY KEY,mode TEXT NOT NULL,due TEXT NOT NULL,plan TEXT NOT NULL,plan_sha TEXT NOT NULL,grant_path TEXT,
      grant_sha TEXT,site TEXT NOT NULL,reader TEXT NOT NULL,limit_n INTEGER,state TEXT NOT NULL,
      claimed_at TEXT,outcome TEXT);")?;
    Ok(())
}

pub(crate) fn view(c: &Connection, day: &str) -> Result<Value> {
    Ok(c.query_row("SELECT mode,due,state,claimed_at,outcome FROM morning_triggers WHERE day=?1",[day],|r|Ok(json!({
        "mode":r.get::<_,String>(0)?,"scheduled_for":r.get::<_,String>(1)?,"state":r.get::<_,String>(2)?,
        "claimed_at":r.get::<_,Option<String>>(3)?,"outcome":r.get::<_,Option<String>>(4)?,
    }))).optional()?.unwrap_or(Value::Null))
}

fn hash(path: &Path) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}

pub(crate) fn register(
    args: &[String],
    db: &Path,
    site: &Path,
    reader: &Path,
    day: &str,
) -> Result<Value> {
    let time =
        DateTime::parse_from_rfc3339(crate::opt(args, "--at").context("缺一次性启动时刻 --at")?)?;
    ensure!(
        time.offset().local_minus_utc() == 28800
            && time.format("%Y-%m-%d").to_string() == day
            && time > Utc::now()
            && time.with_timezone(&Utc) - Utc::now() <= chrono::Duration::hours(4),
        "一次性启动须在同业务日、北京时间未来四小时以内"
    );
    let fixture = args.iter().any(|s| s == "--public-fixture");
    let observe = args.iter().any(|s| s == "--public-observe");
    let round = crate::opt(args, "--round-plan");
    ensure!(
        if round.is_some() {
            !fixture
                && !observe
                && crate::opt(args, "--public-plan").is_none()
                && crate::opt(args, "--grant").is_none()
                && crate::opt(args, "--public-limit").is_none()
        } else {
            fixture ^ observe
        },
        "此入口仅登记隔离的一次性回环任务或经授权的公开观察任务"
    );
    let plan = PathBuf::from(
        round
            .or_else(|| crate::opt(args, "--public-plan"))
            .context("缺晨班计划")?,
    )
    .canonicalize()?;
    let grant = crate::opt(args, "--grant")
        .map(|p| Path::new(p).canonicalize())
        .transpose()?;
    let limit = crate::opt(args, "--public-limit")
        .map(str::parse::<usize>)
        .transpose()?;
    ensure!(
        limit.is_none_or(|n| n > 0 && n <= 250),
        "读取上限须为 1–250"
    );
    let mode = if round.is_some() {
        "first_pass_round"
    } else if fixture {
        "public_fixture"
    } else {
        "public_observation"
    };
    let mut c = crate::connection(db)?;
    let old = view(&c, day)?;
    if !old.is_null() {
        return Ok(old);
    }
    let site = site.canonicalize()?;
    let reader = reader.canonicalize()?;
    let db = db.canonicalize()?;
    if round.is_some() {
        crate::morning_round::input(plan.to_str().context("整班计划路径无效")?, day, &db, &site)?;
    } else {
        crate::morning_public::input(args, &site, &db, day, fixture)?;
    }
    let plan_sha = hash(&plan)?;
    let grant_sha = grant.as_deref().map(hash).transpose()?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(
        crate::jobs::view(&tx, day)?.is_null(),
        "本业务日已有晨班记录；不能再排一次"
    );
    tx.execute("INSERT OR IGNORE INTO morning_triggers(day,mode,due,plan,plan_sha,grant_path,grant_sha,site,reader,limit_n,state)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'queued')",
        params![day,mode,time.to_rfc3339(),plan.to_str(),plan_sha,grant.as_deref().and_then(Path::to_str),
            grant_sha,site.to_str(),reader.to_str(),limit])?;
    tx.commit()?;
    view(&c, day)
}

struct Trigger {
    day: String,
    mode: String,
    due: String,
    plan: PathBuf,
    plan_sha: String,
    grant: Option<PathBuf>,
    grant_sha: Option<String>,
    site: PathBuf,
    reader: PathBuf,
    limit: Option<usize>,
}
fn trigger(c: &Connection) -> Result<Option<Trigger>> {
    Ok(c.query_row("SELECT day,mode,due,plan,plan_sha,grant_path,grant_sha,site,reader,limit_n FROM morning_triggers
        WHERE state='queued' AND julianday(due)<=julianday('now') ORDER BY due LIMIT 1",[],|r|Ok(Trigger{
        day:r.get(0)?,mode:r.get(1)?,due:r.get(2)?,plan:r.get::<_,String>(3)?.into(),plan_sha:r.get(4)?,
        grant:r.get::<_,Option<String>>(5)?.map(PathBuf::from),grant_sha:r.get(6)?,site:r.get::<_,String>(7)?.into(),
        reader:r.get::<_,String>(8)?.into(),limit:r.get(9)?
    })).optional()?)
}
fn dispatch(db: &Path, item: &Trigger) -> Result<Value> {
    let due = DateTime::parse_from_rfc3339(&item.due)?;
    ensure!(
        Utc::now() > due && Utc::now().signed_duration_since(due) < chrono::Duration::minutes(10),
        "一次性晨班错过了约定时间窗口，不补触发"
    );
    ensure!(
        hash(&item.plan)? == item.plan_sha
            && item.grant.as_deref().map(hash).transpose()? == item.grant_sha,
        "计划或授权在定时登记后发生变化"
    );
    if item.mode == "first_pass_round" {
        let args = [
            "morning",
            "start",
            "--from-morning-clock",
            "--round-plan",
            item.plan.to_str().context("整班计划路径编码无效")?,
        ]
        .map(str::to_owned);
        return crate::jobs::run(&args, db, &item.site, &item.reader, &item.day);
    }
    let mut args = vec![
        "morning".to_owned(),
        "start".into(),
        "--from-morning-clock".into(),
        "--public-plan".into(),
        item.plan.to_str().context("计划路径编码无效")?.into(),
        if item.mode == "public_fixture" {
            "--public-fixture".into()
        } else {
            "--public-observe".into()
        },
    ];
    if let Some(g) = item.grant.as_ref() {
        args.extend([
            "--grant".into(),
            g.to_str().context("授权路径编码无效")?.into(),
        ]);
    }
    if let Some(n) = item.limit {
        args.extend(["--public-limit".into(), n.to_string()]);
    }
    crate::jobs::run(&args, db, &item.site, &item.reader, &item.day)
}

fn tick(db: &Path) -> Result<()> {
    let mut c = crate::connection(db)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(item) = trigger(&tx)? else {
        return Ok(());
    };
    let n = tx.execute(
        "UPDATE morning_triggers SET state='claimed',claimed_at=?2 WHERE day=?1 AND state='queued'",
        params![item.day, Utc::now().to_rfc3339()],
    )?;
    ensure!(n == 1, "一次性任务已由另一调度器领取");
    tx.commit()?;
    let result = dispatch(db, &item);
    let (state, detail) = match result {
        Ok(v) if v["state"] == "starting" => ("dispatched", v.to_string()),
        Ok(v) => ("existing", v.to_string()),
        Err(e) => ("dispatch_error", format!("{e:#}")),
    };
    c.execute(
        "UPDATE morning_triggers SET state=?2,outcome=?3 WHERE day=?1 AND state='claimed'",
        params![item.day, state, detail],
    )?;
    Ok(())
}
pub(crate) fn spawn(
    app: std::sync::Arc<crate::App>,
    db: PathBuf,
    morning: bool,
    relationships: Option<crate::relationship_schedule::Clock>,
    videos: bool,
    task_clock: Option<fs::File>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    clock_lifetime: tokio::sync::oneshot::Sender<()>,
) -> Result<thread::JoinHandle<()>> {
    use std::sync::atomic::Ordering;
    Ok(thread::Builder::new()
        .name("operations-clock".into())
        .spawn(move || {
            let _lifetime=clock_lifetime;
            let mut last_relationship = None;
            let mut w1_audit=None;
            let mut x_list_inbox=crate::morning_round::x_lists::LocalInbox::default();
            while !stop.load(Ordering::Acquire) {
                if task_clock.is_some() {
                    let local=chrono::Utc::now().with_timezone(&chrono::FixedOffset::east_opt(28800).unwrap());
                    let key=(local.date_naive(),local.time()>=chrono::NaiveTime::from_hms_opt(7,45,0).unwrap());
                    if w1_audit!=Some(key) {
                        if let Err(e)=crate::morning_w1::record_missed(&app,w1_audit.is_none()) {
                            eprintln!("W1 离线班次：{e:#}");
                        }
                        w1_audit=Some(key);
                    }
                    if let Err(err) = crate::task_admin::tick(&app) {
                        eprintln!("工作台任务时钟：{err:#}");
                    }
                    if let Err(err) = crate::x_dispatch::tick(&app) {
                        eprintln!("X 本机排期时钟：{err:#}");
                    }
                    if let Err(err) = crate::extension_jobs::tick(&app) {
                        eprintln!("扩展短帖过窗结算：{err:#}");
                    }
                    if let Err(err) = crate::relationship::follow_queue::tick(&app) {
                        eprintln!("关注过窗结算：{err:#}");
                    }
                    if let Err(err) = crate::morning_w1::tick(&app) {
                        eprintln!("W1 官网来源：{err:#}");
                    }
                    if let Err(err) = crate::morning_round::native::tick(&app) {
                        eprintln!("论坛/W2 原班：{err:#}");
                    }
                    if let Err(err)=x_list_inbox.tick(&app){ eprintln!("X 名单原件收件：{err:#}"); }
                }
                if morning {
                    if let Err(err) = tick(&db) {
                        eprintln!("晨班时钟：{err:#}");
                    }
                }
                if let Some(config) = relationships.as_ref() {
                    if last_relationship.is_none_or(|at: std::time::Instant| {
                        at.elapsed() >= Duration::from_secs(10)
                    }) {
                        last_relationship = Some(std::time::Instant::now());
                        if let Err(err) = crate::relationship_schedule::tick(&db, &app.reader, config) {
                            eprintln!("关系日历：{err:#}");
                        }
                    }
                }
                if videos {
                    if let Err(err) = crate::video_metrics::tick(&db) {
                        eprintln!("视频归集：{err:#}");
                    }
                }
                thread::sleep(Duration::from_secs(1));
            }
            while app.w1_busy.load(Ordering::Acquire) || app.round_source_busy.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(100));
            }
        })?)
}
