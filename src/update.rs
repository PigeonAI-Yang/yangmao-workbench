use crate::{
    installed::Bundle, installed_version::version, plugin_host::contained, same_host, App,
};
use anyhow::{bail, ensure, Context, Result};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

#[cfg(all(test, windows))]
mod tests;
#[cfg(windows)]
mod windows;

const MANIFEST_LIMIT: u64 = 32 * 1024;
const SETUP_LIMIT: u64 = 1024 * 1024 * 1024;
const GITHUB_RELEASES: &str = "/PigeonAI-Yang/yangmao-workbench/releases/";

fn github_versioned_asset(path: &str, file: &str) -> bool {
    path.strip_prefix(GITHUB_RELEASES)
        .and_then(|rest| rest.strip_prefix("download/v"))
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(tag, name)| version(tag).is_some() && name == file)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Address {
    host: String,
    port: u16,
    path: String,
}
impl Address {
    fn parse(raw: &str) -> Result<Self> {
        let raw = raw
            .strip_prefix("https://")
            .context("更新源必须使用 HTTPS")?;
        let (authority, path) = raw.split_once('/').context("更新 URL 缺少文件路径")?;
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (h, p.parse::<u16>().context("更新 URL 端口无效")?),
            None => (authority, 443),
        };
        ensure!(
            port > 0
                && host.len() <= 253
                && host.split('.').count() >= 2
                && host.split('.').all(|label| !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')),
            "更新 URL 主机无效"
        );
        ensure!(
            path.len() <= 2048
                && path.split('/').all(|p| !p.is_empty()
                    && p != "."
                    && p != ".."
                    && p.bytes().all(
                        |b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
                    )),
            "更新 URL 文件路径无效"
        );
        Ok(Self {
            host: host.to_ascii_lowercase(),
            port,
            path: format!("/{path}"),
        })
    }

    fn public_manifest(&self) -> bool {
        self.host == "github.com"
            && self.port == 443
            && self.path.strip_prefix(GITHUB_RELEASES) == Some("latest/download/latest.json")
    }

    fn public_asset(&self, release: &str) -> bool {
        self.host == "github.com"
            && self.port == 443
            && self.path.strip_prefix(GITHUB_RELEASES)
                == Some(format!("download/v{release}/YangmaoWorkbench-Setup-x64.exe").as_str())
    }

    #[cfg(windows)]
    fn github_redirect(&self, location: &str) -> Option<Self> {
        if self.host != "github.com" || self.port != 443 {
            return None;
        }
        if self.public_manifest() {
            // GitHub resolves /latest/download to a versioned asset in this repository.
            let absolute = if location.starts_with(GITHUB_RELEASES) {
                format!("https://github.com{location}")
            } else {
                location.to_string()
            };
            if let Ok(next) = Self::parse(&absolute) {
                if next.host == self.host
                    && next.port == self.port
                    && github_versioned_asset(&next.path, "latest.json")
                {
                    return Some(next);
                }
            }
        }
        if !(self.public_manifest()
            || github_versioned_asset(&self.path, "latest.json")
            || github_versioned_asset(&self.path, "YangmaoWorkbench-Setup-x64.exe"))
        {
            return None;
        }
        let target = location.strip_prefix("https://release-assets.githubusercontent.com")?;
        let (file, query) = target.split_once('?')?;
        if !file.starts_with("/github-production-release-asset/")
            || Self::parse(&format!(
                "https://release-assets.githubusercontent.com{file}"
            ))
            .is_err()
            || query.is_empty()
            || target.len() > 8192
            || !query.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'-' | b'_' | b'.' | b'~' | b'%' | b'+' | b'=' | b'&' | b'/' | b':'
                    )
            })
        {
            return None;
        }
        Some(Self {
            host: "release-assets.githubusercontent.com".into(),
            port: 443,
            path: target.into(),
        })
    }
}

type Sink<'a> = dyn FnMut(&[u8]) -> Result<()> + 'a;
type Fetch = fn(&Address, &mut Sink<'_>) -> Result<()>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    manifest_url: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload_base64: String,
    signature_base64: String,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    schema_version: u32,
    platform: String,
    version: String,
    setup_url: String,
    size: u64,
    sha256: String,
    #[serde(default)]
    notes: String,
}
#[derive(Clone)]
struct Offer {
    release: Release,
    envelope: Vec<u8>,
    address: Address,
}
struct Source {
    manifest: Address,
    key: Vec<u8>,
    get: Fetch,
}
impl Source {
    #[cfg(windows)]
    fn installed(bundle: &Bundle) -> Result<Option<Self>> {
        let config = contained(&bundle.root, &bundle.root.join("update.json"), false)?;
        if !config.exists() {
            return Ok(None);
        }
        let cfg: Config = serde_json::from_slice(&small_file(&config)?)?;
        let key = STANDARD.decode(
            option_env!("YANGMAO_UPDATE_PUBLIC_KEY_BASE64").context("程序未内置发行更新公钥")?,
        )?;
        ensure!(key.len() == 64, "程序内置的更新公钥无效");
        ensure!(
            version(&bundle.release.version).is_some(),
            "当前安装版版本号无效"
        );
        Ok(Some(Self {
            manifest: Address::parse(&cfg.manifest_url)?,
            key,
            get: windows::get,
        }))
    }
    #[cfg(not(windows))]
    fn installed(_: &Bundle) -> Result<Option<Self>> {
        Ok(None)
    }

    fn accept(&self, envelope: Vec<u8>) -> Result<Offer> {
        ensure!(envelope.len() as u64 <= MANIFEST_LIMIT, "发行清单过大");
        let outer: Envelope = serde_json::from_slice(&envelope)?;
        let payload = STANDARD.decode(outer.payload_base64)?;
        let signature = STANDARD.decode(outer.signature_base64)?;
        #[cfg(windows)]
        ensure!(
            windows::verify(&self.key, &payload, &signature),
            "发行清单签名无效"
        );
        #[cfg(not(windows))]
        {
            let _ = (payload, signature, &self.key);
            bail!("当前平台不能验证更新签名");
        }
        #[cfg(windows)]
        {
            let release: Release = serde_json::from_slice(&payload)?;
            ensure!(
                release.schema_version == 1
                    && release.platform == "windows-x64"
                    && version(&release.version).is_some()
                    && (1..=SETUP_LIMIT).contains(&release.size)
                    && release.sha256.len() == 64
                    && release
                        .sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    && release.notes.len() <= 4096,
                "发行清单内容无效"
            );
            let address = Address::parse(&release.setup_url)?;
            ensure!(
                address.host == self.manifest.host && address.port == self.manifest.port,
                "安装包必须来自同一个 HTTPS 发行源"
            );
            ensure!(
                !self.manifest.public_manifest() || address.public_asset(&release.version),
                "公开发行包必须位于对应版本的 GitHub Release"
            );
            Ok(Offer {
                release,
                envelope,
                address,
            })
        }
    }

    fn check(&self, current: &str) -> Result<Option<Offer>> {
        let mut bytes = vec![];
        (self.get)(&self.manifest, &mut |chunk| {
            ensure!(
                (bytes.len() + chunk.len()) as u64 <= MANIFEST_LIMIT,
                "发行清单过大"
            );
            bytes.extend_from_slice(chunk);
            Ok(())
        })?;
        let offer = self.accept(bytes)?;
        Ok((version(&offer.release.version) > version(current)).then_some(offer))
    }
}
fn small_file(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    File::open(path)?
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MANIFEST_LIMIT, "更新文件过大");
    Ok(bytes)
}

fn staged(bundle: &Bundle, target: &str, create: bool) -> Result<(PathBuf, PathBuf)> {
    ensure!(version(target).is_some(), "无效的更新目标版本");
    let dir = contained(
        &bundle.data,
        &bundle.data.join("updates").join(target),
        create,
    )?;
    Ok((
        contained(&dir, &dir.join("Setup.exe"), false)?,
        contained(&dir, &dir.join("release.json"), false)?,
    ))
}
fn verify_setup(actual: u64, hash: Sha256, release: &Release) -> Result<()> {
    ensure!(
        actual == release.size && format!("{:x}", hash.finalize()) == release.sha256,
        "安装包长度或 SHA-256 与签名清单不符"
    );
    Ok(())
}
fn stage(bundle: &Bundle, source: &Source, offer: &Offer) -> Result<()> {
    let (setup, envelope) = staged(bundle, &offer.release.version, true)?;
    let dir = setup.parent().context("缺少更新缓存目录")?;
    let partial = contained(
        dir,
        &dir.join(format!("Setup-{}.part", std::process::id())),
        false,
    )?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .context("无法创建更新暂存文件")?;
    let result = (|| {
        let mut size = 0;
        let mut hash = Sha256::new();
        (source.get)(&offer.address, &mut |chunk| {
            size += chunk.len() as u64;
            ensure!(size <= offer.release.size, "安装包超过签名清单中的长度");
            hash.update(chunk);
            file.write_all(chunk)?;
            Ok(())
        })?;
        verify_setup(size, hash, &offer.release)?;
        file.sync_all()?;
        drop(file);
        // Only publish a complete, verified installer. The apply process verifies again.
        fs::rename(&partial, setup)?;
        atomic_write(&envelope, &offer.envelope)
    })();
    let _ = fs::remove_file(partial);
    result
}
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let partial = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&partial, path)?;
        Ok(())
    })();
    let _ = fs::remove_file(partial);
    result
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Unconfigured,
    Idle,
    Checking,
    Current,
    Available,
    Downloading,
    Ready,
    Deferred,
    Restarting,
    Error,
}

#[derive(Clone, Serialize)]
struct Issue {
    code: &'static str,
    message: String,
}
impl Issue {
    fn new(code: &'static str, message: impl ToString) -> Self {
        Self {
            code,
            message: message.to_string(),
        }
    }
}
#[derive(Default)]
struct Gate {
    active: usize,
    closing: bool,
}
pub(crate) struct Updater {
    bundle: Bundle,
    source: Option<Source>,
    inner: Mutex<View>,
    gate: Mutex<Gate>,
    exit: Notify,
    desktop: bool,
    rollback: Mutex<Option<String>>,
}
struct View {
    status: Status,
    offer: Option<Offer>,
    error: Option<Issue>,
}
impl Updater {
    pub(crate) fn new(bundle: Bundle, desktop: bool) -> Self {
        let source = if desktop {
            Source::installed(&bundle)
        } else {
            Ok(None)
        };
        Self::with_source(bundle, desktop, source)
    }
    fn with_source(bundle: Bundle, desktop: bool, source: Result<Option<Source>>) -> Self {
        let (source, status, error) = match source {
            Ok(Some(value)) if desktop => (Some(value), Status::Idle, None),
            Ok(_) => (None, Status::Unconfigured, None),
            Err(e) => (None, Status::Error, Some(Issue::new("configuration", e))),
        };
        Self {
            bundle,
            source,
            inner: Mutex::new(View {
                status,
                offer: None,
                error,
            }),
            gate: Mutex::default(),
            exit: Notify::new(),
            desktop,
            rollback: Mutex::default(),
        }
    }
    fn view(&self) -> serde_json::Value {
        let view = self.inner.lock().unwrap();
        let rollback = self
            .desktop
            .then(|| crate::rollback::target(&self.bundle).ok().flatten())
            .flatten();
        serde_json::json!({
            "status":view.status, "current_version":self.bundle.release.version,
            "target":view.offer.as_ref().map(|o| serde_json::json!({
                "version":o.release.version, "size":o.release.size, "notes":o.release.notes,
            })), "error":view.error, "rollback_target":rollback.map(|version| serde_json::json!({"version":version})),
        })
    }
    fn start_check(self: &Arc<Self>) -> Result<(), Issue> {
        let mut view = self.inner.lock().unwrap();
        if self.source.is_none() {
            return if let Some(e) = view.error.clone() {
                Err(e)
            } else {
                Ok(())
            };
        }
        match view.status {
            Status::Checking | Status::Downloading => return Ok(()),
            Status::Restarting => return Err(Issue::new("restarting", "工作台正在重启")),
            _ => (),
        }
        let deferred = (view.status == Status::Deferred)
            .then(|| view.offer.as_ref().unwrap().release.version.clone());
        let ready =
            (view.status == Status::Ready).then(|| view.offer.as_ref().unwrap().release.clone());
        *view = View {
            status: Status::Checking,
            offer: None,
            error: None,
        };
        let updater = self.clone();
        tokio::task::spawn_blocking(move || {
            let checked = updater
                .source
                .as_ref()
                .unwrap()
                .check(&updater.bundle.release.version)
                .and_then(|offer| {
                    let blocked = crate::rollback::suppressed(&updater.bundle)?;
                    Ok(offer.filter(|offer| {
                        version(&offer.release.version) > blocked.as_deref().and_then(version)
                    }))
                });
            let mut view = updater.inner.lock().unwrap();
            *view = match checked {
                Ok(offer) => View {
                    status: match offer.as_ref() {
                        None => Status::Current,
                        Some(o) if deferred.as_ref() == Some(&o.release.version) => {
                            Status::Deferred
                        }
                        Some(o)
                            if ready.as_ref().is_some_and(|cached| {
                                cached.version == o.release.version
                                    && cached.size == o.release.size
                                    && cached.sha256 == o.release.sha256
                            }) =>
                        {
                            Status::Ready
                        }
                        Some(_) => Status::Available,
                    },
                    offer,
                    error: None,
                },
                Err(e) => View {
                    status: Status::Error,
                    offer: None,
                    error: Some(Issue::new("check_failed", e)),
                },
            };
        });
        Ok(())
    }
    fn start_download(self: &Arc<Self>, target: &str) -> Result<(), Issue> {
        let mut view = self.inner.lock().unwrap();
        let offer = matching(
            &view,
            target,
            &[
                Status::Available,
                Status::Deferred,
                Status::Ready,
                Status::Downloading,
                Status::Error,
            ],
        )?
        .clone();
        if matches!(view.status, Status::Ready | Status::Downloading) {
            return Ok(());
        }
        view.status = Status::Downloading;
        view.error = None;
        let updater = self.clone();
        tokio::task::spawn_blocking(move || {
            let downloaded = stage(&updater.bundle, updater.source.as_ref().unwrap(), &offer);
            let mut view = updater.inner.lock().unwrap();
            match downloaded {
                Ok(()) => view.status = Status::Ready,
                Err(e) => {
                    view.status = Status::Error;
                    view.error = Some(Issue::new("download_failed", e));
                }
            }
        });
        Ok(())
    }
    fn later(&self, target: &str) -> Result<(), Issue> {
        let mut view = self.inner.lock().unwrap();
        matching(
            &view,
            target,
            &[Status::Available, Status::Ready, Status::Deferred],
        )?;
        view.status = Status::Deferred;
        Ok(())
    }
    fn restart(
        &self,
        target: &str,
        check_business: impl FnOnce() -> Result<(), Issue>,
    ) -> Result<(), Issue> {
        let mut view = self.inner.lock().unwrap();
        matching(&view, target, &[Status::Ready])?;
        if !self.desktop {
            return Err(Issue::new(
                "desktop_required",
                "请从 Windows 工作台桌面壳操作",
            ));
        }
        let mut gate = self.gate.lock().unwrap();
        if gate.active != 0 {
            return Err(Issue::new("busy", "工作台仍在处理请求，请稍后再确认重启"));
        }
        check_business()?;
        gate.closing = true;
        view.status = Status::Restarting;
        self.exit.notify_one();
        Ok(())
    }
    pub(crate) async fn exit_requested(&self) {
        self.exit.notified().await;
    }
    pub(crate) fn confirmed(&self) -> Option<String> {
        let view = self.inner.lock().unwrap();
        (view.status == Status::Restarting)
            .then(|| view.offer.as_ref().map(|o| o.release.version.clone()))
            .flatten()
    }
    pub(crate) fn confirmed_rollback(&self) -> Option<String> {
        self.rollback.lock().unwrap().clone()
    }
    fn begin_rollback(
        &self,
        selected: &str,
        check_business: impl FnOnce() -> Result<(), Issue>,
    ) -> Result<(), Issue> {
        let mut view = self.inner.lock().unwrap();
        if !self.desktop
            || matches!(
                view.status,
                Status::Checking | Status::Downloading | Status::Restarting
            )
        {
            return Err(Issue::new(
                "rollback_unavailable",
                "请在桌面工作台空闲时回退",
            ));
        }
        let mut gate = self.gate.lock().unwrap();
        if gate.active != 0 {
            return Err(Issue::new("busy", "工作台仍在处理请求，请稍后再确认回退"));
        }
        check_business()?;
        let target = crate::rollback::target(&self.bundle)
            .map_err(|e| Issue::new("rollback_unavailable", e))?;
        if target.as_deref() != Some(selected) {
            return Err(Issue::new(
                "rollback_unavailable",
                "没有与当前数据兼容的已核验旧版",
            ));
        }
        *self.rollback.lock().unwrap() = target;
        gate.closing = true;
        view.status = Status::Restarting;
        view.offer = None;
        self.exit.notify_one();
        Ok(())
    }
}
fn matching<'a>(view: &'a View, target: &str, permitted: &[Status]) -> Result<&'a Offer, Issue> {
    view.offer
        .as_ref()
        .filter(|o| o.release.version == target && permitted.contains(&view.status))
        .ok_or_else(|| {
            Issue::new(
                "version_or_state_changed",
                "更新版本或状态已变化，请刷新后再操作",
            )
        })
}

struct Active(Arc<Updater>);
impl Drop for Active {
    fn drop(&mut self) {
        self.0.gate.lock().unwrap().active -= 1;
    }
}
pub(crate) async fn guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let Some(updater) = app.updater.as_ref().filter(|u| u.desktop) else {
        return next.run(request).await;
    };
    if matches!(
        request.uri().path(),
        "/api/update"
            | "/api/update/check"
            | "/api/update/download"
            | "/api/update/later"
            | "/api/update/restart"
            | "/api/update/rollback"
    ) {
        return next.run(request).await;
    }
    // Static resources and status polling outside the business API do not start work.
    if !request.uri().path().starts_with("/api/") {
        return next.run(request).await;
    }
    let active = {
        let mut gate = updater.gate.lock().unwrap();
        if gate.closing {
            return (StatusCode::SERVICE_UNAVAILABLE, "工作台正在重启").into_response();
        }
        gate.active += 1;
        Active(updater.clone())
    };
    // The request may disconnect while a business handler still has work to finish.
    tokio::spawn(async move {
        let _active = active;
        next.run(request).await
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn business_idle(app: &App) -> Result<(), Issue> {
    if crate::plugin_host::managed_browser_running(app) {
        return Err(Issue::new(
            "browser_busy",
            "Reader 的专用浏览器仍在运行，请先停用 Reader，再确认重启",
        ));
    }
    let pending = (|| -> anyhow::Result<bool> {
        let c = crate::connection(&app.db)?;
        Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM browser_extension_jobs WHERE
            (state='preparing' AND julianday(deadline)>julianday('now')) OR
            (state='unknown' AND receipt IS NULL AND julianday(intent_at)>julianday('now','-2 minutes')))
            OR EXISTS(SELECT 1 FROM article_transport_runs WHERE finished_at IS NULL)", [], |r| r.get(0))?)
    })().map_err(|_| Issue::new("busy_check_failed", "无法确认没有在途业务，请稍后再试"))?;
    if pending {
        return Err(Issue::new(
            "busy",
            "仍有在途浏览器或文章任务，请等待处理完成后再确认重启",
        ));
    }
    Ok(())
}
fn response(app: &App) -> Json<serde_json::Value> {
    Json(app.updater.as_ref().map(|u| u.view()).unwrap_or_else(|| {
        serde_json::json!({
        "status":"unconfigured","current_version":null,"target":null,"error":null,"rollback_target":null
        })
    }))
}
fn failed(status: StatusCode, e: Issue) -> Response {
    (status, Json(serde_json::json!({"error":e}))).into_response()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    version: String,
}

pub(crate) async fn status(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> crate::ApiResult<Json<serde_json::Value>> {
    same_host(&app, &headers)?;
    Ok(response(&app))
}
pub(crate) async fn check(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(_): Json<Empty>,
) -> crate::ApiResult<Response> {
    same_host(&app, &headers)?;
    if let Some(updater) = &app.updater {
        if let Err(e) = updater.start_check() {
            return Ok(failed(StatusCode::CONFLICT, e));
        }
    }
    Ok(response(&app).into_response())
}
fn change(app: &App, method: impl FnOnce(&Arc<Updater>) -> Result<(), Issue>) -> Response {
    match app
        .updater
        .as_ref()
        .ok_or_else(|| Issue::new("unconfigured", "当前工作台没有配置桌面更新"))
        .and_then(method)
    {
        Ok(()) => response(app).into_response(),
        Err(e) => failed(StatusCode::CONFLICT, e),
    }
}
pub(crate) async fn download(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(target): Json<Target>,
) -> crate::ApiResult<Response> {
    same_host(&app, &headers)?;
    Ok(change(&app, |u| u.start_download(&target.version)))
}
pub(crate) async fn later(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(target): Json<Target>,
) -> crate::ApiResult<Response> {
    same_host(&app, &headers)?;
    Ok(change(&app, |u| u.later(&target.version)))
}
pub(crate) async fn restart(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(target): Json<Target>,
) -> crate::ApiResult<Response> {
    same_host(&app, &headers)?;
    Ok(change(&app, |u| {
        u.restart(&target.version, || business_idle(&app))
    }))
}

pub(crate) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/update", get(status))
        .route("/api/update/check", post(check))
        .route("/api/update/download", post(download))
        .route("/api/update/later", post(later))
        .route("/api/update/restart", post(restart))
        .route("/api/update/rollback", post(rollback))
}

async fn rollback(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(target): Json<Target>,
) -> crate::ApiResult<Response> {
    same_host(&app, &headers)?;
    Ok(change(&app, |u| {
        u.begin_rollback(&target.version, || business_idle(&app))
    }))
}

#[cfg(windows)]
fn install_and_activate(
    bundle: &Bundle,
    versions: &Path,
    target: &str,
    source: &Source,
    install: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    ensure!(
        version(target).is_some() && version(target) > version(&bundle.release.version),
        "禁止降级或重装"
    );
    let (setup, envelope) = staged(bundle, target, false)?;
    let offer = source.accept(small_file(&envelope)?)?;
    ensure!(offer.release.version == target, "暂存清单与确认版本不符");
    let dest = contained(versions, &versions.join(target), false)?;
    ensure!(!dest.exists(), "目标版本已存在；不会覆盖");
    let marker = contained(&bundle.data, &bundle.data.join("active-version"), false)?;
    if marker.exists() {
        let prior = String::from_utf8(small_file(&marker)?)?;
        ensure!(
            version(prior.trim()).is_some() && version(prior.trim()) < version(target),
            "目标不比已生效版本新"
        );
    }
    // Hold a read-only share through process creation and completion, denying file replacement.
    let mut lock = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&setup)?;
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 32 * 1024];
    loop {
        let count = lock.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        ensure!(total <= offer.release.size, "暂存安装包长度无效");
        hash.update(&buffer[..count]);
    }
    verify_setup(total, hash, &offer.release)?;
    install(&setup)?;
    ensure!(
        crate::installed_version::next_shell(versions, &bundle.release.version, target).is_some(),
        "Setup 完成后缺少可启动的新版桌面壳"
    );
    ensure!(
        contained(versions, &dest.join("workbench/yangmao-ops.exe"), false)?.is_file(),
        "Setup 完成后缺少新版宿主"
    );
    let next = Bundle::from_args(&[
        "--app-root".into(),
        dest.join("workbench")
            .to_str()
            .context("无效的目标目录")?
            .into(),
        "--data-root".into(),
        bundle.data.to_str().context("无效的数据目录")?.into(),
    ])?;
    ensure!(next.release.version == target, "Setup 写入的实际版本不符");
    crate::plugin_host::verify_bundled_reader_update(bundle, &next)
        .context("随版 Reader 校验失败；旧版保持生效")?;
    crate::rollback::save_pair(bundle, &next)?;
    atomic_write(&marker, target.as_bytes())?;
    drop(lock);
    Ok(())
}

#[cfg(windows)]
pub(crate) fn apply(args: &[String]) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let [_, expected] = args else {
        bail!("需要一个已确认的版本");
    };
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("无法确定用户本地目录")?)
        .canonicalize()?;
    let versions = contained(
        &local,
        &local
            .join("Programs/Yangmao")
            .join(crate::installed_version::PRODUCT_DIR)
            .join("versions"),
        false,
    )?
    .canonicalize()?;
    let exe = std::env::current_exe()?.canonicalize()?;
    let root = exe.parent().context("宿主目录无效")?;
    let bundle = Bundle::from_args(&[
        "--app-root".into(),
        root.to_str().context("宿主目录无效")?.into(),
        "--data-root".into(),
        local
            .join(crate::installed_version::DATA_DIR)
            .to_str()
            .context("数据目录无效")?
            .into(),
    ])?;
    ensure!(
        root == versions.join(&bundle.release.version).join("workbench"),
        "仅支持 Setup 安装目录"
    );
    let _lease = bundle.lease()?;
    let source = Source::installed(&bundle)?.context("没有可信发行源")?;
    let latest = source
        .check(&bundle.release.version)?
        .filter(|offer| offer.release.version == *expected)
        .context("已下载的版本不再是当前发行，可能已撤回")?;
    let (_, envelope) = staged(&bundle, expected, false)?;
    let saved = source.accept(small_file(&envelope)?)?;
    ensure!(
        saved.release.sha256 == latest.release.sha256 && saved.release.size == latest.release.size,
        "当前发行与已确认的安装包不符"
    );
    install_and_activate(&bundle, &versions, expected, &source, |path| {
        let result = Command::new(path)
            .arg("/S")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .status()?;
        ensure!(result.success(), "Setup 失败：{result}");
        Ok(())
    })
}
#[cfg(not(windows))]
pub(crate) fn apply(_: &[String]) -> Result<()> {
    bail!("仅 Windows 安装版支持更新")
}
