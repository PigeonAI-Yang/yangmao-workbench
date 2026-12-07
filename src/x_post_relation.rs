use crate::{invalid,review,ApiError,ApiResult};
use axum::http::StatusCode;
use rusqlite::{params,Connection,OpenFlags,OptionalExtension};
use serde::{Deserialize,Serialize};
use serde_json::{json,Value};
use std::{path::Path,time::Duration};

const OWNER:&str="example_workbench_account";

fn bad(s:&str)->ApiError{invalid(StatusCode::BAD_REQUEST,s)}
fn conflict(s:&str)->ApiError{invalid(StatusCode::CONFLICT,s)}
fn sql(e:rusqlite::Error)->ApiError{anyhow::Error::from(e).into()}

#[derive(Clone, Debug, Serialize,Deserialize,PartialEq,Eq)]
#[serde(tag="kind",rename_all="snake_case",deny_unknown_fields)]
pub(crate) enum Relation {
    Quote {target_url:String},
    ArticleReply {parent_url:String,article_url:String},
}

fn post_url(raw:&str)->Option<(String,String)> {
    let (handle,id)=raw.trim().strip_prefix("https://x.com/")?.split_once("/status/")?;
    if !(1..=15).contains(&handle.len())||!handle.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_')||
        !(15..=20).contains(&id.len())||id.starts_with('0')||!id.bytes().all(|b|b.is_ascii_digit()) {return None;}
    let handle=handle.to_ascii_lowercase();
    Some((handle.clone(),format!("https://x.com/{handle}/status/{id}")))
}

fn normalize_url(value:&mut String,owned:bool)->ApiResult<()> {
    let (handle,url)=post_url(value).ok_or_else(||bad("填写 X 原帖的永久链接，不含查询参数或片段"))?;
    if owned&&handle!=OWNER {return Err(bad("文章回复的父帖和长文链接必须属于 @example_workbench_account"));}
    *value=url;
    Ok(())
}

impl Relation {
    pub(crate) fn normalize(&mut self)->ApiResult<()> {
        match self {
            Self::Quote{target_url}=>normalize_url(target_url,false),
            Self::ArticleReply{parent_url,article_url}=>{
                normalize_url(parent_url,true)?;normalize_url(article_url,true)?;
                if parent_url==article_url{return Err(bad("要回复的主帖与正文中的文章链接不能是同一个对象"));}
                Ok(())
            }
        }
    }

    pub(crate) fn validate_draft(&self,body:&str,images:usize)->ApiResult<()> {
        if body.trim().is_empty(){return Err(bad("请填写引用帖或文章回复的正文"));}
        if let Self::ArticleReply{article_url,..}=self {
            let links=body.split(|c:char|c.is_whitespace()||matches!(c,'<'|'>'))
                .filter(|s|s.contains("https://")||s.contains("http://")).collect::<Vec<_>>();
            if links.len()!=1||post_url(links[0]).is_none_or(|(_,url)|url!=*article_url)||images>0{
                return Err(bad("文章回复须为纯文，正文中只放一条与选定文章完全对应的永久链接"));
            }
        }
        Ok(())
    }

    pub(crate) fn result_differs_from_targets(&self,url:&str)->bool {
        match self{
            Self::Quote{target_url}=>url!=target_url,
            Self::ArticleReply{parent_url,article_url}=>url!=parent_url&&url!=article_url,
        }
    }

    pub(crate) fn matches_readback(&self,obs:&Value,url:&str,body:&str)->bool{
        if !self.result_differs_from_targets(url)||obs["clean_text"].as_str()!=Some(body.trim()) {return false;}
        let target=|name:&str|obs[name].as_str().and_then(post_url).map(|(_,url)|url);
        match self{
            Self::Quote{target_url}=>target("quote_target_url").as_deref()==Some(target_url.as_str())&&obs["reply_parent_url"].is_null(),
            Self::ArticleReply{parent_url,article_url}=>target("reply_parent_url").as_deref()==Some(parent_url.as_str())&&
                target("linked_article_url").as_deref()==Some(article_url.as_str())&&obs["quote_target_url"].is_null(),
        }
    }
}

fn archive(root:&Path,relative:&str)->ApiResult<Option<Connection>>{
    if !root.try_exists().map_err(anyhow::Error::from)? {return Ok(None);}
    let root=root.canonicalize().map_err(anyhow::Error::from)?;
    let p=root.join(relative);
    if !p.try_exists().map_err(anyhow::Error::from)? {return Ok(None);}
    if p.canonicalize().map_err(anyhow::Error::from)?!=p||!p.is_file(){return Err(conflict("旧发布原件路径不能重定向"));}
    let c=Connection::open_with_flags(p,OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql)?;
    c.busy_timeout(Duration::from_secs(2)).map_err(sql)?;
    Ok(Some(c))
}

// Match the old confirmed parent and Article pairing; a quote never borrows this proof.
pub(crate) fn article_targets(c:&Connection,reader:&Path,key:&review::Key,rev:i64,rel:&Relation)->ApiResult<Option<Value>>{
    let Relation::ArticleReply{parent_url,article_url}=rel else{return Ok(None);};
    let prior:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM short_schedule_authorizations a
        JOIN draft_layouts l ON l.day=a.day AND l.fact=a.fact AND l.channel='x' AND l.rev=a.rev
        WHERE json_extract(l.body,'$.post_relation.kind')='article_reply' AND json_extract(l.body,'$.post_relation.parent_url')=?1
        AND NOT(a.day=?2 AND a.fact=?3 AND a.rev=?4))",params![parent_url,key.0,key.1,rev],|r|r.get(0)).map_err(sql)?;
    if prior{return Err(conflict("该主帖已有另一条文章回复放行或待核；请核对原记录"));}
    let local_parent:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM manual_x_handoffs h
        LEFT JOIN draft_layouts l USING(day,fact,channel,rev) WHERE h.channel='x' AND h.url=?1 AND h.observed_at IS NOT NULL
        AND h.published_at IS NOT NULL AND h.readback_sha IS NOT NULL AND json_extract(l.body,'$.post_relation.kind') IS NOT 'article_reply'
        UNION ALL SELECT 1 FROM browser_extension_jobs WHERE state='confirmed'
        AND json_extract(receipt,'$.permalink')=?1 AND json_extract(receipt,'$.account')='@example_workbench_account'
        AND json_extract(receipt,'$.published_at') IS NOT NULL AND json_extract(package,'$.post_relation.kind') IS NOT 'article_reply')",
        [parent_url],|r|r.get(0)).map_err(sql)?;
    let local_article:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM manual_x_handoffs WHERE channel='x_article' AND url=?1
        AND observed_at IS NOT NULL AND published_at IS NOT NULL AND readback_sha IS NOT NULL)",[article_url],|r|r.get(0)).map_err(sql)?;
    let mut legacy_parent=false;
    if let Some(old)=archive(reader,".scratch/x_executor.sqlite3")? {
        let original:Option<Option<String>>=old.query_row("SELECT p.article_status_id FROM executor_post t
            LEFT JOIN executor_article_promo p ON p.parent_post_id=t.id
            WHERE t.url=?1 AND t.status='confirmed' AND t.reply_to IS NULL",[parent_url],|r|r.get(0)).optional().map_err(sql)?;
        if let Some(saved)=original {
            let expected=article_url.rsplit('/').next().unwrap_or_default();
            if saved.as_deref()!=Some(expected) {return Err(conflict("旧主帖没有绑定这篇文章的原记录"));}
            let already:bool=old.query_row("SELECT EXISTS(SELECT 1 FROM executor_post WHERE reply_to=?1 AND group_name='article_promo_reply')",
                [parent_url],|r|r.get(0)).map_err(sql)?;
            if already{return Err(conflict("原队列对此主帖已有文章回复记录；只保留原件，不重建"));}
            legacy_parent=true;
        }
    }
    let legacy_article=if local_article {false} else if let Some(old)=archive(reader,"data/x_publish_ledger.db")? {
        old.query_row("SELECT EXISTS(SELECT 1 FROM publish_log WHERE status_url=?1 AND deleted_at IS NULL
            AND (source='x_article' OR kind='article'))",[article_url],|r|r.get::<_,bool>(0)).map_err(sql)?
    }else{false};
    if !(local_parent||legacy_parent)||!(local_article||legacy_article){
        return Err(conflict("缺已确认主帖或已发 Articles 原件，不能把普通短帖或未发布长文用作文章回复目标"));
    }
    Ok(Some(json!({"parent_source":if legacy_parent{"legacy_confirmed_pair"}else{"workbench_public_receipt"},
        "article_source":if local_article{"workbench_public_receipt"}else{"legacy_publication_ledger"}})))
}
