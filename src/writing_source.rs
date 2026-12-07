use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;

fn day_key(key: &str, prefix: &str) -> Option<chrono::NaiveDate> {
    let (digits, number) = key.strip_prefix(prefix)?.split_once('-')?;
    if digits.len() != 8
        || number.is_empty()
        || number.len() > 12
        || !digits
            .bytes()
            .chain(number.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    chrono::NaiveDate::parse_from_str(digits, "%Y%m%d").ok()
}

pub(crate) fn candidate_key(day: &str, key: &str) -> bool {
    day_key(key, "C-").is_some_and(|d| d.to_string() == day)
}

pub(crate) fn current_candidate(db: &Connection, day: &str, key: &str) -> Result<Option<Value>> {
    if !candidate_key(day, key) {
        return Ok(None);
    }
    let snapshot = db
        .query_row("SELECT body FROM snapshots WHERE day=?1", [day], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    let doc: Value = snapshot
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    Ok(doc["candidates"]
        .as_array()
        .and_then(|rs| {
            let mut matches = rs.iter().filter(|row| row["id"] == key);
            let one = matches.next()?;
            matches.next().is_none().then_some(one)
        })
        .cloned())
}

pub(crate) fn resolve(db: &Connection, docs: &Path, day: &str, key: &str) -> Result<Option<Value>> {
    // 独立稿号的铸造键：来源关联记录在 drafts 行的 source_day/source_key 上。
    // 先核正式快照（当日或已整体导入的来源日都走实时解析），归档只读查询
    // 兜底；最终仍不可读时用铸造时刻冻结的快照，稿子不因来源后来消失而作废。
    // 铸造键标 writable:true——可写性在铸造时刻判定，后续源状态变化不掀桌。
    if let Some((source_day, source_key, frozen)) = db
        .query_row(
            "SELECT source_day,source_key,fact_snapshot FROM drafts
            WHERE day=?1 AND fact=?2 AND source_key IS NOT NULL",
            params![day, key],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    {
        let resolved_day = source_day.as_deref().unwrap_or(day);
        let mut found: Option<Value> = if resolved_day == day {
            resolve(db, docs, resolved_day, &source_key)?
        } else if db
            .query_row("SELECT EXISTS(SELECT 1 FROM snapshots WHERE day=?1)", [resolved_day], |r| {
                r.get::<_, bool>(0)
            })
            .unwrap_or(false)
        {
            resolve(db, docs, resolved_day, &source_key)?
        } else {
            match crate::import::archived_writing_source(docs, resolved_day, &source_key) {
                Ok(record) if record["status"] == "found" => Some(record["source"].clone()),
                _ => None,
            }
        };
        if found.is_none() {
            found = serde_json::from_str::<Value>(&frozen).ok().map(|mut snap| {
                snap["source_unavailable"] = true.into();
                snap
            });
        }
        return Ok(found.map(|mut source| {
            source["writable"] = true.into();
            source["draft_key"] = key.into();
            source["slot"] = json!({"source_day":resolved_day,"source_key":source_key});
            if let Some(body) = source.get("body").cloned() {
                source["asset_links"] =
                    crate::writer_assets::links(docs, resolved_day, &source_key, &body);
            }
            source
        }));
    }
    if !key.starts_with("C-") {
        return Ok(crate::fact_source(db, day, key)?.map(|mut source| {
            source["asset_links"] = crate::writer_assets::links(docs, day, key, &source["body"]);
            source
        }));
    }
    if !candidate_key(day, key) {
        return Ok(None);
    }
    let Some(candidate) = current_candidate(db, day, key)? else {
        // The saved draft's original provenance remains readable if a later pool revision removes the candidate.
        return Ok(db.query_row("SELECT fact_snapshot FROM drafts WHERE day=?1 AND fact=?2 ORDER BY channel LIMIT 1",
            params![day,key],|r|r.get::<_,String>(0)).optional()?
            .as_deref().map(serde_json::from_str).transpose()?.map(|mut source:Value|{
                source["writable"]=false.into();
                source["candidate_archived_in_draft"]=true.into();
                source
            }));
    };
    let mut reference = Value::Null;
    let mut historic = Value::Null;
    if let Some(fact) = candidate["fact"].as_str() {
        let linked_day = day_key(fact, "P-")
            .map(|d| d.to_string())
            .filter(|d| d.as_str() <= day);
        if let Some(linked_day) = linked_day {
            let found = match crate::fact_source(db, &linked_day, fact)? {
                Some(source) => Some(source),
                None => crate::import::archived_fact(docs, &linked_day, fact)?,
            };
            if let Some(mut found) = found {
                found["day"] = linked_day.clone().into();
                if linked_day == day {
                    found["asset_links"] =
                        crate::writer_assets::links(docs, day, fact, &found["body"]);
                }
                if let Some(id) = found["evidence"].as_str() {
                    found["evidence_url"] = format!("/api/days/{linked_day}/evidence/{id}").into();
                }
                historic = found;
            }
            reference = json!({"id":fact,"day":linked_day,"status":if historic.is_null(){"missing"}else{"available"}});
        } else {
            reference = json!({"id":fact,"day":null,"status":"unconfirmed"});
        }
    }
    let evidence_url = candidate["evidence"]
        .as_str()
        .map(|id| format!("/api/days/{day}/evidence/{id}"));
    Ok(Some(
        json!({"id":key,"day":day,"title":candidate["title"],"body":candidate["summary"],
        "source_kind":"candidate","writable":candidate["status"]=="ready","evidence":candidate["evidence"],
        "evidence_url":evidence_url,"links":candidate["links"],"candidate":candidate,
        "asset_links":crate::writer_assets::links(docs,day,key,&candidate["summary"]),
        "historical_fact_ref":reference,"historical_fact":historic}),
    ))
}

pub(crate) fn inbox(doc: &mut Value, day: &str) {
    let ids = doc["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let id = r["id"].as_str()?;
            (r["status"] == "ready" && candidate_key(day, id)).then_some(id.to_owned())
        })
        .collect::<std::collections::BTreeSet<_>>();
    if !ids.is_empty() {
        if let Some(rows) = doc["inbox"].as_array_mut() {
            rows.push(
                json!({"id":"candidate-ready","role":"写手","title":"今日可领候选",
                "summary":"按候选分别打开核据和起稿。共用历史事实卡的候选仍保留各自稿件。",
                "candidate_ids":ids,"fact_ids":[],"status":"本地可领用"}),
            );
        }
    }
}
