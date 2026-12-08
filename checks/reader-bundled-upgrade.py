"""Reopen an upgraded installed host with a compatible new Reader and the same user data."""
import argparse
import json
from pathlib import Path
import re
import shutil
import sys
from tempfile import TemporaryDirectory

from installed import READER, copy_test_python, seed, serving

OLD_HOST, NEW_HOST = "1.9.9", "1.10.0"


def bundle(root, host, reader_source, manifest, binary, runtime=None):
    program = root / host / "workbench"
    (program / "site/docs/operations").mkdir(parents=True)
    (program / "assets").mkdir()
    (program / "assets/index.html").write_text(f"<title>Upgrade fixture {host}</title>", encoding="utf-8")
    shutil.copy2(binary, program / "yangmao-ops.exe")
    if runtime is None:
        (program / "runtime").mkdir()
        copy_test_python(program / "runtime")
    else:
        shutil.copytree(runtime, program / "runtime")
    release = program / "plugins" / READER / manifest["version"]
    (release / "scripts").mkdir(parents=True)
    shutil.copytree(reader_source / "src", release / "src", ignore=shutil.ignore_patterns("__pycache__"))
    shutil.copy2(reader_source / "scripts/reader_preflight.py", release / "scripts/reader_preflight.py")
    (release / "plugin.json").write_text(json.dumps(manifest), encoding="utf-8")
    sidecar = release / "src/pyaireader/sidecar.py"
    updated, matches = re.subn(r'^PLUGIN_VERSION = "[^"]+"$', f'PLUGIN_VERSION = "{manifest["version"]}"',
                              sidecar.read_text(encoding="utf-8"), flags=re.MULTILINE)
    assert matches == 1
    sidecar.write_text(updated, encoding="utf-8")
    (program / "bundle.json").write_text(json.dumps({
        "schema_version": 1, "version": host, "reader_version": manifest["version"],
    }), encoding="utf-8")
    return program, release


def check(call, program, version, state, host):
    assert call("/api/update")["current_version"] == host
    registered = next(x for x in call("/api/plugins")["plugins"] if x["id"] == READER)
    assert registered["manifest"]["version"] == version
    assert registered["state"] == state and Path(registered["root"]).samefile(program)
    health = next(x for x in call("/api/plugins/health")["plugins"] if x["id"] == READER)
    assert health["installed"] and health["state"] == state
    assert health["reader"]["managed_browser"] is None
    if state == "enabled":
        assert health["running"] and health["status"] == "healthy", health
        assert health["reader"]["reported"] and health["reader"]["version"] == version, health
    else:
        assert not health["running"] and not health["reader"]["reported"], health
    assert call("/api/days") == ["2026-12-07"]
    return health["reader"]["version"]


def test_upgrade(args):
    manifest = json.loads((args.reader_source / "plugins" / READER / "plugin.json").read_text(encoding="utf-8-sig"))
    a = manifest["version"]
    major, minor, patch = a.split(".")
    b = f"{major}.{minor}.{int(patch) + 1}"
    with TemporaryDirectory(prefix="bundled-reader-upgrade-", dir=args.temp_root) as temp:
        root = Path(temp)
        old, reader_a = bundle(root, OLD_HOST, args.reader_source, manifest, args.old_binary)
        new, reader_b = bundle(root, NEW_HOST, args.reader_source, {**manifest, "version": b}, args.binary,
                               old / "runtime")
        (old / "seed").mkdir()
        seed(old / "seed/ops.sqlite3")
        for state in ("enabled", "disabled"):
            data = root / f"data-{state}"
            user_reader = data / "plugins" / READER
            cache = user_reader / "kept cache"
            config = {"reader.cache_dir": str(cache)}
            with serving(old, data, old / "yangmao-ops.exe") as (call, _):
                cache.mkdir(parents=True, exist_ok=True)
                saved = call("/api/install/config", body=config, method="PUT")
                assert Path(saved["reader.cache_dir"]).samefile(cache)
                if state == "enabled":
                    call(f"/api/plugins/{READER}/enable", body={})
                old_live = check(call, reader_a, a, state, OLD_HOST)
            sentinel = cache / "keep.txt"
            sentinel.write_text("kept across the Reader upgrade", encoding="utf-8")
            reader_json = user_reader / "reader.json"
            before = reader_json.read_bytes() if reader_json.exists() else None
            with serving(new, data, new / "yangmao-ops.exe") as (call, _):
                new_live = check(call, reader_b, b, state, NEW_HOST)
                saved = call("/api/install/config")
                assert Path(saved["reader.cache_dir"]).samefile(cache)
                audit = [row for row in call("/api/plugins/audit")["audit"] if row["plugin_id"] == READER]
                assert len([row for row in audit if row["action"] == "install"]) == 1
                upgraded = [row for row in audit if row["action"] == "upgrade"]
                assert len(upgraded) == 1, upgraded
                assert (upgraded[0]["old_version"], upgraded[0]["new_version"], upgraded[0]["result"]) == (a, b, "success")
                assert sentinel.read_text(encoding="utf-8") == "kept across the Reader upgrade"
                after = reader_json.read_bytes() if reader_json.exists() else None
                assert before == after and (after is not None) == (state == "enabled")
            print(json.dumps({"state": state, "old_host": OLD_HOST, "new_host": NEW_HOST,
                              "registered_reader": b, "old_live_reader": old_live, "new_live_reader": new_live,
                              "config_and_cache_retained": True, "upgrade_audited": True, "setup_launched": False}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reader-source", required=True, type=Path)
    parser.add_argument("--temp-root", required=True, type=Path)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--old-binary", type=Path, help="Pre-change executable, if available; defaults to --binary")
    args = parser.parse_args()
    if sys.version_info[:2] != (3, 11) or not shutil.which("uv"):
        parser.error("the fixture needs local Windows Python 3.11 and uv")
    args.old_binary = args.old_binary or args.binary
    test_upgrade(args)
