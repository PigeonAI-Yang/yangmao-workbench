"""Run the real Reader through the host on an isolated database and loopback ports."""
import argparse
import contextlib
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
READER = "yangmao.reader.pyaireader"
REPORT = "yangmao.report.snapshot-coverage"
EDGE_URL = "https://example.com/yangmao-reader-edge-fixture"
EDGE_TEXT = "The blue lantern marks the north reading room."


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def edge_test(call, controller, manifest, data, evidence):
    import ctypes
    from ctypes import wintypes
    from playwright.sync_api import sync_playwright

    profile = data / "plugins" / READER / "edge-fixture-profile"
    call("/api/install/config", "PUT", {"reader.browser_provider": "edge", "reader.profile_root": str(profile)})
    scan = call("/api/install/preflight")
    edge = next(row for row in scan["browsers"] if row["engine"] == "edge" and row["installed"])
    assert not profile.exists()
    call("/api/plugins", "POST", {"manifest": manifest}, 201)
    def state():
        return next(p for p in call("/api/plugins/health")["plugins"] if p["id"] == READER)
    before = state()
    assert before["state"] == "disabled" and not before["running"] and before["reader"]["managed_browser"] is None
    assert not profile.exists()
    evidence["before_enable"] = before
    enabled = controller("enable")
    browser_status = enabled["managed_browser"]
    assert enabled["state"] == "enabled" and browser_status["running"] and browser_status["managed_by"] == "yangmao-ops"
    assert Path(browser_status["profile"]).samefile(profile)
    assert Path(browser_status["executable"]).samefile(edge["path"])
    assert controller("enable")["managed_browser"]["pid"] == browser_status["pid"]
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    process_handle = kernel.OpenProcess(0x100000, False, browser_status["pid"])
    assert process_handle, "cannot obtain an observation handle for host-owned Edge"
    port = None
    seen = []
    # The fixture is fulfilled only inside this Edge context. No DNS patch, no
    # network request to a fixture origin, and no change to Reader URL checks.
    paragraphs = [
        EDGE_TEXT + " Visitors enter from the quiet stairwell and find the catalogue on a narrow wooden table beside the inner door. The room is reserved for practice sessions, so the shelf labels are examples and do not point to any external collection.",
        "On the first shelf, a green folder contains a hand drawn map of the courtyard. The map shows a stone bench, a small fountain, and a path that circles back to the entrance. The sample catalogue describes each landmark in the order it appears on the path.",
        "A second folder contains a note about handling practice materials. Readers can unfold one sheet at a time and return it to the folder before taking the next one. A blank card keeps the place of any sheet that has been removed for a closer look.",
        "The north reading room has no login page and asks for no account. The practice article appears in the page only after its script runs. A reader that collects the original response without executing the script will find the title, but none of these paragraphs.",
        "At the end of the exercise, the visitor returns the catalogue to the table and leaves the blue lantern by the door. The final section is a reminder that a useful receipt records the actual words from the room, along with how those words were collected.",
    ]
    codes = json.dumps([[ord(c) for c in paragraph] for paragraph in paragraphs])
    html = """<!doctype html><meta charset="utf-8"><title>Yangmao Edge fixture</title>
<main><article><h1>Yangmao Edge fixture</h1></article></main>
<script>
for (const row of """ + codes + """) {
    const p = document.createElement("p");
    p.textContent = String.fromCharCode(...row);
    document.querySelector("article").appendChild(p);
}
</script>"""
    assert EDGE_TEXT not in html
    try:
        assert kernel.WaitForSingleObject(process_handle, 0) == 258
        marker = profile / "DevToolsActivePort"
        port_text, browser_path = marker.read_text(encoding="utf-8").splitlines()
        port = int(port_text)
        assert port not in (5198, 5199, 8774)
        endpoint = f"http://127.0.0.1:{port}"
        with urllib.request.urlopen(endpoint + "/json/version", timeout=3) as res:
            version = json.load(res)
        assert version["webSocketDebuggerUrl"] == f"ws://127.0.0.1:{port}{browser_path}"
        evidence.update(edge={**browser_status, "browser": version["Browser"], "endpoint": endpoint,
                              "enable_api": f"POST /api/plugins/{READER}/enable"},
                        fixture_requests=seen, fixture_html=html)
        with sync_playwright() as playwright:
            browser = playwright.chromium.connect_over_cdp(endpoint, timeout=5000)
            context = browser.contexts[0]
            idle = context.pages[0] if context.pages else context.new_page()

            def serve_fixture(route):
                if route.request.url == EDGE_URL and route.request.resource_type == "document":
                    seen.append(route.request.url)
                    route.fulfill(status=200, content_type="text/html; charset=utf-8", body=html,
                                  headers={"Cache-Control": "no-store"})
                else:
                    route.abort()

            context.route("**/*", serve_fixture)
            try:
                with ThreadPoolExecutor(max_workers=1) as executor:
                    pending = executor.submit(controller, "edge-probe")
                    while not pending.done():
                        idle.wait_for_timeout(75)
                    response = pending.result()
                receipt = response["receipt"]
                trace = receipt["result"]["trace"]
                assert seen == [EDGE_URL]
                assert all(paragraph in receipt["result"]["clean_text"] for paragraph in paragraphs)
                assert trace["fetch_strategy"] == "browser_only" and trace["auth_strategy"] == "user_session_only"
                assert trace["browser_provider"] == "edge_cdp_profile" and trace["cache_hit"] is False
                assert trace["fetch_engine"] == "authenticated_browser" and trace["user_session_used"]
                nav, extract = trace["attempts"]
                assert nav["engine"] == "authenticated_browser" and nav["status_code"] == 200 and nav["success"]
                assert extract["engine"] == trace["extractor"] and extract["status_code"] is None and extract["raw_bytes_length"] == 0
                assert receipt == json.loads(Path(response["receipt_path"]).read_text(encoding="utf-8"))
                health = state()["reader"]
                assert health["browser_verified"] and health["last_successful_browser_read_at"]
                evidence.update(reader_health=health, receipt=receipt)
            finally:
                if "receipt" not in evidence:
                    evidence["sidecar_replies"] = [json.loads(f.read_text(encoding="utf-8"))
                                                  for f in sorted((profile.parent / "receipts").glob("*.json"))]
    finally:
        try:
            assert kernel.WaitForSingleObject(process_handle, 0) == 258, "fixture must leave Edge running"
            disabled = controller("disable")
            assert disabled["state"] == "disabled" and disabled["managed_browser"] is None
            assert kernel.WaitForSingleObject(process_handle, 3000) == 0, "host-owned Edge process survived stop"
            if port is not None:
                with socket.socket() as sock:
                    sock.settimeout(1)
                    assert sock.connect_ex(("127.0.0.1", port)) != 0, "dedicated Edge port survived stop"
            after = state()
            assert after["running"] is False and after["reader"]["managed_browser"] is None
            evidence["after_disable"] = after
            evidence["edge_closed"] = {"disable_api": f"POST /api/plugins/{READER}/disable",
                                       "process_exited": True, "debug_port_closed": port is not None}
        finally:
            kernel.CloseHandle(process_handle)


def optional_report_test(call, reader_action, reader_manifest, program, data, evidence):
    report_api = f"/api/plugins/{REPORT}/report"
    releases = program / REPORT
    shutil.copytree(ROOT / "plugins" / REPORT, releases)
    first = releases / "1.0.0"
    manifest_file = first / "plugin.json"
    original = manifest_file.read_bytes()
    manifest = json.loads(original)
    upgraded = json.loads((releases / "1.1.0/plugin.json").read_bytes())
    spec = first / "report.json"
    definition = spec.read_bytes()

    def action(name, payload=None, code=200):
        return call(f"/api/plugins/{REPORT}/{name}", "POST", payload or {}, code)

    def health(plugin_id):
        return next(p for p in call("/api/plugins/health")["plugins"] if p["id"] == plugin_id)

    call("/api/plugins", "POST", {"manifest": reader_manifest}, 201)
    reader_action("enable")
    reader = health(READER)
    assert reader["running"] and reader["status"] == "healthy" and reader["reader"]["reported"]
    assert reader["reader"]["managed_browser"] is None, "P3 rehearsal must not start Edge"
    reader_log = data / "plugins" / READER / "sidecar.log"
    boot = reader_log.read_bytes()
    assert len([j for j in map(json.loads, boot.splitlines()) if j["event"] == "started"]) == 1
    dates = call("/api/days")
    assert len(dates) == 10
    call(report_api, code=404)

    spec.write_bytes(definition + b" ")
    tamper_error = call("/api/plugins", "POST", {"manifest": manifest}, 409)
    spec.write_bytes(definition)
    unapproved = {**manifest, "entry": {"command": "unapproved.exe"}}
    manifest_file.write_text(json.dumps(unapproved), encoding="utf-8")
    command_error = call("/api/plugins", "POST", {"manifest": unapproved}, 409)
    manifest_file.write_bytes(original)
    installed = call("/api/plugins", "POST", {"manifest": manifest}, 201)
    assert installed["state"] == "disabled"
    call(report_api, code=409)
    action("enable")
    assert health(REPORT)["capability_href"] == report_api and health(REPORT)["status"] == "healthy"
    report = call(report_api)
    assert report["version"] == "1.0.0" and report["dates"] == dates[:7] and report["date_count"] == 7
    assert not (data / "plugins" / REPORT).exists(), "GET must not write user data"
    saved = call(report_api, "POST", {}, 201)
    saved_path = Path(saved["saved_to"])
    assert saved_path.is_relative_to((data / "plugins" / REPORT).resolve()) or saved_path.parent.samefile(data / "plugins" / REPORT / "reports")
    stored = saved_path.read_bytes()
    assert json.loads(stored) == report == saved["report"]

    spec.write_bytes(definition + b" ")
    call(report_api, code=503)
    assert health(REPORT)["capability_href"] is None
    spec.write_bytes(definition)
    action("upgrade", {"manifest": upgraded})
    newer = call(report_api)
    assert newer["version"] == "1.1.0" and newer["max_dates"] == 14 and newer["dates"] == dates
    action("rollback", {"version": "1.0.0"})
    assert call(report_api) == report
    action("disable")
    assert health(REPORT)["state"] == "disabled" and health(REPORT)["capability_href"] is None
    call(report_api, code=409)
    call(report_api, "POST", {}, 409)
    assert call("/api/days") == dates and health(READER)["running"]
    action("enable")
    assert call(report_api) == report
    assert action("uninstall")["data_preserved"]
    call(report_api, code=404)
    call(report_api, "POST", {}, 404)
    assert not releases.exists() and len(list(program.glob(f".retired-{REPORT}-*"))) == 1
    assert saved_path.read_bytes() == stored
    final_dates = call("/api/days")
    final_reader = health(READER)
    assert final_dates == dates and final_reader == reader and reader_log.read_bytes() == boot
    assert [r["id"] for r in call("/api/plugins")["plugins"]] == [READER]

    audit = [r for r in call("/api/plugins/audit")["audit"] if r["plugin_id"] == REPORT]
    assert [(r["action"], r["result"]) for r in reversed(audit)] == [
        ("install", "blocked"), ("install", "blocked"), ("install", "success"), ("enable", "success"),
        ("upgrade", "success"), ("rollback", "success"), ("disable", "success"), ("enable", "success"),
        ("uninstall", "success"),
    ]
    evidence.update(report_1_0=report, report_1_1=newer, saved_report=saved,
                    disabled_http=409, uninstalled_http=404, saved_report_retained=True,
                    tampered_release=tamper_error, unapproved_command=command_error,
                    core_dates_after=final_dates, reader_after=final_reader, reader_boot_unchanged=True, audit=audit)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--reader-source", type=Path, required=True)
    p.add_argument("--binary", type=Path, default=ROOT / "target/debug/yangmao-ops.exe")
    p.add_argument("--evidence", type=Path)
    p.add_argument("--temp-root", type=Path, required=True)
    mode = p.add_mutually_exclusive_group()
    mode.add_argument("--edge-only", action="store_true")
    mode.add_argument("--p3-only", action="store_true")
    args = p.parse_args()
    release_manifest = args.reader_source / "plugins" / READER / "plugin.json"
    manifest = json.loads(release_manifest.read_text(encoding="utf-8-sig"))
    evidence = {}
    with tempfile.TemporaryDirectory(prefix="plugin-host-", dir=args.temp_root) as temp:
        home = Path(temp).resolve()
        program = home / "program"
        staged = program / READER / manifest["version"]
        staged.mkdir(parents=True)
        shutil.copy2(release_manifest, staged / "plugin.json")
        shutil.copytree(args.reader_source / "src", staged / "src", ignore=shutil.ignore_patterns("__pycache__"))
        (staged / "scripts").mkdir()
        shutil.copy2(args.reader_source / "scripts/reader_preflight.py", staged / "scripts")
        data = home / "data"
        data.mkdir()
        db = data / "ops.sqlite3"
        with contextlib.closing(sqlite3.connect(db)) as c:
            c.executescript("CREATE TABLE snapshots(day TEXT PRIMARY KEY, body TEXT NOT NULL, rev INTEGER NOT NULL);"
                            "INSERT INTO snapshots VALUES ('2026-12-07','{}',1);")
            if args.p3_only:
                days = [f"2026-11-{day:02d}" for day in range(22, 31)]
                c.executemany("INSERT INTO snapshots VALUES (?,'{}',1)", [(day,) for day in days])
                c.commit()
        site = home / "site"
        (site / "docs/operations").mkdir(parents=True)
        assets = home / "assets"
        assets.mkdir()
        (assets / "index.html").write_text("<!doctype html><title>Isolated workbench</title>", encoding="utf-8")
        binary = shutil.copy2(args.binary, home / "yangmao-ops.exe")
        env = {**os.environ, "YANGMAO_PLUGIN_ROOT": str(program), "YANGMAO_READER_PYTHON": sys.executable}
        port = free_port()

        def call(path, method="GET", body=None, code=200, headers=None):
            payload = None if body is None else json.dumps(body).encode()
            req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", payload,
                                         {"Content-Type": "application/json", **(headers or {})}, method=method)
            try:
                response = urllib.request.urlopen(req, timeout=55)
            except urllib.error.HTTPError as e:
                response = e
            with response:
                text = response.read()
                assert response.status == code, (method, path, response.status, text)
                return json.loads(text) if path != "/" else text

        def controller(action, body=None, code=200):
            return call(f"/api/plugins/{READER}/{action}", "POST", body or {}, code)

        logs = home / "host.log"
        with logs.open("wb") as output:
            proc = subprocess.Popen([str(binary), "serve", "--isolated-api", "--db", str(db), "--port",
                                     str(port), "--site", str(site), "--reader", str(home / "legacy-reader-absent"),
                                     "--assets", str(assets)], cwd=home, env=env, stdout=output,
                                    stderr=subprocess.STDOUT, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            try:
                for _ in range(75):
                    try:
                        assert b"Isolated workbench" in call("/")
                        break
                    except urllib.error.URLError:
                        if proc.poll() is not None:
                            raise RuntimeError(logs.read_text(encoding="utf-8", errors="replace"))
                        time.sleep(.1)
                else:
                    raise RuntimeError("host did not start")
                if args.edge_only:
                    edge_test(call, controller, manifest, data, evidence)
                    print("Dedicated Edge integration passed: rendered fixture, browser-only trace, receipt, cleanup")
                    return
                if args.p3_only:
                    optional_report_test(call, controller, manifest, program, data, evidence)
                    print("P3 report integration passed: capability, versions, data retention, audit, Reader and core")
                    return
                assert any(i["key"] == "reader_release" and i["status"] == "missing"
                           for i in call("/api/install/preflight")["items"])
                assert call("/api/browser-routing/desktop")
                discovered = subprocess.check_output([str(binary), "browser-work", "discover", "--db", str(db)],
                                                     cwd=home, env=env)
                assert json.loads(discovered)
                saved = call("/api/install/config")
                plugin_data = data / "plugins" / READER
                values = {"reader.browser_provider": "edge", "reader.profile_root": str(plugin_data / "test-profile"),
                          "reader.cache_dir": str(plugin_data / "test-cache"), "reader.receipt_dir": str(plugin_data / "test-receipts")}
                for bad in ({"reader.browser_provider": "firefox"}, {"install_root": str(home)}, {"reader.cache_dir": str(home)}):
                    call("/api/install/config", "PUT", {**values, **bad}, 400)
                    assert call("/api/install/config") == saved
                applied = call("/api/install/config", "PUT", values)
                assert applied == call("/api/install/config")
                assert all(applied[k] == v for k, v in values.items())
                evidence["saved_and_read_back"] = applied
                call("/api/plugins", "POST", {"manifest": manifest}, 201)
                scan = call("/api/install/preflight")
                assert all(any(i["key"] == key and i["status"] == "pass" for i in scan["items"])
                           for key in ("python", "uv", "plugin.json", "reader_release", "db"))
                evidence["preflight"] = scan
                health = lambda: next(v for v in call("/api/plugins/health")["plugins"] if v["id"] == READER)
                assert health()["installed"] and health()["running"] is False
                controller("enable")
                before = health()
                assert before["running"] and before["status"] == "healthy" and before["reader"]["can_read"] is None
                assert before["reader"]["browser_provider"] == "edge_cdp_profile"
                evidence["before_read"] = before
                call(f"/api/plugins/{READER}/probe", "POST", {}, 403, {"Origin": "https://other.example"})
                result = controller("probe")
                receipt = result["receipt"]
                assert receipt["result"]["title"] == "Example Domain"
                assert "without needing permission" in receipt["result"]["clean_text"]
                assert receipt == json.loads(Path(result["receipt_path"]).read_text(encoding="utf-8"))
                assert Path(result["receipt_path"]).parent.samefile(values["reader.receipt_dir"])
                assert (Path(values["reader.cache_dir"]) / "reader_cache.sqlite3").is_file()
                after = health()
                assert after["reader"]["can_read"] is True and after["reader"]["browser_verified"] is False
                evidence["read"] = {"request_id": receipt["request_id"], "schema_version": receipt["schema_version"],
                                    "url": receipt["result"]["final_url"], "title": receipt["result"]["title"],
                                    "text": receipt["result"]["clean_text"], "quality": receipt["result"]["quality"]["level"],
                                    "receipt_path": result["receipt_path"], "health": after}
                evidence["runtime_config"] = json.loads((plugin_data / "reader.json").read_text(encoding="utf-8"))
                controller("uninstall", code=409)
                # A staged version with a different manifest but unchanged Reader code fails its real version handshake.
                next_manifest = {**manifest, "version": "0.1.1"}
                next_root = staged.with_name(next_manifest["version"])
                shutil.copytree(staged, next_root)
                (next_root / "plugin.json").write_text(json.dumps(next_manifest), encoding="utf-8")
                controller("upgrade", {"manifest": next_manifest}, 409)
                assert health()["reader"]["version"] == manifest["version"]
                assert health()["reader"]["can_read"] is True
                controller("disable")
                assert health()["running"] is False
                controller("probe", code=409)
                events = (plugin_data / "sidecar.log").read_text(encoding="utf-8").splitlines()
                for event in filter(lambda v: v.get("event") == "started", map(json.loads, events)):
                    with socket.socket() as s:
                        s.settimeout(1)
                        assert s.connect_ex(("127.0.0.1", event["port"])) != 0
                assert Path(result["receipt_path"]).is_file()
                evidence["closed_reader_ports"] = [json.loads(e)["port"] for e in events if json.loads(e).get("event") == "started"]

                optional = {"schema_version": 1, "id": "local.fixture", "display_name": "Fixture",
                            "version": "1.0.0", "kind": "optional", "entry": {"command": "fixture.exe"},
                            "uninstall": {"mode": "remove", "preserve_data": False}}
                for ver in ("1.0.0", "2.0.0"):
                    folder = program / optional["id"] / ver
                    folder.mkdir(parents=True)
                    (folder / "plugin.json").write_text(json.dumps({**optional, "version": ver}), encoding="utf-8")
                    (folder / "fixture.exe").write_text(f"fixture version {ver}", encoding="utf-8")
                marker = data / "plugins" / optional["id"] / "user.txt"
                marker.parent.mkdir()
                marker.write_text("preserve user data", encoding="utf-8")
                call("/api/plugins", "POST", optional, 201)
                call("/api/plugins/local.fixture/upgrade", "POST", {"manifest": {**optional, "version": "2.0.0"}})
                active = lambda: next(row for row in call("/api/plugins")["plugins"] if row["id"] == optional["id"])
                assert (Path(active()["root"]) / "fixture.exe").read_text() == "fixture version 2.0.0"
                call("/api/plugins/local.fixture/rollback", "POST", {})
                assert (Path(active()["root"]) / "fixture.exe").read_text() == "fixture version 1.0.0"
                assert call("/api/plugins/local.fixture/uninstall", "POST", {})["data_preserved"]
                assert not (program / optional["id"]).exists()
                assert marker.read_text(encoding="utf-8") == "preserve user data"
                evidence["audit"] = call("/api/plugins/audit")["audit"]
            finally:
                if proc.poll() is None:
                    try:
                        controller("disable")
                    except (AssertionError, urllib.error.URLError):
                        pass
                proc.terminate()
                proc.wait(timeout=10)
                if args.evidence:
                    args.evidence.write_text(json.dumps(evidence, ensure_ascii=False, indent=2), encoding="utf-8")
    print("Reader host integration passed: config, preflight, known content, failed upgrade, stop, rollback, uninstall")


if __name__ == "__main__":
    main()
