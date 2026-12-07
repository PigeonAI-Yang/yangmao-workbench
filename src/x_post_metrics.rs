// ===== X 已确认自有帖后台指标只读回采 =====
// 站主授权:现有账号、现有 X 权限,定时回采入工作台,只读。
// 服务对象:browser_extension_jobs 已 confirmed 的自有帖——作者与
// permalink 在出单时双重锁定,扩展按锁定的地址只读读取,绝不从
// 时间线挑选或猜测。曝光等指标按实际来源标明(作者可见 analytics
// 链接/详情页),取不到后台数据如实记录原因,绝不用公开统计冒充后台。
// 不采首页/时间线(关注停点所涉),不做任何写平台动作。
use crate::{invalid, ApiResult, App};
use axum::{extract::State, http::{HeaderMap, StatusCode}, Json};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::Arc;

fn no(m: &str) -> crate::ApiError { invalid(StatusCode::CONFLICT, m) }

pub(crate) fn schema(c: &Connection) -> anyhow::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS x_post_metrics_jobs(
          id INTEGER PRIMARY KEY,
          post_job INTEGER NOT NULL,
          permalink TEXT NOT NULL,
          status_id TEXT NOT NULL,
          actor TEXT NOT NULL,
          packet TEXT NOT NULL,
          state TEXT NOT NULL,
          target_at TEXT NOT NULL,
          deadline TEXT NOT NULL,
          granted_at TEXT NOT NULL,
          claimed_at TEXT,
          lease TEXT,
          receipt TEXT,
          finished_at TEXT
        );
        CREATE UNIQUE INDEX IF NOT EXISTS x_post_metrics_unique
          ON x_post_metrics_jobs(post_job, target_at);
        CREATE INDEX IF NOT EXISTS x_post_metrics_active
          ON x_post_metrics_jobs(state, deadline);",
    )?;
    Ok(())
}

// 已确认自有帖盘点:confirmed 且回执携带精确 permalink 与原帖作者。
// permalink 解析严格——只有 x.com/<account>/status/<id> 的完整形态
// 才算数,截断、变形、转交链接一律不进候选。
fn confirmed_posts(c: &Connection) -> anyhow::Result<Vec<Value>> {
    let mut stmt = c.prepare(
        "SELECT id, task, receipt FROM browser_extension_jobs
         WHERE purpose='publish' AND state='confirmed' ORDER BY id",
    )?;
    let mut posts = Vec::new();
    for row in stmt.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?))
    })? {
        let (id, task, receipt) = row?;
        let Some(receipt) = receipt else { continue };
        let Ok(rec) = serde_json::from_str::<Value>(&receipt) else { continue };
        let Some(permalink) = rec["permalink"].as_str() else { continue };
        let Some(caps) = parse_permalink(permalink, "@example_workbench_account") else { continue };
        posts.push(json!({
            "job": id, "task": task, "permalink": permalink,
            "status_id": caps, "published_at": rec["published_at"],
        }));
    }
    Ok(posts)
}

fn parse_permalink(url: &str, account: &str) -> Option<String> {
    let re = regex_lite(url);
    let handle = account.trim_start_matches('@');
    if re.0 != handle { return None }
    Some(re.1)
}

// 手写解析避免引 regex 依赖:https://x.com/<handle>/status/<15-20 位数字>
fn regex_lite(url: &str) -> (String, String) {
    let prefix = "https://x.com/";
    let Some(rest) = url.strip_prefix(prefix) else { return (String::new(), String::new()) };
    let Some(slash) = rest.find('/') else { return (String::new(), String::new()) };
    let handle = &rest[..slash];
    let tail = &rest[slash + 1..];
    let Some(id) = tail.strip_prefix("status/") else { return (String::new(), String::new()) };
    if id.len() < 15 || id.len() > 20 || !id.chars().all(|c| c.is_ascii_digit()) || id.starts_with('0') {
        return (String::new(), String::new());
    }
    (handle.to_string(), id.to_string())
}

fn freeze_packet(post: &Value) -> Value {
    json!({
        "readonly": true,
        "account": "@example_workbench_account",
        "permalink": post["permalink"],
        "status_id": post["status_id"],
        "post_job": post["job"],
    })
}

pub(crate) async fn apply(State(app): State<Arc<App>>, h: HeaderMap, Json(v): Json<Value>) -> ApiResult<Json<Value>> {
    // 与短帖/名单同构:授单/维护只在工作台页面,领取/交回/可见性允许已配对扩展。
    const EXTENSION_ACTIONS: [&str; 4] = ["next", "claim", "visibility", "finish"];
    let action_field = v["action"].as_str().unwrap_or("");
    if EXTENSION_ACTIONS.contains(&action_field) {
        crate::extension_jobs::host_or_paired(&app, &h)?;
    } else {
        crate::same_host(&app, &h)?;
    }
    let mut c = crate::connection(&app.db)?;
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| anyhow::Error::from(e))?;
    let now = chrono::Utc::now();
    let at = now.to_rfc3339();
    settle_expired(&tx, &at)?;
    let action = v["action"].as_str().unwrap_or("");
    let response = match action {
        "scan" => {
            // 工作台可见的候选盘点:每篇已确认自有帖及其回采状态。
            let posts = confirmed_posts(&tx)?;
            let mut rows = Vec::new();
            for post in &posts {
                let job_id = post["job"].as_i64().unwrap_or(0);
                let mut stmt = tx.prepare(
                    "SELECT id, state, target_at, deadline, receipt FROM x_post_metrics_jobs
                     WHERE post_job=?1 ORDER BY id DESC LIMIT 6",
                ).map_err(|e| anyhow::Error::from(e))?;
                let runs: Vec<Value> = stmt.query_map([job_id], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?, "state": r.get::<_, String>(1)?,
                        "target_at": r.get::<_, String>(2)?, "deadline": r.get::<_, String>(3)?,
                        "receipt": r.get::<_, Option<String>>(4)?.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                    }))
                }).map_err(|e| anyhow::Error::from(e))?.filter_map(|x| x.ok()).collect();
                rows.push(json!({"post": post, "runs": runs}));
            }
            json!({"posts": rows, "channel_enabled": crate::task_admin::dispatch_enabled(&tx, "x-post-metrics").unwrap_or(false)})
        },
        "grant" => {
            // 授单:对已确认自有帖排一次只读回采。目标时间必须在未来,
            // 同一帖同一目标时刻幂等(唯一键),重复授单返回已有单不重复排。
            // 定时节奏没有文献出处,不编造固定间隔;回采时刻由授单指定。
            let post_job = v["post_job"].as_i64().ok_or_else(|| no("缺发布单编号"))?;
            let target = v["target_at"].as_str().unwrap_or("");
            let target_dt = chrono::DateTime::parse_from_rfc3339(target).map_err(|_| no("目标时刻需 RFC3339 带时区"))?.with_timezone(&chrono::Utc);
            if target_dt <= now { return Err(no("目标时刻必须在未来")) }
            let actor = v["actor"].as_str().unwrap_or("").trim();
            if actor.is_empty() || actor.chars().count() > 64 { return Err(no("授单需要办理人")) }
            if !crate::task_admin::dispatch_enabled(&tx, "x-post-metrics").map_err(|e| anyhow::Error::from(e))? {
                return Err(no("X 帖子指标回采车道未开启,未授单"));
            }
            let posts = confirmed_posts(&tx)?;
            let Some(post) = posts.iter().find(|p| p["job"].as_i64() == Some(post_job)) else {
                return Err(no("该单不是已确认的自有帖或 permalink 不可证,不能回采"));
            };
            let existing: Option<(i64, String)> = tx.query_row(
                "SELECT id, state FROM x_post_metrics_jobs WHERE post_job=?1 AND target_at=?2",
                params![post_job, target_dt.to_rfc3339()], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional().map_err(|e| anyhow::Error::from(e))?;
            if let Some((id, state)) = existing {
                tx.commit().map_err(|e| anyhow::Error::from(e))?;
                return Ok(Json(json!({"ok": true, "idempotent": true, "job_id": id, "state": state,
                    "note": "同一帖同一目标时刻的回采单已存在,未重复排"})));
            }
            // 执行窗:目标时刻起 2 小时。窗口长度是实现选择(同短帖执行窗),
            // 过期结算不补采,与短帖同纪律。
            let deadline = (target_dt + chrono::Duration::hours(2)).to_rfc3339();
            let packet = freeze_packet(post);
            tx.execute(
                "INSERT INTO x_post_metrics_jobs(post_job,permalink,status_id,actor,packet,state,target_at,deadline,granted_at)
                 VALUES(?1,?2,?3,?4,?5,'queued',?6,?7,?8)",
                params![post_job, post["permalink"].as_str().unwrap_or(""), post["status_id"].as_str().unwrap_or(""),
                    actor, packet.to_string(), target_dt.to_rfc3339(), deadline, at],
            ).map_err(|e| anyhow::Error::from(e))?;
            let id = tx.last_insert_rowid();
            json!({"ok": true, "job_id": id, "target_at": target_dt.to_rfc3339(), "deadline": deadline})
        },
        "next" => {
            if !crate::task_admin::dispatch_enabled(&tx, "x-post-metrics").map_err(|e| anyhow::Error::from(e))? {
                json!({"job": null, "channel_enabled": false})
            } else {
                let busy: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM x_post_metrics_jobs WHERE state IN ('claimed','reading') AND julianday(deadline)>julianday(?1))",
                    [at.as_str()], |r| r.get(0),
                ).map_err(|e| anyhow::Error::from(e))?;
                let id: Option<i64> = if busy { None } else {
                    tx.query_row(
                        "SELECT id FROM x_post_metrics_jobs WHERE state='queued' AND julianday(target_at)<=julianday(?1) AND julianday(deadline)>julianday(?1) ORDER BY target_at LIMIT 1",
                        [at.as_str()], |r| r.get(0),
                    ).optional().map_err(|e| anyhow::Error::from(e))?
                };
                match id {
                    Some(id) => json!({"job": {"id": id}}),
                    None => json!({"job": null}),
                }
            }
        },
        "claim" => {
            let id = v["id"].as_i64().ok_or_else(|| no("缺编号"))?;
            if !crate::task_admin::dispatch_enabled(&tx, "x-post-metrics").map_err(|e| anyhow::Error::from(e))? {
                return Err(no("X 帖子指标回采车道已暂停,不能领取"));
            }
            let busy: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM x_post_metrics_jobs WHERE state IN ('claimed','reading') AND id<>?1 AND julianday(deadline)>julianday(?2))",
                params![id, at], |r| r.get(0),
            ).map_err(|e| anyhow::Error::from(e))?;
            if busy { return Err(no("另一篇帖子正在回采,等它交回")) }
            let row: Option<(String, String, String)> = tx.query_row(
                "SELECT packet, target_at, deadline FROM x_post_metrics_jobs WHERE id=?1 AND state='queued' AND julianday(target_at)<=julianday(?2) AND julianday(deadline)>julianday(?2)",
                params![id, at], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).optional().map_err(|e| anyhow::Error::from(e))?;
            let Some((packet, target_at, deadline)) = row else {
                return Err(no("这份回采单不在可领取状态(未到点、已过窗或已被领)"));
            };
            let lease: String = tx.query_row("SELECT lower(hex(randomblob(24)))", [], |r| r.get(0)).map_err(|e| anyhow::Error::from(e))?;
            tx.execute(
                "UPDATE x_post_metrics_jobs SET state='claimed', claimed_at=?1, lease=?2 WHERE id=?3",
                params![at, lease, id],
            ).map_err(|e| anyhow::Error::from(e))?;
            tx.commit().map_err(|e| anyhow::Error::from(e))?;
            let packet_json: Value = serde_json::from_str(&packet).map_err(anyhow::Error::from)?;
            return Ok(Json(json!({"job": {"id": id, "lease": lease, "packet": packet_json,
                "target_at": target_at, "deadline": deadline}})));
        },
        "visibility" => {
            // 可见性:本通道的下一单/在办状态,供扩展决定是否值得开工。
            // 访问停点不阻塞纯本地查询,只如实上报。
            let active: Option<Value> = tx.query_row(
                "SELECT id, state, deadline FROM x_post_metrics_jobs WHERE state IN ('claimed','reading') AND julianday(deadline)>julianday(?1) LIMIT 1",
                [at.as_str()], |r| Ok(json!({"id": r.get::<_, i64>(0)?, "state": r.get::<_, String>(1)?, "deadline": r.get::<_, String>(2)?})),
            ).optional().map_err(|e| anyhow::Error::from(e))?;
            let next_due: Option<String> = tx.query_row(
                "SELECT target_at FROM x_post_metrics_jobs WHERE state='queued' AND julianday(deadline)>julianday(?1) ORDER BY target_at LIMIT 1",
                [at.as_str()], |r| r.get(0),
            ).optional().map_err(|e| anyhow::Error::from(e))?.flatten();
            json!({"channel_enabled": crate::task_admin::dispatch_enabled(&tx, "x-post-metrics").unwrap_or(false),
                "active": active, "next_due_at": next_due})
        },
        "finish" => {
            let id = v["id"].as_i64().ok_or_else(|| no("缺编号"))?;
            let lease = v["lease"].as_str().unwrap_or("");
            let row: Option<(String, String)> = tx.query_row(
                "SELECT state, packet FROM x_post_metrics_jobs WHERE id=?1 AND lease=?2",
                params![id, lease], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional().map_err(|e| anyhow::Error::from(e))?;
            let Some((state, packet)) = row else { return Err(no("回采单或租约不符")) };
            if state == "received" || state == "failed" {
                let receipt: Option<String> = tx.query_row("SELECT receipt FROM x_post_metrics_jobs WHERE id=?1", [id], |r| r.get(0))
                    .optional().map_err(|e| anyhow::Error::from(e))?.flatten();
                tx.commit().map_err(|e| anyhow::Error::from(e))?;
                return Ok(Json(json!({"ok": true, "idempotent": true,
                    "receipt": receipt.and_then(|s| serde_json::from_str::<Value>(&s).ok())})));
            }
            if state != "claimed" && state != "reading" { return Err(no("这份回采单不在交回状态")) }
            let outcome = v["outcome"].as_str().unwrap_or("");
            let packet_json: Value = serde_json::from_str(&packet).map_err(anyhow::Error::from)?;
            match outcome {
                "capture" => {
                    // 捕获账身份核验:permalink/status_id 必须与冻结包逐字一致,
                    // 绝不让错页的读数落到这篇帖的账上。
                    let capture = &v["capture"];
                    if capture.is_null() { return Err(no("缺捕获账")) }
                    let mut mismatches = Vec::new();
                    if capture["permalink"].as_str() != packet_json["permalink"].as_str() {
                        mismatches.push("permalink 与冻结包不符");
                    }
                    if capture["status_id"].as_str() != packet_json["status_id"].as_str() {
                        mismatches.push("status_id 与冻结包不符");
                    }
                    if capture["author"].as_str() != Some("@example_workbench_account") {
                        mismatches.push("作者不符");
                    }
                    if !mismatches.is_empty() {
                        return Err(no(&format!("捕获账身份核验未过:{}", mismatches.join(";"))));
                    }
                    // 指标来源纪律:后台数据(impressions 及详情页指标)只在确实
                    // 读到作者可见入口时入账,并标明来源;读不到必须带原因,绝不
                    // 允许只给公开栏数字却标成后台。
                    let metrics = &capture["metrics"];
                    let impressions = &metrics["impressions"];
                    let impressions_ok = impressions.as_i64().is_some()
                        && metrics["impressions_source"].as_str().map(|s| s.starts_with("analytics")).unwrap_or(false);
                    let impressions_absent_ok = impressions.is_null()
                        && metrics["impressions_unavailable"].as_str().map(|s| !s.is_empty()).unwrap_or(false);
                    if !impressions_ok && !impressions_absent_ok {
                        return Err(no("曝光指标必须要么带来源的后台读数,要么带缺失原因"));
                    }
                    let receipt = json!({
                        "captured_at": at, "outcome": "capture",
                        "metrics": metrics, "evidence": capture["evidence"],
                    });
                    tx.execute(
                        "UPDATE x_post_metrics_jobs SET state='received', receipt=?1, finished_at=?2, lease=NULL WHERE id=?3",
                        params![receipt.to_string(), at, id],
                    ).map_err(|e| anyhow::Error::from(e))?;
                    tx.commit().map_err(|e| anyhow::Error::from(e))?;
                    return Ok(Json(json!({"ok": true, "receipt": receipt})));
                },
                "stop" | "failed" => {
                    let reason = v["reason"].as_str().unwrap_or("unconfirmed");
                    let receipt = json!({"at": at, "outcome": outcome, "reason": reason,
                        "detail": v["detail"]});
                    tx.execute(
                        "UPDATE x_post_metrics_jobs SET state='failed', receipt=?1, finished_at=?2, lease=NULL WHERE id=?3",
                        params![receipt.to_string(), at, id],
                    ).map_err(|e| anyhow::Error::from(e))?;
                    tx.commit().map_err(|e| anyhow::Error::from(e))?;
                    return Ok(Json(json!({"ok": true, "receipt": receipt})));
                },
                _ => return Err(no("结局必须是 capture/stop/failed")),
            }
        },
        _ => return Err(no("未知动作")),
    };
    tx.commit().map_err(|e| anyhow::Error::from(e))?;
    Ok(Json(response))
}

// 届满死单结算:领了没交回且过窗的单转为 undelivered,释放串行位。
// 不补采,与短帖同纪律。
fn settle_expired(tx: &Connection, at: &str) -> ApiResult<()> {
    tx.execute(
        "UPDATE x_post_metrics_jobs SET state='undelivered',
          receipt=json_object('at',?1,'outcome','undelivered','reason','lease_expired_without_delivery'),
          lease=NULL
         WHERE state IN ('claimed','reading') AND receipt IS NULL AND julianday(deadline)<=julianday(?1)",
        [at],
    ).map_err(|e| anyhow::Error::from(e))?;
    Ok(())
}

pub(crate) async fn read(State(app): State<Arc<App>>) -> ApiResult<Json<Value>> {
    let c = crate::connection(&app.db)?;
    let posts = confirmed_posts(&c)?;
    let mut rows = Vec::new();
    for post in &posts {
        let job_id = post["job"].as_i64().unwrap_or(0);
        let mut stmt = c.prepare(
            "SELECT id, state, target_at, receipt, finished_at FROM x_post_metrics_jobs WHERE post_job=?1 ORDER BY id DESC LIMIT 4",
        ).map_err(|e| anyhow::Error::from(e))?;
        let runs: Vec<Value> = stmt.query_map([job_id], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "state": r.get::<_, String>(1)?, "target_at": r.get::<_, String>(2)?,
                "receipt": r.get::<_, Option<String>>(3)?.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                "finished_at": r.get::<_, Option<String>>(4)?}))
        }).map_err(|e| anyhow::Error::from(e))?.filter_map(|x| x.ok()).collect();
        rows.push(json!({"post": post, "runs": runs}));
    }
    Ok(Json(json!({"posts": rows})))
}
