use crate::{invalid, same_host, valid_day, ApiResult, App};
use axum::{
    extract::{Path as Route, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io::Read, path::Path, sync::Arc};

const SOURCES: [(&str, &str, &str); 3] = [
    ("zh-cn", "script.txt", "简体口播原稿"),
    ("zh-hant", "script-zh-hant.txt", "繁体口播原稿"),
    ("review", "审看说明.txt", "本版审看说明"),
];
const APPROVED_SOURCES: [(&str, &str, &str); 3] = [
    SOURCES[0],
    SOURCES[1],
    ("captions", "screen-captions.txt", "核准屏显"),
];

fn confined_text(root: &Path, relative: &Path) -> Option<Vec<u8>> {
    let root = root.canonicalize().ok()?;
    let path = root.join(relative);
    if path.canonicalize().ok()? != path || !path.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(128 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    std::str::from_utf8(&bytes).ok()?;
    (!bytes.is_empty() && bytes.len() <= 128 * 1024).then_some(bytes)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn revision(label: &str) -> Option<&str> {
    let tail = label.strip_prefix("daily-v")?;
    let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
    (digits > 0 && digits <= 4 && !tail.starts_with('0')).then(|| &label[..7 + digits])
}

fn receipt(docs: &Path, day: &str) -> Option<Vec<u8>> {
    confined_text(docs, Path::new(&format!("runs/{day}/script.md")))
}

fn script_file(docs: &Path, day: &str, edition: &str, name: &str) -> Option<Vec<u8>> {
    let root = docs.parent()?.parent()?;
    confined_text(
        root,
        Path::new(&format!("video/episodes/{day}/revisions/{edition}/{name}")),
    )
}

struct Decision<'a> {
    version: &'a str,
    name: &'a str,
    decision: &'a str,
    state: &'a str,
}

fn decision_parts(text: &str) -> impl Iterator<Item = &str> {
    text.split(['，', '；', '。', ',', ';']).map(str::trim)
}

fn approved_delivery(row: &Decision<'_>) -> bool {
    decision_parts(row.decision).any(|clause| matches!(clause, "站主共审通过" | "站主已批准"))
        && decision_parts(row.state).any(|clause| matches!(clause, "已下发视频制作" | "已交制作" | "已交剪辑制作"))
        && ![row.decision, row.state].iter().any(|text| ["退回", "撤回", "不再使用", "未交制作", "不交制作"]
            .iter().any(|marker| text.contains(*marker)))
}

fn approved_archive<'a>(note: &'a str, day: &str) -> Option<(Decision<'a>, BTreeMap<&'a str, &'a str>)> {
    let mut sections = note.split("\n## ");
    sections.next()?;
    let last = sections.last()?;
    let (heading, body) = last.split_once('\n')?;
    let (when, title) = heading.trim_end().split_once(' ')?;
    chrono::NaiveTime::parse_from_str(when, "%H:%M").ok()?;
    let version = title
        .strip_prefix("站主已批准 ")?
        .strip_suffix("，统筹已交剪辑制作")?;
    if revision(version) != Some(version)
        || !body.lines().any(|l| l.starts_with("当前状态：已批准、已交制作。"))
    {
        return None;
    }
    let date = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    if !body.lines().any(|l| l.starts_with(&format!(
        "站主已明确通过 {} {version} 口播，统筹已按三份核准散列直接交剪辑制作。",
        date.format("%m/%d")
    ))) {
        return None;
    }
    let mut hashes = BTreeMap::new();
    for line in body.lines().skip_while(|l| !l.starts_with("批准版本（")).skip(1).take_while(|l| l.starts_with("- ")) {
        let (name, raw) = line.strip_prefix("- ")?.split_once(' ')?;
        let hex = raw.trim();
        if !matches!(hex.len(), 12 | 64) || !hex.bytes().all(|v| v.is_ascii_hexdigit())
            || hashes.insert(name, hex).is_some()
        {
            return None;
        }
    }
    if hashes.len()!=APPROVED_SOURCES.len() || !APPROVED_SOURCES.iter().all(|(_,name,_)| hashes.contains_key(name)) {
        return None;
    }
    Some((Decision {version, name:version, decision:heading.trim_end(), state:"已批准、已交制作"}, hashes))
}

fn recorded_hashes<'a>(note: &'a str, edition: &str) -> BTreeMap<&'a str, &'a str> {
    let section = note
        .lines()
        .skip_while(|l| {
            !l.strip_prefix("## ")
                .is_some_and(|s| revision(s) == Some(edition))
        })
        .skip(1)
        .take_while(|line| !line.starts_with("## "));
    let mut result = BTreeMap::new();
    for line in section {
        let Some((name, tail)) = line
            .strip_prefix("- \x60")
            .and_then(|l| l.split_once("\x60 \x60"))
        else {
            continue;
        };
        let Some(hex) = tail
            .strip_suffix('\x60')
            .filter(|s| matches!(s.len(), 12 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit()))
        else {
            continue;
        };
        result.insert(name, hex);
    }
    result
}

pub(crate) fn bundle(docs: &Path, day: &str) -> Option<Value> {
    let bytes = receipt(docs, day)?;
    let receipt_sha = digest(&bytes);
    let note = std::str::from_utf8(&bytes).ok()?;
    let heading = note
        .lines()
        .find(|l| !l.trim().is_empty())?
        .trim_start_matches('\u{feff}');
    let date = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    let standard_heading = heading.starts_with(&format!("# {day} "));
    let archive_heading = heading == date.format("# %-m 月 %-d 日日报写稿记录").to_string();
    if !standard_heading && !archive_heading {
        return None;
    }
    let mut rows: Vec<_> = note
        .lines()
        .filter(|_| standard_heading)
        .skip_while(|l| *l != "## 版本决定沿革")
        .skip(1)
        .take_while(|l| !l.starts_with("## "))
        .filter_map(|line| {
            let mut fields = line
                .trim()
                .strip_prefix('|')?
                .strip_suffix('|')?
                .split('|')
                .map(str::trim);
            let name = fields.next()?;
            let version = revision(name)?;
            let decision = fields.next()?;
            let state = fields.next()?;
            (fields.next().is_none() && !decision.is_empty() && !state.is_empty()).then_some(
                Decision {
                    version,
                    name,
                    decision,
                    state,
                },
            )
        })
        .collect();
    let archive = if rows.is_empty() {
        let (row, hashes) = approved_archive(note,day)?;
        rows.push(row);
        Some(hashes)
    } else {
        None
    };
    let base = format!("/api/days/{day}/daily-script");
    let mut latest = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        latest.insert(row.version, index);
    }
    let current = rows
        .iter()
        .filter(|r| r.name.contains("（当前）"))
        .collect::<Vec<_>>();
    let current = if archive.is_some() {
        Some(rows[0].version)
    } else if let [only] = current.as_slice() {
        Some(only.version)
    } else {
        None
    };
    let historically_delivered=archive.is_some() || current.and_then(|version|latest.get(version))
        .is_some_and(|&index|approved_delivery(&rows[index]));
    let versions=rows.iter().enumerate().map(|(index,row)|{
        let stored=latest.get(row.version)==Some(&index);
        let is_current=stored&&current==Some(row.version);
        let previous_state=if is_current&&historically_delivered {"approved"}
            else if !stored && row.state.contains("退回") {"withdrawn_initial"}
            else if row.state.contains("再退")||row.state.contains("退回"){"returned"}
            else if ["待审", "待共审", "待站主确认", "待站主共审", "待站主审", "待统筹审", "待统筹复审"]
                .iter().any(|phrase|row.state.contains(*phrase)){"awaiting_review"}else{"record_only"};
        let expected=archive.clone().unwrap_or_else(||recorded_hashes(note,row.version));
        let sources=if archive.is_some(){&APPROVED_SOURCES}else{&SOURCES};
        let files = if stored {sources.iter().filter_map(|(key,name,label)|{
            let data=script_file(docs,day,row.version,name)?;
            let sha=digest(&data);
            let printed=expected.get(name).copied();
            let matches=printed.map(|v|sha.starts_with(&v.to_ascii_lowercase()));
            Some(json!({"id":key,"name":name,"label":label,"sha256":sha,"bytes":data.len(),
                "recorded_sha256":printed,"recorded_hash_matches":matches,
                "href":matches.is_none_or(|ok|ok).then(||format!("{base}/{}/{key}/{sha}",row.version))}))
        }).collect::<Vec<_>>()}else{vec![]};
        let availability=if !stored{"decision_only_previous_bytes_unavailable"}
            else if files.len()!=sources.len()||files.iter().any(|f|f["recorded_hash_matches"]==false){"incomplete"}
            else if files.iter().any(|f|f["recorded_hash_matches"].is_null()){"readable_actual_hash"}
            else{"verified_readable"};
        json!({"record_id":format!("{}:{}",row.version,index+1),"revision":row.version,"label":row.name,
           "decision":row.decision,"decision_status":row.state,"state":previous_state,"current":is_current,
           "publication_status":decision_parts(row.state).any(|clause|clause=="未发布").then_some("not_published"),
           "availability":availability,"files":files,"production_allowed":false})
    }).collect::<Vec<_>>();
    Some(
        json!({"date":day,"owner":"日报写手","scope":"original_read_only","current_revision":current,
        "production_allowed":false,"historically_delivered":historically_delivered,"receipt":{"label":"原 script.md 审定记录","href":format!("{base}/record/receipt/{receipt_sha}"),
        "sha256":receipt_sha,"source":format!("docs/operations/runs/{day}/script.md")},"versions":versions}),
    )
}

pub(crate) fn inbox(docs: &Path, day: &str, view: &mut Value) {
    let Some(data) = bundle(docs, day) else {
        return;
    };
    if let Some(rows) = view["inbox"].as_array_mut() {
        let current = data["versions"]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["current"] == true));
        rows.push(json!({"id":"daily-script-archive","role":"日报写手","kind":"daily_script","title":"日报简繁口播与审定记录",
            "status":current.and_then(|r|r["decision_status"].as_str()).unwrap_or("原审定记录可读"),
            "summary":"同一业务日的原审定记录、留存稿与可核版本；仅供查阅。",
            "fact_ids":[],"evidence":null,"source_href":data["receipt"]["href"],"daily_script":data}));
    }
}

pub(crate) async fn original(
    State(app): State<Arc<App>>,
    Route((day, edition, key, sha)): Route<(String, String, String, String)>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let missing = || {
        invalid(
            StatusCode::NOT_FOUND,
            "这份日报原件不存在或已变更，请从收件箱重开",
        )
    };
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
    {
        return Err(missing());
    }
    let index = bundle(&app.docs, &day).ok_or_else(missing)?;
    let bytes = if edition == "record" && key == "receipt" && index["receipt"]["sha256"] == sha {
        receipt(&app.docs, &day)
    } else {
        let raw = index["versions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["revision"] == edition)
            .flat_map(|r| r["files"].as_array().into_iter().flatten())
            .find(|f| f["id"] == key && f["sha256"] == sha && f["href"].is_string())
            .ok_or_else(missing)?;
        script_file(
            &app.docs,
            &day,
            &edition,
            raw["name"].as_str().ok_or_else(missing)?,
        )
    }
    .filter(|bytes| digest(bytes) == sha)
    .ok_or_else(missing)?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
        ],
        bytes,
    )
        .into_response())
}
