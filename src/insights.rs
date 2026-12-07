use crate::import::{optional, Evidence};
use anyhow::Result;
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveTime, Utc};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

fn read(path: &Path) -> Result<Value> {
    Ok(optional(path)?
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or(Value::Null))
}

fn metric(text: &str, heading: &str) -> Option<u64> {
    let mut lines = text.lines();
    lines.find(|s| s.trim() == heading)?;
    lines
        .take(4)
        .map(str::trim)
        .find_map(|s| s.replace(',', "").parse().ok())
}

fn nights(path: &Path) -> Result<Value> {
    if !path.is_file() {
        return Ok(json!({"state":"missing","source":path,"outcomes":[],"recent":[]}));
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    let mut q=db.prepare("SELECT coalesce(outcome,'unknown'),count(*) FROM target GROUP BY coalesce(outcome,'unknown') ORDER BY 1")?;
    let outcomes = q
        .query_map([], |r| {
            Ok(json!({"status":r.get::<_,String>(0)?,"records":r.get::<_,u64>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut q = db.prepare(
        "SELECT t.id,t.handle,coalesce(t.outcome,'unknown'),r.business_date,
         EXISTS(SELECT 1 FROM review_submit s WHERE s.target_id=t.id AND s.confirmed_at IS NOT NULL)
       FROM target t LEFT JOIN review_day r ON r.run_id=t.run_id ORDER BY t.id DESC LIMIT 40",
    )?;
    let recent=q.query_map([],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"handle":r.get::<_,String>(1)?,
        "status":r.get::<_,String>(2)?,"date":r.get::<_,Option<String>>(3)?,"receipt_confirmed":r.get::<_,bool>(4)?})))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (receipts,confirmed):(u64,u64)=db.query_row("SELECT count(DISTINCT target_id),count(DISTINCT CASE WHEN confirmed_at IS NOT NULL THEN target_id END) FROM review_submit",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
    Ok(
        json!({"state":"observed","source":path,"outcomes":outcomes,"recent":recent,
        "unique_submissions":receipts,"confirmed_submissions":confirmed,"unknown_policy":"回关未知时保留待核；没有取关入口"}),
    )
}

fn x_sample(docs: &Path, day: &str, ev: &mut Evidence) -> Result<Value> {
    let date = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
    let candidates = [date, date.pred_opt().unwrap_or(date)];
    for date in candidates {
        let filename = docs
            .join("runs")
            .join(date.to_string())
            .join("x-video-analytics.json");
        let raw = read(&filename)?;
        if raw.is_null() {
            continue;
        }
        let mut count = 0;
        let samples:Vec<_>=raw["postAnalytics"].as_array().into_iter().flatten().map(|r|{
            let timestamp=|k:&str| DateTime::parse_from_rfc3339(r[k].as_str()?).ok();
            let age=timestamp("observed").zip(timestamp("published_at"))
                .map(|(observed,published)|(observed-published).num_minutes())
                .filter(|age|*age>=0);
            let comparable=age.is_some_and(|a|(1380..=1500).contains(&a));
            if comparable {count+=1;}
            json!({"title":r["post"],"url":r["url"],"observed_at":r["observed"],"published_at":r["published_at"],
                "age_minutes":age,"comparable_24h":comparable,"metrics":r["metrics"]})
        }).collect();
        return Ok(
            json!({"state":"observed","account":raw["account"],"observed_at":raw["observed"],"observed_day":date,
            "samples":samples,"n_24h":count,"comparison_ready":count>=2,"comparison_basis":"发布约 24 小时读数（±1 小时）",
            "evidence":ev.add(&filename,docs)}),
        );
    }
    Ok(json!({"state":"missing","samples":[],"n_24h":0,"comparison_ready":false}))
}

pub(crate) fn snapshot(docs: &Path, scratch: &Path, day: &str, ev: &mut Evidence) -> Result<Value> {
    let seo = docs.join("seo/gsc").join(day);
    let google_path = seo.join("gsc-date.json");
    let bing_path = seo.join("bing-performance.json");
    let g = read(&google_path)?;
    let b = read(&bing_path)?;
    let t = g["report"].as_str().unwrap_or("");
    let s = b["keywords"]["report"].as_str().unwrap_or("");
    let note = docs.join("runs").join(day).join("search.md");
    let google = json!({"engine":"GSC","impressions":metric(t,"总曝光次数"),"clicks":metric(t,"总点击次数"),"observed_at":g["time"],
        "scope":"Google Web · 原报表范围","evidence":ev.add(&google_path,docs)});
    let bing = json!({"engine":"Bing","impressions":metric(s,"Total Impressions"),"clicks":metric(s,"Total Clicks"),
        "observed_at":b["keywords"]["time"],"scope":b["surface"],"window":b["window"],"evidence":ev.add(&bing_path,docs)});
    let weekly = std::fs::read_dir(docs.join("seo/weekly"))
        .ok()
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|s| s == "md")
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok() && d <= day)
        })
        .max();
    let weekly = if let Some(path) = weekly {
        let text = optional(&path)?.unwrap_or_default();
        let summary = text
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#') && !l.starts_with('|'))
            .take(2)
            .collect::<Vec<_>>();
        let actions = text
            .lines()
            .filter(|l| l.starts_with("| ") && l.contains(" | ") && l.split(" | ").count() == 3)
            .filter(|l| !l.contains("负责人") && !l.starts_with("| ---"))
            .take(8)
            .collect::<Vec<_>>();
        json!({"date":path.file_stem().and_then(|x|x.to_str()),"summary":summary,"actions":actions,"evidence":ev.add(&path,docs)})
    } else {
        Value::Null
    };
    Ok(
        json!({"search":[google,bing],"search_review":ev.add(&note,docs),"weekly":weekly,
        "x":x_sample(docs,day,ev)?,"nightly":nights(&scratch.join("firefox_nightly_review.sqlite3"))?}),
    )
}

pub(crate) fn week(docs: &Path, db: &Connection, through: &str) -> Result<Value> {
    let zone = FixedOffset::east_opt(28_800).unwrap();
    let day = NaiveDate::parse_from_str(through, "%Y-%m-%d")?;
    let first = day - Duration::days(day.weekday().num_days_from_sunday().into());
    let last = first + Duration::days(6);
    let midnight = |d: NaiveDate| {
        d.and_hms_opt(0, 0, 0)
            .unwrap()
            .and_local_timezone(zone)
            .unwrap()
    };
    let start = midnight(first);
    let end = midnight(last + Duration::days(1));
    let as_of = midnight(day + Duration::days(1)).min(Utc::now().with_timezone(&zone));
    let stamp = |v: &Value| {
        v.as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    };
    let rows = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut post_views = Vec::new();
    let mut analytics = Vec::new();
    let mut published = BTreeMap::new();
    let url = |item: &Value| {
        item["url"]
            .as_str()
            .filter(|s| {
                s.strip_prefix("https://x.com/example_workbench_account/status/")
                    .is_some_and(|id| {
                        (15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
                    })
            })
            .map(str::to_owned)
    };
    for offset in 0..=7 {
        let date = first + Duration::days(offset);
        if date > day {
            break;
        }
        let run = docs.join("runs").join(date.to_string());
        for item in rows(&read(&run.join("x-post-views.json"))?) {
            if item["platform"] != "X" {
                continue;
            }
            let (Some(id), Some(time), Some(observed)) = (
                url(&item),
                stamp(&item["published"]),
                stamp(&item["observed"]),
            ) else {
                continue;
            };
            if time < start || time >= end || time > observed || observed > as_of {
                continue;
            }
            // Independent archives may round to seconds. Materially different
            // publication times for one URL are not usable for age matching.
            published
                .entry(id.clone())
                .and_modify(|prev: &mut Option<DateTime<FixedOffset>>| {
                    if prev.is_some_and(|p| (p - time).num_seconds().abs() > 1) {
                        *prev = None
                    }
                })
                .or_insert(Some(time));
            if let Some(n) = metric_number(&item["postViews"]) {
                post_views.push((
                    id,
                    item["post"].as_str().unwrap_or("X 帖子").to_owned(),
                    "帖子查看",
                    n,
                    observed,
                    date.to_string(),
                    "x-post-views.json",
                ));
            }
        }
        let source = read(&run.join("x-video-analytics.json"))?;
        if source["account"] != "@example_workbench_account" {
            continue;
        }
        for item in rows(&source["postAnalytics"]) {
            let (Some(id), Some(observed)) = (url(&item), stamp(&item["observed"])) else {
                continue;
            };
            if observed > as_of {
                continue;
            }
            if let Some(n) = metric_number(&item["metrics"]["展示量"]) {
                analytics.push((
                    id,
                    item["post"].as_str().unwrap_or("X 帖子").to_owned(),
                    "展示量",
                    n,
                    observed,
                    date.to_string(),
                    "x-video-analytics.json",
                ));
            }
        }
    }
    let mut samples = BTreeMap::new();
    let mut all: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for (url, title, key, value, seen, date, source) in post_views.into_iter().chain(analytics) {
        let Some(Some(origin)) = published.get(&url) else {
            continue;
        };
        let age = (seen - *origin).num_minutes();
        if age < 0 {
            continue;
        }
        all.entry(key).or_default().insert(url.clone());
        if !(1380..=1500).contains(&age) {
            continue;
        }
        let delta = (age - 1440).abs();
        let rec = json!({"url":url,"title":title,"metric":key,"value":value,"published_at":origin,
            "observed_at":seen,"age_minutes":age,"source":source,"archive_day":date});
        samples
            .entry((key, url))
            .and_modify(|prev: &mut (i64, Value)| {
                if delta < prev.0 {
                    *prev = (delta, rec.clone());
                }
            })
            .or_insert((delta, rec));
    }
    let cohorts: Vec<_> = ["展示量", "帖子查看"]
        .into_iter()
        .map(|label| {
            let entries: Vec<_> = samples
                .iter()
                .filter(|((name, _), _)| *name == label)
                .map(|(_, (_, v))| v)
                .collect();
            json!({"metric":label,"observed_posts":all.get(label).map_or(0,BTreeSet::len),
            "at_24h":entries.len(),"can_compare":entries.len()>=2,"samples":entries})
        })
        .collect();
    let mut q=db.prepare("SELECT day,fact,id,kind,channel,decision,owner,review_day,observed_at,publication FROM topic_feedback
        WHERE julianday(observed_at)>=julianday(?1) AND julianday(observed_at)<julianday(?2)
        ORDER BY review_day,day,fact,id")?;
    let followups=q.query_map([start.to_rfc3339(),as_of.to_rfc3339()],|r|Ok(json!({
        "day":r.get::<_,String>(0)?,"fact":r.get::<_,String>(1)?,"id":r.get::<_,String>(2)?,
        "kind":r.get::<_,String>(3)?,"channel":r.get::<_,String>(4)?,"decision":r.get::<_,String>(5)?,
        "owner":r.get::<_,String>(6)?,"review_day":r.get::<_,String>(7)?,"observed_at":r.get::<_,String>(8)?,
        "publication":r.get::<_,String>(9)?
    })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut observed = Vec::new();
    let mut simulation = 0;
    for r in followups {
        if r["kind"] == "observed" {
            observed.push(r);
        } else if r["kind"] == "simulation" {
            simulation += 1;
        }
    }
    let editorial = received_editorial_followups(docs, db, start, as_of)?;
    Ok(
        json!({"start":first,"end":last,"as_of":as_of,"week_complete":as_of>=end,"cohorts":cohorts,
        "basis":"同一 X 账号；按原帖发布时间归周；发布 24 小时±1 小时，每帖每项取最接近 24 小时的一次",
        "observed_decisions":observed,"editorial_followups":editorial,
        "simulation_decisions_omitted":simulation}),
    )
}

pub(crate) fn last_completed_week(docs: &Path, db: &Connection, day: &str) -> Result<Value> {
    let today = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
    let end = today - Duration::days(i64::from(today.weekday().num_days_from_sunday()) + 1);
    week(docs, db, &end.to_string())
}

fn received_editorial_followups(
    docs: &Path,
    db: &Connection,
    start: DateTime<FixedOffset>,
    until: DateTime<FixedOffset>,
) -> Result<Vec<Value>> {
    let Some(root) = docs.join("runs").canonicalize().ok() else {
        return Ok(vec![]);
    };
    let mut q = db.prepare(
        "SELECT w.id,w.day,w.title,w.result,w.artifact,w.assignee,e.actor,e.at
        FROM role_work w JOIN role_work_events e ON e.task_id=w.id AND e.action='receive'
        WHERE w.kind='interaction' AND w.state='received' AND w.fact IS NULL AND e.actor=w.recipient
        AND NOT EXISTS(SELECT 1 FROM relationship_cases k WHERE k.task=w.id)
        AND julianday(e.at)>=julianday(?1) AND julianday(e.at)<julianday(?2)
        ORDER BY e.at,w.id",
    )?;
    let mut items = Vec::new();
    for row in q.query_map([start.to_rfc3339(), until.to_rfc3339()], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
        ))
    })? {
        let (id, day, title, result, artifact, assignee, receiver, received_at) = row?;
        let Ok(date) = NaiveDate::parse_from_str(&day, "%Y-%m-%d") else {
            continue;
        };
        if date.to_string() != day {
            continue;
        }
        let Some((readback, decision)) = result
            .as_deref()
            .and_then(|text| text.split_once("给写手的下一步："))
            .filter(|(_, d)| !d.trim().is_empty())
        else {
            continue;
        };
        let prefix = "https://x.com/example_workbench_account/status/";
        let mut links = BTreeSet::new();
        for tail in readback.split(prefix).skip(1) {
            let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
            if (15..=20).contains(&digits)
                && !tail.starts_with('0')
                && !tail[digits..].starts_with(|c: char| {
                    c.is_ascii_alphanumeric() || matches!(c, '/' | '?' | '#')
                })
            {
                links.insert(format!("{prefix}{}", &tail[..digits]));
            }
        }
        if links.len() != 1 {
            continue;
        }
        let publication = links.into_iter().next().unwrap();
        let source = format!("docs/operations/runs/{day}/close.md");
        if artifact.as_deref() != Some(source.as_str()) {
            continue;
        }
        let path = root.join(&day).join("close.md");
        if !path.canonicalize().is_ok_and(|p| p == path)
            || !path.metadata().is_ok_and(|m| m.len() < 256 * 1024)
        {
            continue;
        }
        let Ok(report) = std::fs::read_to_string(path) else {
            continue;
        };
        let mut clock = None;
        let mut observations = BTreeSet::new();
        for line in report.lines() {
            if line.starts_with("## ") {
                clock = line
                    .split_once('（')
                    .and_then(|(_, tail)| tail.strip_suffix(" 北京时间）"))
                    .and_then(|h| NaiveTime::parse_from_str(h, "%H:%M:%S").ok());
            }
            let Some(time) = clock else {
                continue;
            };
            if !line.starts_with("- X：")
                || !line.contains(&publication)
                || !readback.contains(&time.format("%H:%M:%S").to_string())
            {
                continue;
            }
            let Some(value) = line.split_once("帖子查看 ").and_then(|(_, n)| {
                let count = n.split(|c: char| !c.is_ascii_digit()).next()?;
                readback
                    .contains(&format!("帖子查看 {count}"))
                    .then_some(count)?
                    .parse::<u64>()
                    .ok()
            }) else {
                continue;
            };
            let observed = date
                .and_time(time)
                .and_local_timezone(*start.offset())
                .single()
                .unwrap();
            let Some(accepted) = DateTime::parse_from_rfc3339(&received_at).ok() else {
                continue;
            };
            if observed >= start && observed < until && observed <= accepted {
                observations.insert((observed, value));
            }
        }
        if observations.len() != 1 {
            continue;
        }
        let (observed, views) = observations.into_iter().next().unwrap();
        items.push(json!({"id":format!("received-task-{id}"),"kind":"editorial_followup",
            "title":title,"fact":null,"channel":"x","publication":publication,
            "reader_reply_verified":false,"decision":decision.trim(),"owner":"写手",
            "observed_at":observed,"observation":{"label":"帖子查看","value":views,"scope":"public_post_view_count",
                "source":source},"original_task":{"id":id,"day":day,"state":"received","assignee":assignee,
                "received_by":receiver,"received_at":received_at,
                "href":format!("/?date={day}&view=work&task={id}"),
                "api_href":format!("/api/days/{day}/role-work/{id}")},
            "scope_note":"原岗签收的编辑后续决定；未核读者回复正文，不计入真实反馈或已入库选题。"}));
    }
    Ok(items)
}

fn metric_number(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().replace(',', "").parse().ok())
}
