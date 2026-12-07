use crate::{
    browser_work, connection, firefox_observer, invalid, same_host, valid_day, video_metrics,
    ApiResult, App,
};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Path as Route, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Days, FixedOffset, NaiveDate, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    path::Path,
    sync::Arc,
};

const ACCOUNT: &str = "@example_workbench_account";
const POST_PREFIX: &str = "https://x.com/example_workbench_account/status/";
const LANE: &str = "x-metrics";

pub(crate) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS video_x_probes(
      day TEXT NOT NULL,slot TEXT NOT NULL,binding TEXT NOT NULL,PRIMARY KEY(day,slot));
      CREATE TABLE IF NOT EXISTS video_x_sample_labels(
        work_id TEXT NOT NULL,metric TEXT NOT NULL,observed_key TEXT NOT NULL,
        label TEXT NOT NULL,unit TEXT,raw TEXT NOT NULL,PRIMARY KEY(work_id,metric,observed_key));",
    )?;
    Ok(())
}
fn local() -> FixedOffset {
    FixedOffset::east_opt(28800).unwrap()
}
fn stamp(raw: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(raw).ok()
}
fn now() -> String {
    Utc::now().with_timezone(&local()).to_rfc3339()
}
fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn bounded(root: &Path, name: &str) -> Result<Vec<u8>> {
    let root = root.canonicalize()?;
    let file = root.join(name).canonicalize()?;
    ensure!(
        file.parent() == Some(root.as_path()) && file.metadata()?.len() <= 1024 * 1024,
        "X 作品原件越界或过大"
    );
    Ok(fs::read(file)?)
}
fn decode(data: &[u8]) -> Result<Value> {
    Ok(serde_json::from_str(
        std::str::from_utf8(data)?.trim_start_matches('\u{feff}'),
    )?)
}

fn work_id(url: &str) -> Option<&str> {
    url.strip_prefix(POST_PREFIX)
        .filter(|id| (15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()))
}

// Read only the designated catalogue's literal daily ID and X URL fields.
// The catalogue binds the edition to the permalink; a separate post receipt proves identity and time.
pub(crate) fn catalogue(docs: &Path) -> Result<(BTreeMap<NaiveDate, Option<String>>, String)> {
    let site = docs
        .parent()
        .and_then(Path::parent)
        .context("缺网站源目录")?;
    let bytes = bounded(&site.join("src/data"), "published-videos.ts")?;
    let mut rows = BTreeMap::new();
    let mut episode = None;
    fn literal(raw: &str) -> Option<&str> {
        let raw = raw.trim().strip_suffix(',')?;
        raw.strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
    }
    for line in std::str::from_utf8(&bytes)?.lines().map(str::trim) {
        if let Some(raw) = line.strip_prefix("id:") {
            episode = literal(raw)
                .and_then(|s| s.strip_prefix("daily-"))
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
            if let Some(episode) = episode {
                ensure!(rows.insert(episode, None).is_none(), "目录期次不唯一");
            }
        } else if line == "}," {
            episode = None;
        } else if let Some(raw) = line.strip_prefix("xUrl:") {
            if let Some(episode) = episode {
                let url = literal(raw)
                    .filter(|url| work_id(url).is_some())
                    .context("当期 X 原帖链接未核实")?;
                ensure!(
                    rows.insert(episode, Some(url.to_owned())) == Some(None),
                    "目录 X 原帖不唯一"
                );
            }
        }
    }
    ensure!(!rows.is_empty(), "视频索引没有可识别的交付期次");
    Ok((rows, digest(&bytes)))
}

fn post_receipt(raw: &Value, url: &str) -> Option<DateTime<FixedOffset>> {
    if raw["success"] != true || raw["url"] != url || raw["final_url"] != url {
        return None;
    }
    if raw["author"] == ACCOUNT {
        return stamp(raw["published_at_raw"].as_str()?);
    }
    // pyaireader's compact DOM receipt ties author and time to the same original
    // tweet header. A handle anywhere in the post body is insufficient.
    if raw["status_code"] != 200 {
        return None;
    }
    let html = raw["html_preview"].as_str()?;
    let header = html
        .split_once(r#"<div data-testid="User-Name">"#)?
        .1
        .split_once("</div>")?
        .0;
    let header = header.strip_prefix(&format!(r#"{ACCOUNT}<a href="{url}"><time datetime=""#))?;
    stamp(header.split_once('"')?.0)
}

fn target(docs: &Path, episode: NaiveDate, url: &str, index_sha: &str) -> Result<Option<Value>> {
    let id = work_id(url).context("缺有效 X 作品号")?;
    let runs = docs.join("runs").canonicalize()?;
    let mut confirmed: Option<(DateTime<FixedOffset>, String, String)> = None;
    for days in 0..=3 {
        let day = episode
            .checked_add_days(Days::new(days))
            .context("原帖证据日期无效")?
            .to_string();
        let folder = runs.join(&day);
        let root = match folder.canonicalize() {
            Ok(root) if root == folder => root,
            Ok(_) => anyhow::bail!("X 原件日期目录越界"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let mut files = fs::read_dir(&root)?.collect::<std::io::Result<Vec<_>>>()?;
        files.sort_by_key(|f| f.file_name());
        for entry in files {
            let name = entry.file_name();
            let Some(name) = name
                .to_str()
                .filter(|n| n.starts_with("x-") && n.ends_with("-detail.json"))
            else {
                continue;
            };
            if !entry.file_type()?.is_file() {
                continue;
            }
            let bytes = bounded(&root, name)?;
            let Ok(raw) = decode(&bytes) else {
                continue;
            };
            let Some(time) = post_receipt(&raw, url) else {
                continue;
            };
            if let Some((old, _, _)) = &confirmed {
                ensure!(
                    old.timestamp() == time.timestamp(),
                    "X 原帖收据中的发帖时间冲突"
                );
            } else {
                confirmed = Some((time, digest(&bytes), format!("{day}/{name}")));
            }
        }
    }
    Ok(confirmed.map(|(time,post_sha,receipt)|json!({"episode":episode.to_string(),
      "account":ACCOUNT,"work_id":id,"url":url,"published_at":time.to_rfc3339(),
      "selection":"published_video_catalogue_and_verified_original_post",
      "binding_evidence":{"post_sha256":post_sha,"catalogue_sha256":index_sha,
        "post_receipt":format!("docs/operations/runs/{receipt}"),"catalogue":"src/data/published-videos.ts"}})))
}

pub(crate) fn hold(path: &Path) -> Result<Option<Value>> {
    let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(browser_work::held_for(&c,ACCOUNT,"x-metrics").map_err(|e|anyhow::anyhow!("{}",e.1))?.map(|hold|
        json!({"status":"account_stop","navigation_sent":false,"stop":hold,"reason":hold["reason"]})))
}

fn observe(app: &App, binding: &Value) -> Result<Value> {
    if let Some(hold) = hold(&app.db)? {
        return Ok(hold);
    }
    if !app.video_x_live {
        return Ok(json!({"status":"not_enabled","navigation_sent":false}));
    }
    let c = connection(&app.db)?;
    let profile = c
        .query_row(
            "SELECT profile,account FROM firefox_profiles WHERE lane=?1",
            [LANE],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((profile, account)) = profile else {
        return Ok(json!({"status":"profile_unconfigured","navigation_sent":false}));
    };
    if account != ACCOUNT {
        return Ok(json!({"status":"profile_account_mismatch","navigation_sent":false}));
    }
    let busy: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM firefox_slots WHERE lane=?1
        AND state IN ('reserved','attached','human','reconcile'))",
        [LANE],
        |r| r.get(0),
    )?;
    if busy {
        return Ok(json!({"status":"profile_reserved","navigation_sent":false}));
    }
    let base = app.firefox_observer.as_ref().context("没有受管 Firefox")?;
    let shared = crate::browser_routing::shared_profile(&c, LANE)?;
    let (path, exe) = if let Some((_, path, exe)) = &shared {
        (path.as_path(), Some(exe.clone()))
    } else {
        (
            Path::new(&profile),
            crate::browser_routing::exclusive_executable(&c, LANE)?,
        )
    };
    let cfg = if let Some(exe) = exe {
        base.with_executable(&exe, &app.db)?
    } else {
        base.clone()
    };
    cfg.check_profile(path, &app.db)?;
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path.join("yangmao-x-metrics.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(json!({"status":"profile_reserved","navigation_sent":false}));
    }
    if let Some(hold) = hold(&app.db)? {
        return Ok(hold);
    }
    let published = binding["published_at"]
        .as_str()
        .context("X 期次未绑定实际发布时间")?;
    let url = binding["url"].as_str().context("缺 X 原帖")?;
    let result = if let Some((group, _, _)) = &shared {
        let mut active = app
            .shared_metrics
            .try_lock()
            .map_err(|_| anyhow::anyhow!("统计窗口正在办理其他平台"))?;
        if active
            .get(group)
            .map(|o| o.ended())
            .transpose()?
            .unwrap_or(false)
        {
            active.remove(group);
        }
        if !active.contains_key(group) {
            if let Some(hold) = hold(&app.db)? {
                return Ok(hold);
            }
            let observer = firefox_observer::SharedMetricsObserver::start(cfg, path.to_path_buf())?;
            active.insert(group.clone(), observer);
        }
        let windows = &active[group];
        ensure!(windows.profile == path, "统计共享 profile 在本次采样前变化");
        windows.x_video(&app.db, url, published)?
    } else {
        cfg.x_video_observation(path, &app.db, url, published)?
    };
    if matches!(
        result["status"].as_str(),
        Some("rate_limit" | "forbidden" | "login" | "login_required" | "verification_required")
    ) {
        browser_work::record_observed_stop(&c,ACCOUNT,0,result["status"].as_str().unwrap(),
            "x-metrics","x_video_analytics","X 原帖 analytics 停止",&result)?;
    }
    Ok(result)
}

fn slot(s: &str) -> Result<&'static str> {
    match s {
        "evening" => Ok("scheduled-x-evening"),
        "late" => Ok("scheduled-x-late"),
        _ => anyhow::bail!("未知 X 归集班"),
    }
}

fn finish(
    db: &mut Connection,
    day: &str,
    slot: &str,
    binding: &Value,
    result: Value,
    fixture: bool,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let precision = if fixture {
        "creator_fixture_exact"
    } else {
        "creator_exact"
    };
    let scope = if fixture {
        "x_post_analytics_fixture_storage"
    } else {
        "x_post_analytics_capture"
    };
    let id = binding["work_id"].as_str().context("缺 X 作品号")?;
    let url = binding["url"].as_str().context("缺 X 原帖地址")?;
    let episode = binding["episode"].as_str().context("缺 X 期次")?;
    let mut samples = vec![];
    let mut evidence = Value::Null;
    if result["status"] == "observed" {
        ensure!(
            result["account"] == ACCOUNT
                && result["work_id"] == id
                && result["surface"] == "post_analytics",
            "X 后台对象不匹配"
        );
        let published = binding["published_at"]
            .as_str()
            .and_then(stamp)
            .context("缺 X 实际发布时间")?;
        let verified = result["published_at"]
            .as_str()
            .and_then(stamp)
            .context("页面未核到原帖时间")?;
        ensure!(
            published.timestamp() == verified.timestamp(),
            "X 后台原帖发布时间不符"
        );
        let observed = result["observed_at"]
            .as_str()
            .and_then(stamp)
            .context("缺 X 观察时刻")?;
        ensure!(
            observed >= published
                && observed
                    .with_timezone(&local())
                    .format("%Y-%m-%d")
                    .to_string()
                    == day,
            "X 观察时窗不符"
        );
        let document = json!({"business_day":day,"slot":slot,"target":binding,"scope":scope,"observation":result});
        let bytes = serde_json::to_vec(&document)?;
        let key = digest(&bytes);
        let source = format!("/api/video-originals/{key}");
        tx.execute(
            "INSERT OR IGNORE INTO video_originals VALUES(?1,?2,'x-post-analytics.json',?3)",
            params![key, day, bytes],
        )?;
        video_metrics::work(
            &tx,
            "x",
            id,
            episode,
            ACCOUNT,
            url,
            binding["title"].as_str().unwrap_or(id),
            binding["published_at"].as_str(),
        )?;
        let at = observed.to_rfc3339();
        let sort = observed.to_utc().to_rfc3339();
        let age = (observed - published).num_minutes();
        let mut seen = BTreeSet::new();
        for field in result["metrics"].as_array().context("X 无同帖指标")? {
            let metric = field["metric"]
                .as_str()
                .filter(|m| matches!(*m, "x_impressions" | "x_video_views" | "x_unique_views"))
                .context("不属于同帖统计的指标")?;
            let label = field["label"]
                .as_str()
                .filter(|v| !v.is_empty() && v.len() < 100)
                .context("X 缺原标签")?;
            let raw = field["raw"]
                .as_str()
                .filter(|v| !v.is_empty() && v.len() < 100)
                .context("X 缺原计数文字")?;
            let unit = field["unit"].as_str();
            let value = field["value"].as_u64().context("X 原指标不是确数")?;
            ensure!(seen.insert(metric), "X 同指标重复");
            video_metrics::sample(
                &tx,
                "x",
                id,
                metric,
                &sort,
                Some(&at),
                Some(age),
                precision,
                value,
                &key,
            )?;
            tx.execute(
                "INSERT INTO video_x_sample_labels VALUES(?1,?2,?3,?4,?5,?6)",
                params![id, metric, sort, label, unit, raw],
            )?;
            samples.push(
                json!({"metric":metric,"label":label,"unit":unit,"raw":raw,"value":value,
                "work_id":id,"episode":episode,"account":ACCOUNT,"observed_at":at,"original":key,
                "original_url":source,"precision":precision,"surface":"post_analytics"}),
            );
        }
        evidence = source.into();
    }
    let status = if samples.is_empty() {
        "partial"
    } else if fixture {
        "creator_fixture_observed"
    } else {
        "creator_observed"
    };
    let receipt = json!({"scope":scope,"business_day":day,"slot":slot,"source_day":episode,
        "target":binding,"result":result,"platforms":[{"platform":"x","work_id":id,"status":status,
            "samples":samples,"original_url":evidence,"missing_metrics":result["gaps"]}]});
    tx.execute(
        "UPDATE video_collection_jobs SET state=?3,finished_at=?4,detail=?5
        WHERE day=?1 AND slot=?2 AND state='running'",
        params![day, slot, status, now(), receipt.to_string()],
    )?;
    tx.commit()?;
    Ok(receipt)
}

fn capture(
    app: &App,
    day: &str,
    slot: &str,
    planned: Option<&str>,
    binding: Value,
) -> Result<Value> {
    let fixture = app
        .firefox_observer
        .as_ref()
        .is_some_and(|config| config.fixture_origin().is_some());
    ensure!(
        fixture && planned.is_none()
            || Utc::now()
                .with_timezone(&local())
                .format("%Y-%m-%d")
                .to_string()
                == day,
        "X 采样须归实际北京时间业务日"
    );
    let episode = binding["episode"].as_str().context("缺 X 期次")?;
    let mut db = connection(&app.db)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let fingerprint = digest(&serde_json::to_vec(&json!([
        episode,
        binding["url"],
        binding["published_at"]
    ]))?);
    if let Some((original,state,body))=tx.query_row("SELECT p.binding,j.state,j.detail
        FROM video_collection_jobs j JOIN video_x_probes p USING(day,slot) WHERE j.day=?1 AND j.slot=?2",
        params![day,slot],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).optional()?{
        ensure!(fingerprint==original,"本班已绑定另一版原帖证据");
        return Ok(json!({"deduplicated":true,"state":state,"receipt":body.as_deref().map(serde_json::from_str::<Value>).transpose()?}));
    }
    let now = now();
    let planned = planned.unwrap_or(&now);
    tx.execute("INSERT INTO video_collection_jobs(day,slot,due,scheduled_for,source_day,site,state,started_at)
        VALUES(?1,?2,?3,?3,?4,'x-creator','running',?5)",params![day,slot,planned,episode,now])?;
    tx.execute(
        "INSERT INTO video_x_probes VALUES(?1,?2,?3)",
        params![day, slot, fingerprint],
    )?;
    tx.commit()?;
    let result = observe(app, &binding)
        .unwrap_or_else(|e| json!({"status":"observer_error","reason":e.to_string()}));
    let receipt = match finish(&mut db, day, slot, &binding, result, fixture) {
        Ok(receipt) => receipt,
        Err(e) => finish(
            &mut db,
            day,
            slot,
            &binding,
            json!({"status":"sample_conflict","reason":e.to_string()}),
            fixture,
        )?,
    };
    Ok(json!({"deduplicated":false,"receipt":receipt}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    episode: String,
    url: String,
    run_key: String,
}
pub(crate) async fn capture_api(
    State(app): State<Arc<App>>,
    Route(day): Route<String>,
    h: HeaderMap,
    Json(request): Json<Request>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    if !(1..=48).contains(&request.run_key.len())
        || !request
            .run_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(invalid(
            StatusCode::BAD_REQUEST,
            "手动采样键仅接受英数和短横线",
        ));
    }
    let id = format!("manual-x-{}", request.run_key);
    let value = tokio::task::spawn_blocking(move || {
        let episode = NaiveDate::parse_from_str(&request.episode, "%Y-%m-%d")?;
        ensure!(episode.to_string() == request.episode, "无效交付期次");
        let (rows, hash) = catalogue(&app.docs)?;
        ensure!(
            rows.get(&episode).and_then(Option::as_deref) == Some(request.url.as_str()),
            "X 原帖不属于该交付期次"
        );
        let binding = target(&app.docs, episode, &request.url, &hash)?
            .context("X 作品尚无独立核实的作者与实发时间")?;
        ensure!(
            binding["published_at"]
                .as_str()
                .and_then(stamp)
                .is_some_and(|t| t <= Utc::now()),
            "不能采样尚未发布的原帖"
        );
        capture(&app, &day, &id, None, binding)
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(|e| invalid(StatusCode::CONFLICT, &e.to_string()))?;
    Ok(Json(value))
}

pub(crate) fn scheduled(app: &App, day: &str, name: &str, planned: &str) -> Result<Option<Value>> {
    if !app.video_x_live {
        return Ok(None);
    }
    let time = stamp(planned).context("缺 X 采样计划时间")?;
    let (rows, hash) = catalogue(&app.docs)?;
    for (episode, url) in rows
        .range(..=time.with_timezone(&local()).date_naive())
        .rev()
    {
        let Some(url) = url else {
            return Ok(Some(
                json!({"no_target":true,"episode":episode,"reason":"edition_x_permalink_missing","hold":hold(&app.db)?}),
            ));
        };
        let Some(binding) = target(&app.docs, *episode, url, &hash)? else {
            return Ok(Some(
                json!({"no_target":true,"episode":episode,"reason":"original_post_not_verified","hold":hold(&app.db)?}),
            ));
        };
        let posted = binding["published_at"]
            .as_str()
            .and_then(stamp)
            .context("无原帖实际发出时间")?;
        if posted > time {
            continue;
        }
        return Ok(Some(capture(
            app,
            day,
            slot(name)?,
            Some(planned),
            binding,
        )?));
    }
    Ok(Some(
        json!({"no_target":true,"reason":"no_delivered_x_work_before_slot","hold":hold(&app.db)?}),
    ))
}

pub(crate) fn reconcile(c: &Connection, day: &str, name: &str, at: &str) -> Result<Option<Value>> {
    let slot = slot(name)?;
    let old=c.query_row("SELECT state,detail FROM video_collection_jobs WHERE day=?1 AND slot=?2 AND site='x-creator'",
        params![day,slot],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).optional()?;
    let Some((state, body)) = old else {
        return Ok(None);
    };
    if state == "running" {
        let receipt = json!({"scope":"reconciliation_only","business_day":day,"slot":slot,
            "result":{"status":"interrupted","reason":"上次 X 同帖采样结果未确认；同班不重采"}});
        c.execute(
            "UPDATE video_collection_jobs SET state='interrupted',finished_at=?3,detail=?4
            WHERE day=?1 AND slot=?2 AND state='running'",
            params![day, slot, at, receipt.to_string()],
        )?;
        return Ok(Some(json!({"state":"interrupted","receipt":receipt})));
    }
    Ok(Some(
        json!({"state":state,"deduplicated":true,"receipt":body.as_deref().map(serde_json::from_str::<Value>).transpose()?}),
    ))
}
