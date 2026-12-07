use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveDateTime, Utc};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::Path,
};

fn local() -> FixedOffset {
    FixedOffset::east_opt(28_800).unwrap()
}
fn stable_entry(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x400 == 0
        }
        #[cfg(not(windows))]
        {
            !meta.file_type().is_symlink()
        }
    })
}
fn read_small(path: &Path, cap: u64) -> Option<Vec<u8>> {
    if !stable_entry(path) || !path.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}
fn backup_stamp(name: &str) -> bool {
    let mut parts = name.split('-');
    let (Some(date), Some(time)) = (parts.next(), parts.next()) else {
        return false;
    };
    date.len() == 8
        && time.len() == 6
        && NaiveDateTime::parse_from_str(&format!("{date}-{time}"), "%Y%m%d-%H%M%S").is_ok()
        && parts
            .next()
            .is_none_or(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        && parts.next().is_none()
}

fn backup_restore(receipt: &Value) -> (Value, String) {
    let databases: Vec<_> = receipt["sqlite_restored_counts"].as_object().into_iter().flatten()
        .filter_map(|(path, count)| {
            let filename = path.rsplit(['/', '\\']).next()?;
            let name = match path.as_str() {
                "data/material-library/yangmao.sqlite3" => "素材库",
                "data/free-ai/catalog.sqlite3" => "权益库",
                _ if filename == "ops.sqlite3" => "工作台运营库（ops.sqlite3）",
                _ => filename,
            };
            Some((name, count.as_u64()?, filename == "ops.sqlite3"))
        }).collect();
    let ops_verified = databases.iter().any(|(_, _, is_ops)| *is_ops);
    let sqlite = databases.iter().map(|(name, count, _)| json!({"name":name,"count":count})).collect::<Vec<_>>();
    let posts = receipt["d1_restored_posts"].as_u64();
    let published = receipt["d1_restored_published_posts"].as_u64();
    let mut scopes = databases.iter().map(|(name, count, _)| format!("{name} {count} 条")).collect::<Vec<_>>();
    match (posts, published) {
        (Some(total), Some(live)) => scopes.push(format!("网站 D1 文章 {total} 篇（已发布 {live} 篇）")),
        (Some(total), None) => scopes.push(format!("网站 D1 文章 {total} 篇")),
        (None, Some(live)) => scopes.push(format!("网站 D1 已发布文章 {live} 篇")),
        (None, None) => {}
    }
    let mut summary = if scopes.is_empty() {String::new()} else {format!("；已验证恢复：{}", scopes.join("、"))};
    if !ops_verified {summary.push_str("；这份回执未提供工作台运营库（ops.sqlite3）的恢复证据");}
    (json!({"sqlite":sqlite,"d1_restored_posts":posts,"d1_restored_published_posts":published,
        "workbench_database":if ops_verified {"verified"} else {"not_evidenced"}}), summary)
}

fn backup_result(root: &Path) -> Option<Value> {
    if !stable_entry(root) {
        return None;
    }
    let mut receipts=fs::read_dir(root).ok()?.filter_map(Result::ok)
        .filter_map(|entry|{
            let raw=entry.file_name();
            let name=raw.to_str()?;
            let (stamp,file,status)=if let Some(s)=name.strip_prefix('.').and_then(|n|n.strip_suffix(".incomplete")) {
                (s,"FAILED.json","failed")
            } else {(name,"SUCCESS.json","success")};
            if !backup_stamp(stamp) || !entry.file_type().ok()?.is_dir() || !stable_entry(&entry.path()) {return None}
            let receipt:Value=serde_json::from_slice(&read_small(&entry.path().join(file),64_000)?).ok()?;
            if receipt["status"]!=status || receipt["engine"]=="yangmao-workbench-backup-v1" {return None}
            let time=receipt[if status=="failed" {"time"} else {"completed_at"}].as_str()?;
            let time=DateTime::parse_from_rfc3339(time).ok()?.with_timezone(&local());
            let phase=receipt["phase"].as_str().filter(|p|p.len()<=64);
            let known_error=receipt["type"].as_str().filter(|e|e.len()<=40);
            let (status_note, restore)=if status=="failed" {
                (format!("原备份失败{}",phase.map_or_else(String::new,|p|format!("（{p}）"))), Value::Null)
            } else {
                let (restore, summary) = backup_restore(&receipt);
                (format!("原任务成功保存 {} 个文件{summary}",receipt["workspace_files"].as_u64()?), restore)
            };
            Some((time,json!({"status":status,"artifact_date":time.date_naive(),"artifact_at":time.to_rfc3339(),
                "source":format!("原私有备份 · {file}"),"snapshot":stamp,
                "summary":status_note,"phase":phase,"error_type":known_error,"files":receipt["workspace_files"],"restore":restore,
                "previous_snapshot":receipt["previous_snapshot"],"controlled_by_workbench":false})))
        }).collect::<Vec<_>>();
    receipts.sort_by_key(|(time, _)| *time);
    let mut latest = receipts.last()?.1.clone();
    latest["last_success"] = receipts
        .iter()
        .rev()
        .find(|(_, r)| r["status"] == "success")
        .map(|(_, r)| json!({"snapshot":r["snapshot"],"date":r["artifact_date"],
            "completed_at":r["artifact_at"],"restore":r["restore"]}))
        .unwrap_or(Value::Null);
    if latest["status"] == "failed" {
        let failure = latest["summary"].as_str().unwrap_or_default();
        latest["summary"] = match latest["last_success"]["date"].as_str() {
            Some(date) => format!("{failure}；上次成功：{date}"),
            None => format!("{failure}；未读到上次成功回执"),
        }.into();
    }
    Some(latest)
}

#[derive(Clone, Copy)]
enum GithubJob {
    Stars,
    Candidates,
}
impl GithubJob {
    fn log(self) -> &'static str {
        match self {
            Self::Stars => "gh-stars-daily.log",
            Self::Candidates => "gh-discover-daily.log",
        }
    }
    fn artifact(self) -> &'static str {
        match self {
            Self::Stars => "gh-stars-result.json",
            Self::Candidates => "gh-discover-result.json",
        }
    }
    fn windows_name(self) -> &'static str {
        match self {
            Self::Stars => "Yangmao-GitHubStars-Daily",
            Self::Candidates => "Yangmao-GitHubDiscover-Daily",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct WindowsRun {
    state: &'static str,
    started_at: Option<DateTime<FixedOffset>>,
    enabled: Option<bool>,
    next_at: Option<DateTime<FixedOffset>>,
    result: i32,
}

#[cfg(windows)]
fn windows_run(job: GithubJob) -> Option<WindowsRun> {
    use chrono::{Local, TimeZone};
    use windows::{
        core::BSTR,
        Win32::{
            Foundation::SYSTEMTIME,
            System::{
                Com::{
                    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                    COINIT_MULTITHREADED,
                },
                TaskScheduler::{
                    ITaskService, TaskScheduler, TASK_STATE_DISABLED, TASK_STATE_QUEUED,
                    TASK_STATE_READY, TASK_STATE_RUNNING,
                },
                Variant::{VariantTimeToSystemTime, VARIANT},
            },
        },
    };
    struct Init;
    impl Drop for Init {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let _init = Init;
        let service: ITaskService =
            CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER).ok()?;
        let empty = VARIANT::default();
        service.Connect(&empty, &empty, &empty, &empty).ok()?;
        let task = service
            .GetFolder(&BSTR::from("\\"))
            .ok()?
            .GetTask(&BSTR::from(job.windows_name()))
            .ok()?;
        let state = match task.State().ok()? {
            TASK_STATE_DISABLED => "disabled",
            TASK_STATE_QUEUED => "queued",
            TASK_STATE_READY => "ready",
            TASK_STATE_RUNNING => "running",
            _ => "unknown",
        };
        let from_scheduler_date = |date| {
            let mut t = SYSTEMTIME::default();
            if VariantTimeToSystemTime(date, &mut t) == 0 || t.wYear < 2000 {
                return None;
            }
            let t = NaiveDate::from_ymd_opt(t.wYear.into(), t.wMonth.into(), t.wDay.into())?
                .and_hms_milli_opt(
                    t.wHour.into(),
                    t.wMinute.into(),
                    t.wSecond.into(),
                    t.wMilliseconds.into(),
                )?;
            Local
                .from_local_datetime(&t)
                .single()
                .map(|at| at.with_timezone(&local()))
        };
        let enabled = task.Enabled().ok().map(|value| value.as_bool());
        let next_at = (enabled == Some(true))
            .then(|| task.NextRunTime().ok().and_then(from_scheduler_date))
            .flatten();
        Some(WindowsRun {
            state,
            started_at: task.LastRunTime().ok().and_then(from_scheduler_date),
            enabled,
            next_at,
            result: task.LastTaskResult().ok()?,
        })
    }
}

#[cfg(not(windows))]
fn windows_run(_: GithubJob) -> Option<WindowsRun> {
    None
}

fn log_tail(path: &Path) -> Option<String> {
    if !stable_entry(path) || !path.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut header = [0, 0];
    file.read_exact(&mut header).ok()?;
    let utf16 = header == [255, 254];
    let span = (len.saturating_sub(64 * 1024) / 2) * 2;
    file.seek(SeekFrom::Start(span.max(if utf16 { 2 } else { 0 })))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(64 * 1024 + 2).read_to_end(&mut bytes).ok()?;
    let text = if utf16 {
        String::from_utf16_lossy(
            &bytes
                .chunks_exact(2)
                .map(|x| u16::from_le_bytes([x[0], x[1]]))
                .collect::<Vec<_>>(),
        )
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let text = text.trim_start_matches('\u{feff}');
    Some(if span > 2 {
        text.split_once('\n')?.1.to_owned()
    } else {
        text.to_owned()
    })
}

struct GithubArtifact {
    written_at: DateTime<FixedOffset>,
    rows: u64,
}

fn github_artifact(site: &Path, job: GithubJob) -> Option<GithubArtifact> {
    let folder = site.join("scripts");
    if !stable_entry(&folder) {
        return None;
    }
    let path = folder.join(job.artifact());
    if !stable_entry(&path) {
        return None;
    }
    let file = File::open(path).ok()?;
    let first = file.metadata().ok()?;
    if !first.is_file() || first.len() > 1024 * 1024 {
        return None;
    }
    let written_at = first.modified().ok()?;
    let mut bytes = Vec::new();
    (&file).take(1024 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    let later = file.metadata().ok()?;
    if later.modified().ok()? != written_at
        || later.len() != first.len()
        || bytes.len() as u64 != first.len()
    {
        return None;
    }
    let rows: Vec<Value> = serde_json::from_slice(&bytes).ok()?;
    let mut ids = std::collections::BTreeSet::new();
    for row in &rows {
        let id = match job {
            GithubJob::Stars => row["id"].as_u64()?.to_string(),
            GithubJob::Candidates => row["repo"]
                .as_str()
                .filter(|s| !s.is_empty())?
                .to_ascii_lowercase(),
        };
        if !ids.insert(id) {
            return None;
        }
    }
    Some(GithubArtifact {
        written_at: DateTime::<Utc>::from(written_at).with_timezone(&local()),
        rows: rows.len() as u64,
    })
}

struct Settled {
    rows: u64,
    info: Value,
}

fn log_settlements(job: GithubJob, text: &str) -> (Vec<Settled>, bool) {
    let mut settled = vec![];
    let mut stars_started = false;
    let mut candidate_scan = None;
    for line in text.lines().map(str::trim) {
        match job {
            GithubJob::Stars => {
                if line
                    .strip_prefix("tools: ")
                    .and_then(|s| s.strip_suffix(" (remote)"))
                    .is_some_and(|s| s.parse::<u64>().is_ok())
                {
                    stars_started = true;
                    continue;
                }
                if let Some(rows) = line
                    .strip_prefix("updated ")
                    .and_then(|s| s.strip_suffix(" rows -> D1 (remote)"))
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|_| stars_started)
                {
                    settled.push(Settled{rows,info:json!({"updated_rows":rows,"summary":format!("更新 {rows} 条星标记录")})});
                    stars_started = false;
                }
            }
            GithubJob::Candidates => {
                if let Some(value) = line.strip_prefix("searched ") {
                    candidate_scan = (|| {
                        let (queries, tail) = value.split_once(" queries; found ")?;
                        let (done, planned) = queries.split_once('/')?;
                        let (new, _) = tail.split_once(" new candidates")?;
                        let (done, planned, new) = (
                            done.parse::<u64>().ok()?,
                            planned.parse::<u64>().ok()?,
                            new.parse::<u64>().ok()?,
                        );
                        (planned > 0 && done <= planned).then_some((done, planned, new))
                    })();
                    continue;
                }
                let terminal = if line == "no new candidates, nothing to insert" {
                    Some(0)
                } else {
                    line.strip_prefix("verified ")
                        .and_then(|s| s.strip_suffix(" pending tools in D1 (remote)"))
                        .and_then(|s| s.parse::<u64>().ok())
                        .filter(|n| *n > 0)
                };
                if let Some(terminal) = terminal {
                    if let Some((done, planned, rows)) =
                        candidate_scan.take().filter(|(_, _, n)| *n == terminal)
                    {
                        settled.push(Settled{rows,info:json!({"queries_completed":done,"queries_planned":planned,
                            "new_candidates":rows,"summary":format!("执行 {done}/{planned} 项查询，新增 {rows} 个候选")})});
                    }
                }
            }
        }
    }
    (settled, stars_started || candidate_scan.is_some())
}

fn github_readback(
    job: GithubJob,
    log: Option<&str>,
    artifact: Option<&GithubArtifact>,
    run: Option<&WindowsRun>,
) -> Option<Value> {
    if log.is_none() && artifact.is_none() && run.is_none() {
        return None;
    }
    let (settled, unfinished) = log
        .map(|text| log_settlements(job, text))
        .unwrap_or_default();
    let belongs = artifact
        .zip(run.and_then(|r| r.started_at))
        .is_some_and(|(a, s)| a.written_at >= s);
    let current_confirmed = belongs
        && !unfinished
        && run.is_some_and(|r| matches!(r.state, "ready" | "disabled") && r.result == 0)
        && artifact
            .zip(settled.last())
            .is_some_and(|(a, s)| a.rows == s.rows);
    let latest=artifact.and_then(|a|{
        if belongs && !current_confirmed {return None;}
        let proof=settled.iter().rev().find(|s|s.rows==a.rows)?;
        let mut value=json!({"status":if current_confirmed{"success"}else{"reported"},
            "artifact_at":a.written_at.to_rfc3339(),"artifact_date":a.written_at.date_naive(),
            "artifact_source":format!("scripts/{}",job.artifact()),"timestamp_kind":"business_artifact_written",
            "clock_run_verified":current_confirmed});
        value.as_object_mut()?.extend(proof.info.as_object()?.clone());
        Some(value)
    });
    let status = match run {
        None => "unknown",
        Some(r) if matches!(r.state, "running" | "queued") => r.state,
        Some(r) if r.started_at.is_none() => {
            if r.state == "disabled" {
                "disabled"
            } else {
                "unknown"
            }
        }
        Some(r) if !matches!(r.state, "ready" | "disabled") => "unknown",
        Some(r) if r.result != 0 => "failed",
        Some(_) if current_confirmed => "completed",
        Some(_) => "settlement_unconfirmed",
    };
    let run_line = match status {
        "running" => "本轮 Windows 作业运行中",
        "queued" => "Windows 作业排队中",
        "failed" => "本轮 Windows 作业失败",
        "completed" => "本轮 Windows 作业已完成",
        "settlement_unconfirmed" => "本轮 Windows 已退出，未核实本轮业务结算",
        "disabled" => "原 Windows 作业已禁用",
        _ => "未读到可确认的本轮 Windows 状态",
    };
    let current_at = run
        .and_then(|r| r.started_at)
        .filter(|_| status != "queued");
    let exit = run
        .filter(|r| r.started_at.is_some() && matches!(r.state, "ready" | "disabled"))
        .map(|r| r.result);
    let note = format!(
        "{run_line}{}{}。结果日期取已核业务产物写入时间；日志没有实际退出时刻。",
        current_at
            .map(|at| format!("（北京 {}）", at.format("%m/%d %H:%M:%S")))
            .unwrap_or_default(),
        exit.filter(|n| *n != 0)
            .map(|n| format!("，退出码 {n}"))
            .unwrap_or_default()
    );
    let mut result = latest.clone().unwrap_or_else(|| {
        json!({"status":if status=="failed"{"failed"}else{"partial"},
        "summary":"没有可核的上次完成结果","clock_run_verified":false})
    });
    if let Some(summary) = latest.as_ref().and_then(|row| row["summary"].as_str()) {
        result["summary"] = format!("最近已完成：{summary}").into();
    }
    result["latest_completed"] = json!(latest);
    result["current_run"] = json!({"status":status,"windows_task":job.windows_name(),
        "windows_state":run.map(|r|r.state),"started_at":current_at,"business_date":current_at.map(|t|t.date_naive()),
        "exit_code":exit,"completed_at":null,"summary":run_line});
    result["source"] = job.log().into();
    result["controlled_by_workbench"] = false.into();
    result["timestamp_note"] = note.into();
    Some(result)
}

fn github_result(site: &Path, job: GithubJob) -> Option<Value> {
    let logs = site.join("logs");
    if !stable_entry(&logs) {
        return None;
    }
    let real_site = Path::new(".").join("../yangmao-web");
    let read_runtime = sites_match(site, &real_site);
    let before = read_runtime.then(|| windows_run(job)).flatten();
    let log = log_tail(&logs.join(job.log()));
    let artifact = github_artifact(site, job);
    let after = read_runtime.then(|| windows_run(job)).flatten();
    // A status transition during the read is neither an observed success nor
    // proof that a newly replaced artifact belongs to the preceding run.
    let artifact = (before == after).then_some(artifact.as_ref()).flatten();
    let mut result = github_readback(job, log.as_deref(), artifact, after.as_ref())?;
    if let Some(run) = after {
        result["windows_schedule"] = json!({"enabled":run.enabled,"next_at":run.next_at});
    }
    Some(result)
}

fn sites_match(left: &Path, right: &Path) -> bool {
    left.canonicalize()
        .ok()
        .zip(right.canonicalize().ok())
        .is_some_and(|(l, r)| l == r)
}

fn offers(docs: &Path) -> Option<Value> {
    let today = Utc::now().with_timezone(&local()).date_naive();
    for days in 0..14 {
        let date = today - Duration::days(days);
        let folder = docs.join("runs").join(date.to_string());
        if !stable_entry(&folder) {
            continue;
        }
        let p = folder.join("free-ai.md");
        let Some(bytes) = read_small(&p, 64_000) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let observed = text
            .lines()
            .filter_map(|l| l.split('|').nth(3))
            .filter_map(|l| l.trim().split_once(" · "))
            .filter(|(_,scan)| serde_json::from_str::<Value>(scan.trim()).is_ok_and(|v|v.get("workbench").is_none()))
            .map(|(when,_)|when)
            .filter_map(|date| DateTime::parse_from_rfc3339(date).ok())
            .filter(|time| time.with_timezone(&local()).date_naive() == date)
            .collect::<Vec<_>>();
        if let Some(latest) = observed.iter().max() {
            return Some(
                json!({"status":"partial","source":"原业务日免费 AI 扫描回执","artifact_date":date,
                "artifact_at":latest.to_rfc3339(),"scanned_sources":observed.len(),"controlled_by_workbench":false,
                "summary":format!("已找到 {date} 免费 AI 扫描回执（{} 路）；未覆盖整轮专项权益和中转站",observed.len())}),
            );
        }
    }
    None
}

pub(crate) fn morning_original(docs: &Path, day: NaiveDate, kind: &str) -> Option<String> {
    let name = match kind {
        "report" => "intake.md",
        "start" => "first-pass-morning-run.log",
        "status" => "first-pass-morning-final-status.json",
        "delivery" => "workbench-readback-morning-final.json",
        _ => return None,
    };
    let root = docs.join("runs").canonicalize().ok()?;
    let path = root.join(day.to_string()).join(name);
    if path.canonicalize().ok()? != path {
        return None;
    }
    String::from_utf8(read_small(&path, 256 * 1024)?).ok()
}

fn morning_result(docs: &Path, today: NaiveDate) -> Option<Value> {
    for age in 0..14 {
        let day = today - Duration::days(age);
        let Some(log) = morning_original(docs, day, "start") else {
            continue;
        };
        let date = day.to_string();
        let started = log.lines().find_map(|line| {
            DateTime::parse_from_rfc3339(line.strip_prefix("START ")?)
                .ok()
                .map(|t| t.with_timezone(&local()))
                .filter(|t| t.date_naive() == day)
        });
        let Some(started) = started else { continue };
        let archive = |kind| -> Option<Value> {
            serde_json::from_str(morning_original(docs, day, kind)?.trim_start_matches('\u{feff}'))
                .ok()
        };
        let coverage = archive("status").filter(|v| v["date"] == date && v["round"] == "morning");
        let delivered = archive("delivery")
            .filter(|v| v["date"] == date && v["revision"].as_u64().is_some_and(|n| n > 0));
        let counts = delivered.as_ref().and_then(|v| {
            let candidates=v["counts"]["candidates"].as_u64()?;
            let facts=v["counts"]["facts"].as_u64()?;
            let pools=v["pools"].as_array()?;
            let pool=|name| pools.iter().find(|p|p["id"]==name && p["status"]=="loaded")?["count"].as_u64();
            let (main,community)=(pool("主池")?,pool("社区工具池")?);
            if main.checked_add(community)!=Some(candidates)||v["facts"].as_array()?.len() as u64!=facts {return None;}
            Some(json!({"candidates":candidates,"facts":facts,"main_pool":main,"community_pool":community,
                "revision":v["revision"],"x_complete_lists":v["counts"]["x_complete_lists"],
                "x_expected_lists":v["counts"]["x_expected_lists"]}))
        });
        let done = coverage
            .as_ref()
            .is_some_and(|v| v["complete"] == true && v["selection_allowed"] == true);
        let status = if done {
            "success"
        } else if counts.is_some() || coverage.is_some() {
            "partial"
        } else {
            "reported"
        };
        let content = if let Some(counts) = &counts {
            format!(
                "{}已交 {} 条候选（主池 {}、社区 {}）、{} 张当日事实卡",
                if done { "" } else { "整轮未完成；" },
                counts["candidates"],
                counts["main_pool"],
                counts["community_pool"],
                counts["facts"]
            )
        } else if done {
            "原班逐源回执已完成；尚未取得当日交付数量".into()
        } else if coverage.is_some() {
            "整轮未完成；尚未取得可核的当日交付数量".into()
        } else {
            "已核实原班启动；尚未取得当日覆盖或交付结果".into()
        };
        let href = |kind| format!("/api/task-admin/morning-original/{day}/{kind}");
        let report = morning_original(docs, day, "report").is_some();
        return Some(
            json!({"status":status,"source":"原资讯晨采业务日回执","executor":"原资讯采集岗",
            "artifact_date":day,"started_at":started,"artifact_label":"查看原资讯晨采回执",
            "artifact_href":href(if report {"report"}else{"start"}),
            "summary":content,"timestamp_note":format!("原资讯采集岗 {} 实际启动；工作台未接管此班。",started.format("%m/%d %H:%M:%S")),
            "counts":counts,"selection_allowed":coverage.as_ref().and_then(|v|v["selection_allowed"].as_bool()),
            "evidence":{"start":href("start"),"coverage":coverage.as_ref().map(|_|href("status")),
                "delivery":delivered.as_ref().map(|_|href("delivery"))},
            "timestamp_kind":"business_day","clock_run_verified":false,"controlled_by_workbench":false}),
        );
    }
    None
}

pub(crate) fn weekly_original(docs: &Path, date: NaiveDate, kind: &str) -> Option<String> {
    let root = docs.canonicalize().ok()?;
    let path = match kind {
        "report" => root.join("seo").join("weekly").join(format!("{date}.md")),
        "handoff" => root.join("runs").join(date.to_string()).join("weekly.md"),
        _ => return None,
    };
    if path.canonicalize().ok()? != path {
        return None;
    }
    let text = String::from_utf8(read_small(&path, 256 * 1024)?).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

fn completed_weeks(day: NaiveDate) -> [(NaiveDate, NaiveDate); 2] {
    let sunday = day - Duration::days(day.weekday().num_days_from_sunday().into());
    [
        (sunday - Duration::days(14), sunday - Duration::days(8)),
        (sunday - Duration::days(7), sunday - Duration::days(1)),
    ]
}

fn weekly_review(docs: &Path, day: NaiveDate) -> Option<Value> {
    let latest = fs::read_dir(docs.join("seo").join("weekly"))
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()?.to_str()? != "md" {
                return None;
            }
            let key = path.file_stem()?.to_str()?;
            let date = NaiveDate::parse_from_str(key, "%Y-%m-%d").ok()?;
            (date <= day && key == date.to_string()).then_some(date)
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .rev()
        .find(|date| weekly_original(docs, *date, "report").is_some())?;
    let weeks = completed_weeks(day);
    let note = format!(
        "本轮比较北京时间两个完整周：{} 至 {}、{} 至 {}（周日至周六）。",
        weeks[0].0, weeks[0].1, weeks[1].0, weeks[1].1
    );
    let base = format!("/api/task-admin/weekly-review/{latest}");
    Some(json!({
        "status":"reported","source":"原统筹周经营复盘档案","artifact_date":latest,
        "artifact_label":"打开最近周报原件","artifact_href":format!("{base}/report"),
        "handoff_href":weekly_original(docs,latest,"handoff").map(|_|format!("{base}/handoff")),
        "summary":format!("最近可读原报日期：{latest}"),
        "timestamp_note":note,
        "comparison_weeks":weeks.map(|(start,end)|json!({"start":start,"end":end})),
        "clock_run_verified":false,"controlled_by_workbench":false
    }))
}

#[derive(Clone, Copy)]
enum Patrol {
    Morning,
    Review,
    Delivery,
    Evening,
    Night,
}

impl Patrol {
    fn for_task(task: &str) -> Option<Self> {
        match task {
            "oversight_morning" => Some(Self::Morning),
            "oversight_review" => Some(Self::Review),
            "oversight_delivery" => Some(Self::Delivery),
            "oversight_evening" => Some(Self::Evening),
            "oversight_night" => Some(Self::Night),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Morning => "晨巡",
            Self::Review => "审片巡检",
            Self::Delivery => "本地交付巡检",
            Self::Evening => "傍晚巡检",
            Self::Night => "晚巡",
        }
    }

    fn time(self) -> &'static str {
        match self {
            Self::Morning => "10:30",
            Self::Review => "14:30",
            Self::Delivery => "16:30",
            Self::Evening => "17:30",
            Self::Night => "21:30",
        }
    }

    fn actual_from_heading(self, line: &str) -> Option<(chrono::NaiveTime, &'static str)> {
        let (slot, observed)=line.strip_prefix("## ")?.split_once(['｜','|'])?;
        let name=slot.trim().strip_prefix(self.time())?.strip_prefix(' ')?.trim();
        let names: &[&str]=match self {
            Self::Morning=>&["晨班","晨巡","晨间巡检"],
            Self::Review=>&["审片班","审片巡检","看片巡检"],
            Self::Delivery=>&["本地交付班","本地交付巡检","交付巡检"],
            Self::Evening=>&["傍晚巡检","傍晚班"],
            Self::Night=>&["晚巡","夜巡","夜间巡检"],
        };
        if !names.contains(&name) {return None;}
        let observed=observed.trim().strip_suffix("（北京时间）").unwrap_or(observed.trim()).trim();
        let (time, kind)=observed.split_once(' ')?;
        let kind=match kind.trim(){
            "补核"=>"补核",
            "实际核验"=>"核验",
            "实际巡检"=>"巡检",
            _=>return None,
        };
        Some((chrono::NaiveTime::parse_from_str(time,"%H:%M").ok()?,kind))
    }

    fn recorded_inline(self, line: &str) -> bool {
        let openings: &[&str] = match self {
            Self::Morning => &["北京时间 10:30 晨班，", "10:30 北京时间。", "10:30 晨巡。"],
            Self::Night => &["21:30 晚巡。", "21:30 夜巡。", "北京时间 21:30 晚巡，"],
            _ => &[],
        };
        openings.iter().filter_map(|prefix|line.strip_prefix(prefix)).any(|tail| {
            let tail=tail.trim_start();
            ["统筹核对","已对照","已核对","已回查","已复查","已核查"]
                .iter().any(|start|tail.starts_with(start))
        })
    }
}

pub(crate) fn is_patrol(task: &str) -> bool {
    Patrol::for_task(task).is_some()
}

struct PatrolRecord {
    excerpt: String,
    actual: Option<(chrono::NaiveTime, &'static str)>,
    outcome: &'static str,
    outcome_label: &'static str,
}

fn patrol_record(docs: &Path, day: NaiveDate, patrol: Patrol) -> Option<PatrolRecord> {
    let root=docs.join("runs").canonicalize().ok()?;
    let path=root.join(day.to_string()).join("patrol.md");
    if path.canonicalize().ok()?!=path {
        return None;
    }
    let text=String::from_utf8(read_small(&path,128*1024)?).ok()?;
    let heading=day.format("# %-m 月 %-d 日统筹巡检").to_string();
    if text.trim_start_matches('\u{feff}').lines().next()? != heading {
        return None;
    }
    let rows=text.lines().collect::<Vec<_>>();
    let mut starts=rows.iter().enumerate().filter_map(|(i,line)| {
        let actual=patrol.actual_from_heading(line);
        (actual.is_some() || patrol.recorded_inline(line)).then_some((i,actual))
    });
    let (start,actual)=starts.next()?;
    if starts.next().is_some() {
        return None;
    }
    let body=rows[start+1..].iter().copied().take_while(|line| {
        let line=line.strip_prefix("北京时间 ").unwrap_or(line);
        !line.starts_with("## ") && (actual.is_some() || !line.get(..5)
             .is_some_and(|s|chrono::NaiveTime::parse_from_str(s,"%H:%M").is_ok()))
    }).collect::<Vec<_>>();
    if actual.is_some() && body.iter().all(|line|line.trim().is_empty()) {return None;}
    let (outcome,outcome_label)=match patrol {
        Patrol::Review if body.iter().any(|line|line.contains("没有本期连续审片可看")) =>
            ("no_video_to_review","已巡检，本期没有连续审片可看"),
        Patrol::Delivery if body.iter().any(|line|line.contains("没有可供交付的成片")) =>
            ("no_video_to_deliver","已巡检，本期没有可供交付的成片"),
        _ => ("recorded","有原巡检记录"),
    };
    let mut excerpt=vec![heading.as_str(),"",rows[start]];
    excerpt.extend(body);
    Some(PatrolRecord {excerpt:format!("{}\n",excerpt.join("\n").trim_end()),actual,outcome,outcome_label})
}

pub(crate) fn patrol_original(docs: &Path, day: NaiveDate, task: &str) -> Option<String> {
    Some(patrol_record(docs,day,Patrol::for_task(task)?)?.excerpt)
}

pub(crate) fn patrol_result(docs: &Path, day: NaiveDate, task: &str) -> Option<Value> {
    let patrol=Patrol::for_task(task)?;
    let record=patrol_record(docs,day,patrol)?;
    let time=chrono::NaiveTime::parse_from_str(patrol.time(),"%H:%M").ok()?;
    let planned_at=day.and_time(time).and_local_timezone(local()).single()?;
    let actual_at=record.actual.and_then(|(time,_)|day.and_time(time).and_local_timezone(local()).single());
    let actual_label=record.actual.map_or_else(||"实际时间原文未单记".to_owned(),
        |(time,kind)|format!("实际 {} {kind}",time.format("%H:%M")));
    Some(json!({"status":"reported","source":"原统筹巡检记录","executor":"统筹",
        "artifact_date":day,"artifact_at":actual_at,"planned_at":planned_at,"actual_at":actual_at,
        "actual_kind":record.actual.map(|(_,kind)|kind),"outcome":record.outcome,
        "artifact_label":format!("查看原{}记录",patrol.name()),
        "artifact_href":format!("/api/task-admin/patrol-original/{day}/{task}"),
        "summary":format!("{day} {}：计划 {}；{actual_label}；{}",patrol.name(),patrol.time(),record.outcome_label),
        "timestamp_note":"时间以原件所记北京时间为准。该班由统筹办理，工作台未接管。",
        "timestamp_kind":record.actual.map(|_|"reported_patrol_time"),"clock_run_verified":false,"controlled_by_workbench":false}))
}

pub(crate) fn previous_patrol_artifact(docs: &Path, today: NaiveDate, task: &str) -> Option<Value> {
    let patrol=Patrol::for_task(task)?;
    (1..14).find_map(|age| {
        let day=today-Duration::days(age);
        patrol_original(docs,day,task)?;
        Some(json!({"label":format!("查看上次原{}记录（非今日）",patrol.name()),"date":day,
            "source":"原统筹巡检记录","href":format!("/api/task-admin/patrol-original/{day}/{task}"),"execution_verified":false}))
    })
}

pub(crate) fn read(task: &str, docs: &Path) -> Option<Value> {
    match task {
        "backup" => backup_result(Path::new(r"unconfigured/backup")),
        "github_stars" => github_result(docs.parent()?.parent()?, GithubJob::Stars),
        "github_candidates" => github_result(docs.parent()?.parent()?, GithubJob::Candidates),
        "morning" => morning_result(docs, Utc::now().with_timezone(&local()).date_naive()),
        "offers" => offers(docs),
        "weekly_review" => weekly_review(docs, Utc::now().with_timezone(&local()).date_naive()),
        _ if is_patrol(task) => patrol_result(docs,Utc::now().with_timezone(&local()).date_naive(),task),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekly_review_uses_only_completed_beijing_calendar_weeks() {
        let date = |s| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let expected = [
            (date("2026-11-15"), date("2026-11-21")),
            (date("2026-11-22"), date("2026-11-28")),
        ];
        assert_eq!(completed_weeks(date("2026-11-29")), expected);
        assert_eq!(completed_weeks(date("2026-12-05")), expected);
        assert_eq!(completed_weeks(date("2026-11-28"))[1], expected[0]);
    }

    fn time(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    fn run(state: &'static str, started: &str, result: i32) -> WindowsRun {
        WindowsRun {
            state,
            started_at: Some(time(started)),
            enabled: None,
            next_at: None,
            result,
        }
    }

    #[test]
    fn github_candidates_requires_its_own_terminal_and_artifact() {
        let prior = "searched 11/11 queries; found 0 new candidates (existing: 108 repos, min-stars 8000)\nno new candidates, nothing to insert\n";
        let open = format!("{prior}searched 11/11 queries; found 2 new candidates (existing: 108 repos, min-stars 8000)\n");
        let old = GithubArtifact {
            written_at: time("2026-11-28T09:30:24+08:00"),
            rows: 0,
        };
        let live = GithubArtifact {
            written_at: time("2026-11-29T09:30:33+08:00"),
            rows: 2,
        };
        let start = "2026-11-29T09:30:01+08:00";
        let job = GithubJob::Candidates;
        for (state, code, expected) in [("running", 267009, "running"), ("ready", 1, "failed")] {
            let result =
                github_readback(job, Some(&open), Some(&old), Some(&run(state, start, code)))
                    .unwrap();
            assert_eq!(result["current_run"]["status"], expected);
            assert_eq!(result["latest_completed"]["artifact_date"], "2026-11-28");
            assert_eq!(result["latest_completed"]["new_candidates"], 0);
        }
        let done = format!("{open}verified 2 pending tools in D1 (remote)\n");
        for text in [&open, &done] {
            let result =
                github_readback(job, Some(text), Some(&live), Some(&run("ready", start, 1)))
                    .unwrap();
            assert_eq!(result["current_run"]["status"], "failed");
            assert!(result["latest_completed"].is_null());
            assert!(result["artifact_at"].is_null());
        }
        let result =
            github_readback(job, Some(&done), Some(&live), Some(&run("ready", start, 0))).unwrap();
        assert_eq!(result["current_run"]["status"], "completed");
        assert_eq!(result["latest_completed"]["artifact_date"], "2026-11-29");
        assert_eq!(result["latest_completed"]["new_candidates"], 2);
    }

    #[test]
    fn github_stars_replays_real_start_append_and_completion_when_requested() {
        let Ok(output) = std::env::var("YANGMAO_GITHUB_REPLAY_OUTPUT") else {
            return;
        };
        let base = Path::new(".");
        let site = base.join("../yangmao-web");
        let backup = Path::new("unconfigured/backup/workspace");
        let handoff = base.join("state/coo-ui-handoff-20261129");
        let read = |name: &str| -> Value {
            serde_json::from_slice(&fs::read(handoff.join(name)).unwrap()).unwrap()
        };
        let before = read("github-stars-before-0900.json");
        let during = read("github-stars-during-0900.json");
        let complete = read("github-stars-complete-0900.json");
        let log = fs::read(site.join("logs/gh-stars-daily.log")).unwrap();
        assert_eq!(&log[..2], &[255, 254]);
        let old_len = before["log_offset"].as_u64().unwrap() as usize;
        let during_end = old_len + 2 * during["delta_characters"].as_u64().unwrap() as usize;
        let finished_end = complete["windows"]["log_bytes"].as_u64().unwrap() as usize;
        let decode = |end| {
            String::from_utf16_lossy(
                &log[2..end]
                    .chunks_exact(2)
                    .map(|v| u16::from_le_bytes([v[0], v[1]]))
                    .collect::<Vec<_>>(),
            )
        };
        let start = complete["windows"]["actual_start"].as_str().unwrap();
        let job = GithubJob::Stars;
        let old = github_artifact(backup, job).unwrap();
        let completed = github_artifact(&site, job).unwrap();
        assert_eq!(old.written_at.date_naive().to_string(), "2026-11-28");
        assert_eq!(completed.written_at.date_naive().to_string(), "2026-11-29");
        assert_eq!(old.rows, 116);
        assert_eq!(completed.rows, 116);
        assert_eq!(
            log_settlements(job, &decode(old_len)).0.len(),
            log_settlements(job, &decode(during_end)).0.len()
        );
        let before = github_readback(
            job,
            Some(&decode(old_len)),
            Some(&old),
            Some(&run("ready", before["last_start"].as_str().unwrap(), 0)),
        )
        .unwrap();
        let during = github_readback(
            job,
            Some(&decode(during_end)),
            Some(&old),
            Some(&run("running", start, 267009)),
        )
        .unwrap();
        let failed = github_readback(
            job,
            Some(&decode(during_end)),
            Some(&old),
            Some(&run("ready", start, 2)),
        )
        .unwrap();
        let done = github_readback(
            job,
            Some(&decode(finished_end)),
            Some(&completed),
            Some(&run("ready", start, 0)),
        )
        .unwrap();
        for (item, date, status) in [
            (&before, "2026-11-28", "completed"),
            (&during, "2026-11-28", "running"),
            (&failed, "2026-11-28", "failed"),
            (&done, "2026-11-29", "completed"),
        ] {
            assert_eq!(item["artifact_date"], date, "{item}");
            assert_eq!(item["updated_rows"], 116, "{item}");
            assert_eq!(item["current_run"]["status"], status, "{item}");
        }
        assert_eq!(during["current_run"]["business_date"], "2026-11-29");
        assert_eq!(failed["current_run"]["exit_code"], 2);
        assert!(done["current_run"]["completed_at"].is_null());
        let candidates = GithubJob::Candidates;
        let candidates_log = log_tail(&backup.join("logs").join(candidates.log())).unwrap();
        let candidates_artifact = github_artifact(backup, candidates).unwrap();
        let candidates_old = github_readback(
            candidates,
            Some(&candidates_log),
            Some(&candidates_artifact),
            Some(&run("ready", "2026-11-28T09:30:01+08:00", 0)),
        )
        .unwrap();
        assert_eq!(candidates_old["current_run"]["status"], "completed");
        assert_eq!(candidates_old["latest_completed"]["new_candidates"], 0);
        assert_eq!(candidates_old["latest_completed"]["queries_completed"], 11);
        fs::write(
            output,
            serde_json::to_vec_pretty(&json!({"log_offsets":[old_len,during_end,finished_end],
            "before":before,"running":during,"failed_fixture":failed,"completed":done,
            "candidates_previous_real_archive":candidates_old}))
            .unwrap(),
        )
        .unwrap();
    }
}
