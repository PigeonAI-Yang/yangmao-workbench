use crate::process::{detached, hidden, inspect as identify, same_image};
use crate::{morning_public, morning_round, morning_x};
use anyhow::{bail, ensure, Context, Result};
use chrono::{NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

pub fn schema(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS morning_jobs(
      day TEXT PRIMARY KEY, mode TEXT NOT NULL, state TEXT NOT NULL,
      attempt INTEGER NOT NULL, planned TEXT NOT NULL, started TEXT, born TEXT, pid INTEGER,
      site TEXT NOT NULL, reader TEXT NOT NULL, evidence TEXT, stopped TEXT, exit_code INTEGER);
      CREATE UNIQUE INDEX IF NOT EXISTS one_active_morning ON morning_jobs(mode)
      WHERE state IN ('starting','running','reconcile');
      CREATE TABLE IF NOT EXISTS morning_attempts(
        day TEXT NOT NULL, attempt INTEGER NOT NULL, event TEXT NOT NULL, at TEXT NOT NULL,
        evidence TEXT, PRIMARY KEY(day,attempt,event));",
    )?;
    Ok(())
}

pub fn view(c: &Connection, day: &str) -> Result<Value> {
    let mut result=c.query_row("SELECT mode,state,attempt,planned,started,born,pid,site,reader,evidence,stopped,exit_code
        FROM morning_jobs WHERE day=?1",[day],|r| Ok(json!({
        "day":day,"mode":r.get::<_,String>(0)?,"state":r.get::<_,String>(1)?,
        "attempt":r.get::<_,i64>(2)?,"planned":r.get::<_,String>(3)?,"started":r.get::<_,Option<String>>(4)?,
        "birth":r.get::<_,Option<String>>(5)?,"pid":r.get::<_,Option<u32>>(6)?,
        "site":r.get::<_,String>(7)?,"reader":r.get::<_,String>(8)?,"evidence":r.get::<_,Option<String>>(9)?,
        "stopped":r.get::<_,Option<String>>(10)?,"exit_code":r.get::<_,Option<i64>>(11)?,
    }))).optional()?.unwrap_or(Value::Null);
    if let Some(attempt) = result["attempt"].as_i64() {
        result["trigger"] = crate::morning_schedule::view(c, day)?;
        let raw=c.query_row("SELECT evidence FROM morning_attempts WHERE day=?1 AND attempt=?2 AND event='collector-started'",
            params![day,attempt],|r|r.get::<_,String>(0)).optional()?;
        result["executor"] = raw
            .map(|raw| serde_json::from_str(&raw))
            .transpose()?
            .unwrap_or(Value::Null);
        let mut q=c.prepare("SELECT event,at,evidence FROM morning_attempts WHERE day=?1 AND attempt=?2 ORDER BY at,event")?;
        result["events"]=json!(q.query_map(params![day,attempt], |r|Ok(json!({
            "event":r.get::<_,String>(0)?,"at":r.get::<_,String>(1)?,"evidence":r.get::<_,Option<String>>(2)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?);
        if morning_public::is_public(&result["mode"]) {
            if let Some((path, binding)) = result["evidence"]
                .as_str()
                .zip(morning_public::bound(c, day)?)
            {
                let path = Path::new(path);
                if binding.verify_receipt(day, attempt, path) {
                    result["public_receipt"] = serde_json::from_slice(&fs::read(path)?)?;
                }
            }
        }
        if morning_x::is_x(&result["mode"]) {
            if let Some(p) = result["evidence"].as_str().map(Path::new) {
                if morning_x::verify(c, day, attempt, p) {
                    result["x_receipt"] = serde_json::from_slice(&fs::read(p)?)?;
                }
            }
        }
        if morning_round::is_round(&result["mode"]) {
            result["round"] = morning_round::view(c, day)?;
        }
    }
    Ok(result)
}

fn event(
    c: &Connection,
    day: &str,
    attempt: i64,
    name: &str,
    evidence: Option<&str>,
) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO morning_attempts VALUES (?1,?2,?3,?4,?5)",
        params![day, attempt, name, Utc::now().to_rfc3339(), evidence],
    )?;
    Ok(())
}

fn executor_alive(executor: &Value) -> Result<bool> {
    let Some(pid) = executor["pid"].as_u64() else {
        return Ok(false);
    };
    ensure!(
        executor["birth"].is_string() && executor["image"].is_string(),
        "执行器身份记录未完整，不能自动认领或重跑"
    );
    let actual = identify(pid as u32)?;
    if actual["born"] != executor["birth"] {
        return Ok(false);
    }
    ensure!(
        actual["image"] == executor["image"],
        "执行器路径与持久化记录不符"
    );
    Ok(true)
}
fn live_state(c: &mut Connection, day: &str) -> Result<Value> {
    let mut job = view(c, day)?;
    let state = job["state"].as_str();
    if !matches!(state, Some("running" | "starting")) {
        return Ok(job);
    }
    // A launcher that lost contact before storing a PID cannot infer that no request happened.
    if state == Some("starting") {
        return Ok(job);
    }
    let pid = job["pid"].as_u64().context("运行中的任务缺 PID")? as u32;
    let probe = identify(pid)?;
    if probe["born"].is_null() || probe["born"] != job["birth"] {
        if executor_alive(&job["executor"])? {
            job["state"] = json!("monitor_missing");
            return Ok(job);
        }
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n=tx.execute("UPDATE morning_jobs SET state='reconcile',stopped=?3 WHERE day=?1 AND attempt=?2 AND state='running' AND pid=?4",
            params![day,job["attempt"].as_i64(),Utc::now().to_rfc3339(),pid])?;
        if n == 1 {
            event(
                &tx,
                day,
                job["attempt"].as_i64().unwrap(),
                "worker-exited-without-result",
                None,
            )?;
        }
        tx.commit()?;
        return view(c, day);
    }
    ensure!(
        same_image(&probe)?,
        "PID 存在，但不属于已登记的 Rust 工作进程"
    );
    Ok(job)
}

fn receipts(site: &Path, day: &str) -> Vec<PathBuf> {
    let run = site.join("docs/operations/runs").join(day);
    let mut results: Vec<_> = [
        "first-pass/morning/receipt.json",
        "first-pass-morning-final-status.json",
        "first-pass-morning-run.log",
    ]
    .into_iter()
    .map(|f| run.join(f))
    .filter(|p| p.is_file())
    .collect();
    if results.is_empty() {
        if let Ok(files) = fs::read_dir(site.join("docs/operations/sources/x/raw")) {
            let prefix = format!("{day}-list-");
            results.extend(
                files
                    .filter_map(|f| f.ok())
                    .filter(|f| {
                        let name = f.file_name();
                        let name = name.to_string_lossy();
                        name.starts_with(&prefix)
                            && name.contains("-morning-")
                            && name.ends_with(".json")
                    })
                    .map(|f| f.path())
                    .take(1),
            );
        }
    }
    results
}
fn canonical(path: &Path) -> Result<PathBuf> {
    Ok(path
        .canonicalize()
        .with_context(|| path.display().to_string())?)
}

pub fn run(args: &[String], db: &Path, site: &Path, reader: &Path, day: &str) -> Result<Value> {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
    ensure!(day.len() == 10, "业务日格式错误");
    let mut c = super::connection(db)?;
    if args.first().is_some_and(|a| a == "worker") {
        let initial = view(&c, day)?;
        let result = worker(args, &mut c, day);
        if let (Some(path), Some(attempt)) =
            (initial["evidence"].as_str(), initial["attempt"].as_i64())
        {
            let log = Path::new(path).with_file_name(format!("{attempt}.log"));
            if let Ok(mut file) = fs::OpenOptions::new().append(true).open(log) {
                match &result {
                    Ok(v) => {
                        let _ = writeln!(file, "{v}");
                    }
                    Err(e) => {
                        let _ = writeln!(file, "{e:#}");
                    }
                }
            }
        }
        return result;
    }
    let old = live_state(&mut c, day)?;
    let action = args.get(1).map(String::as_str).unwrap_or("status");
    if action == "schedule" {
        return crate::morning_schedule::register(args, db, site, reader, day);
    }
    let history = receipts(site, day);
    if action == "status" {
        return Ok(if old.is_null() {
            json!({"day":day,"state":if history.is_empty(){"unassigned"}else{"legacy_observed"},
            "existing_evidence":history,"planned":format!("{day}T07:30:00+08:00"),"trigger":crate::morning_schedule::view(&c,day)?})
        } else {
            old
        });
    }
    if action == "adopt" {
        ensure!(
            old["state"] == "monitor_missing",
            "当前没有可重新认领的运行中执行器"
        );
        let attempt = old["attempt"].as_i64().unwrap();
        let pid = std::process::id();
        let own = identify(pid)?;
        let born = own["born"]
            .as_str()
            .context("无法取得新监看进程的创建时间")?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE morning_jobs SET pid=?4,born=?5
            WHERE day=?1 AND attempt=?2 AND pid=?3 AND state='running'",
            params![day, attempt, old["pid"].as_u64(), pid, born],
        )?;
        ensure!(n == 1, "同一尝试已由另一个进程认领");
        event(&tx,day,attempt,&format!("adopted:{pid}"),Some(&json!({
            "previous_monitor_pid":old["pid"],"monitor_pid":pid,"monitor_birth":born,"executor":old["executor"]
        }).to_string()))?;
        tx.commit()?;
        return monitor(&mut c, day, &old, old["executor"].clone(), None);
    }
    if action == "reconcile-fixture" {
        ensure!(
            old["mode"] == "fixture" && old["state"] == "reconcile",
            "只能用演练回执对账演练任务"
        );
        let ticket = old["attempt"].as_i64().unwrap();
        let receipt: PathBuf = old["evidence"].as_str().context("缺回执位置")?.into();
        let receipt_body: Value = serde_json::from_slice(&fs::read(&receipt)?)?;
        ensure!(
            receipt_body == json!({"fixture":true,"day":day,"attempt":ticket,"result":"complete"}),
            "演练回执与本次原任务不符"
        );
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("UPDATE morning_jobs SET state='complete',exit_code=0 WHERE day=?1 AND attempt=?2 AND state='reconcile'",params![day,ticket])?;
        event(&tx, day, ticket, "reconciled", receipt.to_str())?;
        tx.commit()?;
        return view(&c, day);
    }
    if action == "reconcile-x" {
        ensure!(
            morning_x::is_x(&old["mode"]) && old["state"] == "reconcile",
            "只对已确认退出的原名单采集对账"
        );
        let attempt = old["attempt"].as_i64().unwrap();
        let path = job_path(&old, "evidence")?;
        let trusted = morning_x::verify(&c, day, attempt, &path);
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !trusted {
            morning_x::preserve_interrupted(&tx, day)?;
        }
        tx.execute("UPDATE morning_jobs SET state='partial' WHERE day=?1 AND attempt=?2 AND state='reconcile'",params![day,attempt])?;
        event(
            &tx,
            day,
            attempt,
            "reconciled-x",
            Some(if trusted {
                "读回原名单尝试回执"
            } else {
                "保留名单原件；意外退出的动作不重发"
            }),
        )?;
        tx.commit()?;
        return view(&c, day);
    }
    if action == "reconcile-public" {
        ensure!(
            morning_public::is_public(&old["mode"]) && old["state"] == "reconcile",
            "只对已确认退出的原生静态来源任务对账"
        );
        let bind = morning_public::bound(&c, day)?.context("缺同窗原计划")?;
        let attempt = old["attempt"].as_i64().unwrap();
        let evidence = job_path(&old, "evidence")?;
        let trusted = bind.verify_receipt(day, attempt, &evidence);
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n=tx.execute("UPDATE morning_jobs SET state='partial' WHERE day=?1 AND attempt=?2 AND state='reconcile'",
            params![day,attempt])?;
        if n == 1 {
            event(
                &tx,
                day,
                attempt,
                "reconciled-public",
                Some(if trusted {
                    "已读回本次静态来源收据，整班保持部分"
                } else {
                    "进程已退出；保留原游标与未知来源停点，独立来源可续，未确认请求不重发"
                }),
            )?;
        }
        tx.commit()?;
        return view(&c, day);
    }
    if action == "reconcile-round" {
        ensure!(
            morning_round::is_round(&old["mode"]) && old["state"] == "reconcile",
            "整班执行器未确认退出或本业务日不是整班"
        );
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        morning_round::reconcile(&tx, day)?;
        tx.execute(
            "UPDATE morning_jobs SET state='partial' WHERE day=?1 AND state='reconcile'",
            [day],
        )?;
        event(
            &tx,
            day,
            old["attempt"].as_i64().unwrap(),
            "reconciled-round",
            Some("留存中断来源及已读原件，不重发结果不明请求"),
        )?;
        tx.commit()?;
        return view(&c, day);
    }
    let recover_x_start = action == "recover-x-start";
    ensure!(
        matches!(action, "start" | "resume" | "recover-x-start"),
        "未知晨班操作"
    );
    let exercise = super::opt(args, "--fixture-seconds")
        .map(str::parse::<u64>)
        .transpose()?;
    ensure!(exercise.is_none_or(|s| s <= 300), "演练最多 300 秒");
    let public = super::opt(args, "--public-plan").is_some();
    let x = super::opt(args, "--x-plan").is_some();
    let round = super::opt(args, "--round-plan").is_some();
    let round_limit = super::opt(args, "--round-limit")
        .map(str::parse::<usize>)
        .transpose()?;
    ensure!(
        !round || (!x && !public && exercise.is_none() && !recover_x_start),
        "整班计划不能与单来源观察混用"
    );
    ensure!(
        round_limit.is_none_or(|n| round && (1..=18).contains(&n)),
        "整班验收阶段限额为 1–18"
    );
    let x_fixture = args.iter().any(|s| s == "--x-fixture");
    let public_fixture = args.iter().any(|s| s == "--public-fixture");
    let observe = args.iter().any(|s| s == "--public-observe");
    ensure!(
        !(public_fixture && observe) && (!(public_fixture || observe) || public),
        "静态来源观察或演练须给出计划，且两种模式不可混用"
    );
    ensure!(!public || exercise.is_none(), "请选择一种演练入口");
    ensure!(
        !(x && (public || exercise.is_some())) && (!x_fixture || x),
        "请选择一种原晨班来源读取范围"
    );
    let x_seconds = super::opt(args, "--x-seconds")
        .map(str::parse::<u64>)
        .transpose()?;
    let x_batch = super::opt(args, "--x-batch-fixture")
        .map(str::parse::<usize>)
        .transpose()?;
    ensure!(
        x_seconds.is_none_or(|v| x && (30..=900).contains(&v))
            && x_batch.is_none_or(|v| x_fixture && v > 0),
        "名单预算参数不适用本次任务"
    );
    let public_limit = super::opt(args, "--public-limit")
        .map(str::parse::<usize>)
        .transpose()?;
    ensure!(
        public_limit.is_none_or(|v| v > 0 && v <= 250),
        "静态来源上限应为 1–250"
    );
    let fixture = exercise.is_some();
    let mode = if round {
        "first_pass_round"
    } else if x_fixture {
        "x_fixture"
    } else if x {
        "x_observation"
    } else if observe {
        "public_observation"
    } else if public_fixture {
        "public_fixture"
    } else if public {
        "public"
    } else if fixture {
        "fixture"
    } else {
        "live"
    };
    let state = old["state"].as_str();
    if !old.is_null() && (action == "start" || !matches!(state, Some("partial"))) {
        return Ok(old);
    }
    ensure!(
        action == "start" || (!old.is_null() && old["mode"] == mode),
        "续跑必须沿用已有任务和模式"
    );
    let site = canonical(site)?;
    let reader = canonical(reader)?;
    let db = canonical(db)?;
    if action != "start" {
        ensure!(
            old["site"].as_str().map(Path::new) == Some(site.as_path())
                && old["reader"].as_str().map(Path::new) == Some(reader.as_path()),
            "续跑必须沿用原项目和读取器"
        );
    }
    let trigger = crate::morning_schedule::view(&c, day)?;
    let from_clock = args.iter().any(|s| s == "--from-morning-clock");
    if action == "start" && !trigger.is_null() {
        ensure!(
            from_clock && trigger["state"] == "claimed" && trigger["mode"] == mode,
            "本业务日已登记一次性触发，请等 Rust 时钟领取"
        );
    }
    let stamp = if from_clock && trigger["state"] == "claimed" && trigger["mode"] == mode {
        trigger["scheduled_for"].as_str().unwrap_or("").to_owned()
    } else {
        format!("{day}T07:30:00+08:00")
    };
    if !fixture && !public && !x && !round {
        return Ok(
            json!({"day":day,"state":if history.is_empty(){"native_reader_not_ready"}else{"legacy_observed"},
            "existing_evidence":history,"planned":stamp,"note":"资讯晨班仍由旧系统启动；此版本不会运行旧采集入口"}),
        );
    }
    if public && !public_fixture && !observe && !history.is_empty() {
        return Ok(
            json!({"day":day,"state":"legacy_observed","existing_evidence":history,"planned":stamp,
            "note":"旧端已经采集本业务日，不启动另一个晨班"}),
        );
    }
    let input = if public {
        Some(morning_public::input(
            args,
            &site,
            &db,
            day,
            public_fixture,
        )?)
    } else {
        None
    };
    let x_input = if x {
        Some(morning_x::input(args, &site, &db, day, x_fixture)?)
    } else {
        None
    };
    let round_input = super::opt(args, "--round-plan")
        .map(|p| morning_round::input(p, day, &db, &site))
        .transpose()?;
    if recover_x_start {
        ensure!(x && !old.is_null(), "恢复首跳需要原名单计划");
        morning_x::can_recover_start(&c, day, &old)?;
    }
    if public
        && action == "resume"
        && !morning_public::bound(&c, day)?
            .context("未绑定原静态来源计划")?
            .has_remaining()?
    {
        return Ok(old);
    }
    if x && action == "resume" && !morning_x::has_remaining(&c, day)? {
        return Ok(old);
    }
    if round && action == "resume" && !morning_round::remaining(&c, day)? {
        return Ok(old);
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = view(&tx, day)?;
    if current != old {
        return Ok(current);
    }
    let attempt = old["attempt"].as_i64().unwrap_or(0) + 1;
    let logdir = db.parent().unwrap().join("morning").join(day);
    fs::create_dir_all(&logdir)?;
    let evidence = if round {
        logdir.join(format!("{attempt}-round.json"))
    } else if x {
        logdir.join(format!("{attempt}-x-list.json"))
    } else if public {
        logdir.join(format!("{attempt}-public.json"))
    } else {
        logdir.join(format!("{attempt}-fixture.json"))
    };
    tx.execute("INSERT INTO morning_jobs(day,mode,state,attempt,planned,site,reader,evidence)
        VALUES (?1,?2,'starting',?3,?4,?5,?6,?7)
        ON CONFLICT(day) DO UPDATE SET state='starting',attempt=excluded.attempt,started=NULL,born=NULL,pid=NULL,
          stopped=NULL,exit_code=NULL,evidence=excluded.evidence",
        params![day,mode,attempt,stamp,site.to_str(),reader.to_str(),evidence.to_str()])?;
    if let Some(input) = input.as_ref() {
        morning_public::bind(&tx, day, &logdir, input)?;
    }
    if let Some(input) = x_input.as_ref() {
        morning_x::bind(&tx, day, input)?;
    }
    if let Some(input) = round_input.as_ref() {
        let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM morning_jobs WHERE day<>?1 AND state IN ('starting','running','reconcile'))",
            [day],|r|r.get(0))?;
        ensure!(!active, "同一工作台还有晨班正在执行或待对账");
        morning_round::bind(&tx, day, &site, input)?;
    }
    event(&tx, day, attempt, "claimed", None)?;
    tx.commit()?;

    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(logdir.join(format!("{attempt}.log")))?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args([
        "worker",
        "--ticket",
        &format!("{day}:{attempt}"),
        "--date",
        day,
        "--db",
    ])
    .arg(&db)
    .args(["--fixture-seconds", &exercise.unwrap_or(0).to_string()]);
    for flag in ["--fixture-unknown", "--fixture-partial"] {
        if fixture && args.iter().any(|x| x == flag) {
            cmd.arg(flag);
        }
    }
    if let Some(count) = public_limit {
        cmd.args(["--public-limit", &count.to_string()]);
    }
    if let Some(count) = round_limit {
        cmd.args(["--round-limit", &count.to_string()]);
    }
    for flag in ["--x-seconds", "--x-batch-fixture"] {
        if let Some(n) = super::opt(args, flag) {
            cmd.args([flag, n]);
        }
    }
    if recover_x_start {
        cmd.arg("--recover-x-start");
    }
    match detached(
        Path::new(cmd.get_program()),
        &cmd.get_args().collect::<Vec<_>>(),
    ) {
        Ok(pid) => Ok(
            json!({"day":day,"state":"starting","pid":pid,"attempt":attempt,"evidence":evidence,"planned":stamp}),
        ),
        Err(e) => {
            c.execute("UPDATE morning_jobs SET state='launch_failed',stopped=?3 WHERE day=?1 AND attempt=?2 AND state='starting'",
                params![day,attempt,Utc::now().to_rfc3339()])?;
            event(&c, day, attempt, "spawn-failed", Some(&e.to_string()))?;
            bail!("未能启动晨班进程：{e}")
        }
    }
}

fn worker(args: &[String], c: &mut Connection, day: &str) -> Result<Value> {
    let requested = super::opt(args, "--ticket").context("缺晨班凭据")?;
    let own = view(c, day)?;
    let attempt = own["attempt"].as_i64().context("未领取晨班")?;
    ensure!(
        requested == format!("{day}:{attempt}") && own["state"] == "starting",
        "晨班凭据失效"
    );
    let pid = std::process::id();
    let identity = identify(pid)?;
    let born = identity["born"].as_str().context("工作进程缺创建时间")?;
    ensure!(same_image(&identity)?, "工作进程无法识别自身执行文件");
    ensure!(
        own["mode"] == "fixture"
            || morning_public::is_public(&own["mode"])
            || morning_x::is_x(&own["mode"])
            || morning_round::is_round(&own["mode"]),
        "此任务没有已登记的 Rust 读取器"
    );
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = tx.execute(
        "UPDATE morning_jobs SET state='running',started=?3,born=?4,pid=?5
        WHERE day=?1 AND attempt=?2 AND state='starting'",
        params![day, attempt, Utc::now().to_rfc3339(), born, pid],
    )?;
    ensure!(n == 1, "本次尝试已有其他工作进程认领");
    event(
        &tx,
        day,
        attempt,
        "worker-started",
        Some(&json!({"pid":pid,"birth":born}).to_string()),
    )?;
    tx.commit()?;

    let evidence = job_path(&own, "evidence")?;
    let public = morning_public::is_public(&own["mode"]);
    let x = morning_x::is_x(&own["mode"]);
    let round = morning_round::is_round(&own["mode"]);
    let unknown = !public && !x && !round && args.iter().any(|a| a == "--fixture-unknown");
    let seconds = super::opt(args, "--fixture-seconds")
        .unwrap_or("0")
        .parse::<u64>()?;
    ensure!(seconds <= 300, "演练最多 300 秒");
    let result = if args.iter().any(|a| a == "--fixture-partial") {
        "partial"
    } else {
        "complete"
    };
    let mut cmd = Command::new(std::env::current_exe()?);
    if round {
        let db = super::opt(args, "--db").context("缺整班任务库")?;
        cmd.args([
            "round-worker",
            "--db",
            db,
            "--date",
            day,
            "--ticket",
            requested,
        ]);
        if let Some(n) = super::opt(args, "--round-limit") {
            cmd.args(["--round-limit", n]);
        }
    } else if x {
        let db = super::opt(args, "--db").context("缺晨班任务库")?;
        cmd.args(["x-worker", "--db", db, "--date", day, "--ticket", requested]);
        for flag in ["--x-seconds", "--x-batch-fixture"] {
            if let Some(n) = super::opt(args, flag) {
                cmd.args([flag, n]);
            }
        }
        if args.iter().any(|s| s == "--recover-x-start") {
            cmd.arg("--recover-x-start");
        }
    } else if public {
        let db = super::opt(args, "--db").context("缺晨班任务库")?;
        cmd.args([
            "public-worker",
            "--db",
            db,
            "--date",
            day,
            "--ticket",
            requested,
        ]);
        if let Some(n) = super::opt(args, "--public-limit") {
            cmd.args(["--public-limit", n]);
        }
    } else {
        cmd.args([
            "fixture",
            "--date",
            day,
            "--ticket",
            requested,
            "--fixture-seconds",
            &seconds.to_string(),
            "--result",
            result,
            "--evidence",
        ])
        .arg(&evidence);
    }
    cmd.stdin(Stdio::null());
    hidden(&mut cmd);
    let child = cmd.spawn().context("无法启动采集执行器")?;
    let child_id = child.id();
    let child_state = identify(child_id).unwrap_or(Value::Null);
    let executor = json!({"pid":child_id,"birth":child_state["born"],"image":child_state["image"],
        "ignore_result":unknown,"day":day,"attempt":attempt});
    event(
        c,
        day,
        attempt,
        "collector-started",
        Some(&executor.to_string()),
    )?;
    monitor(c, day, &own, executor, Some(child))
}

fn job_path(job: &Value, key: &str) -> Result<PathBuf> {
    job[key]
        .as_str()
        .map(PathBuf::from)
        .with_context(|| format!("缺少 {key}"))
}

fn monitor(
    c: &mut Connection,
    day: &str,
    job: &Value,
    executor: Value,
    mut child: Option<std::process::Child>,
) -> Result<Value> {
    let attempt = job["attempt"].as_i64().unwrap();
    let public = morning_public::is_public(&job["mode"]);
    let x = morning_x::is_x(&job["mode"]);
    let round = morning_round::is_round(&job["mode"]);
    ensure!(
        job["mode"] == "fixture" || public || x || round,
        "此任务没有可恢复的 Rust 读取器"
    );
    let evidence = job_path(job, "evidence")?;
    let code = loop {
        if let Some(child) = child.as_mut() {
            if let Some(exit) = child.try_wait()? {
                break exit.code();
            }
        } else if !executor_alive(&executor)? {
            break None;
        }
        thread::sleep(Duration::from_secs(1));
    };
    let state = if round {
        if matches!(code, Some(0) | None) && morning_round::verify(c, day, attempt, &evidence) {
            "partial"
        } else {
            "reconcile"
        }
    } else if x {
        if matches!(code, Some(0) | None) && morning_x::verify(c, day, attempt, &evidence) {
            "partial"
        } else {
            "reconcile"
        }
    } else if public {
        let binding = morning_public::bound(c, day)?.context("缺同窗原计划")?;
        if matches!(code, Some(0) | None) && binding.verify_receipt(day, attempt, &evidence) {
            "partial"
        } else {
            "reconcile"
        }
    } else if executor["ignore_result"] == true {
        "reconcile"
    } else {
        match fs::read_to_string(&evidence)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        {
            Some(r) if r["fixture"] == true && r["day"] == day && r["attempt"] == attempt => {
                match (r["result"].as_str(), code) {
                    (Some("complete"), Some(0) | None) => "complete",
                    (Some("partial"), Some(2) | None) => "partial",
                    _ => "reconcile",
                }
            }
            _ => "reconcile",
        }
    };
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n=tx.execute("UPDATE morning_jobs SET state=?3,stopped=?4,exit_code=?5 WHERE day=?1 AND attempt=?2 AND state='running' AND pid=?6",
        params![day,attempt,state,Utc::now().to_rfc3339(),code,std::process::id()])?;
    ensure!(n == 1, "监看者已失去尝试所有权");
    event(&tx, day, attempt, state, evidence.to_str())?;
    tx.commit()?;
    view(c, day)
}

pub fn fixture(args: &[String], day: &str) -> Result<Value> {
    let ticket = super::opt(args, "--ticket").context("缺演练凭据")?;
    let (ticket_day, attempt) = ticket.split_once(':').context("演练凭据无效")?;
    let attempt = attempt.parse::<i64>()?;
    let seconds = super::opt(args, "--fixture-seconds")
        .context("缺演练时长")?
        .parse::<u64>()?;
    let result = super::opt(args, "--result").context("缺演练结果")?;
    let evidence = PathBuf::from(super::opt(args, "--evidence").context("缺演练回执路径")?);
    ensure!(
        ticket_day == day
            && attempt > 0
            && seconds <= 300
            && matches!(result, "complete" | "partial")
            && evidence
                .file_name()
                .is_some_and(|n| n == format!("{attempt}-fixture.json").as_str()),
        "演练参数不匹配"
    );
    let trigger = evidence.with_extension("trigger.json");
    let payload = json!({"pid":std::process::id(),"day":day,"attempt":attempt,"entered_at":Utc::now().to_rfc3339()});
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&trigger)?;
    serde_json::to_writer(&mut file, &payload)?;
    file.sync_all()?;
    thread::sleep(Duration::from_secs(seconds));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&evidence)?;
    let proof = json!({"fixture":true,"day":day,"attempt":attempt,"result":result});
    serde_json::to_writer(&mut file, &proof)?;
    file.sync_all()?;
    if result == "partial" {
        std::process::exit(2);
    }
    Ok(proof)
}
