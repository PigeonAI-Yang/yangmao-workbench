use super::*;

pub(super) const ID: &str = "yangmao.report.snapshot-coverage";
const SCHEMA: &str = "yangmao.report.snapshot-coverage.v1";
const V1_MANIFEST: &[u8] =
    include_bytes!("../../plugins/yangmao.report.snapshot-coverage/1.0.0/plugin.json");
const V1_REPORT: &[u8] =
    include_bytes!("../../plugins/yangmao.report.snapshot-coverage/1.0.0/report.json");
const V11_MANIFEST: &[u8] =
    include_bytes!("../../plugins/yangmao.report.snapshot-coverage/1.1.0/plugin.json");
const V11_REPORT: &[u8] =
    include_bytes!("../../plugins/yangmao.report.snapshot-coverage/1.1.0/report.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReportSpec {
    schema_version: u32,
    title: String,
    max_dates: u32,
}

pub(super) fn verify_contents(m: &Manifest, bytes: &[u8]) -> Result<()> {
    ensure!(
        approved(m)? == bytes,
        "report.json 与宿主批准的发行内容不一致"
    );
    Ok(())
}
fn approved(m: &Manifest) -> Result<&'static [u8]> {
    let (manifest, spec) = match m.version.as_str() {
        "1.0.0" => (V1_MANIFEST, V1_REPORT),
        "1.1.0" => (V11_MANIFEST, V11_REPORT),
        _ => bail!("此报告版本未经宿主批准"),
    };
    let approved: Manifest = serde_json::from_slice(manifest)?;
    ensure!(&approved == m, "报告 manifest 不符合宿主批准的版本");
    Ok(spec)
}
pub(super) fn check(app: &App, m: &Manifest, root: &FsPath) -> Result<()> {
    let spec = approved(m)?;
    let file = contained(&app.plugin_root, &root.join("report.json"), false)?;
    let mut bytes = Vec::new();
    fs::File::open(&file)
        .context("预置发行目录缺少 report.json")?
        .take(spec.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes == spec, "report.json 与宿主批准的发行内容不一致");
    Ok(())
}

fn view(app: &App, m: &Manifest, spec: ReportSpec) -> Result<Value> {
    let c = Connection::open_with_flags(&app.db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut s = c.prepare("SELECT day FROM snapshots ORDER BY day DESC LIMIT ?")?;
    let dates = s
        .query_map([spec.max_dates], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"schema_version":SCHEMA,"plugin_id":ID,"version":m.version,"title":spec.title,
        "max_dates":spec.max_dates,"date_count":dates.len(),"dates":dates}),
    )
}

fn resolve(app: &App) -> ApiResult<(Manifest, ReportSpec)> {
    let c = Connection::open_with_flags(&app.db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let record: Option<(String, String)> = c
        .query_row("SELECT manifest,state FROM plugins WHERE id=?", [ID], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let (raw, state) = record.ok_or_else(|| invalid(StatusCode::NOT_FOUND, "报告插件未安装"))?;
    if state != "enabled" {
        return Err(invalid(StatusCode::CONFLICT, "报告插件已停用"));
    }
    let m: Manifest = serde_json::from_str(&raw)?;
    release(app, &m).map_err(|e| fail(StatusCode::SERVICE_UNAVAILABLE, e))?;
    let spec: ReportSpec = serde_json::from_slice(approved(&m)?)?;
    if spec.schema_version != 1 || !(1..=31).contains(&spec.max_dates) {
        return Err(invalid(
            StatusCode::SERVICE_UNAVAILABLE,
            "宿主批准的报告定义无效",
        ));
    }
    Ok((m, spec))
}

pub(crate) async fn read(State(app): State<Arc<App>>, h: HeaderMap) -> ApiResult<Json<Value>> {
    same_host(&app, &h)?;
    block(move || {
        let _guard = app
            .plugin_runtime
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("插件监护不可用"))?;
        let (m, spec) = resolve(&app)?;
        Ok(Json(view(&app, &m, spec)?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Save {}

pub(crate) async fn save(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Json(_): Json<Save>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    same_host(&app, &h)?;
    block(move || {
        let _guard = app
            .plugin_runtime
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("插件监护不可用"))?;
        let (m, spec) = resolve(&app)?;
        let report = view(&app, &m, spec)?;
        let dir = contained(
            data(&app),
            &data(&app).join("plugins").join(ID).join("reports"),
            true,
        )?;
        let id = Utc::now()
            .timestamp_nanos_opt()
            .context("无法生成报告编号")?;
        let path = dir.join(format!("coverage-{id}.json"));
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let wrote = serde_json::to_writer(&mut f, &report)
            .map_err(anyhow::Error::from)
            .and_then(|_| Ok(f.sync_all()?));
        drop(f);
        if let Err(e) = wrote {
            let _ = fs::remove_file(&path);
            return Err(e.into());
        }
        Ok((
            StatusCode::CREATED,
            Json(json!({"report_id":id.to_string(),"report":report,"saved_to":path})),
        ))
    })
    .await
}
