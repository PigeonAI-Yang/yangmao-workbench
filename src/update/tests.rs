use super::*;
use axum::middleware::from_fn_with_state;
use serde_json::{json, Value};
use std::{
    net::{Ipv4Addr, TcpStream},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

const MOCK_SETUP: &[u8] = b"MZ mock setup; never a runnable binary";
const EXPECTED: &str = "1.10.0";
const CURRENT: &str = "1.9.9";
const MANIFESTS: &str = include_str!("../../checks/fixtures/signed-update.json");

fn reader_manifest(version: &str) -> Value {
    json!({
        "schema_version":1, "id":crate::plugin_host::READER,"kind":"required-reader",
        "display_name":"Fixture Reader", "version":version,
        "entry":{"command":"uv","working_dir":"{plugin_root}", "args":
            ["run","--project","{plugin_root}","python","-m","pyaireader.sidecar","--config","{plugin_data}/reader.json"]},
        "uninstall":{"mode":"disable-only","preserve_data":true},
        "protocol":{"schema_version":"yangmao.reader.sidecar.v1",
            "health_path":"/reader.health","read_path":"/reader.read","stop_path":"/reader.stop"}
    })
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "yangmao-update-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn new_program(&self, manifest_version: &str, reader_manifest: &Value) -> PathBuf {
        let program = self.0.join("versions").join(manifest_version);
        let workbench = program.join("workbench");
        for name in [
            "yangmao-ops-shell.exe",
            "workbench/yangmao-ops.exe",
            "workbench/assets/index.html",
            "workbench/runtime/uv.exe",
            "workbench/runtime/python.exe",
        ] {
            let p = program.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"non-executable fixture").unwrap();
        }
        fs::create_dir_all(workbench.join("site/docs/operations")).unwrap();
        let reader_version = reader_manifest["version"].as_str().unwrap();
        let serialized = serde_json::to_vec(reader_manifest).unwrap();
        let reader = workbench
            .join("plugins")
            .join(crate::plugin_host::READER)
            .join(reader_version);
        for name in [
            "plugin.json",
            "scripts/reader_preflight.py",
            "src/pyaireader/sidecar.py",
        ] {
            let p = reader.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(
                p,
                if name == "plugin.json" {
                    serialized.as_slice()
                } else {
                    b"fixture"
                },
            )
            .unwrap();
        }
        fs::write(
            workbench.join("bundle.json"),
            json!({"schema_version":1,"version":manifest_version,
            "reader_version":reader_version,"rollback_contract":"workbench-data.v1"})
            .to_string(),
        )
        .unwrap();
        workbench
    }
    fn bundle(&self) -> Bundle {
        let program = self.new_program(CURRENT, &reader_manifest("0.1.0"));
        Bundle::from_args(&[
            "--app-root".into(),
            program.to_str().unwrap().into(),
            "--data-root".into(),
            self.0.join("data").to_str().unwrap().into(),
        ])
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture_fetch(a: &Address, sink: &mut Sink<'_>) -> Result<()> {
    let fixtures: Value = serde_json::from_str(MANIFESTS)?;
    let mut envelope = match a.path.as_str() {
        "/newer.json" | "/bad-signature.json" => fixtures["newer"].clone(),
        "/same.json" => fixtures["same"].clone(),
        "/older.json" => fixtures["older"].clone(),
        "/windows/Workbench-1.10.0.exe" => return sink(MOCK_SETUP),
        "/network-error.json" => bail!("controlled source: connection refused"),
        _ => bail!("unknown fixture URL"),
    };
    if a.path == "/bad-signature.json" {
        let mut signature = STANDARD.decode(envelope["signature_base64"].as_str().unwrap())?;
        signature[0] ^= 1;
        envelope["signature_base64"] = json!(STANDARD.encode(signature));
    }
    sink(&serde_json::to_vec(&envelope)?)
}
fn source(path: &str) -> Source {
    let fixtures: Value = serde_json::from_str(MANIFESTS).unwrap();
    Source {
        manifest: Address::parse(&format!("https://updates.example.test/{path}")).unwrap(),
        key: STANDARD
            .decode(fixtures["public_key"].as_str().unwrap())
            .unwrap(),
        get: fixture_fetch,
    }
}

#[test]
fn github_redirects_stay_in_public_workbench_release() {
    let manifest = Address::parse(
        "https://github.com/PigeonAI-Yang/yangmao-workbench/releases/latest/download/latest.json",
    )
    .unwrap();
    let tagged = manifest
        .github_redirect("/PigeonAI-Yang/yangmao-workbench/releases/download/v1.2.3/latest.json")
        .unwrap();
    let hop = "https://release-assets.githubusercontent.com/github-production-release-asset/123/abc?se=2026-12-07T03%3A55%3A00Z&jwt=a.b.c&response-content-disposition=attachment%3B+filename%3Dlatest.json";
    let cdn = tagged.github_redirect(hop).unwrap();
    assert_eq!(cdn.host, "release-assets.githubusercontent.com");
    assert!(cdn.path.ends_with("filename%3Dlatest.json"));
    assert!(cdn.github_redirect(hop).is_none());
    assert!(manifest.github_redirect(hop).is_some());
    for bad in [
        "http://release-assets.githubusercontent.com/github-production-release-asset/123/abc?x=y",
        "https://release-assets.githubusercontent.com.evil.test/github-production-release-asset/123/abc?x=y",
        "https://release-assets.githubusercontent.com@evil.test/github-production-release-asset/123/abc?x=y",
        "https://release-assets.githubusercontent.com:443/github-production-release-asset/123/abc?x=y",
        "https://release-assets.githubusercontent.com/github-production-release-asset/123/abc?x=y#bad",
        "/another/project/releases/download/v1.2.3/latest.json",
        "/PigeonAI-Yang/yangmao-workbench/releases/download/v1.2.3/other.json",
        "/PigeonAI-Yang/yangmao-workbench/releases/download/v1.2.3-beta/latest.json",
    ] {
        assert!(manifest.github_redirect(bad).is_none(), "{bad}");
    }
    let other = Address::parse("https://updates.example.test/workbench/latest.json").unwrap();
    assert!(other.github_redirect(hop).is_none());
    let setup = Address::parse(
        "https://github.com/PigeonAI-Yang/yangmao-workbench/releases/download/v1.2.3/YangmaoWorkbench-Setup-x64.exe",
    ).unwrap();
    assert!(setup.public_asset("1.2.3") && !setup.public_asset("1.2.4"));
    assert!(setup.github_redirect(hop).is_some());
}

#[test]
fn signed_versions_and_invalid_origin() {
    assert_eq!(
        source("newer.json")
            .check(CURRENT)
            .unwrap()
            .unwrap()
            .release
            .version,
        EXPECTED
    );
    assert!(source("same.json").check(CURRENT).unwrap().is_none());
    assert!(source("older.json").check(CURRENT).unwrap().is_none());
    assert!(source("bad-signature.json")
        .check(CURRENT)
        .err()
        .unwrap()
        .to_string()
        .contains("签名无效"));
    let mut other = source("newer.json");
    other.manifest.host = "other.example.test".into();
    assert!(other
        .check(CURRENT)
        .err()
        .unwrap()
        .to_string()
        .contains("同一个 HTTPS"));
    for bad in [
        "http://updates.example.test/latest.json",
        "https://attacker@updates.example.test/latest.json",
        "https://updates.example.test\\x/latest.json",
        "https://updates.example.test/../latest.json",
        "https://updates.example.test/a%2f?.json",
    ] {
        assert!(Address::parse(bad).is_err(), "{bad}");
    }
    assert!(version("01.10.0").is_none());
    assert!(version("1.10.0-beta").is_none());
}

#[test]
fn refused_https_does_not_change_active_version() {
    let fixture = Fixture::new();
    let bundle = fixture.bundle();
    let marker = bundle.data.join("active-version");
    fs::write(&marker, CURRENT).unwrap();
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let receiver = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => panic!("WinHTTP did not connect to the test endpoint: {result:?}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut prefix = [0; 3];
        socket.read_exact(&mut prefix).unwrap();
        assert_eq!(prefix[..2], [0x16, 0x03], "the client initiated TLS");
        // Deliberately return plaintext rather than a valid TLS session on the owned socket.
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    });
    let mut release_source = source("newer.json");
    release_source.get = windows::get;
    release_source.manifest =
        Address::parse(&format!("https://127.0.0.1:{port}/latest.json")).unwrap();
    assert!(release_source.check(CURRENT).is_err());
    receiver.join().unwrap();
    assert_eq!(fs::read_to_string(marker).unwrap(), CURRENT);
    assert!(!bundle.data.join("updates").exists());
}

fn app(updater: Arc<Updater>, port: u16) -> Arc<App> {
    Arc::new(App {
        db: updater.bundle.data.join("ops.sqlite3"),
        port,
        updater: Some(updater.clone()),
        assets: Default::default(),
        docs: Default::default(),
        reader: Default::default(),
        daily: false,
        host_control: None,
        task_clock: false,
        video_clock: false,
        video_bili_chrome: false,
        video_x_live: false,
        video_creator_live: false,
        growth_observer: false,
        relationship_legacy_baseline: false,
        x_dispatch_fixture: false,
        x_short_live: false,
        w1: crate::morning_w1::Execution::Disabled,
        w1_busy: Default::default(),
        forum_w2_native: false,
        round_source_busy: Default::default(),
        firefox_observer: None,
        observed_firefox: Default::default(),
        shared_metrics: Default::default(),
        plugin_root: Default::default(),
        plugin_runtime: Default::default(),
        isolated_api: false,
        installed: Some(updater.bundle.clone()),
        reader_bundle: None,
    })
}
async fn request(
    port: u16,
    method: &str,
    path: &str,
    body: String,
    origin: Option<&str>,
) -> (u16, Value) {
    let (method, path, origin) = (
        method.to_owned(),
        path.to_owned(),
        origin.map(str::to_owned),
    );
    tokio::task::spawn_blocking(move || {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        write!(s, "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", body.len()).unwrap();
        if let Some(origin) = origin { write!(s, "Origin: {origin}\r\n").unwrap(); }
        write!(s, "\r\n{body}").unwrap();
        let mut response = String::new();
        s.read_to_string(&mut response).unwrap();
        let (head, data) = response.split_once("\r\n\r\n").unwrap();
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(data).unwrap_or(Value::String(data.into())))
    }).await.unwrap()
}
async fn get_status(port: u16, expected: &str) -> Value {
    for _ in 0..75 {
        let (code, value) = request(port, "GET", "/api/update", String::new(), None).await;
        assert_eq!(code, 200);
        if value["status"] == expected {
            return value;
        }
        assert_ne!(value["status"], "error", "{value}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("status didn't reach {expected}");
}
async fn post_update(port: u16, action: &str, value: Value) -> (u16, Value) {
    request(
        port,
        "POST",
        &format!("/api/update/{action}"),
        value.to_string(),
        None,
    )
    .await
}

#[tokio::test]
async fn downloaded_update_can_be_rechecked_after_withdrawal() {
    static CHECKS: AtomicUsize = AtomicUsize::new(0);
    let fixture = Fixture::new();
    let mut feed = source("newer.json");
    feed.get = |address, sink| {
        if address.path == "/newer.json" && CHECKS.fetch_add(1, Ordering::Relaxed) >= 2 {
            let current = Address {
                path: "/same.json".into(),
                ..address.clone()
            };
            fixture_fetch(&current, sink)
        } else {
            fixture_fetch(address, sink)
        }
    };
    let updater = Arc::new(Updater::with_source(fixture.bundle(), true, Ok(Some(feed))));
    async fn wait(updater: &Updater, expected: Status, checks: usize) {
        for _ in 0..100 {
            if CHECKS.load(Ordering::Relaxed) == checks
                && updater.inner.lock().unwrap().status == expected
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("wanted {checks} feed reads; state: {}", updater.view());
    }

    assert!(updater.start_check().is_ok());
    wait(&updater, Status::Available, 1).await;
    assert!(updater.start_download(EXPECTED).is_ok());
    wait(&updater, Status::Ready, 1).await;
    assert!(updater.start_check().is_ok());
    wait(&updater, Status::Ready, 2).await;
    assert!(updater.start_check().is_ok());
    wait(&updater, Status::Current, 3).await;
    assert!(updater.view()["target"].is_null());
    assert!(updater.restart(EXPECTED, || Ok(())).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn api_confirmation_drains_then_activates_mock_setup() {
    let fixture = Fixture::new();
    let bundle = fixture.bundle();
    let release_source = source("newer.json");
    let updater = Arc::new(Updater::with_source(
        bundle.clone(),
        true,
        Ok(Some(source("newer.json"))),
    ));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = app(updater.clone(), port);
    crate::plugin_host::register_bundled(&app).unwrap();
    let c = crate::connection(&app.db).unwrap();
    let notify_entered = Arc::new(Notify::new());
    let notify_leave = Arc::new(Notify::new());
    let router = routes()
        .route(
            "/api/business-fixture",
            post({
                let (entered, leave) = (notify_entered.clone(), notify_leave.clone());
                move || async move {
                    entered.notify_one();
                    leave.notified().await;
                    Json(json!({"completed":true}))
                }
            }),
        )
        .with_state(app.clone())
        .layer(from_fn_with_state(app.clone(), guard));
    let shutdown = updater.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { shutdown.exit_requested().await })
            .await
            .unwrap();
    });
    let target = json!({"version":EXPECTED});
    let marker = bundle.data.join("active-version");
    assert_eq!(get_status(port, "idle").await["current_version"], CURRENT);
    assert_eq!(post_update(port, "check", json!({})).await.0, 200);
    let available = get_status(port, "available").await;
    assert_eq!(available["target"]["version"], EXPECTED);
    assert_eq!(post_update(port, "restart", target.clone()).await.0, 409);
    assert_eq!(
        post_update(port, "later", target.clone()).await.1["status"],
        "deferred"
    );
    assert_eq!(post_update(port, "check", json!({})).await.0, 200);
    get_status(port, "deferred").await;
    assert!(!bundle.data.join("updates").exists());
    assert!(!marker.exists());
    assert_eq!(
        request(
            port,
            "POST",
            "/api/update/download",
            target.to_string(),
            Some("https://elsewhere.example")
        )
        .await
        .0,
        403
    );
    assert_eq!(
        post_update(port, "download", json!({"version":"2.0.0"}))
            .await
            .0,
        409
    );
    assert_eq!(post_update(port, "download", target.clone()).await.0, 200);
    get_status(port, "ready").await;
    assert_eq!(
        fs::read(staged(&bundle, EXPECTED, false).unwrap().0).unwrap(),
        MOCK_SETUP
    );
    assert!(!marker.exists());

    c.execute("INSERT INTO article_transport_runs VALUES('test-operation','layout',22,'2026-12-07T00:00:00Z',NULL,NULL)", []).unwrap();
    assert_eq!(
        post_update(port, "restart", target.clone()).await.1["error"]["code"],
        "busy"
    );
    c.execute(
        "UPDATE article_transport_runs SET finished_at=offered_at",
        [],
    )
    .unwrap();
    let request_in_progress = tokio::spawn(request(
        port,
        "POST",
        "/api/business-fixture",
        "{}".into(),
        None,
    ));
    notify_entered.notified().await;
    let during = post_update(port, "restart", target.clone()).await;
    assert_eq!(during.0, 409);
    assert_eq!(during.1["error"]["code"], "busy");
    assert!(!marker.exists());
    notify_leave.notify_one();
    assert_eq!(request_in_progress.await.unwrap().1["completed"], true);
    drop(c);

    let confirmed = post_update(port, "restart", target).await;
    assert_eq!(confirmed.0, 200);
    assert_eq!(confirmed.1["status"], "restarting");
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updater.confirmed().as_deref(), Some(EXPECTED));
    assert!(!marker.exists());

    let config = bundle
        .data
        .join("plugins")
        .join(crate::plugin_host::READER)
        .join("reader.json");
    let plugin = bundle
        .data
        .join("plugins/yangmao.report.snapshot-coverage/1.0.0/plugin.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    fs::write(&config, br#"{"reader":{"browser_provider":"edge"}}"#).unwrap();
    fs::write(&plugin, b"persisted local plugin").unwrap();
    let db_before = fs::read(&app.db).unwrap();
    install_and_activate(
        &bundle,
        &fixture.0.join("versions"),
        EXPECTED,
        &release_source,
        |setup| {
            assert_eq!(fs::read(setup).unwrap(), MOCK_SETUP);
            assert!(fs::write(setup, b"can't replace verified executable").is_err());
            fixture.new_program(EXPECTED, &reader_manifest("0.1.1"));
            Ok(())
        },
    )
    .unwrap();
    let active = fs::read_to_string(marker).unwrap();
    assert_eq!(active, EXPECTED);
    let versions = fixture.0.join("versions");
    use crate::installed_version::next_shell;
    assert_eq!(
        next_shell(&versions, CURRENT, &active).unwrap(),
        versions.join(EXPECTED).join("yangmao-ops-shell.exe")
    );
    assert!(next_shell(&versions, EXPECTED, &active).is_none());
    assert!(next_shell(&versions, CURRENT, "1.11.0").is_none());
    assert_eq!(fs::read(&app.db).unwrap(), db_before);
    assert_eq!(
        fs::read(config).unwrap(),
        br#"{"reader":{"browser_provider":"edge"}}"#
    );
    assert_eq!(fs::read(plugin).unwrap(), b"persisted local plugin");
    assert!(bundle.root.join("yangmao-ops.exe").exists());
    let next = Bundle::from_args(&[
        "--app-root".into(),
        versions
            .join(EXPECTED)
            .join("workbench")
            .to_str()
            .unwrap()
            .into(),
        "--data-root".into(),
        bundle.data.to_str().unwrap().into(),
    ])
    .unwrap();
    let reopened = self::app(
        Arc::new(Updater::with_source(next.clone(), false, Ok(None))),
        0,
    );
    crate::plugin_host::register_bundled(&reopened).unwrap();
    let c = crate::connection(&reopened.db).unwrap();
    let (registered, state, audit): (String, String, i64) = c
        .query_row(
            "SELECT json_extract(manifest,'$.version'), state, (SELECT count(*) FROM plugin_audit
        WHERE plugin_id=?1 AND action='upgrade' AND old_version='0.1.0' AND new_version='0.1.1'
        AND result='success') FROM plugins WHERE id=?1",
            [crate::plugin_host::READER],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (registered.as_str(), state.as_str(), audit),
        ("0.1.1", "disabled", 1)
    );
    c.execute("CREATE TABLE mock_incompatible_schema(n INTEGER)", [])
        .unwrap();
    assert!(crate::rollback::target(&next).unwrap().is_none());
    c.execute("DROP TABLE mock_incompatible_schema", [])
        .unwrap();
    drop(c);
    assert_eq!(
        crate::rollback::target(&next).unwrap().as_deref(),
        Some(CURRENT)
    );
    crate::rollback::apply(&next, CURRENT).unwrap();
    assert_eq!(
        crate::rollback::reader_bundle(&bundle)
            .unwrap()
            .unwrap()
            .release
            .reader_version,
        "0.1.1"
    );
    assert_eq!(
        crate::rollback::suppressed(&bundle).unwrap().as_deref(),
        Some(EXPECTED)
    );
    let rolled_back = Arc::new(Updater::with_source(
        bundle,
        true,
        Ok(Some(source("newer.json"))),
    ));
    assert!(rolled_back.start_check().is_ok());
    tokio::time::timeout(Duration::from_secs(5), async {
        while rolled_back.view()["status"] == "checking" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(rolled_back.view()["status"], "current");
    assert!(rolled_back.view()["target"].is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn api_keeps_current_on_no_update_and_network_error() {
    for (path, expected) in [
        ("same.json", "current"),
        ("network-error.json", "error"),
        ("bad-signature.json", "error"),
    ] {
        let fixture = Fixture::new();
        let bundle = fixture.bundle();
        let updater = Arc::new(Updater::with_source(
            bundle.clone(),
            true,
            Ok(Some(source(path))),
        ));
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = routes().with_state(app(updater, port));
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        assert_eq!(post_update(port, "check", json!({})).await.0, 200);
        let value = get_status(port, expected).await;
        assert_eq!(value["current_version"], CURRENT);
        assert!(value["target"].is_null());
        if expected == "error" {
            assert_eq!(value["error"]["code"], "check_failed");
        }
        assert!(!bundle.data.join("active-version").exists());
        assert!(!bundle.data.join("updates").exists());
        server.abort();
        let _ = server.await;
    }
}

#[test]
fn installation_failure_and_tampered_setup_leave_old_version() {
    let fixture = Fixture::new();
    let bundle = fixture.bundle();
    let src = source("newer.json");
    let offer = src.check(CURRENT).unwrap().unwrap();
    stage(&bundle, &src, &offer).unwrap();
    let versions = fixture.0.join("versions");
    let marker = bundle.data.join("active-version");
    fs::write(&marker, CURRENT).unwrap();
    let install_result = install_and_activate(&bundle, &versions, EXPECTED, &src, |_| {
        bail!("mock Setup exit code 2")
    });
    assert!(install_result
        .unwrap_err()
        .to_string()
        .contains("exit code 2"));
    assert_eq!(fs::read_to_string(&marker).unwrap(), CURRENT);
    let (setup, _) = staged(&bundle, EXPECTED, false).unwrap();
    fs::write(setup, b"altered").unwrap();
    let result = install_and_activate(&bundle, &versions, EXPECTED, &src, |_| {
        panic!("tampered Setup must never run")
    });
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&marker).unwrap(), CURRENT);
    stage(&bundle, &src, &offer).unwrap();
    let incompatible = install_and_activate(&bundle, &versions, EXPECTED, &src, |_| {
        let mut incompatible = reader_manifest("0.1.1");
        incompatible["protocol"]["schema_version"] = json!("yangmao.reader.sidecar.v2");
        fixture.new_program(EXPECTED, &incompatible);
        Ok(())
    });
    assert!(incompatible.unwrap_err().to_string().contains("Reader"));
    assert_eq!(fs::read_to_string(marker).unwrap(), CURRENT);
}
