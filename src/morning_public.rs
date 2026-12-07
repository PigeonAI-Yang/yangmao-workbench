use crate::{connection, invalid, public_read, same_host, valid_day, ApiResult, App};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Path as Route, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS morning_public_plan (
        day TEXT PRIMARY KEY,plan TEXT NOT NULL,grant TEXT,hash TEXT NOT NULL,planned INTEGER NOT NULL,
        capture_db TEXT NOT NULL,fixture INTEGER NOT NULL,
        FOREIGN KEY(day) REFERENCES morning_jobs(day));
      CREATE TABLE IF NOT EXISTS morning_public_material (
        day TEXT NOT NULL,id TEXT NOT NULL,source_id TEXT NOT NULL,url TEXT NOT NULL,received_at TEXT NOT NULL,
        sha256 TEXT NOT NULL,bytes INTEGER NOT NULL,
        PRIMARY KEY(day,id), FOREIGN KEY(day) REFERENCES morning_public_plan(day));")?;
    Ok(())
}

pub(crate) fn is_public(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some("public" | "public_fixture" | "public_observation")
    )
}

pub(crate) struct PlanInput {
    raw: Vec<u8>,
    grant: Option<Vec<u8>>,
    hash: String,
    planned: usize,
    fixture: bool,
}
pub(crate) struct Binding {
    plan: PathBuf,
    grant: Option<PathBuf>,
    pub hash: String,
    pub planned: usize,
    capture_db: PathBuf,
    fixture: bool,
}

pub(crate) fn input(
    args: &[String],
    site: &Path,
    db: &Path,
    day: &str,
    fixture: bool,
) -> Result<PlanInput> {
    let raw = fs::read(crate::opt(args, "--public-plan").context("缺公开来源计划")?)?;
    let (hash, planned) = public_read::identity(&raw, fixture, day)?;
    let state = Path::new(".")
        .join("state")
        .canonicalize()?;
    let observation = args.iter().any(|a| a == "--public-observe");
    let grant = if fixture {
        let parent = db.parent().context("夹具需使用 state 下的单独目录")?;
        ensure!(
            parent.starts_with(&state) && parent != state,
            "回环晨班须用 state 下的独立库"
        );
        None
    } else {
        ensure!(
            site == Path::new(".")
                .join("../yangmao-web")
                .canonicalize()?,
            "仅限原采集目录"
        );
        if observation {
            ensure!(
                db.parent()
                    .is_some_and(|p| p.starts_with(&state) && p != state)
                    && planned == 1,
                "实时只读验收只允许在独立库读取单个公开来源"
            );
        } else {
            ensure!(
                db == state.join("ops.sqlite3").canonicalize()?,
                "正式晨班只能使用工程唯一状态库"
            );
        }
        let bytes =
            fs::read(crate::opt(args, "--grant").context("未确认旧端已交接，正式晨班拒绝启动")?)?;
        let g: Value =
            serde_json::from_str(std::str::from_utf8(&bytes)?.trim_start_matches('\u{feff}'))?;
        let today =
            chrono::Utc::now().with_timezone(&chrono::FixedOffset::east_opt(28800).unwrap());
        ensure!(
            today.format("%Y-%m-%d").to_string() == day
                && today.time() >= chrono::NaiveTime::from_hms_opt(7, 30, 0).unwrap()
                && g["date"] == day
                && g["plan_sha256"] == hash
                && g["scope"] == "native-public-static-slice"
                && g["sole_operator"] == true
                && g["morning_owner"]
                    == if observation {
                        "observation"
                    } else {
                        "yangmao-ops"
                    }
                && g["approved_by"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()),
            "授权不匹配本日晨班和原计划"
        );
        if observation {
            let plan: Value =
                serde_json::from_str(std::str::from_utf8(&raw)?.trim_start_matches('\u{feff}'))?;
            let source = &plan["sources"][0];
            let url = source["url"].as_str().context("缺原公开 URL")?;
            let host = url.split('/').nth(2).context("缺来源域名")?;
            let index = site
                .join("docs/operations/sources/official/raw")
                .join(format!("{day}-morning"))
                .join("index.json");
            let basis: Value =
                serde_json::from_str(fs::read_to_string(index)?.trim_start_matches('\u{feff}'))?;
            let rows = basis["by_source"]
                .as_array()
                .context("缺当日原队列已读回执")?;
            ensure!(
                rows.iter().any(|r| r["id"] == source["id"]
                    && r["url"] == url
                    && r["public_read"] == true
                    && r["observation"]["http_status"] == 200
                    && r["observation"]["final_url"] == url
                    && r["observation"]["retry_after"].is_null()),
                "今日原队列未证明该公开源可读"
            );
            ensure!(
                !rows.iter().any(|r| r["url"]
                    .as_str()
                    .and_then(|u| u.split('/').nth(2))
                    .is_some_and(|h| h.eq_ignore_ascii_case(host))
                    && (matches!(
                        r["observation"]["http_status"].as_u64(),
                        Some(401 | 403 | 407 | 429)
                    ) || !r["observation"]["retry_after"].is_null()
                        || r["observation"]["outcome"]
                            .as_str()
                            .is_some_and(|s| matches!(
                                s,
                                "access_denied" | "challenge" | "protected_stop"
                            )))),
                "此域已有访问保护，不做实时验收"
            );
            return Ok(PlanInput {
                raw,
                grant: Some(bytes),
                hash,
                planned,
                fixture,
            });
        }
        let allowed = site.join("docs/operations/runs").join(day).canonicalize()?;
        let proof = Path::new(
            g["legacy_release_receipt"]
                .as_str()
                .context("缺旧端放行回执")?,
        )
        .canonicalize()?;
        ensure!(
            proof.starts_with(allowed) && proof.extension().is_some_and(|s| s == "json"),
            "旧端放行回执不属于同一晨班"
        );
        let release: Value =
            serde_json::from_str(fs::read_to_string(proof)?.trim_start_matches('\u{feff}'))?;
        ensure!(
            release["date"] == day
                && release["workflow"] == "information-morning"
                && release["state"] == "released"
                && release["next_owner"] == "yangmao-ops"
                && release["released_by"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()),
            "旧端仍持有执行权；没有可核对的接班放行"
        );
        Some(bytes)
    };
    Ok(PlanInput {
        raw,
        grant,
        hash,
        planned,
        fixture,
    })
}

fn write_frozen(path: &Path, raw: &[u8]) -> Result<()> {
    if path.exists() {
        ensure!(fs::read(path)? == raw, "原晨班绑定的文件已存在且内容不同");
        return Ok(());
    }
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(raw)?;
    f.sync_all()?;
    Ok(())
}

pub(crate) fn bound(c: &Connection, day: &str) -> Result<Option<Binding>> {
    Ok(c.query_row(
        "SELECT plan,grant,hash,planned,capture_db,fixture FROM morning_public_plan WHERE day=?1",
        [day],
        |r| {
            Ok(Binding {
                plan: r.get::<_, String>(0)?.into(),
                grant: r.get::<_, Option<String>>(1)?.map(PathBuf::from),
                hash: r.get(2)?,
                planned: r.get(3)?,
                capture_db: r.get::<_, String>(4)?.into(),
                fixture: r.get(5)?,
            })
        },
    )
    .optional()?)
}
pub(crate) fn bind(c: &Connection, day: &str, logdir: &Path, input: &PlanInput) -> Result<()> {
    if let Some(existing) = bound(c, day)? {
        ensure!(
            existing.hash == input.hash
                && existing.fixture == input.fixture
                && existing.planned == input.planned
                && fs::read(existing.plan)? == input.raw,
            "续跑必须沿用本业务日原计划"
        );
        if let (Some(old), Some(new)) = (existing.grant, input.grant.as_ref()) {
            ensure!(fs::read(old)? == *new, "续跑须沿用原晨班静态源授权");
        }
        return Ok(());
    }
    let plan = logdir.join("public-plan.json");
    write_frozen(&plan, &input.raw)?;
    let grant = if let Some(raw) = input.grant.as_ref() {
        let path = logdir.join("public-grant.json");
        write_frozen(&path, raw)?;
        Some(path)
    } else {
        None
    };
    c.execute(
        "INSERT INTO morning_public_plan VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            day,
            plan.to_str(),
            grant.as_deref().and_then(Path::to_str),
            input.hash,
            input.planned,
            logdir.join("public.sqlite3").to_str(),
            input.fixture
        ],
    )?;
    Ok(())
}

impl Binding {
    fn args(&self, inspect: bool, limit: Option<&str>) -> Result<Vec<String>> {
        ensure!(
            format!("{:x}", Sha256::digest(fs::read(&self.plan)?)) == self.hash,
            "冻结的来源计划已变化"
        );
        let p = |path: &Path| {
            path.to_str()
                .map(str::to_owned)
                .context("公开读取文件路径编码无效")
        };
        let mut r = vec!["public-read".to_owned()];
        if inspect {
            r.push("status".into());
        }
        r.extend([
            "--plan".into(),
            p(&self.plan)?,
            "--db".into(),
            p(&self.capture_db)?,
        ]);
        if self.fixture {
            r.push("--fixture".into());
        }
        if let Some(grant) = self.grant.as_ref() {
            r.extend(["--grant".into(), p(grant)?]);
        }
        if let Some(n) = limit {
            r.extend(["--limit".into(), n.into()]);
        }
        Ok(r)
    }
    pub(crate) fn capture_status(&self) -> Result<Value> {
        public_read::run(&self.args(true, None)?)
    }
    pub(crate) fn has_remaining(&self) -> Result<bool> {
        if !self.capture_db.is_file() {
            return Ok(true);
        }
        let data = self.capture_status()?;
        let records = data["records"].as_array().context("缺原读取游标")?;
        Ok(records.len() < self.planned || records.iter().any(|r| r["state"] == "in_flight"))
    }
    pub(crate) fn verify_receipt(&self, day: &str, attempt: i64, path: &Path) -> bool {
        fs::read(path)
            .ok()
            .as_deref()
            .and_then(|s| serde_json::from_slice::<Value>(s).ok())
            .is_some_and(|r| {
                r["day"] == day
                    && r["attempt"] == attempt
                    && r["plan_sha256"] == self.hash
                    && r["result"] == "partial"
                    && r["scope"] == "native-public-static-slice"
                    && r["fixture"] == self.fixture
            })
    }
}

pub(crate) fn execute(db: &Path, args: &[String], day: &str) -> Result<Value> {
    let c = connection(db)?;
    let row = crate::jobs::view(&c, day)?;
    let attempt = row["attempt"].as_i64().context("缺本次尝试")?;
    ensure!(
        is_public(&row["mode"])
            && row["state"] == "running"
            && crate::opt(args, "--ticket") == Some(format!("{day}:{attempt}").as_str()),
        "缺同日同尝试的晨班领取记录"
    );
    let binding = bound(&c, day)?.context("未绑定公开来源原计划")?;
    let result = public_read::run_with(
        &binding.args(false, crate::opt(args, "--public-limit"))?,
        |item| {
            let id = format!("{:x}", Sha256::digest(item.id.as_bytes()));
            c.execute(
                "INSERT OR IGNORE INTO morning_public_material VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    day,
                    id,
                    item.id,
                    item.url,
                    item.received_at,
                    item.digest,
                    item.bytes
                ],
            )?;
            Ok(())
        },
    )?;
    let records = result["records"].as_array().context("缺逐源记录")?;
    let captured = records.iter().filter(|r| r["state"] == "captured").count();
    let proof = json!({"day":day,"attempt":attempt,"plan_sha256":binding.hash,"fixture":binding.fixture,"mode":row["mode"],
        "scope":"native-public-static-slice","result":"partial","complete":false,
        "slice":{"planned":binding.planned,"captured":captured,"observed":records.len(),"records":records},
        "unmigrated":["X 六列表","Linux DO 与 V2EX","W1 其余读取路径","W2 常规社区"]});
    let path = Path::new(row["evidence"].as_str().context("缺晨班收据路径")?);
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?;
    f.write_all(&serde_json::to_vec_pretty(&proof)?)?;
    f.sync_all()?;
    Ok(proof)
}
pub(crate) fn materials(c: &Connection, day: &str) -> Result<Vec<Value>> {
    let mut q=c.prepare("SELECT m.id,source_id,url,received_at,sha256,bytes,p.fixture
      FROM morning_public_material m JOIN morning_public_plan p USING(day) WHERE m.day=?1 ORDER BY received_at,m.id")?;
    let rows=q.query_map([day],|r|Ok(json!({"id":r.get::<_,String>(0)?,"source":r.get::<_,String>(1)?,"url":r.get::<_,String>(2)?,
        "received_at":r.get::<_,String>(3)?,"sha256":r.get::<_,String>(4)?,"bytes":r.get::<_,usize>(5)?,"fixture":r.get::<_,bool>(6)?,
        "status":"原件待核"})))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

#[derive(serde::Deserialize)]
pub(crate) struct MaterialQuery {
    representation: Option<MaterialRepresentation>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all="snake_case")]
enum MaterialRepresentation { Text, Original }

pub async fn raw(
    State(app): State<Arc<App>>,
    Route((day, id)): Route<(String, String)>,
    Query(query): Query<MaterialQuery>,
    h: HeaderMap,
) -> ApiResult<Response> {
    same_host(&app, &h)?;
    valid_day(&day)?;
    let c = connection(&app.db)?;
    if let Some((raw,original_sha,encoding)) = crate::morning_w1::raw(&c, &day, &id)? {
        if crate::morning_w1::sha(&raw)!=original_sha {
            return Err(invalid(StatusCode::CONFLICT,"W1 原件摘要不匹配"));
        }
        let mut response=if matches!(query.representation,Some(MaterialRepresentation::Original)) {
            ([(header::CONTENT_TYPE,"application/octet-stream"),(header::CONTENT_DISPOSITION,"attachment")],raw)
                .into_response()
        }else{
            let text=public_read::w1_text(&raw,encoding.as_deref()).map_err(|e|invalid(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,&format!("{e:#}；可用 ?representation=original 获取原件字节")))?;
            ([(header::CONTENT_TYPE,"text/plain; charset=utf-8")],text.as_bytes().to_vec()).into_response()
        };
        let headers=response.headers_mut();
        headers.insert(header::X_CONTENT_TYPE_OPTIONS,axum::http::HeaderValue::from_static("nosniff"));
        headers.insert(header::CONTENT_SECURITY_POLICY,axum::http::HeaderValue::from_static("default-src 'none'; sandbox"));
        headers.insert("x-yangmao-original-sha256",original_sha.parse().map_err(anyhow::Error::from)?);
        return Ok(response);
    }
    if let Some(raw) = crate::morning_x::raw(&c, &day, &id)? {
        return Ok((
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            raw,
        )
            .into_response());
    }
    if let Some(raw) = crate::morning_round::raw(&c, &day, &id)? {
        return Ok((
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            raw,
        )
            .into_response());
    }
    let missing = || invalid(StatusCode::NOT_FOUND, "未找到本次晨班保存的原件");
    let bind = bound(&c, &day)?.ok_or_else(missing)?;
    let row = c
        .query_row(
            "SELECT source_id,sha256 FROM morning_public_material WHERE day=?1 AND id=?2",
            params![day, id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(anyhow::Error::from)?
        .ok_or_else(missing)?;
    let data = public_read::raw_material(&bind.capture_db, &row.0)?.ok_or_else(missing)?;
    if format!("{:x}", Sha256::digest(&data)) != row.1 {
        return Err(invalid(StatusCode::CONFLICT, "原件摘要不匹配"));
    }
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        data,
    )
        .into_response())
}
