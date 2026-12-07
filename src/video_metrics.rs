use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Path as Route, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    sync::Arc,
};

const X: &str = "https://x.com/example_workbench_account/status/";
const BILI: &str = "https://www.bilibili.com/video/";
#[path = "video_bili_chrome.rs"]
pub(crate) mod bili_chrome;
const DELIVERY_ROOT: &str = "unconfigured/video";
const DELIVERY_RECEIPT: &str = "发布记录.json";
pub(crate) const BILI_ACCOUNT: &str = "0";
const PLATFORMS: [(&str, &str); 4] = [
    ("x", "x-metrics"),
    ("bilibili", "bilibili-metrics"),
    ("youtube", "youtube-metrics"),
    ("wechat", "wechat-video-metrics"),
];
fn local() -> FixedOffset {
    FixedOffset::east_opt(28800).unwrap()
}
fn stamp(s: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(s).ok()
}
fn numeric(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
}

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS video_collection_jobs(
        day TEXT NOT NULL,slot TEXT NOT NULL,due TEXT NOT NULL,scheduled_for TEXT NOT NULL,source_day TEXT NOT NULL,
        site TEXT NOT NULL,state TEXT NOT NULL,started_at TEXT,finished_at TEXT,detail TEXT,
        PRIMARY KEY(day,slot));
      CREATE TABLE IF NOT EXISTS video_bili_probes(
        day TEXT NOT NULL,slot TEXT NOT NULL,request TEXT NOT NULL,PRIMARY KEY(day,slot),
        FOREIGN KEY(day,slot) REFERENCES video_collection_jobs(day,slot));
      CREATE TABLE IF NOT EXISTS video_bili_targets(
        day TEXT NOT NULL,slot TEXT NOT NULL,episode TEXT NOT NULL,account TEXT NOT NULL,
        work_id TEXT NOT NULL,url TEXT NOT NULL,delivery_receipt TEXT NOT NULL,receipt_sha256 TEXT NOT NULL,
        selection TEXT NOT NULL DEFAULT 'manual',
        PRIMARY KEY(day,slot));
      CREATE TABLE IF NOT EXISTS video_originals(
        id TEXT PRIMARY KEY,source_day TEXT NOT NULL,name TEXT NOT NULL,body BLOB NOT NULL);
      CREATE TABLE IF NOT EXISTS video_works(
        platform TEXT NOT NULL,work_id TEXT NOT NULL,episode TEXT NOT NULL,account TEXT NOT NULL,
        url TEXT NOT NULL,title TEXT NOT NULL,published_at TEXT,PRIMARY KEY(platform,work_id));
      CREATE TABLE IF NOT EXISTS video_samples(
        platform TEXT NOT NULL,work_id TEXT NOT NULL,metric TEXT NOT NULL,observed_key TEXT NOT NULL,
        observed_at TEXT,age_minutes INTEGER,precision TEXT NOT NULL,value INTEGER NOT NULL,original TEXT NOT NULL,
        PRIMARY KEY(platform,work_id,metric,observed_key),FOREIGN KEY(platform,work_id) REFERENCES video_works(platform,work_id));")?;
    if !c.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('video_bili_targets') WHERE name='selection')",[],
        |r|r.get::<_,bool>(0))? {
        c.execute("ALTER TABLE video_bili_targets ADD COLUMN selection TEXT NOT NULL DEFAULT 'manual'",[])?;
    }
    crate::video_creator::schema(c)?;
    bili_chrome::schema(c)?;
    Ok(())
}

fn raw(c: &Connection, day: &str, root: &Path, name: &str) -> Result<(String, Vec<u8>)> {
    let file = root.join(name).canonicalize()?;
    ensure!(
        file.parent() == Some(root) && file.metadata()?.len() <= 2 * 1024 * 1024,
        "归集原件不在本业务日或超过限制"
    );
    let body = fs::read(file)?;
    let id = format!("{:x}", Sha256::digest(&body));
    c.execute(
        "INSERT OR IGNORE INTO video_originals VALUES (?1,?2,?3,?4)",
        params![id, day, name, body],
    )?;
    Ok((id, body))
}
fn decode(bytes: &[u8]) -> Result<Value> {
    Ok(serde_json::from_str(
        std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}'),
    )?)
}

fn xid(url: &str) -> Option<&str> {
    let id = url.strip_prefix(X)?;
    ((15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}
fn bid(url: &str) -> Option<&str> {
    let id = url.strip_prefix(BILI)?.trim_end_matches('/');
    (id.starts_with("BV") && id.len() == 12 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(id)
}
pub(crate) fn work(
    c: &Connection,
    platform: &str,
    id: &str,
    episode: &str,
    account: &str,
    url: &str,
    title: &str,
    published: Option<&str>,
) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO video_works VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![platform, id, episode, account, url, title, published],
    )?;
    if platform == "x" {
        c.execute(
            "UPDATE video_works SET episode=CASE WHEN episode='' THEN ?3 ELSE episode END,
            published_at=coalesce(published_at,?6) WHERE platform=?1 AND work_id=?2
            AND (episode=?3 OR episode='') AND account=?4 AND url=?5
            AND (episode<>?3 OR (published_at IS NULL AND ?6 IS NOT NULL))",
            params![platform, id, episode, account, url, published],
        )?;
    }
    let bound: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM video_works WHERE platform=?1 AND work_id=?2
        AND episode=?3 AND account=?4 AND url=?5)",
        params![platform, id, episode, account, url],
        |r| r.get(0),
    )?;
    ensure!(bound, "同一作品 ID 的账号、原链或期次不一致");
    Ok(())
}
pub(crate) fn sample(
    c: &Connection,
    platform: &str,
    id: &str,
    metric: &str,
    key: &str,
    observed: Option<&str>,
    age: Option<i64>,
    precision: &str,
    count: u64,
    original: &str,
) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO video_samples VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            platform,
            id,
            metric,
            key,
            observed,
            age,
            precision,
            i64::try_from(count)?,
            original
        ],
    )?;
    let existing:i64=c.query_row("SELECT value FROM video_samples WHERE platform=?1 AND work_id=?2 AND metric=?3 AND observed_key=?4",
        params![platform,id,metric,key],|r|r.get(0))?;
    ensure!(existing == count as i64, "同一次观察的读数发生冲突");
    Ok(())
}

fn x_metrics(c: &Connection, day: &str, root: &Path) -> Result<usize> {
    let (video_key, video) = raw(c, day, root, "x-video-analytics.json")?;
    let v = decode(&video)?;
    ensure!(v["account"] == "@example_workbench_account", "X 指标账号与登记不一致");
    let posts = raw(c, day, root, "x-post-views.json")
        .ok()
        .and_then(|(key, bytes)| Some((key, decode(&bytes).ok()?.as_array()?.clone())));
    let catalogue = root
        .parent()
        .and_then(Path::parent)
        .and_then(|docs| crate::video_x::catalogue(docs).ok())
        .map(|(rows, _)| rows);
    let video_alias = raw(c, day, root, "close.md")
        .ok()
        .is_some_and(|(_, bytes)| {
            std::str::from_utf8(&bytes).is_ok_and(|note| {
                note.lines().any(|line| {
                    line.contains("x-video-analytics.json")
                        && line.contains("同帖")
                        && line.contains("视频「浏览量」")
                })
            })
        });
    let date = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
    let mut n = 0;
    for row in v["postAnalytics"].as_array().context("缺 X 同帖指标")? {
        let Some(url) = row["url"].as_str() else {
            continue;
        };
        let Some(id) = xid(url) else { continue };
        let title = row["post"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(id);
        let Some(observed) = row["observed"].as_str() else {
            continue;
        };
        let Some(obs) = stamp(observed).filter(|t| t.with_timezone(&local()).date_naive() == date)
        else {
            continue;
        };
        let same_post = || {
            posts
                .iter()
                .flat_map(|(_, rows)| rows)
                .filter(|p| p["url"] == url && p["platform"] == "X")
        };
        let mut dates: BTreeSet<_> = same_post()
            .filter_map(|p| p["published"].as_str().and_then(stamp))
            .collect();
        if let Some(at) = row["published_at"].as_str().and_then(stamp) {
            dates.insert(at);
        }
        let pub_time = (dates.len() == 1)
            .then(|| dates.first().copied())
            .flatten()
            .filter(|p| *p <= obs);
        let pub_at = pub_time.map(|t| t.to_rfc3339());
        let verified_episode = catalogue.as_ref().and_then(|rows| {
            rows.iter()
                .find_map(|(date, wanted)| (wanted.as_deref() == Some(url)).then_some(*date))
        });
        let edition = verified_episode.or_else(|| {
            pub_time
                .map(|t| t.with_timezone(&local()).date_naive())
                .filter(|d| {
                    title.contains("羊毛团日报")
                        && title.contains(&d.format("%-m月%-d日").to_string())
                })
        });
        let episode = edition.map(|d| d.to_string()).unwrap_or_default();
        let bound = c
            .query_row(
                "SELECT episode,account,url FROM video_works WHERE platform='x' AND work_id=?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        if bound.as_ref().is_some_and(|(old, account, link)| {
            account != "@example_workbench_account"
                || link != url
                || (!old.is_empty() && !episode.is_empty() && old != &episode)
        }) {
            continue;
        }
        let episode = bound
            .as_ref()
            .filter(|(old, _, _)| !old.is_empty())
            .map(|(old, _, _)| old.as_str())
            .unwrap_or(&episode);
        work(
            c,
            "x",
            id,
            episode,
            "@example_workbench_account",
            url,
            title,
            pub_at.as_deref(),
        )?;
        let age = pub_time.map(|p| (obs - p).num_minutes());
        let video_label = if !row["metrics"]["视频浏览量"].is_null() || !video_alias {
            "视频浏览量"
        } else {
            "浏览量"
        };
        for (label, metric) in [
            ("展示量", "x_impressions"),
            (video_label, "x_video_views"),
            ("独立浏览量", "x_unique_views"),
        ] {
            let v = &row["metrics"][label];
            if let Some(count) = numeric(v).filter(|n| i64::try_from(*n).is_ok()) {
                let raw = v
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string());
                n += usize::from(record_x_archive(
                    c, id, metric, obs, observed, age, count, &video_key, label, &raw,
                )?);
            }
        }
        if let Some((post_key, _)) = &posts {
            for p in same_post() {
                let Some(at) = p["observed"].as_str() else {
                    continue;
                };
                let Some(seen) =
                    stamp(at).filter(|t| t.with_timezone(&local()).date_naive() == date)
                else {
                    continue;
                };
                let Some(count) = numeric(&p["postViews"]).filter(|n| i64::try_from(*n).is_ok())
                else {
                    continue;
                };
                let age = pub_time
                    .filter(|t| *t <= seen)
                    .map(|t| (seen - t).num_minutes());
                let raw = p["rawLabel"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| p["postViews"].to_string());
                n += usize::from(record_x_archive(
                    c,
                    id,
                    "x_post_views",
                    seen,
                    at,
                    age,
                    count,
                    post_key,
                    "帖子查看",
                    &raw,
                )?);
            }
        }
    }
    Ok(n)
}

fn record_x_archive(
    c: &Connection,
    id: &str,
    metric: &str,
    time: DateTime<FixedOffset>,
    observed: &str,
    age: Option<i64>,
    count: u64,
    original: &str,
    label: &str,
    raw: &str,
) -> Result<bool> {
    let key = time.to_utc().to_rfc3339();
    let previous = c
        .query_row(
            "SELECT precision,value FROM video_samples WHERE platform='x' AND work_id=?1
       AND metric=?2 AND observed_key=?3",
            params![id, metric, key],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    if previous.is_some_and(|(precision, value)| precision != "recorded" || value != count as i64) {
        return Ok(false);
    }
    sample(
        c,
        "x",
        id,
        metric,
        &key,
        Some(observed),
        age,
        "recorded",
        count,
        original,
    )?;
    c.execute(
        "INSERT OR IGNORE INTO video_x_sample_labels VALUES(?1,?2,?3,?4,NULL,?5)",
        params![id, metric, key, label, raw],
    )?;
    Ok(true)
}

pub(crate) fn overview_archived_samples(
    docs: &Path,
    days: impl Iterator<Item = NaiveDate>,
) -> Result<(Connection, Vec<Value>)> {
    let mut c = Connection::open_in_memory()?;
    schema(&c)?;
    crate::video_x::schema(&c)?;
    let mut absences = vec![];
    let Ok(root) = docs.join("runs").canonicalize() else {
        return Ok((c, absences));
    };
    for day in days {
        let day = day.to_string();
        let Ok(folder) = root.join(&day).canonicalize() else {
            continue;
        };
        if folder != root.join(&day) || !folder.is_dir() {
            continue;
        }
        {
            let tx = c.transaction()?;
            if x_metrics(&tx, &day, &folder).is_ok() {
                tx.commit()?;
            }
        }
        let tx = c.transaction()?;
        if let Ok((disposition, _)) = late_note(&tx, &day, &folder) {
            tx.commit()?;
            if disposition["no_new_video"] == true {
                absences.push(json!({"day":day,"platforms":["x","bilibili"],
                    "status":"no_new_video_in_observed_scope","source":"original_operator_report",
                    "artifact":format!("{day}/close.md")}));
            }
        }
    }
    Ok((c, absences))
}

fn late_note(c: &Connection, day: &str, root: &Path) -> Result<(Value, String)> {
    let (original, data) = raw(c, day, root, "close.md")?;
    let note = std::str::from_utf8(&data)?;
    let late = note
        .lines()
        .skip_while(|line| !line.starts_with("## 23:45 晚班（"))
        .collect::<Vec<_>>();
    ensure!(!late.is_empty(), "缺晚班实际回执，班前计划不算");
    let absence = late
        .iter()
        .any(|l| l.contains("正片仍未见公开投稿") && l.contains("新增网站卡 0"));
    let row = late
        .iter()
        .find(|line| line.starts_with("| B 站 |"))
        .context("缺 B 站晚班读数")?;
    let url = row
        .split_once("](")
        .and_then(|(_, s)| s.split_once(')'))
        .map(|(url, _)| url)
        .context("B 站原帖缺链接")?;
    let id = bid(url).context("B 站链接不是可核作品 ID")?;
    let count = row
        .split_once("公开播放 ")
        .and_then(|(_, s)| s.split(|ch: char| !ch.is_ascii_digit()).next())
        .and_then(|s| s.parse::<u64>().ok())
        .context("B 站公开播放未记精确值")?;
    let clock = row
        .split_once(")，")
        .and_then(|(_, s)| s.split_once(" 发；"))
        .map(|(iso, _)| iso)
        .context("B 站原帖缺发布时间")?;
    let month_day = clock.split_once(' ').context("B 站时刻格式变化")?;
    let (month, number) = month_day
        .0
        .split_once('/')
        .context("B 站发布日期格式变化")?;
    let calendar = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
    let year = chrono::Datelike::year(&calendar);
    let mut episode =
        NaiveDate::from_ymd_opt(year, month.parse()?, number.parse()?).context("B 站日期有误")?;
    if episode > calendar {
        episode = NaiveDate::from_ymd_opt(year - 1, month.parse()?, number.parse()?)
            .context("B 站跨年日期有误")?;
    }
    let published = format!("{}T{}+08:00", episode, month_day.1);
    ensure!(stamp(&published).is_some(), "B 站原帖时间有误");
    let age = row
        .split_once("片龄约 ")
        .and_then(|(_, s)| s.split_once(" 小时 "))
        .and_then(|(h, m)| {
            Some(h.parse::<i64>().ok()? * 60 + m.split_once(" 分")?.0.parse::<i64>().ok()?)
        });
    // The operator recorded an approximate collection time. Do not synthesize a timestamp for it.
    ensure!(
        late.iter().any(|s| s.contains("UID 0")),
        "B 站回执未核账号"
    );
    work(
        c,
        "bilibili",
        id,
        &episode.to_string(),
        "0",
        url,
        "羊毛团日报（原班回执）",
        Some(&published),
    )?;
    sample(
        c,
        "bilibili",
        id,
        "bilibili_public_plays",
        &format!("{day}|late"),
        None,
        age,
        "operator_approximate",
        count,
        &original,
    )?;
    Ok((
        json!({"no_new_video":if absence{Some(true)}else{None},"basis":"original_operator_report",
        "scope":"原班已见边界内；不作全天无新增声明","website":"保留原班登记；未执行网站写入"}),
        original,
    ))
}

fn articles(c: &Connection, day: &str, root: &Path) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    let mut files = fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>()?;
    files.sort_by_key(|p| p.file_name());
    for f in files {
        let name = f.file_name().to_string_lossy().into_owned();
        if !name.starts_with("x-long-read-") || !name.ends_with(".json") {
            continue;
        }
        let (raw_id, body) = raw(c, day, root, &name)?;
        let r = decode(&body)?;
        let url = r["url"].as_str().unwrap_or("");
        if let Some(id) = xid(url).filter(|id| seen.insert(id.to_string())) {
            if r["success"] == true
                && r["url"] == r["final_url"]
                && r["author"] == "@example_workbench_account"
                && r["clean_text"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
                && r["published_at_utc"]
                    .as_str()
                    .and_then(stamp)
                    .is_some_and(|t| t.with_timezone(&local()).date_naive().to_string() == day)
            {
                rows.push(json!({"id":id,"url":url,"title":r["title"],"published_at":r["published_at_utc"],"original":raw_id}));
            }
        }
    }
    Ok(rows)
}

pub(crate) fn classify(
    status: u64,
    identity: bool,
    boundary: bool,
    new_items: usize,
) -> &'static str {
    match status {
        401 => "login_required",
        403 => "forbidden",
        429 => "rate_limit",
        200 if identity && boundary && new_items == 0 => "no_new_in_window",
        200 if identity && boundary => "observed_new",
        _ => "unconfirmed",
    }
}

fn replay(c: &Connection, site: &Path, source: &str, slot: &str) -> Result<Value> {
    let docs = site.join("docs/operations/runs").canonicalize()?;
    let root = docs.join(source).canonicalize()?;
    ensure!(
        root.parent() == Some(docs.as_path()),
        "归集档案日期路径越界"
    );
    let mut gaps = vec![
        "YouTube：待登记已登录专窗、频道与作品 ID",
        "微信视频号：待登记已登录专窗、账号与作品 ID",
    ];
    let mut details = Vec::new();
    let mut no_new = Value::Null;
    let articles;
    if slot == "late" {
        let x = x_metrics(c, source, &root)?;
        let (note, original) = late_note(c, source, &root)?;
        no_new = note;
        details.push(json!({"platform":"x","state":"archived_samples","metric_samples":x}));
        details.push(json!({"platform":"bilibili","state":"archived_operator_sample","metric_samples":1,"original":original}));
        articles = crate::video_metrics::articles(c, source, &root)?;
        gaps.push("X 长文：归档只证实已读原帖，未扩展到整日或自动写网站");
    } else {
        for (platform, name, expected) in [
            (
                "x",
                "x-close-1900-recovery-read.json",
                "https://x.com/example_workbench_account/media",
            ),
            (
                "bilibili",
                "bilibili-close-1900-recovery-read.json",
                "https://space.bilibili.com/0/upload/video",
            ),
        ] {
            let (original, bytes) = raw(c, source, &root, name)?;
            let row = decode(&bytes)?;
            let identity =
                row["success"] == true && row["final_url"] == expected && row["url"] == expected;
            details.push(json!({"platform":platform,"state":classify(if identity{200}else{0},identity,false,0),
                "original":original,"observed_at":row["fetched_at"],"complete":false}));
        }
        articles = vec![];
        gaps.push("19:00 原件证明访问到列表，没凭网页壳推断帖子数或今晚无新增");
    }
    Ok(
        json!({"scope":"archived_video_collection_replay","source_day":source,"slot":slot,"checks":details,
        "articles":articles,"video_disposition":no_new,"gaps":gaps,"platform_requests":0,"site_writes":0}),
    )
}

pub(crate) fn available(c: &Connection, day: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM video_collection_jobs WHERE day=?1)",
        [day],
        |r| r.get(0),
    )?)
}

pub async fn original(
    State(app): State<Arc<crate::App>>,
    Route(id): Route<String>,
    h: HeaderMap,
) -> crate::ApiResult<Response> {
    crate::same_host(&app, &h)?;
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(crate::invalid(StatusCode::NOT_FOUND, "没有归集原件"));
    }
    let c = crate::connection(&app.db)?;
    let body = c
        .query_row("SELECT body FROM video_originals WHERE id=?1", [id], |r| {
            r.get::<_, Vec<u8>>(0)
        })
        .optional()
        .map_err(anyhow::Error::from)?
        .ok_or_else(|| crate::invalid(StatusCode::NOT_FOUND, "没有归集原件"))?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response())
}

pub(crate) fn view(c: &Connection, day: &str) -> Result<Value> {
    let mut q = c.prepare(
        "SELECT slot,due,scheduled_for,source_day,state,started_at,finished_at,detail
        FROM video_collection_jobs WHERE day=?1 ORDER BY due,slot",
    )?;
    let rows = q.query_map([day], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
        ))
    })?;
    let jobs=rows.map(|r| {
        let (slot,due,scheduled,source,state,start,end,detail)=r?;
        Ok(json!({"slot":slot,"due":due,"scheduled_for":scheduled,"source_day":source,"state":state,
            "started_at":start,"finished_at":end,"result":detail.as_deref().map(|text|serde_json::from_str::<Value>(text)).transpose()?}))
    }).collect::<Result<Vec<_>>>()?;
    let mut q=c.prepare("SELECT w.platform,w.work_id,w.episode,w.account,w.url,w.title,w.published_at,
        s.metric,s.observed_at,s.age_minutes,s.precision,s.value,s.original,
        s.value-(SELECT old.value FROM video_samples old WHERE old.platform=s.platform AND old.work_id=s.work_id
            AND old.metric=s.metric AND old.precision=s.precision AND old.observed_key<s.observed_key
            ORDER BY old.observed_key DESC LIMIT 1)
        ,coalesce(xl.label,cl.label),coalesce(xl.unit,cl.unit),coalesce(xl.raw,cl.raw),cl.period
        FROM video_works w JOIN video_samples s USING(platform,work_id)
        LEFT JOIN video_x_sample_labels xl ON s.platform='x' AND xl.work_id=s.work_id AND xl.metric=s.metric AND xl.observed_key=s.observed_key
        LEFT JOIN video_creator_sample_labels cl ON cl.platform=s.platform AND cl.work_id=s.work_id AND cl.metric=s.metric AND cl.observed_key=s.observed_key
        ORDER BY w.episode DESC,w.platform,s.observed_key DESC,s.metric LIMIT 200")?;
    let samples=q.query_map([],|r|{
        let mut item=json!({"platform":r.get::<_,String>(0)?,"work_id":r.get::<_,String>(1)?,"episode":r.get::<_,String>(2)?,
        "account":r.get::<_,String>(3)?,"url":r.get::<_,String>(4)?,"title":r.get::<_,String>(5)?,"published_at":r.get::<_,Option<String>>(6)?,
        "metric":r.get::<_,String>(7)?,"observed_at":r.get::<_,Option<String>>(8)?,"age_minutes":r.get::<_,Option<i64>>(9)?,
        "precision":r.get::<_,String>(10)?,"value":r.get::<_,i64>(11)?,"original":r.get::<_,String>(12)?,"delta":r.get::<_,Option<i64>>(13)?});
        if let Some(label)=r.get::<_,Option<String>>(14)?{
            item["label"]=label.into();
            item["unit"]=json!(r.get::<_,Option<String>>(15)?);
            item["raw"]=json!(r.get::<_,Option<String>>(16)?);
            if let Some(period)=r.get::<_,Option<String>>(17)? {item["period"]=period.into();}
            item["original_url"]=format!("/api/video-originals/{}",item["original"].as_str().unwrap()).into();
        }
        Ok(item)})?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"day":day,"jobs":jobs,"samples":samples,"platforms":profiles(c)?}))
}

pub(crate) fn profiles(c: &Connection) -> Result<Vec<Value>> {
    let mut profiles = Vec::new();
    for (platform, lane) in PLATFORMS {
        let configured: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM firefox_profiles WHERE lane=?1)",
            [lane],
            |r| r.get(0),
        )?;
        let live_verified:bool=c.query_row("SELECT EXISTS(
            SELECT 1 FROM firefox_profiles f WHERE f.lane=?1
            AND NOT EXISTS(SELECT 1 FROM firefox_effective_stops WHERE account=f.account AND cleared_at IS NULL
                AND scope IN ('account',f.lane))
            AND (EXISTS(SELECT 1 FROM video_samples s JOIN video_works w USING(platform,work_id)
                WHERE s.platform=?2 AND s.precision='creator_exact' AND f.account=w.account)
              OR (?2='bilibili' AND EXISTS(
                SELECT 1 FROM video_collection_jobs j JOIN video_works w
                ON w.platform=?2 AND w.work_id=json_extract(j.detail,'$.platforms[0].work_id')
                WHERE j.site='bilibili-creator' AND j.state='creator_observed' AND f.account=w.account
                AND json_extract(j.detail,'$.scope')='bilibili_creator_capture'
                AND json_array_length(j.detail,'$.platforms[0].samples')>0))))",
           params![lane,platform],|r|r.get(0))?;
        let shared:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM browser_route_policy r JOIN firefox_profiles f ON f.lane=r.profile_lane WHERE r.lane=?1 AND r.strategy='shared')",[lane],|r|r.get(0))?;
        let mut verified=live_verified;
        let mut account_bound=configured;
        if !configured && shared && matches!(platform,"youtube"|"wechat") {
            let (count,acct):(usize,Option<String>)=c.query_row(
                "SELECT COUNT(DISTINCT account),MIN(account) FROM video_creator_targets WHERE platform=?1 AND fixture=0",
                [platform],|r|Ok((r.get(0)?,r.get(1)?)))?;
            if count==1 {
                account_bound=true;
                verified=c.query_row("SELECT EXISTS(SELECT 1 FROM video_samples s JOIN video_works w USING(platform,work_id)
                    WHERE s.platform=?1 AND s.precision='creator_exact' AND w.account=?2
                    AND NOT EXISTS(SELECT 1 FROM firefox_effective_stops WHERE account=?2 AND cleared_at IS NULL AND scope IN ('account',?3)))",
                    params![platform,acct,lane],|r|r.get(0))?;
            }
        }
        profiles.push(json!({"platform":platform,"lane":lane,"configured":account_bound,"shared_window_configured":shared,
            "live_verified":verified}));
    }
    Ok(profiles)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct BiliProbe {
    executable: String,
    origin: Option<String>,
    work_id: String,
    #[serde(default)]
    inspect_account: bool,
}

fn open_bili_probe(
    db: &Path,
    c: &Connection,
    probe: &BiliProbe,
    app: Option<&crate::App>,
    fresh: bool,
) -> Result<Value> {
    ensure!(
        probe.origin.is_none() || !crate::daily_database(db),
        "正式归集库不读取隔离样页"
    );
    let (profile, account): (String, String) = c
        .query_row(
            "SELECT profile,account FROM firefox_profiles WHERE lane='bilibili-metrics'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .context("B 站统计专窗未登记")?;
    ensure!(account == BILI_ACCOUNT, "统计专窗未登记当前作品账号");
    let busy: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM firefox_slots WHERE lane='bilibili-metrics'
        AND state IN ('reserved','attached','human','reconcile'))",
        [],
        |r| r.get(0),
    )?;
    if busy {
        return Ok(json!({"status":"profile_reserved"}));
    }
    let hold: Option<String> = c
        .query_row(
            "SELECT reason FROM firefox_effective_stops WHERE account=?1 AND cleared_at IS NULL
                AND scope IN ('account','bilibili-metrics')
        ORDER BY number DESC LIMIT 1",
            [&account],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(reason) = hold {
        return Ok(json!({"status":"account_stop","reason":reason}));
    }
    let shared = crate::browser_routing::shared_profile(c, "bilibili-metrics")?;
    if shared.is_some() && app.is_none() {
        anyhow::bail!("已配置共享统计窗口，须从同一工作台入口执行");
    }
    let profile = shared
        .as_ref()
        .map(|(_, path, _)| path.as_path())
        .unwrap_or_else(|| Path::new(&profile));
    let selected = if let Some((_, _, exe)) = &shared {
        Some(exe.clone())
    } else {
        crate::browser_routing::exclusive_executable(c, "bilibili-metrics")?
    };
    let config = crate::firefox_observer::Config::new(
        selected
            .as_deref()
            .and_then(Path::to_str)
            .unwrap_or(&probe.executable),
        probe.origin.as_deref(),
        crate::daily_database(db),
    )?;
    config.check_profile(profile, db)?;
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(profile.join("yangmao-bilibili-metrics.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(json!({"status":"profile_reserved"}));
    }
    let blocked: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM firefox_effective_stops
        WHERE account=?1 AND cleared_at IS NULL AND scope IN ('account','bilibili-metrics'))",
        [&account],
        |r| r.get(0),
    )?;
    if blocked {
        return Ok(json!({"status":"account_stop"}));
    }
    let work = (!probe.inspect_account).then_some(probe.work_id.as_str());
    let result = if let Some((group, _, _)) = &shared {
        let mut active = app
            .unwrap()
            .shared_metrics
            .try_lock()
            .map_err(|_| anyhow::anyhow!("统计窗口已有原任务执行"))?;
        if active
            .get(group)
            .map(|w| w.ended())
            .transpose()?
            .unwrap_or(false)
        {
            active.remove(group);
        }
        if !active.contains_key(group) {
            let observer = crate::firefox_observer::SharedMetricsObserver::start(
                config,
                profile.to_path_buf(),
            )?;
            active.insert(group.clone(), observer);
        }
        let observer = &active[group];
        ensure!(
            observer.profile == profile,
            "统计窗口配置已变更，未接管原窗口"
        );
        observer.bili(&account, work, probe.inspect_account, fresh)?
    } else {
        config.bili_creator_observation(profile, db, &account, work, probe.inspect_account)?
    };
    let stop = if matches!(
        result["analysis"]["status"].as_str(),
        Some("forbidden" | "rate_limit" | "verification_required" | "login" | "login_required")
    ) {
        &result["analysis"]
    } else {
        &result
    };
    if matches!(
        stop["status"].as_str(),
        Some("forbidden" | "rate_limit" | "verification_required" | "login" | "login_required")
    ) {
        c.execute("INSERT INTO firefox_account_stops(account,task,reason,evidence,at) VALUES(?1,0,?2,?3,?4)",
            params![account,stop["status"].as_str().unwrap(),
              format!("B 站创作中心停止：{}{}",stop["status"],stop["http_status"].as_u64().map(|n|format!("（HTTP {n}）")).unwrap_or_default()),
              Utc::now().to_rfc3339()])?;
    }
    Ok(result)
}

fn bili_probe_args(args: &[String], fixture: bool) -> Result<BiliProbe> {
    let url = crate::opt(args, "--url").context("需要指定可核的 B 站  BV 作品链接")?;
    let work_id = bid(url).context("作品链接须包含有效 BV 编号")?.to_owned();
    let origin = crate::opt(args, "--firefox-fixture-origin").map(str::to_owned);
    ensure!(
        origin.is_some() == fixture,
        "实际后台与本机样页须分别选择入口"
    );
    Ok(BiliProbe {
        executable: crate::opt(args, "--firefox-observer")
            .context("缺 Firefox 路径")?
            .into(),
        origin,
        work_id,
        inspect_account: args.iter().any(|a| a == "--inspect-account"),
    })
}

pub(crate) fn bili_probe(db: &Path, args: &[String]) -> Result<Value> {
    ensure!(
        !crate::daily_database(db),
        "B 站后台读取候选尚未接管正式归集"
    );
    let probe = bili_probe_args(args, true)?;
    let c = crate::connection(db)?;
    let result = open_bili_probe(db, &c, &probe, None, false)?;
    Ok(json!({"scope":"isolated_bilibili_creator_candidate","result":result}))
}

fn read_delivery(root: &Path, file: &Path) -> Result<Vec<u8>> {
    ensure!(
        file.strip_prefix(root)?.components().count() == 2
            && file
                .file_name()
                .is_some_and(|name| name == DELIVERY_RECEIPT)
            && file.is_file()
            && file.metadata()?.len() <= 128 * 1024,
        "请指定该期发布助手真实发布记录"
    );
    Ok(fs::read(file)?)
}

fn bili_publication(bytes: &[u8]) -> Result<Option<(String, DateTime<Utc>)>> {
    let receipt = decode(bytes)?;
    ensure!(receipt["platforms"].is_object(), "发布回执缺平台清单");
    let record = &receipt["platforms"]["bilibili"];
    if record["status"] != "已发布" {
        return Ok(None);
    }
    let url = record["url"]
        .as_str()
        .filter(|u| bid(u).is_some())
        .context("交付原件缺有效 BV 链接")?;
    let published = record["time"]
        .as_i64()
        .and_then(DateTime::from_timestamp_millis)
        .context("交付原件没有实发时间")?;
    Ok(Some((url.to_owned(), published)))
}

fn published_bili_receipt(episode: &str, path: &Path, work_id: &str) -> Result<Value> {
    NaiveDate::parse_from_str(episode, "%Y-%m-%d")?;
    let root = Path::new(DELIVERY_ROOT)
        .join(format!("{episode}-daily/delivery"))
        .canonicalize()?;
    let file = path.canonicalize()?;
    let bytes = read_delivery(&root, &file)?;
    let (url, published) = bili_publication(&bytes)?.context("交付原件未确认发布")?;
    ensure!(bid(&url) == Some(work_id), "交付原件没有匹配的 BV 链接");
    ensure!(published <= Utc::now(), "交付原件的实发时间不能在将来");
    Ok(
        json!({"episode":episode,"url":url,"published_at":published.to_rfc3339(),
        "source":"publisher_delivery_receipt","receipt_sha256":format!("{:x}",Sha256::digest(&bytes))}),
    )
}

fn finish_bili_capture(
    c: &mut Connection,
    probe: &BiliProbe,
    day: &str,
    slot: &str,
    delivery: &Value,
    result: Value,
) -> Result<Value> {
    let mut tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let receipt = write_bili_capture(&mut tx, probe, day, slot, delivery, result)?;
    tx.commit()?;
    Ok(receipt)
}

fn write_bili_capture(
    tx: &mut rusqlite::Transaction<'_>,
    probe: &BiliProbe,
    day: &str,
    slot: &str,
    delivery: &Value,
    mut result: Value,
) -> Result<Value> {
    let running: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM video_collection_jobs
        WHERE day=?1 AND slot=?2 AND state='running')",params![day,slot],|r|r.get(0))?;
    ensure!(running,"统计子单已结束，不能再写样本");
    let episode = delivery["episode"].as_str().context("样本无交付期次")?;
    let mut samples = vec![];
    let precision = if probe.origin.is_none() {
        "creator_exact"
    } else {
        "creator_fixture_exact"
    };
    let mut surfaces = vec![];
    for (surface, observation) in [("work_list", &result), ("analysis", &result["analysis"])] {
        if observation.is_null() {
            continue;
        }
        let mut disposition = json!({"surface":surface,"status":observation["status"],
            "ambiguous_labels":observation["ambiguous_labels"],"unconfirmed_labels":observation["unconfirmed_labels"],
            "http_status":observation["http_status"]});
        if observation["status"] != "observed" {
            surfaces.push(disposition);
            continue;
        }
        let savepoint = tx.savepoint()?;
        let capture = (|| -> Result<(Value, Vec<Value>)> {
            ensure!(
                observation["uid"] == BILI_ACCOUNT && observation["bvid"] == probe.work_id,
                "后台作品或账号不匹配"
            );
            let when = observation["observed_at"]
                .as_str()
                .context("后台缺观察时间")?;
            let published = delivery["published_at"]
                .as_str()
                .context("缺交付实发时间")?;
            let age = stamp(when)
                .zip(stamp(published))
                .map(|(end, start)| (end - start).num_minutes())
                .filter(|age| *age >= 0);
            ensure!(age.is_some(), "实发早于或等于实际观察时间才能登记片龄");
            let url = delivery["url"].as_str().context("缺交付链接")?;
            let title = result["title"]
                .as_str()
                .filter(|t| !t.is_empty())
                .unwrap_or(&probe.work_id);
            work(
                &savepoint,
                "bilibili",
                &probe.work_id,
                episode,
                BILI_ACCOUNT,
                url,
                title,
                Some(published),
            )?;
            let mut document_observation = observation.clone();
            document_observation
                .as_object_mut()
                .context("后台记录格式错误")?
                .remove("analysis");
            let document = json!({"business_day":day,"slot":slot,"delivery":delivery,
                "observation":document_observation,"scope":precision,"surface":surface});
            let bytes = serde_json::to_vec(&document)?;
            let id = format!("{:x}", Sha256::digest(&bytes));
            let original_url = format!("/api/video-originals/{id}");
            let fields = observation["metrics"]
                .as_array()
                .context("后台没有可核实的指标")?;
            ensure!(!fields.is_empty(), "后台没有可核实的指标");
            savepoint.execute(
                "INSERT OR IGNORE INTO video_originals VALUES(?1,?2,?3,?4)",
                params![id, day, format!("bilibili-creator-{surface}.json"), bytes],
            )?;
            let mut saved = Vec::new();
            for field in fields {
                let mut record = json!({"surface":surface,"source":observation["source"],
                    "metric":"bilibili_creator_visible_metric","label":field["label"],
                    "value":field["value"],"unit":field["unit"],"raw":field["raw"],
                    "work_id":probe.work_id,"episode":episode,"observed_at":when,"original":id,
                    "original_url":original_url,"precision":precision});
                if surface == "work_list"
                    && field["label"] == "播放量"
                    && observation["label"] == "播放量"
                {
                    let count = numeric(&observation["value"]).context("后台播放量不是确数")?;
                    if count <= i64::MAX as u64 {
                        sample(
                            &savepoint,
                            "bilibili",
                            &probe.work_id,
                            "bilibili_creator_plays",
                            when,
                            Some(when),
                            age,
                            precision,
                            count,
                            &id,
                        )?;
                        record["metric"] = "bilibili_creator_plays".into();
                        record["value"] = count.into();
                    }
                }
                saved.push(record);
            }
            Ok((
                json!({"surface":surface,"status":"observed","work_id":probe.work_id,
                "source":observation["source"],"observed_at":when,"original_url":original_url,
                "ambiguous_labels":observation["ambiguous_labels"],
                "unconfirmed_labels":observation["unconfirmed_labels"]}),
                saved,
            ))
        })();
        match capture {
            Ok((entry, saved)) => {
                savepoint.commit()?;
                disposition = entry;
                samples.extend(saved);
            }
            Err(error) => {
                savepoint.finish()?;
                disposition["status"] = "sample_conflict".into();
                disposition["reason"] = error.to_string().into();
            }
        }
        surfaces.push(disposition);
    }
    let observed_artifact = !samples.is_empty();
    let state = if probe.inspect_account && result["status"] == "identity_verified" {
        "identity_verified"
    } else if observed_artifact {
        if probe.origin.is_none() {
            "creator_observed"
        } else {
            "creator_fixture_observed"
        }
    } else {
        "partial"
    };
    let chrome=result["engine"]=="chrome";
    let mut receipt = json!({"scope":if probe.origin.is_none(){"bilibili_creator_capture"}else{"bilibili_creator_fixture_storage"},
        "business_day":day,"slot":slot,"source_day":episode,"result":std::mem::take(&mut result),
        "target":{"episode":episode,"account":BILI_ACCOUNT,"work_id":probe.work_id,"url":delivery["url"],
            "receipt_sha256":delivery["receipt_sha256"],"selection":delivery["target_selection"]},
        "platforms":[{"platform":"bilibili","work_id":probe.work_id,"status":state,"samples":samples,
            "surfaces":surfaces}]});
    if chrome { receipt["platforms"][0]["engine"]="chrome".into(); }
    tx.execute("UPDATE video_collection_jobs SET state=?3,finished_at=?4,detail=?5 WHERE day=?1 AND slot=?2 AND state='running'",
        params![day,slot,state,Utc::now().with_timezone(&local()).to_rfc3339(),receipt.to_string()])?;
    Ok(receipt)
}

pub(crate) fn capture_bili(db: &Path, args: &[String], day: &str) -> Result<Value> {
    capture_bili_inner(db, args, day, None, None)
}

struct ScheduledCapture<'a> {
    slot: &'a str,
    planned_at: &'a str,
    receipt_sha256: &'a str,
    target_selection: &'a str,
}

fn scheduled_slot(slot: &str) -> Option<&'static str> {
    match slot {
        "evening" => Some("scheduled-bili-evening"),
        "late" => Some("scheduled-bili-late"),
        _ => None,
    }
}

fn capture_bili_inner(
    db: &Path,
    args: &[String],
    day: &str,
    app: Option<&crate::App>,
    scheduled: Option<ScheduledCapture<'_>>,
) -> Result<Value> {
    let day_parsed = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
    let fixture = crate::opt(args, "--firefox-fixture-origin").is_some();
    ensure!(!fixture || !crate::daily_database(db), "正式库拒绝样页采样");
    ensure!(
        fixture && scheduled.is_none()
            || day_parsed == Utc::now().with_timezone(&local()).date_naive(),
        "采样必须归实际北京时间业务日"
    );
    let probe = bili_probe_args(args, fixture)?;
    let episode = crate::opt(args, "--episode").context("缺发布助手的交付期次")?;
    let file = Path::new(crate::opt(args, "--delivery-receipt").context("缺发布助手的发布记录")?);
    let mut delivery = published_bili_receipt(episode, file, &probe.work_id)?;
    let slot = if let Some(s) = &scheduled {
        ensure!(
            delivery["receipt_sha256"] == s.receipt_sha256,
            "发布回执已变更，未采样；请核对原班作品绑定"
        );
        delivery["target_selection"] = s.target_selection.into();
        scheduled_slot(s.slot).context("未知归集班次")?.to_owned()
    } else {
        let key = crate::opt(args, "--run-key").context("缺已交接班次的唯一键")?;
        ensure!(
            (1..=48).contains(&key.len())
                && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "手动班次仅接受英数及短横线"
        );
        format!("manual-bili-{key}")
    };
    let mut c = crate::connection(db)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut frozen = json!({"work_id":probe.work_id,"episode":episode,"delivery_sha":delivery["receipt_sha256"]});
    if probe.inspect_account {
        frozen["inspect_account"] = true.into();
    }
    let frozen = frozen.to_string();
    if let Some((stored,status,detail))=tx.query_row(
        "SELECT p.request,j.state,j.detail FROM video_collection_jobs j JOIN video_bili_probes p USING(day,slot)
        WHERE j.day=?1 AND j.slot=?2",params![day,slot],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).optional()? {
        ensure!(stored==frozen,"同一手动班次已绑定另一份交付，请保留原回执");
        return Ok(json!({"state":status,"deduplicated":true,
            "receipt":detail.as_deref().map(serde_json::from_str::<Value>).transpose()?}));
    }
    let now = Utc::now().with_timezone(&local()).to_rfc3339();
    let planned = scheduled.as_ref().map_or(now.as_str(), |s| s.planned_at);
    tx.execute("INSERT INTO video_collection_jobs(day,slot,due,scheduled_for,source_day,site,state,started_at)
        VALUES(?1,?2,?3,?3,?4,'bilibili-creator','running',?5)",params![day,slot,planned,episode,now])?;
    tx.execute(
        "INSERT INTO video_bili_probes VALUES(?1,?2,?3)",
        params![day, slot, frozen],
    )?;
    tx.commit()?;
    let result = open_bili_probe(db, &c, &probe, app, scheduled.is_some())
        .unwrap_or_else(|err| json!({"status":"observer_error","reason":err.to_string()}));
    let receipt = match finish_bili_capture(&mut c, &probe, day, &slot, &delivery, result) {
        Ok(receipt) => receipt,
        Err(error) => finish_bili_capture(
            &mut c,
            &probe,
            day,
            &slot,
            &delivery,
            json!({"status":"sample_conflict","reason":error.to_string()}),
        )?,
    };
    Ok(json!({"deduplicated":false,"receipt":receipt}))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BiliCaptureRequest {
    episode: String,
    url: String,
    run_key: String,
    delivery_receipt: String,
    #[serde(default)]
    inspect_account: bool,
}

pub(crate) async fn capture_bili_api(
    State(app): State<Arc<crate::App>>,
    Route(day): Route<String>,
    headers: HeaderMap,
    Json(request): Json<BiliCaptureRequest>,
) -> crate::ApiResult<Json<Value>> {
    crate::same_host(&app, &headers)?;
    crate::valid_day(&day)?;
    let config = app
        .firefox_observer
        .as_ref()
        .ok_or_else(|| crate::invalid(StatusCode::CONFLICT, "工作台尚未启用受管 Firefox"))?;
    let mut flags = vec![
        "--episode".into(),
        request.episode,
        "--url".into(),
        request.url,
        "--run-key".into(),
        request.run_key,
        "--delivery-receipt".into(),
        request.delivery_receipt,
        "--firefox-observer".into(),
        config.executable().to_string_lossy().into_owned(),
    ];
    if let Some(origin) = config.fixture_origin() {
        flags.extend(["--firefox-fixture-origin".into(), origin.into()]);
    }
    if request.inspect_account {
        flags.push("--inspect-account".into());
    }
    let result = tokio::task::spawn_blocking(move || {
        capture_bili_inner(&app.db, &flags, &day, Some(&app), None)
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(result))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BiliTargetRequest {
    episode: String,
    url: String,
    delivery_receipt: String,
}

#[derive(PartialEq)]
struct BiliTarget {
    episode: String,
    account: String,
    work_id: String,
    url: String,
    file: String,
    sha256: String,
    selection: String,
}

fn bili_target(c: &Connection, day: &str, slot: &str) -> Result<Option<BiliTarget>> {
    Ok(c.query_row(
        "SELECT episode,account,work_id,url,delivery_receipt,receipt_sha256,selection FROM video_bili_targets
      WHERE day=?1 AND slot=?2",
        params![day, slot],
        |r| {
            Ok(BiliTarget {
                episode: r.get(0)?,
                account: r.get(1)?,
                work_id: r.get(2)?,
                url: r.get(3)?,
                file: r.get(4)?,
                sha256: r.get(5)?,
                selection: r.get(6)?,
            })
        },
    )
    .optional()?)
}

fn target_view(day: &str, slot: &str, target: Option<&BiliTarget>) -> Value {
    json!({"business_day":day,"slot":slot,"target":target.map(|t|json!({"episode":t.episode,
        "account":t.account,"work_id":t.work_id,"url":t.url,"receipt_sha256":t.sha256,"selection":t.selection}))})
}

enum AutoTarget {
    Found(BiliTarget),
    Missing,
    Unconfirmed {
        episode: String,
        reason: &'static str,
    },
}

fn auto_bili_target(root: &Path, planned: DateTime<FixedOffset>) -> Result<AutoTarget> {
    let root = root.canonicalize().context("发布助手交付库不可读")?;
    let mut episodes = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(episode) = name.to_str().and_then(|name| name.strip_suffix("-daily")) else {
            continue;
        };
        let Ok(day) = NaiveDate::parse_from_str(episode, "%Y-%m-%d") else {
            continue;
        };
        if day <= planned.with_timezone(&local()).date_naive()
            && day.to_string() == episode
            && entry.file_type()?.is_dir()
        {
            episodes.push((day, entry.path()));
        }
    }
    episodes.sort_unstable_by_key(|(day, _)| std::cmp::Reverse(*day));
    for (day, base) in episodes {
        let episode = day.to_string();
        let folder = base.join("delivery");
        let delivery = match folder.canonicalize() {
            Ok(path) if path == folder => path,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            _ => {
                return Ok(AutoTarget::Unconfirmed {
                    episode,
                    reason: "delivery_path_unconfirmed",
                })
            }
        };
        let mut versions = fs::read_dir(&delivery)?.collect::<std::io::Result<Vec<_>>>()?;
        versions.sort_unstable_by_key(|e| e.file_name());
        let mut chosen: Option<(DateTime<Utc>, BiliTarget)> = None;
        for version in versions {
            if !version.file_type()?.is_dir() {
                continue;
            }
            let expected = version.path().join(DELIVERY_RECEIPT);
            let file = match expected.canonicalize() {
                Ok(path) if path == expected => path,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                _ => {
                    return Ok(AutoTarget::Unconfirmed {
                        episode,
                        reason: "receipt_path_unconfirmed",
                    })
                }
            };
            let Ok(bytes) = read_delivery(&delivery, &file) else {
                return Ok(AutoTarget::Unconfirmed {
                    episode,
                    reason: "receipt_unreadable",
                });
            };
            let publication = match bili_publication(&bytes) {
                Ok(v) => v,
                Err(_) => {
                    return Ok(AutoTarget::Unconfirmed {
                        episode,
                        reason: "receipt_invalid",
                    })
                }
            };
            let Some((url, published)) = publication else {
                continue;
            };
            if published > planned {
                continue;
            }
            let work_id = bid(&url).context("已核链接没有 BV 编号")?;
            if let Some((prior_time, prior)) = &chosen {
                if prior.work_id != work_id || *prior_time != published {
                    return Ok(AutoTarget::Unconfirmed {
                        episode,
                        reason: "conflicting_published_versions",
                    });
                }
                continue;
            }
            chosen = Some((
                published,
                BiliTarget {
                    episode: episode.clone(),
                    account: BILI_ACCOUNT.into(),
                    work_id: work_id.into(),
                    url,
                    file: file.to_str().context("发布回执路径不可读")?.into(),
                    sha256: format!("{:x}", Sha256::digest(&bytes)),
                    selection: "publisher_auto".into(),
                },
            ));
        }
        if let Some((_, target)) = chosen {
            return Ok(AutoTarget::Found(target));
        }
    }
    Ok(AutoTarget::Missing)
}

pub(crate) async fn read_bili_target(
    State(app): State<Arc<crate::App>>,
    Route((day, slot)): Route<(String, String)>,
    headers: HeaderMap,
) -> crate::ApiResult<Json<Value>> {
    crate::same_host(&app, &headers)?;
    crate::valid_day(&day)?;
    if scheduled_slot(&slot).is_none() {
        return Err(crate::invalid(StatusCode::NOT_FOUND, "没有该采样班次"));
    }
    let c = crate::connection(&app.db)?;
    Ok(Json(target_view(
        &day,
        &slot,
        bili_target(&c, &day, &slot)?.as_ref(),
    )))
}

pub(crate) async fn bind_bili_target(
    State(app): State<Arc<crate::App>>,
    Route((day, slot)): Route<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<BiliTargetRequest>,
) -> crate::ApiResult<Json<Value>> {
    crate::same_host(&app, &headers)?;
    crate::valid_day(&day)?;
    let task = match slot.as_str() {
        "evening" => "video_evening",
        "late" => "video_late",
        _ => return Err(crate::invalid(StatusCode::NOT_FOUND, "没有该采样班次")),
    };
    if !app.video_clock {
        return Err(crate::invalid(
            StatusCode::CONFLICT,
            "此实例没有接管后台采样时钟",
        ));
    }
    let conflict = |e: &str| crate::invalid(StatusCode::CONFLICT, e);
    let work_id = bid(&request.url)
        .ok_or_else(|| conflict("缺有效 BV 编号"))?
        .to_owned();
    let file = Path::new(&request.delivery_receipt)
        .canonicalize()
        .map_err(|_| conflict("发布助手原件不可读"))?;
    let evidence = published_bili_receipt(&request.episode, &file, &work_id)
        .map_err(|_| conflict("原件未证该期、该 BV 及已发布时间"))?;
    let target = BiliTarget {
        episode: request.episode,
        account: BILI_ACCOUNT.into(),
        work_id,
        url: evidence["url"].as_str().context("缺已核作品链接")?.into(),
        file: file.to_str().context("发布回执路径不可读")?.into(),
        sha256: evidence["receipt_sha256"]
            .as_str()
            .context("缺回执指纹")?
            .into(),
        selection: "manual".into(),
    };
    let mut c = crate::connection(&app.db)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(anyhow::Error::from)?;
    if bili_target(&tx, &day, &slot)?.as_ref() != Some(&target) {
        let claimed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM task_runs WHERE task=?1 AND slot_day=?2 AND started IS NOT NULL)",
            params![task,day],|r|r.get(0)).map_err(anyhow::Error::from)?;
        if claimed
            || day.as_str()
                < Utc::now()
                    .with_timezone(&local())
                    .date_naive()
                    .to_string()
                    .as_str()
        {
            return Err(conflict("原班已领取或已过期，请保留原作品绑定"));
        }
        tx.execute("INSERT INTO video_bili_targets VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'manual')
            ON CONFLICT(day,slot) DO UPDATE SET episode=excluded.episode,account=excluded.account,
            work_id=excluded.work_id,url=excluded.url,delivery_receipt=excluded.delivery_receipt,receipt_sha256=excluded.receipt_sha256,
            selection=excluded.selection",
            params![day,slot,target.episode,target.account,target.work_id,target.url,target.file,target.sha256])
            .map_err(anyhow::Error::from)?;
    }
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(Json(target_view(&day, &slot, Some(&target))))
}

fn resolve_bili_target(
    c: &Connection,
    day: &str,
    slot: &str,
    planned_at: &str,
) -> Result<AutoTarget> {
    let target = if let Some(target) = bili_target(c, day, slot)? {
        target
    } else {
        let planned = stamp(planned_at).context("缺已核对的采样计划时间")?;
        ensure!(
            planned.with_timezone(&local()).date_naive().to_string() == day,
            "采样班与计划日期不符"
        );
        let target = match auto_bili_target(Path::new(DELIVERY_ROOT), planned) {
            Ok(AutoTarget::Found(target)) => target,
            Ok(result) => return Ok(result),
            Err(_) => return Ok(AutoTarget::Unconfirmed { episode:String::new(), reason:"delivery_catalogue_unreadable" }),
        };
        c.execute(
            "INSERT INTO video_bili_targets VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                day,
                slot,
                target.episode,
                target.account,
                target.work_id,
                target.url,
                target.file,
                target.sha256,
                target.selection
            ],
        )?;
        target
    };
    ensure!(
        target.account == BILI_ACCOUNT && bid(&target.url) == Some(&target.work_id),
        "原班账号或作品绑定失效"
    );
    Ok(AutoTarget::Found(target))
}

pub(crate) fn scheduled_capture(
    app: &crate::App,
    day: &str,
    slot: &str,
    planned_at: &str,
) -> Result<Option<Value>> {
    ensure!(app.video_clock, "此工作台未启后台归集时钟");
    let c = crate::connection(&app.db)?;
    let target=match resolve_bili_target(&c,day,slot,planned_at)? {
        AutoTarget::Found(target)=>target,
        AutoTarget::Missing=>return Ok(None),
        AutoTarget::Unconfirmed{episode,reason}=>return Ok(Some(json!({"target_resolution":{
            "status":"target_unconfirmed","episode":(!episode.is_empty()).then_some(episode),"reason":reason}}))),
    };
    let config = app
        .firefox_observer
        .as_ref()
        .context("采样没有受管 Firefox")?;
    let mut flags = vec![
        "--episode".into(),
        target.episode,
        "--url".into(),
        target.url,
        "--delivery-receipt".into(),
        target.file,
        "--firefox-observer".into(),
        config.executable().to_string_lossy().into_owned(),
    ];
    if let Some(origin) = config.fixture_origin() {
        flags.extend(["--firefox-fixture-origin".into(), origin.into()]);
    }
    Ok(Some(capture_bili_inner(
        &app.db,
        &flags,
        day,
        Some(app),
        Some(ScheduledCapture {
            slot,
            planned_at,
            receipt_sha256: &target.sha256,
            target_selection: &target.selection,
        }),
    )?))
}

pub(crate) fn reconcile_scheduled(
    c: &Connection,
    day: &str,
    slot: &str,
    finished: &str,
) -> Result<Option<Value>> {
    let slot = scheduled_slot(slot).context("未知归集班次")?;
    let job = c
        .query_row(
            "SELECT state,detail FROM video_collection_jobs WHERE day=?1 AND slot=?2",
            params![day, slot],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    let Some((state, detail)) = job else {
        return Ok(None);
    };
    if state == "running" {
        let receipt = json!({"scope":"reconciliation_only","business_day":day,"slot":slot,
            "result":{"status":"interrupted","reason":"上次后台采样结果未确认；同班不重发请求"}});
        c.execute(
            "UPDATE video_collection_jobs SET state='interrupted',finished_at=?3,detail=?4
            WHERE day=?1 AND slot=?2 AND state='running'",
            params![day, slot, finished, receipt.to_string()],
        )?;
        return Ok(Some(json!({"state":"interrupted","receipt":receipt})));
    }
    Ok(Some(json!({"state":state,"deduplicated":true,"receipt":
        detail.as_deref().map(serde_json::from_str::<Value>).transpose()?})))
}

#[cfg(test)]
mod automatic_bili_target {
    use super::*;

    #[test]
    fn original_receipt_serves_late_and_following_day() -> Result<()> {
        let folder = PathBuf::from(".")
            .join("state")
            .join(format!(
                "automatic-bili-target-{}-{}",
                std::process::id(),
                Utc::now().timestamp_nanos_opt().unwrap()
            ));
        let receipt = Path::new(DELIVERY_ROOT)
            .join("2026-11-27-daily/delivery/daily-r2")
            .join(DELIVERY_RECEIPT);
        let original = fs::read(receipt)?;
        let target_path = folder
            .join("2026-11-27-daily/delivery/daily-r2")
            .join(DELIVERY_RECEIPT);
        fs::create_dir_all(target_path.parent().unwrap())?;
        fs::write(&target_path, &original)?;
        let next = folder
            .join("2026-11-28-daily/delivery/not-published")
            .join(DELIVERY_RECEIPT);
        fs::create_dir_all(next.parent().unwrap())?;
        fs::write(&next, br#"{"platforms":{"bilibili":{"status":"pending"}}}"#)?;
        let select = |at: &str| auto_bili_target(&folder, stamp(at).unwrap());
        assert!(matches!(
            select("2026-11-27T19:00:00+08:00")?,
            AutoTarget::Missing
        ));
        let dates = [
            "2026-11-27T23:45:00+08:00",
            "2026-11-28T19:00:00+08:00",
            "2026-11-28T23:45:00+08:00",
        ];
        let expected_sha = format!("{:x}", Sha256::digest(&original));
        for at in dates {
            let AutoTarget::Found(target) = select(at)? else {
                anyhow::bail!("原期次未自动接续：{at}");
            };
            assert_eq!(
                (
                    target.episode.as_str(),
                    target.account.as_str(),
                    target.work_id.as_str(),
                    target.selection.as_str(),
                    target.sha256.as_str()
                ),
                (
                    "2026-11-27",
                    BILI_ACCOUNT,
                    "BV1841tztEE3",
                    "publisher_auto",
                    expected_sha.as_str()
                )
            );
        }
        fs::write(&next, b"not JSON")?;
        assert!(
            matches!(select(dates[1])?,AutoTarget::Unconfirmed{ref episode,reason:"receipt_invalid"} if episode=="2026-11-28")
        );
        let competing = folder
            .join("2026-11-27-daily/delivery/competing")
            .join(DELIVERY_RECEIPT);
        fs::create_dir_all(competing.parent().unwrap())?;
        fs::write(
            &competing,
            std::str::from_utf8(&original)?.replace("BV1841tztEE3", "BV1zzzzzzzzz"),
        )?;
        assert!(
            matches!(select(dates[0])?,AutoTarget::Unconfirmed{ref episode,reason:"conflicting_published_versions"} if episode=="2026-11-27")
        );
        assert_eq!(fs::read(&target_path)?, original);
        println!("原件 {expected_sha}：发布前不选，原夜班与次日两班一致，坏回执和冲突版本均停");
        Ok(())
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BiliReleaseRequest {
    window: String,
    context: String,
}

pub(crate) async fn release_bili_api(
    State(app): State<Arc<crate::App>>,
    headers: HeaderMap,
    Json(request): Json<BiliReleaseRequest>,
) -> crate::ApiResult<Json<Value>> {
    crate::same_host(&app, &headers)?;
    let result = tokio::task::spawn_blocking(move || {
        let c = crate::connection(&app.db)?;
        let (group, profile, _) = crate::browser_routing::shared_profile(&c, "bilibili-metrics")?
            .context("没有已登记的 B 站共享统计路由")?;
        let active = app
            .shared_metrics
            .try_lock()
            .map_err(|_| anyhow::anyhow!("原窗口还有业务在处理"))?;
        let observer = active.get(&group).context("本实例未持有原 B 站统计窗口")?;
        ensure!(observer.profile == profile, "原窗口与当前路由不符");
        observer.release_bili(request.window, request.context)
    })
    .await
    .map_err(anyhow::Error::from)?;
    result
        .map(Json)
        .map_err(|err| crate::invalid(StatusCode::CONFLICT, &err.to_string()))
}

pub(crate) fn register(db: &Path, site: &Path, args: &[String], day: &str) -> Result<Value> {
    ensure!(
        !crate::daily_database(db),
        "尚未切换正式归集；只能在隔离库登记试跑"
    );
    let day_parsed = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
    let source = crate::opt(args, "--archive-day").context("缺归集原件业务日")?;
    NaiveDate::parse_from_str(source, "%Y-%m-%d")?;
    let slot = crate::opt(args, "--slot").context("缺 19:00 或 23:45 班次")?;
    let window = match slot {
        "evening" => "19:00:00",
        "late" => "23:45:00",
        _ => anyhow::bail!("未知归集班次"),
    };
    let site = site.canonicalize()?;
    let mut c = crate::connection(db)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM video_collection_jobs WHERE day=?1 AND slot=?2)",
        params![day, slot],
        |r| r.get(0),
    )?;
    if exists {
        return view(&tx, day);
    }
    let due = crate::opt(args, "--at")
        .and_then(stamp)
        .context("缺北京时间试跑时刻")?;
    ensure!(
        due.offset() == &local()
            && due.date_naive() == day_parsed
            && due > Utc::now()
            && due.signed_duration_since(Utc::now()) <= Duration::hours(4),
        "归集试跑必须使用同日北京时间近时墙钟"
    );
    let intended = format!("{source}T{window}+08:00");
    let probe = if args.iter().any(|s| s == "--probe-bili") {
        Some(bili_probe_args(args, true)?)
    } else {
        None
    };
    tx.execute("INSERT INTO video_collection_jobs(day,slot,due,scheduled_for,source_day,site,state) VALUES(?1,?2,?3,?4,?5,?6,'queued')",
        params![day,slot,due.to_rfc3339(),intended,source,site.to_str()])?;
    if let Some(probe) = probe {
        tx.execute(
            "INSERT INTO video_bili_probes VALUES(?1,?2,?3)",
            params![day, slot, serde_json::to_string(&probe)?],
        )?;
    }
    tx.commit()?;
    view(&c, day)
}

pub(crate) fn tick(db: &Path) -> Result<()> {
    ensure!(!crate::daily_database(db), "归集影子试跑不得使用正式库");
    let mut c = crate::connection(db)?;
    let mut tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let item = tx
        .query_row(
            "SELECT day,slot,source_day,site,due FROM video_collection_jobs
        WHERE state='queued' AND julianday(due)<=julianday('now') ORDER BY due,slot LIMIT 1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((day, slot, source, site, due)) = item else {
        return Ok(());
    };
    let now = Utc::now().with_timezone(&local());
    let bili: Option<String> = tx
        .query_row(
            "SELECT request FROM video_bili_probes WHERE day=?1 AND slot=?2",
            params![day, slot],
            |row| row.get(0),
        )
        .optional()?;
    tx.execute(
        "UPDATE video_collection_jobs SET state='running',started_at=?3 WHERE day=?1 AND slot=?2",
        params![day, slot, now.to_rfc3339()],
    )?;
    if let Some(request) = bili {
        let probe: BiliProbe = serde_json::from_str(&request)?;
        tx.commit()?;
        let result = if stamp(&due).is_some_and(|due| now - due < Duration::minutes(10)) {
            match open_bili_probe(db, &c, &probe, None, false) {
                Ok(observation) => observation,
                Err(err) => json!({"status":"observer_error","reason":err.to_string()}),
            }
        } else {
            json!({"status":"missed_window"})
        };
        let state = if result["status"] == "observed" {
            "creator_fixture_observed"
        } else {
            "partial"
        };
        let receipt = json!({"scope":"isolated_bilibili_creator_candidate","source_day":source,
            "business_day":day,"slot":slot,"result":result,"platform_write_actions":0,"real_samples_inserted":0,
            "platforms":[{"platform":"bilibili","work_id":probe.work_id,"status":result["status"],
                "samples":[],"scope":"fixture_only"}]});
        c.execute(
            "UPDATE video_collection_jobs SET state=?3,finished_at=?4,detail=?5
            WHERE day=?1 AND slot=?2 AND state='running'",
            params![
                day,
                slot,
                state,
                Utc::now().with_timezone(&local()).to_rfc3339(),
                receipt.to_string()
            ],
        )?;
        return Ok(());
    }
    let savepoint = tx.savepoint_with_name("video_capture")?;
    let result = if stamp(&due).is_some_and(|due| now - due < Duration::minutes(10)) {
        replay(&savepoint, &PathBuf::from(site), &source, &slot)
    } else {
        Err(anyhow::anyhow!("错过隔离试跑时窗"))
    };
    let (state, receipt) = match result {
        Ok(v) => {
            savepoint.commit()?;
            ("archive_replayed", v)
        }
        Err(e) => {
            savepoint.finish()?;
            (
                "partial",
                json!({"scope":"archive_replay","gaps":[format!("{e:#}")]}),
            )
        }
    };
    tx.execute("UPDATE video_collection_jobs SET state=?3,finished_at=?4,detail=?5 WHERE day=?1 AND slot=?2",
        params![day,slot,state,Utc::now().with_timezone(&local()).to_rfc3339(),receipt.to_string()])?;
    tx.commit()?;
    Ok(())
}
