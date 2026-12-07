use crate::{connection, invalid, same_host, valid_day, ApiResult, App};
use anyhow::Result;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

#[path="x_post_relation.rs"]
pub(crate) mod post_relation;

pub const MAX_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS local_media (
        day TEXT NOT NULL,fact TEXT NOT NULL,id TEXT NOT NULL,mime TEXT NOT NULL,bytes BLOB NOT NULL,
        PRIMARY KEY(day,fact,id));
      CREATE TABLE IF NOT EXISTS draft_layouts (
        day TEXT NOT NULL,fact TEXT NOT NULL,channel TEXT NOT NULL,rev INTEGER NOT NULL,body TEXT NOT NULL,
        PRIMARY KEY(day,fact,channel,rev),FOREIGN KEY(day,fact,channel,rev) REFERENCES draft_versions(day,fact,channel,rev));")?;
    Ok(())
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Layout {
    cover: Option<String>,
    images: Vec<Placement>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    post_relation: Option<post_relation::Relation>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Placement {
    media: String,
    after: usize,
    alt: String,
}

impl Layout {
    pub(crate) fn media_ids(&self) -> impl Iterator<Item = &str> {
        self.cover
            .iter()
            .map(String::as_str)
            .chain(self.images.iter().map(|p| p.media.as_str()))
    }
    pub(crate) fn short_ids(&self) -> ApiResult<Vec<&str>> {
        let ids=self.media_ids().collect::<Vec<_>>();
        if ids.len()>4||ids.iter().enumerate().any(|(i,id)|ids[..i].contains(id)) {
            return Err(invalid(StatusCode::BAD_REQUEST,"短帖最多四张图，同一张不能重复"));
        }
        Ok(ids)
    }
    pub(crate) fn from_short_attachments(input:&Value)->ApiResult<Value> {
        let ids:Vec<String>=serde_json::from_value(input.clone()).map_err(|_|invalid(StatusCode::BAD_REQUEST,"附件须按顺序填写本选题的图片 ID"))?;
        let mut ids=ids.into_iter();
        let layout=Self {cover:ids.next(),images:ids.map(|media|Placement{media,after:0,alt:String::new()}).collect(),post_relation:None};
        layout.short_ids()?;
        serde_json::to_value(layout).map_err(|e|anyhow::Error::from(e).into())
    }
    pub(crate) fn empty(&self) -> bool {
        self.cover.is_none() && self.images.is_empty()
    }
    pub(crate) fn has_revision_content(&self)->bool{!self.empty()||self.post_relation.is_some()}
    pub(crate) fn post_relation(&self)->Option<&post_relation::Relation>{self.post_relation.as_ref()}
    pub(crate) fn read(
        db: &Connection,
        day: &str,
        fact: &str,
        channel: &str,
        rev: i64,
    ) -> Result<Self> {
        let row = db
            .query_row(
                "SELECT body FROM draft_layouts WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4",
                params![day, fact, channel, rev],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(row
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default())
    }
    pub(crate) fn resolve(
        db: &Connection,
        day: &str,
        fact: &str,
        replacement: Option<&Value>,
        old: Self,
        body: &str,
    ) -> ApiResult<Self> {
        let mut layout = match replacement {
            Some(v) => {
                let mut next=serde_json::from_value::<Self>(v.clone())
                    .map_err(|_| invalid(StatusCode::BAD_REQUEST, "封面、配图或帖文关系格式无效"))?;
                if v.get("post_relation").is_none(){next.post_relation=old.post_relation;}
                next
            },
            None => old,
        };
        if let Some(relation)=layout.post_relation.as_mut(){relation.normalize()?;}
        if let Some(relation)=layout.post_relation(){relation.validate_draft(body,layout.media_ids().count())?;}
        let count = body
            .replace("\r\n", "\n")
            .split("\n\n")
            .filter(|s| !s.trim().is_empty())
            .count();
        if layout.images.len() > 24
            || layout.images.windows(2).any(|v| v[0].after > v[1].after)
            || layout
                .images
                .iter()
                .any(|x| x.after > count || x.alt.chars().count() > 300)
        {
            return Err(invalid(
                StatusCode::BAD_REQUEST,
                "请检查配图数量、图序和段落位置",
            ));
        }
        for id in layout
            .cover
            .as_ref()
            .into_iter()
            .chain(layout.images.iter().map(|v| &v.media))
        {
            let exists: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM local_media WHERE day=?1 AND fact=?2 AND id=?3)",
                    params![day, fact, id],
                    |r| r.get(0),
                )
                .map_err(anyhow::Error::from)?;
            if !exists {
                return Err(invalid(
                    StatusCode::BAD_REQUEST,
                    "稿件引用了不属于本选题的本地图片",
                ));
            }
        }
        Ok(layout)
    }
    pub(crate) fn save(
        &self,
        db: &Connection,
        day: &str,
        fact: &str,
        channel: &str,
        rev: i64,
    ) -> Result<()> {
        anyhow::ensure!(channel=="x"||self.post_relation.is_none(),"引用与文章回复关系只能绑定 X 短帖");
        if self.has_revision_content() {
            db.execute(
                "INSERT INTO draft_layouts VALUES (?1,?2,?3,?4,?5)",
                params![day, fact, channel, rev, serde_json::to_string(self)?],
            )?;
        }
        Ok(())
    }
}

fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

pub async fn upload(
    State(app): State<Arc<App>>,
    Path((day, fact)): Path<(String, String)>,
    h: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let ty = image_type(&body)
        .filter(|ty| Some(*ty) == h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()))
        .ok_or_else(|| {
            invalid(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "仅接受 PNG、JPEG 或 WebP 图片",
            )
        })?;
    let db = connection(&app.db)?;
    let source = crate::writing_source::resolve(&db, &app.docs, &day, &fact)?
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "没有对应的事实卡"))?;
    if source["writable"] == false {
        return Err(invalid(
            StatusCode::CONFLICT,
            "该候选当前未就绪，不能添加稿件素材",
        ));
    }
    let id = format!("{:x}", Sha256::digest(&body));
    db.execute(
        "INSERT OR IGNORE INTO local_media VALUES (?1,?2,?3,?4,?5)",
        params![day, fact, id, ty, body.as_ref()],
    )
    .map_err(anyhow::Error::from)?;
    Ok(Json(json!({"id":id,"mime":ty})))
}

pub async fn read_media(
    State(app): State<Arc<App>>,
    Path((day, fact, id)): Path<(String, String, String)>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let row = connection(&app.db)?
        .query_row(
            "SELECT mime,bytes FROM local_media WHERE day=?1 AND fact=?2 AND id=?3",
            params![day, fact, id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .optional()
        .map_err(anyhow::Error::from)?
        .ok_or_else(|| invalid(StatusCode::NOT_FOUND, "未找到本选题的图片"))?;
    Ok((
        [
            (header::CONTENT_TYPE, row.0.as_str()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "private, max-age=86400"),
        ],
        row.1,
    )
        .into_response())
}
