use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const LIST: &str = "2082851520417255750";
pub const URL: &str = "https://x.com/i/lists/0";

fn time(raw: &Value) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(raw.as_str()?).ok()
}

pub fn bounds(day: &str) -> Result<(DateTime<FixedOffset>, DateTime<FixedOffset>)> {
    let end = DateTime::parse_from_rfc3339(&format!("{day}T07:30:00+08:00"))?;
    Ok((end - Duration::hours(24), end))
}

pub fn visible_stop(view: &Value) -> Option<&'static str> {
    let url = view["url"].as_str().unwrap_or_default();
    let text = view["shell"].as_str().unwrap_or_default().to_lowercase();
    if url.contains("/i/flow/login")
        || url.contains("/i/jf/onboarding")
        || url.ends_with("/login")
        || url.contains("mode=login")
        || url.contains("redirect_after_login=")
        || (text.contains("log in") && text.contains("sign up"))
        || (text.contains("登录") && text.contains("注册"))
        || text.contains("create your account")
    {
        return Some("x_login_required");
    }
    if view["challenge"] == true
        || url.contains("/account/access")
        || [
            "captcha",
            "verify you're human",
            "verify you are human",
            "确认你是人类",
            "验证码",
        ]
        .into_iter()
        .any(|s| text.contains(s))
    {
        return Some("x_captcha_required");
    }
    if ["403", "forbidden", "拒绝访问", "access denied"].contains(&text.trim())
        || text.trim_start().starts_with("403 forbidden")
        || text.trim_start().starts_with("access denied")
    {
        return Some("x_forbidden");
    }
    if [
        "rate limit exceeded",
        "try again later",
        "请求过于频繁",
        "请稍后再试",
    ]
    .into_iter()
    .any(|s| text.contains(s))
    {
        return Some("x_rate_limited");
    }
    (view["dialogs"] != false).then_some("unexpected_dialog")
}

pub fn access_stop(reason: &str) -> bool {
    [
        "x_login_required",
        "x_captcha_required",
        "x_forbidden",
        "x_rate_limited",
        "x_safety_cooldown",
    ]
    .into_iter()
    .any(|prefix| reason.starts_with(prefix))
}

pub fn rate_deadline(retry_after: Option<&str>) -> String {
    let now = Utc::now();
    let retry = retry_after.and_then(|raw| {
        raw.parse::<u32>()
            .ok()
            .map(|n| now + Duration::seconds(n.into()))
            .or_else(|| DateTime::parse_from_rfc2822(raw).ok().map(|t| t.to_utc()))
    });
    (now + Duration::minutes(60))
        .max(retry.unwrap_or(now))
        .to_rfc3339()
}

pub fn post(p: &Value) -> Option<&str> {
    let id = p["status_id"].as_str()?;
    let who = p["author"].as_str()?;
    if !(1..=15).contains(&who.len())
        || !who.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        || !(15..=20).contains(&id.len())
        || !id.bytes().all(|c| c.is_ascii_digit())
        || p["url"] != format!("https://x.com/{who}/status/{id}")
        || time(&p["posted_at_raw"]).is_none()
        || !matches!(p["timeline_kind"].as_str(), Some("original" | "context"))
    {
        return None;
    }
    Some(id)
}

pub fn validate(view: &Value, url: &str) -> Result<()> {
    let y = view["y"].as_f64().context("缺纵向阅读位置")?;
    let h = view["height"].as_f64().context("缺名单页高度")?;
    let vh = view["viewport"].as_f64().context("缺可读区域高度")?;
    ensure!(
        view["url"] == url
            && view["epoch"].as_f64().is_some()
            && (0.0..=h).contains(&y)
            && (100.0..=h).contains(&vh),
        "名单页身份或可读区域已变化"
    );
    ensure!(view["account"] == true, "未见现有已登录账号的入口");
    Ok(())
}

pub fn y(view: &Value) -> f64 {
    view["y"].as_f64().unwrap_or(-1.)
}

fn ids(view: &Value) -> Vec<&str> {
    view["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(post)
        .collect()
}

pub fn has_bad_rows(view: &Value) -> bool {
    view["rows"]
        .as_array()
        .is_none_or(|rows| rows.iter().any(|p| post(p).is_none()))
}

pub fn same_checkpoint(previous: &Value, current: &Value) -> bool {
    previous["url"] == current["url"]
        && previous["epoch"] == current["epoch"]
        && (y(previous) - y(current)).abs() <= 1.0
        && !has_bad_rows(current)
        && ids(previous) == ids(current)
}

pub fn continuous(previous: &Value, current: &Value) -> bool {
    let movement = y(current) - y(previous);
    if previous["url"] != current["url"]
        || previous["epoch"] != current["epoch"]
        || movement < -1.0
        || movement > previous["viewport"].as_f64().unwrap_or_default() * 0.55 + 3.0
        || has_bad_rows(current)
    {
        return false;
    }
    !ids(current).is_empty()
}

#[derive(Clone)]
pub struct Coverage {
    cutoff: DateTime<FixedOffset>,
    previous: Vec<String>,
    previous_normal: BTreeSet<String>,
    shifted: BTreeSet<String>,
    context_pending: Option<BTreeSet<String>>,
    seen: BTreeSet<String>,
    tail: Vec<(usize, String, DateTime<FixedOffset>)>,
    pub gap: bool,
}

impl Coverage {
    pub fn new(day: &str) -> Result<Self> {
        Ok(Self {
            cutoff: bounds(day)?.0,
            previous: vec![],
            previous_normal: BTreeSet::new(),
            shifted: BTreeSet::new(),
            context_pending: None,
            seen: BTreeSet::new(),
            tail: vec![],
            gap: false,
        })
    }

    pub fn complete(&self) -> bool {
        !self.gap
            && self.context_pending.is_none()
            && self.tail.len() >= 6
            && self
                .tail
                .first()
                .zip(self.tail.last())
                .is_some_and(|(a, b)| a.0 < b.0)
    }

    pub fn observe(&mut self, index: usize, view: &Value) {
        let mut ordered = Vec::new();
        let mut timed = BTreeMap::new();
        for row in view["rows"].as_array().into_iter().flatten() {
            if let Some(id) = post(row) {
                if !timed.contains_key(id) {
                    ordered.push(id.to_owned());
                }
                timed.insert(id, row);
            } else {
                self.gap = true;
            }
        }
        if ordered.is_empty() {
            self.gap = true;
            return;
        }
        let normal: BTreeSet<String> = ordered
            .iter()
            .filter(|id| timed[id.as_str()]["timeline_kind"] == "original")
            .cloned()
            .collect();
        if self.tail.iter().any(|(_, id, _)| {
            self.previous_normal.contains(id)
                && timed.contains_key(id.as_str())
                && !normal.contains(id)
        }) {
            self.tail.clear();
        }
        if ordered != self.previous && !self.previous.is_empty() {
            let positions: BTreeMap<_, _> = self
                .previous
                .iter()
                .enumerate()
                .map(|(i, id)| (id, i))
                .collect();
            let moved: BTreeSet<String> = ordered
                .iter()
                .enumerate()
                .filter(|(i, id)| positions.get(id).is_some_and(|j| j > i))
                .map(|(_, id)| id.clone())
                .collect();
            self.shifted.extend(moved.iter().cloned());
            let n = (3..=ordered.len().min(self.previous.len()))
                .rev()
                .find(|&n| self.previous[self.previous.len() - n..] == ordered[..n])
                .unwrap_or(0);
            let overlap = &ordered[..n];
            if let Some(pending) = self.context_pending.as_ref() {
                if overlap
                    .iter()
                    .filter(|id| pending.contains(*id) && moved.contains(*id))
                    .count()
                    >= 3
                {
                    self.context_pending = None;
                } else if ordered.iter().filter(|id| pending.contains(*id)).count() < 3 {
                    self.gap = true;
                }
            }
            if self.previous_normal.is_disjoint(&normal)
                && overlap
                    .iter()
                    .filter(|id| self.shifted.contains(*id))
                    .count()
                    < 3
            {
                if n == self.previous.len() && ordered[n..].iter().any(|id| !self.seen.contains(id))
                {
                    if self.context_pending.is_none() {
                        self.context_pending = Some(overlap.iter().cloned().collect());
                    }
                } else {
                    self.gap = true;
                }
            }
        }
        for id in &ordered {
            if !self.seen.insert(id.clone()) || !normal.contains(id) {
                continue;
            }
            let stamp = time(&timed[id.as_str()]["posted_at_raw"]).unwrap();
            if stamp > self.cutoff {
                self.tail.clear();
                continue;
            }
            if self.tail.last().is_some_and(|(_, _, ts)| *ts < stamp) {
                self.tail.clear();
            }
            self.tail.push((index, id.clone(), stamp));
        }
        self.previous = ordered;
        self.previous_normal = normal;
    }
}

pub fn archive(day: &str, views: &[Value], reason: &str, can_prove: bool) -> Result<Value> {
    archive_list(day, URL, views, reason, can_prove)
}

pub(crate) fn archive_list(
    day: &str,
    list_url: &str,
    views: &[Value],
    reason: &str,
    can_prove: bool,
) -> Result<Value> {
    let (start, end) = bounds(day)?;
    let mut posts = BTreeMap::new();
    let mut batches = Vec::new();
    let mut coverage = Coverage::new(day)?;
    for (index, view) in views.iter().enumerate() {
        batches.push(ids(view));
        coverage.observe(index, view);
        for row in view["rows"].as_array().into_iter().flatten() {
            let Some(id) = post(row) else { continue };
            posts.entry(id).or_insert(row);
        }
    }
    let window_count = posts
        .values()
        .filter(|r| time(&r["posted_at_raw"]).is_some_and(|s| s > start && s <= end))
        .count();
    let proof = can_prove && Utc::now() >= end && coverage.complete();
    let evidence: Vec<_> = coverage
        .tail
        .into_iter()
        .map(|(batch, id, _)| json!({"batch":batch,"status_id":id}))
        .collect();
    let url = views
        .last()
        .map(|v| v["url"].clone())
        .unwrap_or(Value::Null);
    Ok(
        json!({"success":!posts.is_empty(),"list_url":list_url,"final_url":url,
        "collected_at":Utc::now().to_rfc3339(),"morning":{"date":day,"start":start,"daily_start":start,"end":end},
        "history":"historical gaps not audited by this single-list run",
        "count":posts.len(),"window_unique":window_count,"posts":posts.into_values().collect::<Vec<_>>(),
        "boundary":{"complete":proof,"until":start,"stop_reason":if proof{"boundary_reached"}else{reason},
            "timeline_gap":coverage.gap || !can_prove,"batches":batches,"older_tail":evidence}, "viewports":views}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn november_28_first_list_boundaries() -> Result<()> {
        let path = std::path::Path::new(".").join(
            "../yangmao-web/docs/operations/sources/x/raw/2026-11-28-list-2082851520417255750-morning-001117-1bffa1c0.json",
        );
        let text = std::fs::read_to_string(path)?;
        let saved: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
        let posts: BTreeMap<_, _> = saved["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (post(p).unwrap(), p))
            .collect();
        let mut observed = Vec::new();
        for batch in saved["boundary"]["batches"].as_array().unwrap() {
            let rows: Vec<_> = batch
                .as_array()
                .unwrap()
                .iter()
                .map(|id| posts[id.as_str().unwrap()])
                .collect();
            if !rows.is_empty() {
                observed.push(json!({"url":URL,"rows":rows}));
            }
        }
        let check = archive("2026-11-28", &observed, "saved_viewport_replay", true)?;
        assert_eq!(check["window_unique"], 141);
        assert_eq!(
            check["boundary"]["complete"],
            true,
            "{}",
            check["boundary"].get("timeline_gap").unwrap()
        );
        Ok(())
    }
}
