use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Package {
    schema_version: u32,
    manifest_base64: String,
    report_base64: String,
}

struct Staged(Option<PathBuf>);
impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            for name in ["plugin.json", "report.json"] {
                let _ = fs::remove_file(path.join(name));
            }
            let _ = fs::remove_dir(path);
        }
    }
}

pub(crate) async fn install_local(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Json(p): Json<Package>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    same_host(&app, &h)?;
    if p.schema_version != 1 {
        return Err(invalid(StatusCode::BAD_REQUEST, "本地发行文件格式不受支持"));
    }
    let decode = |raw: &str| {
        STANDARD
            .decode(raw)
            .map_err(|e| fail(StatusCode::BAD_REQUEST, e))
    };
    let manifest = decode(&p.manifest_base64)?;
    let report = decode(&p.report_base64)?;
    let raw = serde_json::from_slice(&manifest).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    let m = parse(raw)?;
    block(move || {
        let _lock = app
            .plugin_runtime
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("插件监护不可用"))?;
        let mut c = connection(&app.db)?;
        if records(&c)?.iter().any(|(old, _)| old.id == m.id) {
            audit(
                &c,
                &m.id,
                "install",
                None,
                Some(&m.version),
                "blocked",
                Some("插件已登记"),
            )?;
            return Err(invalid(StatusCode::CONFLICT, "插件已登记"));
        }
        if let Err(e) = snapshot_report::verify_contents(&m, &report) {
            audit(
                &c,
                &m.id,
                "install",
                None,
                Some(&m.version),
                "blocked",
                Some(&e.to_string()),
            )?;
            return Err(fail(StatusCode::BAD_REQUEST, e));
        }
        let parent = app.plugin_root.parent().context("发行目录缺少父目录")?;
        let base = contained(parent, &app.plugin_root, true)?;
        let dir = contained(&base, &base.join(snapshot_report::ID), true)?;
        let target = contained(&base, &dir.join(&m.version), false)?;
        let mut staged = None;
        if target.exists() {
            release(&app, &m).map_err(|e| fail(StatusCode::CONFLICT, e))?;
        } else {
            let path = dir.join(format!(
                ".incoming-{}",
                Utc::now()
                    .timestamp_nanos_opt()
                    .context("无法生成安装编号")?
            ));
            fs::create_dir(&path)?;
            let slot = Staged(Some(path.clone()));
            for (name, bytes) in [
                ("plugin.json", manifest.as_slice()),
                ("report.json", report.as_slice()),
            ] {
                let mut f = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(path.join(name))?;
                f.write_all(bytes)?;
                f.sync_all()?;
            }
            fs::rename(&path, &target).context("目标发行目录已存在或不可写")?;
            drop(slot);
            staged = Some(Staged(Some(target.clone())));
        }
        let tx = c.transaction()?;
        insert(&tx, &m, &target)?;
        tx.commit()?;
        if let Some(mut files) = staged {
            // Committed files are owned by the plugin registration.
            files.0 = None;
        }
        Ok((
            StatusCode::CREATED,
            Json(json!({"id":m.id,"version":m.version,"state":"disabled","plugin":m})),
        ))
    })
    .await
}
