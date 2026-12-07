use crate::{import, same_host, ApiResult, App};
use axum::{extract::State, http::HeaderMap, Json};
use chrono::{DateTime, FixedOffset, NaiveDate, SecondsFormat};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path, sync::Arc};

fn stamp(text: &str) -> Option<(String, String)> {
    let time = DateTime::parse_from_rfc3339(text).ok()?;
    let day = time
        .with_timezone(&FixedOffset::east_opt(28_800)?)
        .date_naive();
    Some((
        day.to_string(),
        time.to_utc().to_rfc3339_opts(SecondsFormat::Secs, true),
    ))
}

pub(crate) fn archive(path: &Path) -> Option<Value> {
    let info = fs::symlink_metadata(path).ok()?;
    if !info.is_file()
        || info.len() > 2 * 1024 * 1024
        || path.canonicalize().ok()?.file_name() != path.file_name()
    {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()
}

fn x_url(url: &str) -> bool {
    url.strip_prefix("https://x.com/example_workbench_account/status/")
        .is_some_and(|id| (15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()))
}

fn bilibili_url(url: &str) -> bool {
    url.strip_prefix("https://www.bilibili.com/video/BV")
        .is_some_and(|id| {
            let id = id.trim_end_matches('/');
            id.len() == 10 && id.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

fn publication(platform: &str, kind: &str, title: &str, url: &str, ts: &str) -> Option<Value> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 350 {
        return None;
    }
    let (day, time) = stamp(ts)?;
    Some(
        json!({"platform":platform,"kind":kind,"title":title,"url":url,"published_at":time,
        "day":day,"date_only":false}),
    )
}

fn shippable(row: &Value) -> Option<&str> {
    let url = row["url"].as_str()?;
    (row["success"] == true && row["final_url"] == url).then_some(url)
}

fn bilibili(row: &Value) -> Option<Value> {
    let url = shippable(row)?;
    let html = row["html_preview"].as_str()?;
    if !bilibili_url(url) || row["status_code"] != 200 || !html.contains("0") {
        return None;
    }
    let title = row["title"]
        .as_str()?
        .trim_end_matches("_哔哩哔哩_bilibili");
    let tag = html.split('<').find(|s| {
        s.starts_with("meta ")
            && s.split('>')
                .next()
                .is_some_and(|s| s.contains("property=\"video:release_date\""))
    })?;
    let time = tag
        .split('>')
        .next()?
        .split_once("content=\"")?
        .1
        .split_once('"')?
        .0;
    publication("bilibili", "video", title, url, time)
}

fn article(row: &Value) -> Option<Value> {
    let url = shippable(row)?;
    if !x_url(url) || row["author"] != "@example_workbench_account" {
        return None;
    }
    publication(
        "x",
        "article",
        row["title"].as_str()?,
        url,
        row["published_at_utc"].as_str()?,
    )
}

fn video(row: &Value) -> Option<Value> {
    let url = row["url"].as_str()?;
    if !x_url(url) || row["platform"] != "X" {
        return None;
    }
    publication(
        "x",
        "video",
        row["post"].as_str()?,
        url,
        row["published"].as_str()?,
    )
}

pub async fn read(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let rows = crate::connection(&app.db)?;
    let mut days: BTreeMap<String, Value> = BTreeMap::new();
    let blank = |day: &str| json!({"date":day,"publications":[],"schedule":{"status":"missing","source":"旧 X 长文排期","items":[]}});
    let mut q = rows
        .prepare("SELECT day FROM snapshots")
        .map_err(anyhow::Error::from)?;
    for day in q
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(anyhow::Error::from)?
    {
        let day = day.map_err(anyhow::Error::from)?;
        days.insert(day.clone(), blank(&day));
    }
    if let Ok(ledger) = import::legacy_schedule(&app.reader) {
        for item in ledger["items"].as_array().into_iter().flatten() {
            let Some((day, _)) = item["at"].as_str().and_then(stamp) else {
                continue;
            };
            let entry = days.entry(day.clone()).or_insert_with(|| blank(&day));
            let mut item = item.clone();
            item.as_object_mut().unwrap().remove("receipt");
            item["archive_only"] = json!(true);
            if !item["url"].as_str().is_some_and(x_url) {
                item["url"] = Value::Null;
            }
            entry["schedule"]["status"] = json!("loaded");
            entry["schedule"]["items"]
                .as_array_mut()
                .unwrap()
                .push(item);
        }
    }

    for event in publications(&rows, &app.docs, None)? {
        let date = event["day"].as_str().unwrap().to_owned();
        days.entry(date.clone()).or_insert_with(|| blank(&date))["publications"]
            .as_array_mut()
            .unwrap()
            .push(event);
    }
    for day in days.values_mut() {
        day["publications"]
            .as_array_mut()
            .unwrap()
            .sort_by(|a, b| a["published_at"].as_str().cmp(&b["published_at"].as_str()));
    }
    Ok(Json(json!(days.into_values().collect::<Vec<_>>())))
}

pub(crate) fn publications(
    rows: &rusqlite::Connection,
    docs: &Path,
    range: Option<(&str, &str)>,
) -> anyhow::Result<Vec<Value>> {
    let mut events = BTreeMap::new();
    let known_day = |day: &str| range.is_none_or(|(start, end)| day >= start && day <= end);
    if let Ok(root) = docs.join("runs").canonicalize() {
        let mut dirs: Vec<_> = fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry.file_type().is_ok_and(|t| t.is_dir())
                    && entry.file_name().to_str().is_some_and(|day| {
                        day.len() == 10 && NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok()
                    })
            })
            .collect();
        dirs.sort_by_key(|e| e.file_name());
        for dir in dirs {
            let mut files: Vec<_> = fs::read_dir(dir.path())
                .into_iter()
                .flatten()
                .flatten()
                .collect();
            files.sort_by_key(|e| e.file_name());
            for file in files {
                let name = file.file_name();
                let Some(name) = name.to_str() else { continue };
                let is_bili = name.starts_with("bilibili-close-") && name.ends_with("-detail.json");
                let is_article = name
                    .strip_prefix("x-long-read-")
                    .and_then(|s| s.strip_suffix(".json"))
                    .is_some_and(|id| {
                        (15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
                    });
                if !is_bili && !is_article && name != "x-post-views.json" {
                    continue;
                }
                let Some(raw) = archive(&file.path()) else {
                    continue;
                };
                let found: Vec<_> = if is_bili {
                    bilibili(&raw).into_iter().collect()
                } else if is_article {
                    article(&raw).into_iter().collect()
                } else {
                    raw.as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(video)
                        .collect()
                };
                for event in found {
                    if event["day"].as_str().is_some_and(known_day) {
                        events.insert(event["url"].as_str().unwrap().to_owned(), event);
                    }
                }
            }
        }
    }
    for mut event in crate::manual_x::events(rows)? {
        let Some((day, when)) = event["published_at"].as_str().and_then(stamp) else {
            continue;
        };
        if !known_day(&day) {
            continue;
        }
        event["day"] = json!(day);
        event["published_at"] = json!(when);
        event["date_only"] = json!(false);
        if let Some(url) = event["url"].as_str().filter(|url| x_url(url)) {
            events
                .entry(url.to_owned())
                .and_modify(|existing| {
                    if event["media_check"] == "pending" {
                        existing["media_check"] = event["media_check"].clone();
                        existing["excerpt"] = event["excerpt"].clone();
                    }
                })
                .or_insert(event);
        }
    }
    Ok(events.into_values().collect())
}
