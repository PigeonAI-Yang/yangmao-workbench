use chrono::{DateTime, Duration, FixedOffset};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

type Stamp = DateTime<FixedOffset>;

fn stamp(v: &Value) -> Option<Stamp> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok()
}

fn post<'a>(v: &'a Value) -> Option<(&'a str, Stamp)> {
    let id = v["status_id"].as_str()?;
    let author = v["author"].as_str()?;
    let url = v["url"].as_str()?;
    let path = url.strip_prefix("https://x.com/")?;
    let (url_author, url_id) = path.split_once("/status/")?;
    if id != url_id
        || author != url_author
        || id.is_empty()
        || !id.bytes().all(|b| b.is_ascii_digit())
        || !(1..=15).contains(&author.len())
        || !author
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || !(v["text"].as_str().is_some_and(|s| !s.is_empty())
            || v["images"].as_array().is_some_and(|s| !s.is_empty())
            || v["timeline_kind"].as_str().is_some_and(|s| !s.is_empty()))
    {
        return None;
    }
    Some((id, stamp(&v["posted_at_raw"])?))
}

fn tail(
    proof: &Value,
    cut: Stamp,
    records: &BTreeMap<&str, (&Value, Stamp)>,
    batches: &[Value],
) -> Option<()> {
    if proof["complete"] != true || proof["timeline_gap"] != false || stamp(&proof["until"])? != cut
    {
        return None;
    }
    let witnesses = proof["older_tail"].as_array()?;
    if witnesses.len() < 6 {
        return None;
    }
    let mut ids = BTreeSet::new();
    let mut distinct_batches = BTreeSet::new();
    let mut previous = None;
    for item in witnesses {
        let batch = usize::try_from(item["batch"].as_u64()?).ok()?;
        let id = item["status_id"].as_str()?;
        if !ids.insert(id) || !batches.get(batch)?.as_array()?.iter().any(|v| v == id) {
            return None;
        }
        let (record, time) = records.get(id)?;
        if record["timeline_kind"] != "original"
            || *time > cut
            || previous.is_some_and(|p| p < *time)
        {
            return None;
        }
        distinct_batches.insert(batch);
        previous = Some(*time);
    }
    (distinct_batches.len() >= 2).then_some(())
}

pub fn inspect_x(
    raw: &Value,
    day: &str,
    cut: &str,
    list: &str,
) -> Option<(BTreeSet<String>, bool)> {
    let (ids, covered_from)=inspect_x_window(raw,day,cut,list)?;
    Some((ids,covered_from.is_some()))
}

pub(crate) fn inspect_x_window(
    raw: &Value, day: &str, cut: &str, list: &str,
) -> Option<(BTreeSet<String>, Option<DateTime<chrono::FixedOffset>>)> {
    let window = &raw["morning"];
    let end = DateTime::parse_from_rfc3339(cut).ok()?;
    let start = stamp(&window["daily_start"])?;
    let url = format!("https://x.com/i/lists/{list}");
    if window["date"] != day
        || stamp(&window["end"])? != end
        || raw["list_url"] != url
        || end - start != Duration::hours(24)
    {
        return None;
    }
    let posts = raw["posts"].as_array()?;
    if raw["count"].as_u64()? != posts.len() as u64 {
        return None;
    }
    let records: BTreeMap<_, _> = posts
        .iter()
        .filter_map(|p| post(p).map(|(id, ts)| (id, (p, ts))))
        .collect();
    let ids = records
        .iter()
        .filter(|(_, (_, ts))| *ts > start && *ts <= end)
        .map(|(id, _)| id.to_string())
        .collect();
    let proven = (|| {
        let boundary = &raw["boundary"];
        let from = stamp(&window["start"])?;
        if from > start
            || stamp(&boundary["until"])? != from
            || stamp(&raw["collected_at"])? < end
            || raw["success"] != true
        {
            return None;
        }
        let batches = boundary["batches"].as_array()?;
        if raw["final_url"] == url
            && boundary["stop_reason"] == "boundary_reached"
            && tail(boundary, from, &records, batches).is_some()
        {
            return Some(from);
        }
        let daily = &raw["daily_boundary"];
        let through = usize::try_from(daily["through_batch"].as_u64()?).ok()?;
        if boundary["timeline_url_verified"] == true {
            tail(daily, start, &records, batches.get(..=through)?)?;
            return Some(start);
        }
        None
    })();
    Some((ids, proven))
}
