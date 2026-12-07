use crate::{invalid, same_host, timeline, valid_day, video_metrics, ApiResult, App};
use anyhow::Result;
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Days, FixedOffset, NaiveDate, Utc};
use rusqlite::{params, Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, sync::Arc};

const BILI_HOME: &str = "https://space.bilibili.com/0";
const BILI_PUBLIC_LIST: &str = "https://space.bilibili.com/0/upload/video";
const X_HOME: &str = "https://x.com/example_workbench_account";
const PLATFORMS: [(&str, &str, Option<&str>, Option<&str>, &str); 7] = [
    ("x", "X", Some("@example_workbench_account"), Some(X_HOME), "粉丝"),
    (
        "bilibili",
        "B站",
        Some(video_metrics::BILI_ACCOUNT),
        Some(BILI_HOME),
        "粉丝",
    ),
    ("youtube", "YouTube", None, None, "订阅"),
    ("wechat", "视频号", None, None, "粉丝"),
    ("douyin", "抖音", None, None, "粉丝"),
    ("xiaohongshu", "小红书", None, None, "粉丝"),
    ("wechat_official", "微信公众号", None, None, "关注"),
];

fn cn() -> FixedOffset {
    FixedOffset::east_opt(28800).unwrap()
}
fn time(s: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(s).ok()
}
fn date(day: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
}
fn counter(s: &str) -> Option<u64> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse().ok();
    }
    let mut groups = s.split(',');
    let first = groups.next()?;
    if !(1..=3).contains(&first.len())
        || !first.bytes().all(|b| b.is_ascii_digit())
        || !groups.all(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    s.replace(',', "").parse().ok()
}

fn public_followers(
    docs: &Path,
    from: NaiveDate,
    to: NaiveDate,
) -> BTreeMap<&'static str, Vec<Value>> {
    let mut grouped = BTreeMap::<_, Vec<_>>::new();
    let Ok(root) = docs.join("runs").canonicalize() else {
        return grouped;
    };
    for day in from.iter_days().take_while(|d| *d <= to) {
        let folder = root.join(day.to_string());
        if folder.canonicalize().ok().as_ref() != Some(&folder) {
            continue;
        }
        for slot in ["1900", "2345"] {
            for (platform, name) in [
                ("x", format!("x-close-{slot}-articles-visible.json")),
                (
                    "bilibili",
                    format!("bilibili-close-{slot}-submissions.json"),
                ),
            ] {
                let Some(raw) =
                    timeline::archive(&folder.join(&name)).filter(|r| r["success"] == true)
                else {
                    continue;
                };
                let (value, timestamp, url) = if platform == "bilibili" {
                    if raw["url"] != BILI_PUBLIC_LIST || raw["final_url"] != BILI_PUBLIC_LIST {
                        continue;
                    }
                    let lines: Vec<_> = raw["clean_text"]
                        .as_str()
                        .unwrap_or_default()
                        .lines()
                        .map(str::trim)
                        .collect();
                    let candidates: Vec<_> =
                        lines.windows(2).filter(|p| p[0] == "粉丝数").collect();
                    let value = match &candidates[..] {
                        [p] => counter(p[1]),
                        _ => None,
                    };
                    (value, raw["fetched_at"].as_str(), BILI_PUBLIC_LIST)
                } else {
                    if raw["url"] != "https://x.com/example_workbench_account/articles"
                        || raw["x_page_found"] != true
                    {
                        continue;
                    }
                    let public = raw["body_text_head"].as_str().unwrap_or_default();
                    let Some((profile, _)) = public.split_once(" 关注者 帖子 回复") else {
                        continue;
                    };
                    if !profile.contains(" @example_workbench_account ") || !profile.contains(" 编辑个人资料 ")
                    {
                        continue;
                    }
                    (
                        profile.split_whitespace().last().and_then(counter),
                        raw["observed_at"].as_str(),
                        "https://x.com/example_workbench_account/articles",
                    )
                };
                if let (Some(value), Some(at)) = (
                    value,
                    timestamp
                        .and_then(time)
                        .filter(|at| at.with_timezone(&cn()).date_naive() == day),
                ) {
                    grouped.entry(platform).or_default().push(json!({"day":day,"observed_at":at.to_rfc3339(),
                        "value":value,"source":"public_profile_archive","artifact":format!("{day}/{name}"),"url":url}));
                }
            }
        }
    }
    grouped
}

fn stored_samples(c: &Connection, from: &str, to: &str, replay: bool) -> Result<Vec<Value>> {
    let mut q=c.prepare("SELECT s.platform,s.work_id,s.metric,s.observed_at,s.age_minutes,s.precision,s.value,o.name,o.source_day,s.original,
        coalesce(xl.label,cl.label),coalesce(xl.unit,cl.unit),coalesce(xl.raw,cl.raw),cl.period
        FROM video_samples s JOIN video_originals o ON o.id=s.original JOIN video_works w USING(platform,work_id)
        LEFT JOIN video_x_sample_labels xl ON s.platform='x' AND xl.work_id=s.work_id AND xl.metric=s.metric AND xl.observed_key=s.observed_key
        LEFT JOIN video_creator_sample_labels cl ON cl.platform=s.platform AND cl.work_id=s.work_id AND cl.metric=s.metric AND cl.observed_key=s.observed_key
        WHERE o.source_day BETWEEN ?1 AND ?2 AND s.precision IN ('creator_exact','recorded','operator_approximate')
          AND ((w.platform='x' AND w.account='@example_workbench_account') OR (w.platform='bilibili' AND w.account=?3)
            OR (w.platform IN ('youtube','wechat') AND s.precision='creator_exact' AND cl.period='since_published'))
        ORDER BY o.source_day,s.observed_key,s.platform,s.work_id,s.metric")?;
    let rows = q.query_map(params![from, to, video_metrics::BILI_ACCOUNT], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<i64>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, String>(9)?,
            r.get::<_, Option<String>>(10)?,
            r.get::<_, Option<String>>(11)?,
            r.get::<_, Option<String>>(12)?,
            r.get::<_, Option<String>>(13)?,
        ))
    })?;
    let mut output = Vec::new();
    for row in rows {
        let (
            platform,
            id,
            metric,
            at,
            age,
            precision,
            value,
            file,
            archive_day,
            original,
            label,
            unit,
            raw,
            period,
        ) = row?;
        // The per-surface receipt below has the label and unit for new Bilibili samples.
        if precision == "creator_exact" && file == "bilibili-creator-work_list.json" {
            continue;
        }
        let (default_label, source) = match metric.as_str() {
            "x_impressions" => ("展示量", "archive_x_post_analytics"),
            "x_post_views" => ("帖子查看", "archive_x_post_views"),
            "x_video_views" => ("视频浏览量", "archive_x_post_analytics"),
            "x_unique_views" => ("独立浏览量", "archive_x_post_analytics"),
            "bilibili_public_plays" => ("公开播放", "archive_bilibili_public"),
            "bilibili_creator_plays" => ("播放量", "bilibili_creator_visible_work_row"),
            _ if matches!(platform.as_str(),"youtube"|"wechat") && period.is_some() =>
                (label.as_deref().unwrap_or("创作者后台指标"),"creator_visible_work"),
            _ => continue,
        };
        let day = at
            .as_deref()
            .and_then(time)
            .map(|t| t.with_timezone(&cn()).date_naive().to_string())
            .unwrap_or(archive_day.clone());
        if day.as_str() < from || day.as_str() > to {
            continue;
        }
        let source = if platform == "x" && precision == "creator_exact" {
            "x_post_analytics_capture"
        } else {
            source
        };
        output.push(json!({"platform":platform,"work_id":id,"metric":metric,"label":default_label,"value":value,
            "unit":unit,"raw_label":label,"raw":raw,"period":period,"observed_at":at,"day":day,"age_minutes":age,"source":source,"precision":precision,
            "artifact":if !replay && precision=="creator_exact" { Value::Null } else { json!(format!("{archive_day}/{file}")) },
            "original_url":(!replay).then(||format!("/api/video-originals/{original}"))}));
    }
    Ok(output)
}

fn bilibili_jobs(c: &Connection, from: &str, to: &str) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut q = c.prepare(
        "SELECT day,slot,state,started_at,finished_at,detail FROM video_collection_jobs
        WHERE day BETWEEN ?1 AND ?2 AND site='bilibili-creator' ORDER BY day,started_at,slot",
    )?;
    let rows = q.query_map([from, to], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut samples = vec![];
    let mut jobs = vec![];
    for row in rows {
        let (day, slot, state, start, end, body) = row?;
        let parsed = body
            .as_deref()
            .map(serde_json::from_str::<Value>)
            .transpose()?
            .unwrap_or(Value::Null);
        if parsed["scope"] == "bilibili_creator_fixture_storage" {
            continue;
        }
        let p = &parsed["platforms"][0];
        for source in p["samples"].as_array().into_iter().flatten() {
            if source["precision"] != "creator_exact"
                || source["work_id"] != p["work_id"]
                || !matches!(source["surface"].as_str(), Some("analysis" | "work_list"))
            {
                continue;
            }
            let mut sample = source.clone();
            sample["platform"] = "bilibili".into();
            sample["day"] = day.clone().into();
            if let Some(raw) = sample["value"].as_str() {
                if let Ok(value) = raw.parse::<f64>() {
                    if value.is_finite() && value <= 9_007_199_254_740_991.0 {
                        sample["value"] = json!(value);
                    }
                }
            }
            samples.push(sample);
        }
        jobs.push(
            json!({"day":day,"id":slot,"state":state,"started_at":start,"finished_at":end,
            "result":parsed["result"]["status"],"work_id":p["work_id"],"surfaces":p["surfaces"]}),
        );
    }
    Ok((samples, jobs))
}

fn sample_works(c: &Connection) -> Result<BTreeMap<(String, String), Value>> {
    let mut q = c.prepare(
        "SELECT platform,work_id,title,url,episode,published_at FROM video_works
        WHERE (platform='x' AND account='@example_workbench_account') OR (platform='bilibili' AND account=?1)
            OR (platform IN ('youtube','wechat') AND EXISTS(SELECT 1 FROM video_samples s
              WHERE s.platform=video_works.platform AND s.work_id=video_works.work_id AND s.precision='creator_exact'))",
    )?;
    let rows = q.query_map([video_metrics::BILI_ACCOUNT], |r| {
        let (platform, id) = (r.get::<_, String>(0)?, r.get::<_, String>(1)?);
        Ok((
            (platform, id.clone()),
            json!({"id":id,"title":r.get::<_,String>(2)?,
            "url":r.get::<_,String>(3)?,"episode":Some(r.get::<_,String>(4)?).filter(|s|!s.is_empty()),
            "published_at":r.get::<_,Option<String>>(5)?}),
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn assemble(
    c: &Connection,
    docs: &Path,
    from: NaiveDate,
    to: NaiveDate,
    days: u32,
) -> Result<Value> {
    let (first, last) = (from.to_string(), to.to_string());
    let (archive, absences) =
        video_metrics::overview_archived_samples(docs, from.iter_days().take(days as usize))?;
    let mut observations = stored_samples(&archive, &first, &last, true)?;
    observations.extend(stored_samples(c, &first, &last, false)?);
    let (creator, bili_runs) = bilibili_jobs(c, &first, &last)?;
    observations.extend(creator);
    let mut references = sample_works(&archive)?;
    references.extend(sample_works(c)?);
    // An archived source may already have been imported into the workbench. Prefer the stored receipt.
    let mut readings = BTreeMap::new();
    for v in observations {
        let key = [
            "platform",
            "work_id",
            "metric",
            "source",
            "day",
            "observed_at",
        ]
        .map(|k| v[k].as_str().unwrap_or_default().to_owned());
        if v["raw"].is_null()
            && readings
                .get(&key)
                .is_some_and(|old: &Value| !old["raw"].is_null())
        {
            continue;
        }
        readings.insert(key, v);
    }
    let publications = timeline::publications(c, docs, Some((&first, &last)))?;
    let mut followers = public_followers(docs, from, to);
    let profiles = video_metrics::profiles(c)?;
    let mut platforms = vec![];
    for (id, name, account, url, account_label) in PLATFORMS {
        let profile = profiles.iter().find(|v| v["platform"] == id);
        let new_creator = matches!(id, "youtube" | "wechat");
        let mut points = followers.remove(id).unwrap_or_default();
        points.sort_by_key(|v| v["observed_at"].as_str().and_then(time));
        let current = points.last().cloned();
        let change = if points.len() > 1 {
            points
                .last()
                .and_then(|p| p["value"].as_i64())
                .zip(points.first().and_then(|p| p["value"].as_i64()))
                .and_then(|(end, start)| end.checked_sub(start))
        } else {
            None
        };
        let mut works: Vec<_> = publications
            .iter()
            .filter(|v| v["platform"] == id)
            .map(|v| {
                let mut work = v.clone();
                work["id"] = json!(v["url"]
                    .as_str()
                    .and_then(|u| u.trim_end_matches('/').rsplit('/').next()));
                work
            })
            .collect();
        works.sort_by_key(|v| v["published_at"].as_str().and_then(time));
        let known_runs: Vec<_> = if id == "bilibili" {
            bili_runs.iter().collect()
        } else {
            vec![]
        };
        let mut work_samples: Vec<_> = readings.values().filter(|v| v["platform"] == id).collect();
        work_samples.sort_by_key(|v| {
            (
                v["day"].as_str(),
                v["observed_at"].as_str().and_then(time),
                v["work_id"].as_str(),
            )
        });
        let sample_ids: std::collections::BTreeSet<_> = work_samples
            .iter()
            .filter_map(|sample| sample["work_id"].as_str())
            .collect();
        let sampled_works: Vec<_> = sample_ids
            .into_iter()
            .filter_map(|work| {
                let mut record = references.get(&(id.to_owned(), work.to_owned()))?.clone();
                if let Some(published) = works.iter().find(|p| p["id"] == work) {
                    record["title"] = published["title"].clone();
                }
                Some(record)
            })
            .collect();
        let absent: Vec<_> = absences
            .iter()
            .filter(|a| {
                a["platforms"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|p| p == id))
            })
            .collect();
        let availability = if id == "bilibili" || new_creator {
            "creator_reader_available"
        } else if id == "x" {
            "archive_only"
        } else {
            "not_integrated"
        };
        let work_state = if !works.is_empty() {
            "observed"
        } else if !absent.is_empty() {
            "no_new_in_observed_scope"
        } else if id == "x" || id == "bilibili" || new_creator {
            "unknown"
        } else {
            "not_integrated"
        };
        let metric_state = if !work_samples.is_empty() {
            "observed"
        } else if id == "x" || id == "bilibili" || new_creator {
            "no_samples"
        } else {
            "not_integrated"
        };
        let account_state = if current.is_some() {
            "observed"
        } else if id == "x" || id == "bilibili" {
            "no_samples"
        } else {
            "not_integrated"
        };
        let creator_state = if work_samples
            .iter()
            .any(|s| s["precision"] == "creator_exact")
        {
            "observed"
        } else if id == "bilibili" || new_creator {
            "no_samples"
        } else {
            "not_integrated"
        };
        platforms.push(json!({"id":id,"name":name,"integration":availability,
            "account":account.map(|a|json!({"id":a,"url":url})),
            "profile_configured":profile.map(|p| &p["configured"]),
            "creator_verified":profile.map(|p| &p["live_verified"]),
            "account_metrics":[{"id":"followers","label":account_label,"state":account_state,
                "scope":"public_snapshot","latest":current,"points":points,"change_between_samples":change,
                "change_from":if change.is_some(){points.first()}else{None}}],
            "works":{"state":work_state,"scope":"known_publications_only","items":works,"no_new_evidence":absent},
            "work_metrics":{"state":metric_state,"creator_state":creator_state,
                "scope":"individual_work_snapshots","observations":work_samples,"works":sampled_works},
            "runs":known_runs}));
    }
    Ok(
        json!({"timezone":"Asia/Shanghai","range":{"from":first,"to":last,"days":days,"end_inclusive":true},
        "contract_version":1,"platforms":platforms,
        "available":{"timeline":"/api/timeline","task_admin":"/api/task-admin","days":"/api/days"}}),
    )
}

#[derive(Deserialize)]
pub(crate) struct Range {
    date: Option<String>,
    days: Option<u32>,
}

pub(crate) async fn read(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(range): Query<Range>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &headers)?;
    let days = range.days.unwrap_or(7);
    if !matches!(days, 7 | 30 | 90) {
        return Err(invalid(
            StatusCode::BAD_REQUEST,
            "日期范围只支持 7、30 或 90 天",
        ));
    }
    let to = match range.date.as_deref() {
        Some(day) => {
            valid_day(day)?;
            date(day).unwrap()
        }
        None => Utc::now().with_timezone(&cn()).date_naive(),
    };
    let from = to
        .checked_sub_days(Days::new(u64::from(days - 1)))
        .filter(|d| d.to_string().len() == 10)
        .ok_or_else(|| invalid(StatusCode::BAD_REQUEST, "日期范围无效"))?;
    let result = tokio::task::spawn_blocking(move || {
        let c = Connection::open_with_flags(&app.db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        let view = c.unchecked_transaction()?;
        assemble(&view, &app.docs, from, to, days)
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(result))
}
