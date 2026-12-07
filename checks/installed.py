"""Exercise the installation runtime with a disposable C-drive release-shaped fixture."""
import argparse
import base64
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import queue
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
READER = "yangmao.reader.pyaireader"
REPORT = "yangmao.report.snapshot-coverage"


def launch(program, data, engine, desktop=False):
    env = {**os.environ, "YANGMAO_PLUGIN_ROOT": str(data / "wrong-plugin-path"),
           "YANGMAO_READER_PYTHON": str(data / "wrong-python.exe"),
           "PYTHONHOME": str(data / "wrong-python-home")}
    if desktop:
        env["YANGMAO_INSTALLED_SHELL"] = "1"
    return subprocess.Popen([str(engine), "serve", "--installed", "--app-root", str(program),
                             "--data-root", str(data), "--port", "0"], cwd=program, env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))


@contextmanager
def serving(program, data, engine, desktop=False, expect_reopen=False):
    proc = launch(program, data, engine, desktop)
    results = queue.Queue()
    t = threading.Thread(target=lambda: results.put(proc.stdout.readline().decode().strip()), daemon=True)
    t.start()
    try:
        line = results.get(timeout=35)
        if not line.startswith("YANGMAO_HOST_READY "):
            _, detail = proc.communicate(timeout=10)
            raise RuntimeError(detail.decode("utf-8", errors="replace") or f"Unexpected startup output: {line!r}")
        url = "http://127.0.0.1:" + line.split()[1]

        def call(path, code=200, body=None, method=None):
            req = urllib.request.Request(url + path, None if body is None else json.dumps(body).encode(),
                                         {"Content-Type": "application/json"}, method=method)
            try:
                r = urllib.request.urlopen(req, timeout=30)
            except urllib.error.HTTPError as exc:
                r = exc
            with r:
                result = r.read()
                assert r.status == code, (path, r.status, result)
                return result.decode() if path == "/" else json.loads(result)
        yield call, url
        if expect_reopen:
            out, detail = proc.communicate(timeout=15)
            assert proc.returncode == 0 and b"YANGMAO_REOPEN" in out.splitlines(), (proc.returncode, out, detail)
    finally:
        if proc.poll() is None:
            proc.terminate()
        proc.communicate(timeout=10)


def seed(path):
    with sqlite3.connect(path) as c:
        c.executescript("CREATE TABLE snapshots(day TEXT PRIMARY KEY, body TEXT NOT NULL, rev INTEGER NOT NULL);"
                        "INSERT INTO snapshots VALUES ('2026-12-07','{}',1);")
    c.close()


def copy_test_python(dst):
    actual = Path(sys.executable).parent
    for name in ("python.exe", "python3.dll", "python311.dll", "vcruntime140.dll", "vcruntime140_1.dll"):
        shutil.copy2(actual / name, dst / name)
    for name in ("DLLs", "Lib"):
        shutil.copytree(actual / name, dst / name,
                        ignore=shutil.ignore_patterns("site-packages", "__pycache__", "test", "tests", "tkinter", "idlelib"))
    shutil.copy2(shutil.which("uv"), dst / "uv.exe")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--reader-source", type=Path, required=True)
    p.add_argument("--binary", type=Path, default=ROOT / "target/debug/yangmao-ops.exe")
    p.add_argument("--temp-root", type=Path, required=True)
    p.add_argument("--evidence", type=Path)
    args = p.parse_args()
    if sys.version_info[:2] != (3, 11) or not shutil.which("uv"):
        p.error("the fixture needs the local Windows Python 3.11 and uv to copy a minimal runtime")
    evidence = {}
    with tempfile.TemporaryDirectory(prefix="installed-workbench-", dir=args.temp_root) as tmp:
        home = Path(tmp)
        program, data = home / "release tree" / "workbench", home / "user data"
        program.mkdir(parents=True)
        executable = shutil.copy2(args.binary, program / "yangmao-ops.exe")
        (program / "site/docs/operations").mkdir(parents=True)
        (program / "assets").mkdir()
        (program / "assets/index.html").write_text(
            '<!doctype html><meta name="application-name" content="Yangmao Workbench Next"><title>Installed fixture</title>',
            encoding="utf-8")
        runtime = program / "runtime"
        runtime.mkdir()
        copy_test_python(runtime)
        manifest = args.reader_source / "plugins" / READER / "plugin.json"
        m = json.loads(manifest.read_text(encoding="utf-8-sig"))
        dst = program / "plugins" / READER / m["version"]
        dst.mkdir(parents=True)
        shutil.copy2(manifest, dst / "plugin.json")
        shutil.copytree(args.reader_source / "src", dst / "src", ignore=shutil.ignore_patterns("__pycache__"))
        (dst / "scripts").mkdir()
        shutil.copy2(args.reader_source / "scripts/reader_preflight.py", dst / "scripts")
        (program / "bundle.json").write_text(json.dumps(
            {"schema_version": 1, "version": "0.1.0", "reader_version": m["version"]}), encoding="utf-8")
        template = program / "seed/ops.sqlite3"
        template.parent.mkdir()
        # No library should produce a blank business database when the template is absent or invalid.
        for after in ("missing", "invalid"):
            if after == "invalid":
                template.write_bytes(b"invalid")
            failed = launch(program, data, executable)
            _, detail = failed.communicate(timeout=20)
            assert failed.returncode != 0 and not (data / "ops.sqlite3").exists(), detail
            evidence[after + "_seed_refused"] = True
        template.unlink()
        seed(template)
        template_hash = hashlib.sha256(template.read_bytes()).hexdigest()

        src = ROOT / "plugins" / REPORT / "1.0.0"
        directory_request = {"schema_version": 1}
        for key, filename in (("manifest_base64", "plugin.json"), ("report_base64", "report.json")):
            directory_request[key] = base64.b64encode((src / filename).read_bytes()).decode()
        chosen_file = home / "selection fixture.ymplugin"
        chosen_file.write_text(json.dumps(directory_request), encoding="utf-8")
        file_request = json.loads(chosen_file.read_bytes())
        assert file_request == directory_request
        with serving(program, data, executable) as (call, url):
            assert "Installed fixture" in call("/")
            assert call("/api/days") == ["2026-12-07"]
            rows = call("/api/plugins")["plugins"]
            assert [(p["id"], p["state"]) for p in rows] == [(READER, "disabled")]
            assert Path(rows[0]["root"]).samefile(dst)
            scan = call("/api/install/preflight")
            assert all(any(i["key"] == key and i["status"] == "pass" for i in scan["items"])
                       for key in ("reader_release", "python", "uv", "db"))
            uv = next(i for i in scan["items"] if i["key"] == "uv")
            assert Path(uv["detail"]).samefile(runtime / "uv.exe")
            call(f"/api/plugins/{READER}/enable", body={})
            status = next(p for p in call("/api/plugins/health")["plugins"] if p["id"] == READER)
            assert status["status"] == "healthy" and status["running"] and status["reader"]["reported"]
            call(f"/api/plugins/{READER}/disable", body={})
            assert not (data / "plugin-programs" / REPORT).exists()
            bad = {**file_request, "report_base64": base64.b64encode(b"changed").decode()}
            call("/api/install/local-plugin", code=400, body=bad)
            assert not (data / "plugin-programs" / REPORT).exists()
            result = call("/api/install/local-plugin", code=201, body=file_request)
            assert result["id"] == REPORT and result["state"] == "disabled"
            assert (data / "plugin-programs" / REPORT / "1.0.0/report.json").read_bytes() == (src / "report.json").read_bytes()
            call("/api/install/local-plugin", code=409, body=directory_request)
            call(f"/api/plugins/{REPORT}/enable", body={})
            item = next(p for p in call("/api/plugins/health")["plugins"] if p["id"] == REPORT)
            report = call(item["capability_href"])
            assert report["dates"] == ["2026-12-07"]
            evidence.update(host=url, mandatory_reader=rows[0], reader_health=status, reader_preflight=scan["summary"],
                            file_install=result, report=report)
        # Reopen the same directory and check that both user DB registrations are retained.
        with serving(program, data, executable) as (call, _):
            assert call("/api/days") == ["2026-12-07"]
            assert call(f"/api/plugins/{REPORT}/report") == report
            history = call("/api/plugins/audit")["audit"]
            assert len([r for r in history if r["plugin_id"] == READER and r["action"] == "install"]) == 1
            evidence["retained_after_restart"] = True
            evidence["audit"] = history
        assert template_hash == hashlib.sha256(template.read_bytes()).hexdigest()
        evidence["seed_unchanged"] = True
    if args.evidence:
        args.evidence.write_text(json.dumps(evidence, ensure_ascii=False, indent=2), encoding="utf-8")
    print("Installed host passed: validated seed, bundled Reader, file selection, capability and persistence")


if __name__ == "__main__":
    main()
