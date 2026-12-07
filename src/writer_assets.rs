use crate::{connection, invalid, same_host, valid_day, writing_source, ApiResult, App};
use axum::{
    body::Body,
    extract::{Path as Route, State},
    http::{header, HeaderMap, StatusCode},
    response::Response,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};

const MEDIA_HOME: &str = "unconfigured/media/docs/operations/sources/media";
const MAX_READ: u64 = 32 * 1024 * 1024;
#[derive(Debug)]
struct Asset {
    id: String,
    label: String,
    path: PathBuf,
    mime: &'static str,
    kind: &'static str,
    bytes: u64,
}

fn registered(docs: &Path, day: &str, key: &str, text: &str) -> Vec<Asset> {
    let docs_root = docs.canonicalize().ok();
    let media_path = docs.join("sources/media");
    let media_root = media_path.canonicalize().ok().filter(|canon| {
        Path::new(MEDIA_HOME).canonicalize().ok().as_ref() == Some(canon)
            || docs_root
                .as_ref()
                .is_some_and(|root| root.join("sources/media") == *canon)
    });
    let official_path = docs.join("sources/official/raw");
    let official_root = official_path.canonicalize().ok().filter(|canon| {
        docs_root
            .as_ref()
            .is_some_and(|root| root.join("sources/official/raw") == *canon)
    });
    let mut rest = text;
    let mut found: Vec<Asset> = vec![];
    while let Some((_, tail)) = rest.split_once('[') {
        let Some((label, dest)) = tail.split_once("](") else {
            break;
        };
        let Some((dest, tail)) = dest.split_once(')') else {
            break;
        };
        rest = tail;
        let (root, relative, is_capture) = if let Some(relative) = dest.strip_prefix("../media/") {
            (media_root.as_ref(), relative, false)
        } else if let Some(relative) = dest.strip_prefix("../official/raw/") {
            (official_root.as_ref(), relative, true)
        } else {
            continue;
        };
        let Some(root) = root else {
            continue;
        };
        if relative.is_empty()
            || relative.contains(['\\', ':', '%', '#', '?'])
            || relative.chars().any(char::is_control)
            || relative.split('/').any(|p| {
                p.is_empty() || p == "." || p == ".." || p.trim_end_matches([' ', '.']) != p
            })
        {
            continue;
        }
        let Ok(path) = root.join(relative).canonicalize() else {
            continue;
        };
        if !path.starts_with(root) || !path.is_file() {
            continue;
        }
        let (mime, kind) = match (is_capture, path.extension().and_then(|v| v.to_str())) {
            (true, Some("html")) => ("text/plain; charset=utf-8", "html_source"),
            (false, Some("webp")) => ("image/webp", "image"),
            (false, Some("png")) => ("image/png", "image"),
            (false, Some("jpg" | "jpeg")) => ("image/jpeg", "image"),
            (false, Some("mp4")) => ("video/mp4", "video"),
            (false, Some("json")) => ("application/json", "evidence"),
            _ => continue,
        };
        let Ok(meta) = path.metadata() else {
            continue;
        };
        let id = format!("{:x}", Sha256::digest(format!("{day}\0{key}\0{dest}")));
        if !found.iter().any(|r| r.id == id) {
            found.push(Asset {
                id,
                label: label.trim().to_owned(),
                path,
                mime,
                kind,
                bytes: meta.len(),
            });
        }
    }
    found
}

pub(crate) fn links(docs: &Path, day: &str, key: &str, body: &Value) -> Value {
    let rows = registered(docs, day, key, body.as_str().unwrap_or(""));
    json!(rows
        .into_iter()
        .map(|r| json!({"label":r.label,
        "href":format!("/api/days/{day}/writer-assets/{key}/{}",r.id),
        "kind":r.kind,"content_type":r.mime,"bytes":r.bytes}))
        .collect::<Vec<_>>())
}

pub async fn read(
    State(app): State<Arc<App>>,
    Route((day, key, id)): Route<(String, String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &headers)?;
    valid_day(&day)?;
    let missing = || invalid(StatusCode::NOT_FOUND, "没有这项已登记的写手原件");
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(missing());
    }
    let conn = connection(&app.db)?;
    let source = writing_source::resolve(&conn, &app.docs, &day, &key)?.ok_or_else(missing)?;
    let asset = registered(&app.docs, &day, &key, source["body"].as_str().unwrap_or(""))
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(missing)?;
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, asset.mime)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; sandbox",
        )
        .header(header::CACHE_CONTROL, "no-store");
    let span = if asset.kind == "video" {
        response = response.header(header::ACCEPT_RANGES, "bytes");
        if let Some(requested) = headers.get(header::RANGE) {
            let range = requested
                .to_str()
                .ok()
                .and_then(|s| parse_range(s, asset.bytes));
            let Some((start, end)) = range else {
                return Ok(response
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{}", asset.bytes))
                    .body(Body::empty())
                    .map_err(anyhow::Error::from)?);
            };
            response = response.status(StatusCode::PARTIAL_CONTENT).header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{}", asset.bytes),
            );
            Some((start, end))
        } else {
            None
        }
    } else {
        None
    };
    let (start, len) = span.map_or((0, asset.bytes), |(start, end)| (start, end - start + 1));
    if len > MAX_READ {
        return Err(invalid(
            StatusCode::PAYLOAD_TOO_LARGE,
            "原件较大，可通过视频分段读取或直接查看本机原件",
        ));
    }
    let mut file = fs::File::open(&asset.path).map_err(|_| missing())?;
    if file.metadata().map_err(|_| missing())?.len() != asset.bytes {
        return Err(missing());
    }
    let mut data = vec![0; len as usize];
    file.seek(SeekFrom::Start(start))
        .and_then(|_| file.read_exact(&mut data))
        .map_err(|_| missing())?;
    Ok(response
        .header(header::CONTENT_LENGTH, len)
        .body(Body::from(data))
        .map_err(anyhow::Error::from)?)
}

fn parse_range(request: &str, len: u64) -> Option<(u64, u64)> {
    let (start, end) = request.strip_prefix("bytes=")?.split_once('-')?;
    if len == 0 {
        return None;
    }
    if start.is_empty() {
        let n = end.parse::<u64>().ok()?.min(len);
        return (n > 0).then_some((len - n, len - 1));
    }
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        len - 1
    } else {
        end.parse::<u64>().ok()?.min(len - 1)
    };
    (start <= end).then_some((start, end))
}
