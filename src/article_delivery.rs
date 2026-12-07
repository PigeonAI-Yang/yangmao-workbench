use crate::{browser_work::DraftAction, invalid, layout, review, ApiResult};
use axum::http::StatusCode;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct Block {
    kind: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    marks: Vec<Mark>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
struct Mark {
    kind: &'static str,
    start: usize,
    end: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    href: Option<String>,
}

fn inline(kind: &'static str, raw: &str) -> Option<Block> {
    let mut text = String::new();
    let mut marks = vec![];
    let mut rest = raw;
    let mut offset = 0;
    while !rest.is_empty() {
        let parsed = if let Some(tail) = rest.strip_prefix("**") {
            let (value, next) = tail.split_once("**")?;
            Some(("strong", value, None, next))
        } else if let Some(tail) = rest.strip_prefix('`') {
            let (value, next) = tail.split_once('`')?;
            Some(("code", value, None, next))
        } else if let Some((value, next)) = rest
            .strip_prefix('*')
            .and_then(|tail| tail.split_once('*'))
            .filter(|(value, _)| {
                !value.starts_with(char::is_whitespace)
                    && !value.ends_with(char::is_whitespace)
                    && !text.ends_with(|ch: char| ch.is_ascii_alphanumeric())
            })
        {
            Some(("em", value, None, next))
        } else if rest.starts_with('[')
            && rest
                .split_once(']')
                .is_some_and(|(_, t)| t.starts_with('('))
        {
            let (value, tail) = rest[1..].split_once("](")?;
            let (url, next) = tail.split_once(')')?;
            let host = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))?
                .split(['/', '#', '?'])
                .next()?;
            if host.is_empty()
                || !host.contains('.')
                || url.contains(['"', '\'', '<', '>', '\\', '(', ')', '@'])
                || url.chars().any(char::is_whitespace)
            {
                return None;
            }
            Some(("link", value, Some(url.to_owned()), next))
        } else {
            None
        };
        if let Some((kind, value, href, next)) = parsed {
            if value.is_empty()
                || value.contains('\n')
                || (kind != "code"
                    && (value.contains("**") || value.contains('`') || value.contains("](")))
            {
                return None;
            }
            let end = offset + value.encode_utf16().count();
            marks.push(Mark {
                kind,
                start: offset,
                end,
                href,
            });
            text.push_str(value);
            offset = end;
            rest = next;
        } else {
            if rest.starts_with("](") {
                return None;
            }
            let ch = rest.chars().next()?;
            text.push(ch);
            offset += ch.len_utf16();
            rest = &rest[ch.len_utf8()..];
        }
    }
    Some(Block { kind, text, marks })
}

fn blocks(body: &str) -> ApiResult<Vec<Block>> {
    let mut out = Vec::new();
    let mut paragraph = Vec::new();
    let error = || {
        invalid(
            StatusCode::CONFLICT,
            "本稿含目前无法保真转换的格式，未写入平台",
        )
    };
    let flush = |out: &mut Vec<Block>, paragraph: &mut Vec<&str>| -> ApiResult<()> {
        if !paragraph.is_empty() {
            out.push(inline("p", &paragraph.join("\n")).ok_or_else(error)?);
            paragraph.clear();
        }
        Ok(())
    };
    for line in body.lines() {
        let text = line.trim();
        if text.is_empty() {
            flush(&mut out, &mut paragraph)?;
            continue;
        }
        let heading = text.bytes().take_while(|&b| b == b'#').count();
        let ordered = text.split_once(". ").filter(|(n, t)| {
            !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && !t.is_empty()
        });
        let interpreted = if heading > 0 {
            let kind = match heading {
                2 => "h2",
                3 => "h3",
                _ => return Err(error()),
            };
            Some((
                kind,
                text[heading..]
                    .strip_prefix(' ')
                    .filter(|s| !s.is_empty())
                    .ok_or_else(error)?,
            ))
        } else if let Some((_, item)) = ordered {
            Some(("ol", item))
        } else if text == "---" {
            Some(("hr", ""))
        } else if let Some(item) = text.strip_prefix("- ") {
            Some(("ul", item))
        } else {
            None
        };
        if text.contains("~~")
            || text.starts_with(['>', '<', '|', '+'])
            || text.starts_with("* ")
            || text.starts_with("```")
            || (line.starts_with(char::is_whitespace) && interpreted.is_some())
        {
            return Err(error());
        }
        if let Some((kind, item)) = interpreted {
            flush(&mut out, &mut paragraph)?;
            out.push(inline(kind, item).ok_or_else(error)?);
        } else {
            paragraph.push(text);
        }
    }
    flush(&mut out, &mut paragraph)?;
    if out.is_empty() || out.len() > 100 || out.iter().any(|b| b.text.chars().count() > 4000) {
        return Err(error());
    }
    Ok(out)
}

pub(crate) struct Pack {
    pub(crate) fact: String,
    pub(crate) revision: i64,
    pub(crate) source_task: i64,
    pub(crate) sequence: i64,
    pub(crate) fingerprint: String,
    pub(crate) title: String,
    pub(crate) blocks: Vec<Block>,
    cover: Option<(String, String, Vec<u8>)>,
    pub(crate) images: Vec<InlineMedia>,
}

pub(crate) struct InlineMedia {
    pub(crate) id: String,
    pub(crate) after: usize,
    mime: String,
    bytes: Vec<u8>,
}

impl Pack {
    pub(crate) fn metadata(&self) -> Value {
        json!({"fact":self.fact,"revision":self.revision,"source_task":self.source_task,"package":self.sequence,
            "fingerprint":self.fingerprint,"title":self.title,"blocks":self.blocks.len(),
            "cover":self.cover.as_ref().map(|(id,_,_)|id),"inline_count":self.images.len()})
    }

    pub(crate) fn input(&self, include_cover: bool) -> Value {
        let cover = self.cover.as_ref().map(|(id, mime, bytes)| {
            json!({"id":id,"mime":mime,
            "data":include_cover.then(|| STANDARD.encode(bytes))})
        });
        json!({"title":self.title,"blocks":self.blocks,"cover":cover,
            "images":self.images.iter().map(|p|json!({"id":p.id,"after":p.after})).collect::<Vec<_>>()})
    }
    pub(crate) fn image_input(&self, index: usize) -> Value {
        let p = &self.images[index];
        json!({"id":p.id,"after":p.after,"mime":p.mime,"data":STANDARD.encode(&p.bytes)})
    }

    pub(crate) fn browser_packet(&self, day: &str) -> Value {
        let href = |id: &str| format!("/api/days/{day}/media/{}/{id}", self.fact);
        let mut packet = self.input(false);
        packet["cover"] = self.cover.as_ref().map(|(id, mime, _)| {
            json!({"id":id,"mime":mime,"href":href(id)})
        }).into();
        packet["images"] = json!(self.images.iter().map(|p|
            json!({"id":p.id,"after":p.after,"mime":p.mime,"href":href(&p.id)}))
            .collect::<Vec<_>>());
        packet
    }
}

pub(crate) fn assignment(
    db: &Connection,
    day: &str,
    task: i64,
    actor: &str,
) -> rusqlite::Result<Option<(i64, i64, String, i64)>> {
    signed_assignment(db, day, task, actor, "x_article", "article")
}

pub(crate) fn signed_assignment(
    db: &Connection,
    day: &str,
    task: i64,
    actor: &str,
    channel: &str,
    author_kind: &str,
) -> rusqlite::Result<Option<(i64, i64, String, i64)>> {
    let mut q = db.prepare(
        "SELECT p.task_id,p.seq,p.fact,p.rev FROM role_work t
        JOIN role_work_packages p ON p.day=t.day AND p.fact=t.fact
        JOIN role_work author ON author.id=p.task_id
        WHERE t.id=?1 AND t.day=?2 AND t.kind='publish' AND t.assignee=?3
        AND author.kind=?4 AND p.channel=?5 AND p.received_by=?3
        AND p.received_at IS NOT NULL AND p.rev=(SELECT max(rev) FROM draft_versions
            WHERE day=p.day AND fact=p.fact AND channel=?5)
        ORDER BY p.task_id,p.seq",
    )?;
    let rows = q
        .query_map(params![task, day, actor, author_kind, channel], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(if let [one] = rows.as_slice() {
        Some(one.clone())
    } else {
        None
    })
}

fn short_source(
    db: &Connection,
    day: &str,
    task: i64,
    actor: &str,
) -> ApiResult<(Value,layout::Layout)> {
    let Some((source, sequence, fact, revision)) =
        signed_assignment(db, day, task, actor, "x", "short").map_err(anyhow::Error::from)?
    else {
        return Err(conflict("请先签收本选题唯一一份当前 X 短帖稿图包"));
    };
    let key = (day.to_owned(), fact.clone(), "x".into());
    let fingerprint = review::approved_fingerprint(db, &key, revision)?;
    let (_, body, _) = review::draft_version(db, &key, revision)?;
    let layout =
        layout::Layout::read(db, day, &fact, "x", revision).map_err(anyhow::Error::from)?;
    if body.trim().is_empty() || body.chars().count() > 10_000 {
        return Err(conflict("短帖正文必须可核对"));
    }
    Ok((json!({"body":body.trim(),"fact":fact,"source_task":source,"package":sequence,
        "revision":revision,"fingerprint":fingerprint}),layout))
}

const SHORT_IMAGE_BYTES:usize=4*1024*1024;

fn short_image(db:&Connection,day:&str,fact:&str,id:&str,limit:usize)->ApiResult<(String,Vec<u8>)>{
    let (mime,bytes):(String,Vec<u8>)=db.query_row(
        "SELECT mime,bytes FROM local_media WHERE day=?1 AND fact=?2 AND id=?3",
        params![day,fact,id],|r|Ok((r.get(0)?,r.get(1)?)))
        .optional().map_err(anyhow::Error::from)?.ok_or_else(||conflict("短帖审定图已找不到"))?;
    if !matches!(mime.as_str(),"image/webp"|"image/jpeg"|"image/png")||bytes.len()>limit||
        format!("{:x}",Sha256::digest(&bytes))!=id{
        return Err(conflict("短帖审定图无法核实"));
    }
    Ok((mime,bytes))
}

pub(crate) const SHORT_MEDIA_SCHEMA:&str="x_short_media_v2";

pub(crate) fn short_media_manifest(db:&Connection,day:&str,fact:&str,layout:&layout::Layout)->ApiResult<Vec<Value>>{
    short_images(db,day,fact,layout,layout::MAX_BYTES)
}

fn short_images(db:&Connection,day:&str,fact:&str,layout:&layout::Layout,limit:usize)->ApiResult<Vec<Value>>{
    layout.short_ids()?.into_iter().enumerate().map(|(i,id)|{
        let (mime,bytes)=short_image(db,day,fact,id,limit)?;
        Ok(json!({"position":i+1,"id":id,"mime":mime,"bytes":bytes.len(),
            "href":format!("/api/days/{day}/media/{fact}/{id}")}))
    }).collect()
}

pub(crate) fn short_package(db:&Connection,day:&str,task:i64,actor:&str)->ApiResult<Value>{
    let (mut pack,layout)=short_source(db,day,task,actor)?;
    if layout.post_relation().is_some(){return Err(conflict("当前执行入口不支持引用帖或文章回复；未放行成普通短帖"));}
    let ids=layout.short_ids()?;
    if ids.len()>1{return Err(conflict("当前执行入口只支持纯文或单图；本稿含多张审定图，未放行"));}
    pack["media"]=if let Some(id)=ids.first(){
        let fact=pack["fact"].as_str().unwrap_or_default();
        let (mime,bytes)=short_image(db,day,fact,id,SHORT_IMAGE_BYTES)?;
        json!({"id":id,"mime":mime,"data":STANDARD.encode(bytes)})
    }else{Value::Null};
    Ok(pack)
}

pub(crate) fn short_package_v2(db:&Connection,day:&str,task:i64,actor:&str)->ApiResult<Value>{
    let (pack,layout)=short_source(db,day,task,actor)?;
    if layout.post_relation().is_some(){return Err(conflict("当前多图执行入口不支持引用帖或文章回复；未放行成普通短帖"));}
    ordered_short(db,day,pack,&layout)
}

pub(crate) fn short_package_with_relation(db:&Connection,day:&str,task:i64,actor:&str,
    expected:&layout::post_relation::Relation)->ApiResult<Value>{
    let (pack,layout)=short_source(db,day,task,actor)?;
    if layout.post_relation()!=Some(expected){return Err(conflict("请按明确的引用或回复目标读取原审定稿包"));}
    let mut pack=ordered_short(db,day,pack,&layout)?;
    pack["post_relation"]=json!(expected);
    Ok(pack)
}

fn ordered_short(db:&Connection,day:&str,mut pack:Value,layout:&layout::Layout)->ApiResult<Value>{
    let fact=pack["fact"].as_str().unwrap_or_default();
    let images=short_images(db,day,fact,layout,SHORT_IMAGE_BYTES)?;
    pack["schema"]=SHORT_MEDIA_SCHEMA.into();
    pack["images"]=json!(images);
    Ok(pack)
}

pub(crate) fn package(db: &Connection, day: &str, task: i64, actor: &str) -> ApiResult<Pack> {
    let fail = |s| invalid(StatusCode::CONFLICT, s);
    let Some((source_task, sequence, fact, revision)) =
        assignment(db, day, task, actor).map_err(anyhow::Error::from)?
    else {
        return Err(fail("请先签收本选题唯一一份当前 X 长文稿图包，未开始装版"));
    };
    let key = (day.to_owned(), fact.clone(), "x_article".to_owned());
    let fingerprint = review::approved_fingerprint(db, &key, revision)?;
    let (title, body, _) = review::draft_version(db, &key, revision)?;
    let layout = serde_json::to_value(layout::Layout::read(db, day, &fact, "x_article", revision)?)
        .map_err(anyhow::Error::from)?;
    let blocks = blocks(&body)?;
    let mut images: Vec<InlineMedia> = vec![];
    for row in layout["images"].as_array().into_iter().flatten() {
        let id = row["media"].as_str().ok_or_else(|| fail("缺审定正文图"))?;
        let after = row["after"]
            .as_u64()
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i > 0 && *i <= blocks.len() && images.last().is_none_or(|p| p.after < *i))
            .ok_or_else(|| fail("正文图位须是各不相同的审定正文块之后"))?;
        let (mime, bytes): (String, Vec<u8>) = db
            .query_row(
                "SELECT mime,bytes FROM local_media WHERE day=?1 AND fact=?2 AND id=?3",
                params![day, fact, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(anyhow::Error::from)?;
        if bytes.len() > 4 * 1024 * 1024
            || !matches!(mime.as_str(), "image/webp" | "image/png" | "image/jpeg")
            || format!("{:x}", Sha256::digest(&bytes)) != id
        {
            return Err(fail("正文图大小或指纹不能核实"));
        }
        images.push(InlineMedia {
            id: id.into(),
            after,
            mime,
            bytes,
        });
    }
    let cover = if let Some(id) = layout["cover"].as_str() {
        let (mime, bytes): (String, Vec<u8>) = db
            .query_row(
                "SELECT mime,bytes FROM local_media WHERE day=?1 AND fact=?2 AND id=?3",
                params![day, fact, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(anyhow::Error::from)?;
        if bytes.len() > 4 * 1024 * 1024
            || !matches!(mime.as_str(), "image/webp" | "image/png" | "image/jpeg")
            || format!("{:x}", Sha256::digest(&bytes)) != id
        {
            return Err(fail("签收封面大小或指纹不能核实，未上传"));
        }
        Some((id.to_owned(), mime, bytes))
    } else {
        None
    };
    Ok(Pack {
        fact,
        revision,
        source_task,
        sequence,
        fingerprint,
        title,
        blocks,
        cover,
        images,
    })
}

const CHANNEL: &str = "x_article";

fn conflict(s: &str) -> crate::ApiError {
    invalid(StatusCode::CONFLICT, s)
}

pub(crate) struct Stage {
    release: Option<String>,
    public_url: Option<String>,
}

pub(crate) fn stage(
    db: &Connection,
    day: &str,
    task: i64,
    object: &str,
    pack: &Pack,
    write: bool,
    action: &DraftAction,
) -> ApiResult<Stage> {
    if (write || matches!(action, DraftAction::AllowSubmit { .. }))
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM x_local_dispatch WHERE day=?1 AND fact=?2
            AND channel='x_article' AND (intent IS NOT NULL OR state='queued'))",
                params![day, pack.fact],
                |r| r.get::<_, bool>(0),
            )
            .map_err(anyhow::Error::from)?
    {
        return Err(conflict("原稿已有到点放行或提交意图，只能沿原记录对账"));
    }
    let row = db
        .query_row(
            "SELECT task,rev,digest,object,attempted_at,release_at,public_url
        FROM firefox_article_work WHERE day=?1 AND fact=?2",
            params![day, pack.fact],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            },
        )
        .optional()
        .map_err(anyhow::Error::from)?;
    let mut anchor = Stage {
        release: None,
        public_url: None,
    };
    if let Some((owner, rev, fingerprint, previous_object, attempted, release, url)) = row {
        if owner != task
            || rev != pack.revision
            || fingerprint != pack.fingerprint
            || previous_object != object
        {
            return Err(conflict("原发稿单已有不同的平台稿或稿版，先对账，不能替换"));
        }
        if matches!(action, DraftAction::Layout { .. }) && attempted.is_some() {
            return Err(conflict("本单已经尝试装版。请核对现有草稿，避免重复写入"));
        }
        if matches!(
            action,
            DraftAction::ResumeLayout { .. } | DraftAction::ApplyCover { .. }
        ) && attempted.is_none()
        {
            return Err(conflict("本单还没有装版记录，请先开始装版"));
        }
        anchor = Stage {
            release,
            public_url: url,
        };
    } else if matches!(
        action,
        DraftAction::ResumeLayout { .. } | DraftAction::ApplyCover { .. }
    ) {
        return Err(conflict("没有可接续的原稿记录"));
    } else if write || matches!(action, DraftAction::AllowSubmit { .. }) {
        db.execute("INSERT INTO firefox_article_work(task,day,fact,rev,digest,object) VALUES(?1,?2,?3,?4,?5,?6)",
            params![task,day,pack.fact,pack.revision,pack.fingerprint,object]).map_err(anyhow::Error::from)?;
    }
    if write || matches!(action, DraftAction::AllowSubmit { .. }) {
        if anchor.release.is_some() || anchor.public_url.is_some() {
            return Err(conflict("该稿已有放行或原帖记录，先对账，不能再次提交"));
        }
        let external:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM manual_x_handoffs
            WHERE day=?1 AND fact=?2 AND channel='x_article' AND (planned_at IS NOT NULL OR post_id IS NOT NULL))",
            params![day,pack.fact],|r|r.get(0)).map_err(anyhow::Error::from)?;
        if external {
            return Err(conflict("本选题已有平台排期或原帖，不能再提交"));
        }
    }
    if matches!(action, DraftAction::Layout { .. }) {
        db.execute(
            "UPDATE firefox_article_work SET attempted_at=?2 WHERE task=?1",
            params![task, Utc::now().to_rfc3339()],
        )
        .map_err(anyhow::Error::from)?;
    }
    if matches!(action, DraftAction::ApplyCover { .. }) {
        if pack.cover.is_none() {
            return Err(conflict("审定稿没有封面"));
        }
        let inserted = db
            .execute(
                "INSERT OR IGNORE INTO firefox_article_cover_attempt(task,at) VALUES(?1,?2)",
                params![task, Utc::now().to_rfc3339()],
            )
            .map_err(anyhow::Error::from)?;
        if inserted != 1 {
            return Err(conflict("本单已发起封面操作，请核对原稿，不能重复上传"));
        }
    }
    if let DraftAction::AllowSubmit {
        account_confirmed,
        cover_confirmed,
        ..
    } = action
    {
        if !account_confirmed || (pack.cover.is_some() && !cover_confirmed) {
            return Err(conflict(
                "请由操作者核实实际账号和封面，并确认本版本获得实发授权",
            ));
        }
    }
    if matches!(action, DraftAction::Reconcile { .. }) && anchor.release.is_none() {
        return Err(conflict("没有该版本的实发放行，不能登记为本单结果"));
    }
    if matches!(action, DraftAction::PreviewLayout { .. })
        && (anchor.release.is_some() || anchor.public_url.is_some())
    {
        return Err(conflict("本单已有放行或原帖，请沿原记录对账"));
    }
    Ok(anchor)
}

pub(crate) fn finish(
    db: &Connection,
    day: &str,
    task: i64,
    actor: &str,
    pack: &Pack,
    action: &DraftAction,
    stage: &Stage,
    public_pack: Option<&Value>,
    result: &mut Value,
) -> ApiResult<()> {
    result["delivery"] = json!({"release_at":stage.release,"public_url":stage.public_url});
    if matches!(action, DraftAction::ApplyCover { .. })
        && result["layout_steps"]["cover"] == "not_dispatched"
    {
        db.execute(
            "DELETE FROM firefox_article_cover_attempt WHERE task=?1",
            [task],
        )
        .map_err(anyhow::Error::from)?;
    }
    if matches!(action, DraftAction::Layout { .. })
        && matches!(
            result["layout"].as_str(),
            Some("wrong_page" | "account_unconfirmed" | "not_matched")
        )
    {
        db.execute("UPDATE firefox_article_work SET attempted_at=NULL WHERE task=?1 AND release_at IS NULL",[task])
            .map_err(anyhow::Error::from)?;
    }
    if matches!(action, DraftAction::AllowSubmit { .. }) {
        if result["layout"] != "page_matches" {
            return Err(conflict("平台可见的稿件或封面与审定版尚未核齐，不能放行"));
        }
        let at = Utc::now().to_rfc3339();
        db.execute("UPDATE firefox_article_work SET release_at=?2,release_actor=?3 WHERE task=?1 AND release_at IS NULL",
            params![task,at,actor]).map_err(anyhow::Error::from)?;
        db.execute("INSERT OR IGNORE INTO manual_x_handoffs(day,fact,channel,rev,digest,prepared_at) VALUES(?1,?2,?3,?4,?5,?6)",
            params![day,pack.fact,CHANNEL,pack.revision,pack.fingerprint,at]).map_err(anyhow::Error::from)?;
        result["delivery"] = json!({"release_at":at,"state":"manual_submit_authorized"});
    }
    if matches!(action, DraftAction::Reconcile { .. }) {
        if let Some(url) = &stage.public_url {
            let same = result["page"]["type"] == "public_article"
                && result["page"]["text_matches"] == true
                && result["page"]["post_id"]
                    .as_str()
                    .is_some_and(|id| url.rsplit('/').next() == Some(id));
            let media = if same {
                public_pack.map(|p| crate::x_dispatch::media_check(&result["page"], p))
            } else {
                None
            };
            result["delivery"] = json!({"release_at":stage.release,"public_url":url,"state":"verified",
                    "public_readback":if same {"same_public_post"}else{"not_observed_this_time"},
                    "public_media":media.unwrap_or_else(||json!({"status":"unknown"}))});
            return Ok(());
        }
        result["delivery"]["state"] = "awaiting_reconciliation".into();
        let page = &result["page"];
        if page["type"] != "public_article"
            || page["text_matches"] != true
            || page["author"] != "example_workbench_account"
        {
            return Ok(());
        }
        let Some(post) = page["post_id"]
            .as_str()
            .filter(|s| (15..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
        else {
            return Ok(());
        };
        let Some(published) = page["published_at"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        else {
            return Ok(());
        };
        let release = DateTime::parse_from_rfc3339(stage.release.as_deref().unwrap())
            .map_err(anyhow::Error::from)?;
        let observed = Utc::now();
        if published < release - chrono::Duration::minutes(2) || published > observed {
            return Ok(());
        }
        let url = format!("https://x.com/example_workbench_account/status/{post}");
        let data = result.to_string();
        let digest = format!("{:x}", Sha256::digest(data.as_bytes()));
        let row=db.execute("UPDATE manual_x_handoffs SET post_id=?6,url=?7,reported_at=?8,observed_at=?8,published_at=?9,
                readback_sha=?10,receipt=?11
                WHERE day=?1 AND fact=?2 AND channel=?3 AND rev=?4 AND digest=?5 AND post_id IS NULL AND planned_at IS NULL",
            params![day,pack.fact,CHANNEL,pack.revision,pack.fingerprint,post,url,observed.to_rfc3339(),published.to_rfc3339(),digest,data])
            .map_err(anyhow::Error::from)?;
        if row != 1 {
            return Err(conflict("已有原帖、排期或稿版冲突，未覆盖回执"));
        }
        db.execute(
            "UPDATE firefox_article_work SET public_url=?2 WHERE task=?1",
            params![task, url],
        )
        .map_err(anyhow::Error::from)?;
        let public_media = public_pack
            .map(|p| crate::x_dispatch::media_check(page, p))
            .unwrap_or_else(|| json!({"status":"unknown"}));
        result["delivery"] = json!({"release_at":stage.release,"public_url":url,"state":"verified",
            "media_check":if !pack.images.is_empty(){"public_inline_identity_pending"}
            else if pack.cover.is_some(){"public_cover_visible_identity_pending"}else{"not_required"},
            "public_media":public_media});
    }
    Ok(())
}
