use crate::process;
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const DAY: &str = "2026-11-28";

fn command(db: &Path, action: &str, day: &str, extra: &[&str]) -> Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["morning", action, "--date", day, "--db"])
        .arg(db)
        .args(extra);
    process::hidden(&mut command);
    Ok(command)
}
fn run(db: &Path, action: &str, day: &str, extra: &[&str]) -> Result<Value> {
    let result = command(db, action, day, extra)?.output()?;
    ensure!(
        result.status.success(),
        "{}: {}",
        action,
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}
fn wait_for(mut read: impl FnMut() -> Result<Option<Value>>, message: &str) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = read()? {
            return Ok(v);
        }
        ensure!(Instant::now() < deadline, "{message}");
        thread::sleep(Duration::from_millis(125));
    }
}
fn wait_state(db: &Path, day: &str, expected: &str) -> Result<Value> {
    wait_for(
        || {
            let v = run(db, "status", day, &[])?;
            Ok((v["state"] == expected).then_some(v))
        },
        expected,
    )
}
fn wait_child(mut child: Child) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(35);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("隔离认领未在时限内完成");
        }
        thread::sleep(Duration::from_millis(125));
    }
    let result = child.wait_with_output()?;
    ensure!(
        result.status.success(),
        "接管失败：{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}
fn read(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(
        &fs::read(path).with_context(|| path.display().to_string())?,
    )?)
}

pub fn restart() -> Result<Value> {
    let base = Path::new(".").join("state");
    fs::create_dir_all(&base)?;
    let check = base.join(format!(
        "native-restart-{}-{}",
        Utc::now().format("%Y%m%d-%H%M%S"),
        std::process::id()
    ));
    fs::create_dir(&check)?;
    let db = check.join("jobs.sqlite3");
    let timer = ["--fixture-seconds", "10"];
    let start = run(&db, "start", DAY, &timer)?;
    let path = Path::new(start["evidence"].as_str().context("缺演练回执路径")?);
    let trigger = path.with_extension("trigger.json");
    let before =
        wait_for(
            || {
                let v = run(&db, "status", DAY, &[])?;
                Ok((v["state"] == "running"
                    && v["executor"]["birth"].is_string()
                    && trigger.is_file())
                .then_some(v))
            },
            "独立执行器未进入运行状态",
        )?;
    ensure!(
        before["mode"] == "fixture"
            && before["pid"] == start["pid"]
            && before["executor"]["pid"] != before["pid"]
            && before["attempt"] == 1
            && !path.exists(),
        "演练进程或时间窗口不匹配"
    );
    let duplicate = run(&db, "start", DAY, &timer)?;
    ensure!(
        duplicate["pid"] == before["pid"] && duplicate["attempt"] == 1,
        "重复触发改变了任务"
    );
    process::terminate_fixture(
        before["pid"].as_u64().unwrap() as u32,
        before["birth"].as_str().unwrap(),
    )?;
    let gap = run(&db, "status", DAY, &[])?;
    ensure!(
        gap["state"] == "monitor_missing" && gap["executor"] == before["executor"],
        "监看退出后没有留住原执行器"
    );
    let pending = run(&db, "start", DAY, &timer)?;
    ensure!(
        pending["state"] == "monitor_missing" && pending["attempt"] == 1,
        "监看缺失时误启动新尝试"
    );
    let adopted = command(&db, "adopt", DAY, &[])?
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let new = adopted.id();
    let after = wait_for(
        || {
            let row = run(&db, "status", DAY, &[])?;
            Ok((row["pid"] == new && row["state"] == "running").then_some(row))
        },
        "新的 Rust 监看未接管原任务",
    )?;
    ensure!(
        after["birth"] != before["birth"]
            && after["executor"] == before["executor"]
            && after["attempt"] == 1,
        "接管替换了原执行器或尝试"
    );
    let final_state = wait_child(adopted)?;
    ensure!(
        final_state["state"] == "complete"
            && final_state["attempt"] == 1
            && final_state["pid"] == after["pid"],
        "认领后未保存最终回执"
    );
    ensure!(
        run(&db, "start", DAY, &timer)? == final_state,
        "完成后重复触发改变了原任务"
    );
    let marker = read(&trigger)?;
    ensure!(
        marker["pid"] == before["executor"]["pid"] && marker["attempt"] == 1,
        "触发记录不属于原执行器"
    );
    let count = fs::read_dir(path.parent().unwrap())?
        .filter_map(Result::ok)
        .filter(|f| f.file_name().to_string_lossy().ends_with(".trigger.json"))
        .count();
    ensure!(count == 1, "检测到重复业务触发");
    let raw = read(path)?;
    ensure!(
        raw == json!({"fixture":true,"day":DAY,"attempt":1,"result":"complete"}),
        "最终回执错误"
    );

    let lost_day = "2026-11-27";
    run(
        &db,
        "start",
        lost_day,
        &["--fixture-seconds", "1", "--fixture-unknown"],
    )?;
    let unknown = wait_state(&db, lost_day, "reconcile")?;
    ensure!(
        run(&db, "start", lost_day, &timer)? == unknown,
        "结果未知时误重跑"
    );
    let reconciled = run(&db, "reconcile-fixture", lost_day, &[])?;
    ensure!(
        reconciled["state"] == "complete" && reconciled["attempt"] == 1,
        "对账改变原任务编号"
    );
    let partial_day = "2026-11-26";
    run(
        &db,
        "start",
        partial_day,
        &["--fixture-seconds", "1", "--fixture-partial"],
    )?;
    let partial = wait_state(&db, partial_day, "partial")?;
    ensure!(
        partial["exit_code"] == 2 && run(&db, "start", partial_day, &timer)? == partial,
        "部分结果未拦重复启动"
    );
    run(&db, "resume", partial_day, &["--fixture-seconds", "1"])?;
    let continued = wait_state(&db, partial_day, "complete")?;
    ensure!(continued["attempt"] == 2, "续作没有沿用原业务键");

    let receipt = check.join("restart-receipt.json");
    let audit = json!({"engine":"Rust + Win32; isolated fixture, no network", "db":db,
        "before":before,"monitor_missing":gap,"after":after,"final":final_state,"trigger_count":count,
        "trigger":marker,"executor_receipt":raw,"unknown":unknown,"reconciled":reconciled,
        "partial":partial,"continued":continued});
    fs::write(&receipt, serde_json::to_vec_pretty(&audit)?)?;
    Ok(
        json!({"receipt":receipt,"business_day":DAY,"attempt":1,"triggers":count,
        "monitor_before":before["pid"],"monitor_after":after["pid"],"executor":before["executor"]["pid"],
        "executor_birth_filetime":before["executor"]["birth"],"result":final_state["state"],
        "unknown_result":reconciled["state"],"continued_attempt":continued["attempt"]}),
    )
}
