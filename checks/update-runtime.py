"""Probe real installed-host update wiring without launching a browser or Setup."""
import argparse
import json
import os
from pathlib import Path
import queue
import shutil
import socket
import subprocess
from tempfile import TemporaryDirectory
import threading
import time
from urllib.request import Request, urlopen

from installed import READER, seed


def reject_tls(server, observed):
    with server.accept()[0] as connection:
        connection.settimeout(10)
        observed.put(connection.recv(32))
        connection.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")


def smoke(host, reader_source):
    with TemporaryDirectory(prefix="yangmao-update-host-") as temp, socket.socket() as server:
        server.bind(("127.0.0.1", 0))
        server.listen(1)
        server.settimeout(15)
        observations = queue.Queue()
        threading.Thread(target=reject_tls, args=(server, observations), daemon=True).start()

        root = Path(temp)
        bundle = root / "program" / "workbench"
        data = root / "data"
        manifest = reader_source / "plugins" / READER / "plugin.json"
        reader_version = json.loads(manifest.read_text(encoding="utf-8-sig"))["version"]
        reader = bundle / "plugins" / READER / reader_version
        for directory in ("assets", "site/docs/operations", "runtime", "seed"):
            (bundle / directory).mkdir(parents=True, exist_ok=True)
        for file in ("assets/index.html", "runtime/python.exe", "runtime/uv.exe"):
            (bundle / file).write_bytes(b"placeholder; never executed")
        for file in ("scripts/reader_preflight.py", "src/pyaireader/sidecar.py"):
            path = reader / file
            path.parent.mkdir(parents=True, exist_ok=True)
            (reader / file).write_bytes(b"placeholder; never executed")
        shutil.copyfile(manifest, reader / "plugin.json")
        (bundle / "bundle.json").write_text(json.dumps({
            "schema_version": 1, "version": "1.9.9", "reader_version": reader_version,
        }), encoding="utf-8")
        (bundle / "update.json").write_text(json.dumps({
            "manifest_url": f"https://127.0.0.1:{server.getsockname()[1]}/latest.json",
        }), encoding="utf-8")
        seed(bundle / "seed/ops.sqlite3")
        proc = subprocess.Popen([str(host), "serve", "--installed", "--app-root", str(bundle),
                                 "--data-root", str(data), "--port", "0"], cwd=bundle,
                                env={**os.environ, "YANGMAO_INSTALLED_SHELL": "1"},
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        try:
            output = queue.Queue()
            threading.Thread(target=lambda: output.put(proc.stdout.readline()), daemon=True).start()
            parts = output.get(timeout=25).decode().split()
            assert parts[0] == "YANGMAO_HOST_READY", parts
            base = f"http://127.0.0.1:{parts[1]}"

            def call(path, body=None):
                req = Request(base + path, data=body, headers={"Content-Type": "application/json"})
                with urlopen(req, timeout=5) as response:
                    return json.load(response)

            before = call("/api/update")
            assert before == {"status": "idle", "current_version": "1.9.9", "target": None,
                              "error": None, "rollback_target": None}, before
            call("/api/update/check", b"{}")
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                after = call("/api/update")
                if after["status"] != "checking":
                    break
                time.sleep(0.05)
            assert after["status"] == "error" and after["error"]["code"] == "check_failed", after
            assert after["current_version"] == before["current_version"] and after["target"] is None, after
            assert observations.get(timeout=1).startswith(b"\x16\x03")
            assert not (data / "updates").exists() and not (data / "active-version").exists()
            assert READER in json.dumps(call("/api/plugins"))
            print(json.dumps({"check_error": after["error"]["code"], "old_host_still_serving": True,
                              "required_reader_still_registered": True, "setup_launched": False}))
        finally:
            if proc.poll() is None:
                proc.terminate()
            _, error = proc.communicate(timeout=10)
            if error:
                print(error.decode("utf-8", errors="replace"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", required=True, type=Path)
    parser.add_argument("--reader-source", required=True, type=Path)
    args = parser.parse_args()
    smoke(args.host.resolve(strict=True), args.reader_source.resolve(strict=True))
