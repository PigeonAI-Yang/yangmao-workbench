"""Windows rehearsal: mock installer selection, then real installed-host rollback."""
import argparse
from contextlib import closing
import hashlib
import json
from pathlib import Path
import re
import runpy
import sqlite3
import sys
from tempfile import TemporaryDirectory

from installed import READER, seed, serving

FIXTURE = runpy.run_path(str(Path(__file__).with_name("reader-bundled-upgrade.py")))
OLD, NEW = "1.9.9", "1.10.0"
CALENDAR = "/api/days/2026-12-07/calendar"
NOTE = "this saved business record was added while the new host was active"


def configured_program(program):
    path = program / "bundle.json"
    meta = json.loads(path.read_bytes())
    meta["rollback_contract"] = "workbench-data.v1"
    path.write_text(json.dumps(meta), encoding="utf-8")


def signature(db):
    sha = hashlib.sha256()
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as con:
        for row in con.execute("SELECT type,name,tbl_name,coalesce(sql,'') FROM sqlite_schema "
                               "WHERE substr(name,1,7)<>'sqlite_' ORDER BY type,name"):
            for col in row:
                sha.update(col.encode("utf-8") + b"\x00")
    return sha.hexdigest()


def live(call, core, reader):
    assert call("/api/update")["current_version"] == core
    plug = next(p for p in call("/api/plugins/health")["plugins"] if p["id"] == READER)
    assert plug["running"] and plug["status"] == "healthy", plug
    assert plug["reader"]["version"] == reader and plug["reader"]["managed_browser"] is None, plug


def binary_identity(path):
    path = path.resolve(strict=True)
    with path.open("rb") as stream:
        return {"path": str(path), "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}


def test(args, inputs):
    old_version, new_version = args.old_version, args.new_version
    manifest = json.loads((args.reader_source / "plugins" / READER / "plugin.json").read_text(encoding="utf-8-sig"))
    a = manifest["version"]
    p = a.split(".")
    b = ".".join(p[:2] + [str(int(p[2]) + 1)])
    with TemporaryDirectory(prefix="workbench-local-rollback-", dir=args.temp_root) as temp:
        root = Path(temp)
        versions = root / "versions"
        data = root / "data"
        old_file, new_file = (Path(inputs[side]["path"]) for side in ("old_host", "new_host"))
        old, _ = FIXTURE["bundle"](versions, old_version, args.reader_source, manifest, old_file)
        new, _ = FIXTURE["bundle"](versions, new_version, args.reader_source, {**manifest, "version": b}, new_file,
                                   old / "runtime")
        for side, program in (("old_host", old), ("new_host", new)):
            assert binary_identity(program / "yangmao-ops.exe")["sha256"] == inputs[side]["sha256"], side
        for program in (old, new):
            configured_program(program)
            (program.parent / "yangmao-ops-shell.exe").write_bytes(b"placeholder; desktop shell selector is checked separately")
        (old / "seed").mkdir()
        seed(old / "seed/ops.sqlite3")
        config = data / "plugins" / READER / "data cache"
        with serving(old, data, old / "yangmao-ops.exe", desktop=True) as (call, _):
            config.mkdir(parents=True)
            call("/api/install/config", body={"reader.cache_dir": str(config)}, method="PUT")
            call(f"/api/plugins/{READER}/enable", body={})
            live(call, old_version, a)
        # Same local pair that the signed update helper creates after Setup. The Rust test exercises that helper.
        active = data / "active-version"
        active.write_text(new_version, encoding="utf-8")
        (data / "rollback-pair.json").write_text(json.dumps({
            "prior": old_version, "current": new_version, "schema_sha256": signature(data / "ops.sqlite3"),
        }), encoding="utf-8")
        with serving(new, data, new / "yangmao-ops.exe", desktop=True, expect_reopen=True) as (call, _):
            live(call, new_version, b)
            assert call("/api/update")["rollback_target"] == {"version": old_version}
            call(CALENDAR, body={"action": "pause", "channel": "x", "note": NOTE})
            assert call(CALENDAR)["pauses"][0]["reason"] == NOTE
            call("/api/update/rollback", code=409, body={"version": new_version})
            assert active.read_text() == new_version
            answer = call("/api/update/rollback", body={"version": old_version})
            assert answer["status"] == "restarting", answer
        assert active.read_text() == old_version
        for _ in range(2):
            with serving(old, data, old / "yangmao-ops.exe", desktop=True) as (call, _):
                live(call, old_version, b)
                assert Path(call("/api/install/config")["reader.cache_dir"]).samefile(config)
                assert call(CALENDAR)["pauses"][0]["reason"] == NOTE
                assert call("/api/update")["rollback_target"] is None
                assert (data / "local-rollback").read_text().splitlines() == [old_version, new_version]
                assert active.read_text() == old_version
    assert not root.exists(), root
    print(json.dumps({**inputs, "reopened_core": old_version,
                      "reader_live": b, "saved_record_retained": True, "config_retained": True,
                      "rollback_host_exited_cleanly": True, "second_reopen_stayed_rolled_back": True,
                      "temporary_tree_removed": True,
                      "setup_launched": False}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--old-binary", type=Path)
    parser.add_argument("--new-binary", type=Path)
    parser.add_argument("--binary", type=Path, help="Same-build directory fixture only")
    parser.add_argument("--old-version", default=OLD, help="Old bundle/directory version label")
    parser.add_argument("--new-version", default=NEW, help="New bundle/directory version label")
    parser.add_argument("--reader-source", required=True, type=Path)
    parser.add_argument("--temp-root", required=True, type=Path)
    args = parser.parse_args()
    if args.binary and (args.old_binary or args.new_binary):
        parser.error("use --binary only for the same-build fixture, or pass --old-binary and --new-binary")
    if not args.binary and not (args.old_binary and args.new_binary):
        parser.error("pass both --old-binary and --new-binary, or --binary for the directory fixture")
    number = r"(0|[1-9][0-9]{0,8})(\.(0|[1-9][0-9]{0,8})){2}"
    labels = [args.old_version, args.new_version]
    if not all(re.fullmatch(number, label) for label in labels) or tuple(map(int, labels[0].split("."))) >= tuple(
        map(int, labels[1].split("."))
    ):
        parser.error("bundle labels must be increasing numeric x.y.z versions")
    old = binary_identity(args.binary or args.old_binary)
    new = binary_identity(args.binary or args.new_binary)
    if not args.binary and old["sha256"] == new["sha256"]:
        parser.error("old and new binaries are identical; use --binary for the same-build directory fixture")
    inputs = {"scope": "same_build_directory_switch" if args.binary else "distinct_host_binaries",
              "version_directories": labels, "old_host": old, "new_host": new}
    print(json.dumps({"test_inputs": inputs}), file=sys.stderr, flush=True)
    test(args, inputs)
