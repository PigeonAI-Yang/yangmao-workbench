use crate::{connection, invalid, layout, review, same_host, valid_day, ApiResult, App};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub async fn read(
    State(app): State<Arc<App>>,
    Path((day, fact, channel, revision)): Path<(String, String, String, i64)>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    if !matches!(channel.as_str(), "x" | "x_article") {
        return Err(invalid(
            StatusCode::BAD_REQUEST,
            "本站稿件仍使用网站后台交付",
        ));
    }
    let db = connection(&app.db)?;
    let tx = db.unchecked_transaction().map_err(anyhow::Error::from)?;
    let key = (day, fact, channel);
    let digest = review::approved_fingerprint(&tx, &key, revision)?;
    let (title, body, _) = review::draft_version(&tx, &key, revision)?;
    let layout = layout::Layout::read(&tx, &key.0, &key.1, &key.2, revision)?;
    let post_relation=layout.post_relation().cloned();
    let ordered_images=(key.2=="x").then(||crate::article_delivery::short_media_manifest(&tx,&key.0,&key.1,&layout)).transpose()?;
    let layout = serde_json::to_value(layout).map_err(anyhow::Error::from)?;
    let src = |id: &str| format!("/api/days/{}/media/{}/{}", key.0, key.1, id);
    let cover = layout["cover"]
        .as_str()
        .map(|id| json!({"id":id,"src":src(id)}));
    let paragraph_source = body.replace("\r\n", "\n");
    let paragraphs: Vec<_> = paragraph_source
        .split("\n\n")
        .filter(|p| !p.trim().is_empty())
        .collect();
    let pictures = layout["images"].as_array().into_iter().flatten();
    let mut blocks = Vec::new();
    for i in 0..=paragraphs.len() {
        if i > 0 {
            blocks.push(json!({"kind":"text","paragraph":i,"text":paragraphs[i-1]}));
        }
        for image in pictures
            .clone()
            .filter(|p| p["after"].as_u64() == Some(i as u64))
        {
            let id = image["media"].as_str().unwrap();
            blocks.push(json!({"kind":"image","after":i,"id":id,"src":src(id),"alt":image["alt"]}));
        }
    }
    let mut result: Value = json!({"day":key.0,"fact":key.1,"channel":key.2,"revision":revision,
        "mode":"local_preview","title":title,"body":body,"fingerprint":digest,"cover":cover,"blocks":blocks});
    if let Some(images)=ordered_images {
        result["media_schema"]=crate::article_delivery::SHORT_MEDIA_SCHEMA.into();
        result["images"]=json!(images);
    }
    if let Some(relation)=post_relation {result["post_relation"]=json!(relation);}
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}
