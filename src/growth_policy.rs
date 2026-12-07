use crate::{connection, invalid, same_host, ApiResult, App};
use anyhow::{ensure, Result};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Frequency {
    pub replies: usize,
    pub distinct: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrowthPolicy {
    pub topic_words: Vec<String>,
    pub topic_contains: Vec<String>,
    pub verified_required: bool,
    pub short_reply_max: usize,
    pub marked_reply_max: usize,
    pub reply_markers: Vec<String>,
    pub exclude_handle_parts: Vec<String>,
    pub sample_limit: usize,
    pub min_samples: usize,
    pub min_reply_percent: usize,
    pub recent_days: usize,
    pub condition_join: String,
    pub frequency_by_days: Frequency,
    pub frequency_by_peers: Frequency,
}
fn words(s: &str) -> Vec<String> {
    s.split('|').map(str::to_owned).collect()
}
impl Default for GrowthPolicy {
    fn default() -> Self {
        Self {
        topic_words:words("AI|GPT|Claude|Gemini|OpenAI|DeepSeek|LLM|agent|agents|API|token|tokens"),
        topic_contains:words("模型"),verified_required:true,short_reply_max:60,marked_reply_max:80,
        reply_markers:words("赞|好文|学习了|mark|马住|收藏|感谢分享|不错|有用|干货|cool|great|nice|thanks|awesome|amazing|互关|回关|👍|🔥|❤️|💯"),
        exclude_handle_parts:words("bot|official|support|help|news|airdrop|giveaway|promo|crypto|nft"),
        sample_limit:12,min_samples:5,min_reply_percent:60,recent_days:7,condition_join:"any".into(),
        frequency_by_days:Frequency{replies:3,distinct:2},frequency_by_peers:Frequency{replies:6,distinct:3},
    }
    }
}
impl GrowthPolicy {
    fn validate(&self) -> Result<()> {
        for values in [
            &self.topic_words,
            &self.topic_contains,
            &self.reply_markers,
            &self.exclude_handle_parts,
        ] {
            ensure!(
                values.len() <= 80
                    && values.iter().all(|s| s.trim() == s
                        && !s.is_empty()
                        && s.chars().count() <= 40
                        && !s.contains(['\n', '\r'])),
                "每组最多 80 个去掉首尾空格的纯文本词项"
            );
        }
        ensure!(
            !self.topic_words.is_empty() || !self.topic_contains.is_empty(),
            "至少保留一个话题匹配词"
        );
        ensure!(
            (1..=300).contains(&self.short_reply_max)
                && self.marked_reply_max >= self.short_reply_max
                && self.marked_reply_max <= 300,
            "回复字数阈值应有序，最大 300"
        );
        ensure!(
            (1..=40).contains(&self.sample_limit)
                && (1..=self.sample_limit).contains(&self.min_samples)
                && self.min_reply_percent <= 100
                && (1..=30).contains(&self.recent_days),
            "活跃样本、比例或近期窗口超出范围"
        );
        ensure!(
            matches!(self.condition_join.as_str(), "any" | "all"),
            "近期门槛组合仅支持满足其一或同时满足"
        );
        for f in [&self.frequency_by_days, &self.frequency_by_peers] {
            ensure!(
                (1..=self.sample_limit).contains(&f.replies)
                    && (1..=f.replies).contains(&f.distinct),
                "频次与不同对象或日期门槛不能超过样本数量"
            );
        }
        ensure!(
            self.frequency_by_days.distinct <= self.recent_days + 1,
            "日期数超过近期窗口"
        );
        Ok(())
    }
    pub(crate) fn score(
        &self,
        rel: usize,
        total: usize,
        recent: usize,
        days: usize,
        peers: usize,
    ) -> &'static str {
        let by_days =
            recent >= self.frequency_by_days.replies && days >= self.frequency_by_days.distinct;
        let by_peers =
            recent >= self.frequency_by_peers.replies && peers >= self.frequency_by_peers.distinct;
        if total < self.min_samples {
            "insufficient_sample"
        } else if rel * 100 < total * self.min_reply_percent {
            "low_visible_reply_share"
        } else if !(if self.condition_join == "all" {
            by_days && by_peers
        } else {
            by_days || by_peers
        }) {
            "low_recent_reply_frequency"
        } else {
            "high"
        }
    }
    pub(crate) fn matches_topic(&self, topic: &str) -> bool {
        let topic = topic.to_lowercase();
        let han_boundary = |c: char| matches!(c,
            '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' |
            '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2ee5d}' |
            '\u{2f800}'..='\u{2fa1f}' | '\u{30000}'..='\u{323af}');
        let ascii_topics: Vec<_> = self.topic_words.iter()
            .filter(|word| word.is_ascii()).map(|word| word.to_ascii_lowercase()).collect();
        self.topic_contains
            .iter()
            .any(|s| topic.contains(&s.to_lowercase()))
            || topic
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| {
                    self.topic_words
                        .iter()
                        .any(|wanted| word == wanted.to_lowercase())
                })
            || topic.split(|c: char| han_boundary(c) || (!c.is_alphanumeric() && c != '_'))
                .any(|word| ascii_topics.iter().any(|wanted| word == wanted))
    }
    pub(crate) fn eligible_reply(
        &self,
        topic: &str,
        handle: &str,
        verified: bool,
        reply: &str,
    ) -> bool {
        let who = handle.trim().trim_start_matches('@').to_ascii_lowercase();
        let reply = reply.trim().to_lowercase();
        let len = reply.chars().count();
        self.matches_topic(topic)
            && (!self.verified_required || verified)
            && who != "example_workbench_account"
            && !self
                .exclude_handle_parts
                .iter()
                .any(|part| who.contains(&part.to_lowercase()))
            && len > 0
            && (len <= self.short_reply_max
                || (len <= self.marked_reply_max
                    && self
                        .reply_markers
                        .iter()
                        .any(|marker| reply.contains(&marker.to_lowercase()))))
    }
}

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS growth_policy_versions(
      version INTEGER PRIMARY KEY, saved_at TEXT NOT NULL, source TEXT NOT NULL, body TEXT NOT NULL);")?;
    Ok(())
}
pub(crate) fn active(c: &Connection) -> Result<(i64, GrowthPolicy, Option<String>)> {
    let latest=c.query_row("SELECT version,body,saved_at FROM growth_policy_versions ORDER BY version DESC LIMIT 1",[],
        |r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()?;
    Ok(match latest {
        Some((n, raw, at)) => (n, serde_json::from_str(&raw)?, Some(at)),
        None => (0, GrowthPolicy::default(), None),
    })
}
pub(crate) fn at_version(c: &Connection, version: i64) -> Result<GrowthPolicy> {
    if version == 0 {
        return Ok(GrowthPolicy::default());
    }
    let raw: String = c.query_row(
        "SELECT body FROM growth_policy_versions WHERE version=?1",
        [version],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&raw)?)
}
fn view(c: &Connection) -> Result<Value> {
    let (version, policy, updated_at) = active(c)?;
    Ok(
        json!({"version":version,"policy":policy,"defaults":GrowthPolicy::default(),"updated_at":updated_at,
        "scope":"增长候选策略；班次可使用同业务日的本地 Firefox 证据，不会开浏览器或操作账号",
        "local_capture_dispatch_connected":true,"live_growth_intake_connected":false}),
    )
}
pub(crate) async fn read(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    Ok(Json(view(&connection(&app.db)?)?))
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Edit {
    Save {
        expected_version: i64,
        policy: GrowthPolicy,
    },
    RestoreDefaults {
        expected_version: i64,
    },
}
pub(crate) async fn edit(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Json(edit): Json<Edit>,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    let (expected, value, source) = match edit {
        Edit::Save {
            expected_version,
            policy,
        } => (expected_version, policy, "workbench"),
        Edit::RestoreDefaults { expected_version } => (
            expected_version,
            GrowthPolicy::default(),
            "restore_original",
        ),
    };
    value
        .validate()
        .map_err(|e| invalid(StatusCode::BAD_REQUEST, &e.to_string()))?;
    let mut c = connection(&app.db)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(anyhow::Error::from)?;
    let (version, old, _) = active(&tx)?;
    if expected != version {
        return Err(invalid(
            StatusCode::CONFLICT,
            "策略版本已变化，请刷新后再改",
        ));
    }
    if value != old {
        let raw = serde_json::to_string(&value).map_err(anyhow::Error::from)?;
        tx.execute(
            "INSERT INTO growth_policy_versions VALUES(?1,?2,?3,?4)",
            params![version + 1, Utc::now().to_rfc3339(), source, raw],
        )
        .map_err(anyhow::Error::from)?;
    }
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(Json(view(&c)?))
}
