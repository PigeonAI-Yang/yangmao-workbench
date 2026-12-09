"""Build-chain step: download each rollback_from release's published Setup, verify it
against its signed manifest, extract the old host binary, and run the real rollback
rehearsal (checks/local_rollback.py) — producing chain evidence files.

Per CTO design ruling (2026-12-09, sixth pipeline defect): rollback evidence must be
produced by the build chain itself; the static config backfill channel is abolished.
Trust anchor for old binaries is the audit chain itself: the release's signed
latest.json manifest pins the published Setup's sha256/size; we verify bytes before
unpacking. The extracted host's sha256 is measured and recorded as audit transparency.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from urllib.request import ProxyHandler, Request, build_opener

sys.path.insert(0, str(Path(__file__).resolve().parent))
from release_flow import require, opened, public, MAX_MANIFEST, sha  # noqa: E402

REPO = "PigeonAI-Yang/yangmao-workbench"
BASE = f"https://github.com/{REPO}/releases/"
SETUP_ASSET = "YangmaoWorkbench-Setup-x64.exe"
HOST_MEMBER = "workbench\\yangmao-ops.exe"
HARNESS_LIMIT = 64 * 1024


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def fetch(opener, url, limit=None):
    req = Request(url, headers={"Accept-Encoding": "identity", "Cache-Control": "no-cache",
                                "User-Agent": "workbench-rollback-rehearsal"})
    with opener.open(req, timeout=120) as response:
        require(response.status == 200, f"download failed for {url} (status not 200)")
        if limit is None:
            return response.read()
        data = response.read(limit + 1)
        require(len(data) <= limit, f"download exceeded size limit for {url}")
        return data


def verified_manifest(opener, verify_key, tag):
    """Read the version's signed latest.json through the tag's own download URL."""
    url = BASE + f"download/{tag}/latest.json"
    raw = fetch(opener, url, MAX_MANIFEST)
    doc = opened(verify_key, raw, MAX_MANIFEST)
    require(doc["version"] == tag.lstrip("v") and doc["platform"] == "windows-x64"
            and doc["schema_version"] == 1, f"{tag}: signed manifest identity mismatch")
    require(doc["setup_url"] == BASE + f"download/{tag}/{SETUP_ASSET}",
            f"{tag}: signed manifest setup_url mismatch")
    return doc, raw


def extract_host(seven_zip, setup_path, target_dir):
    member = "workbench\\yangmao-ops.exe"
    result = subprocess.run([str(seven_zip), "e", str(setup_path), member, f"-o{target_dir}", "-y"],
                            capture_output=True, timeout=600)
    require(result.returncode == 0, f"NSIS unpack failed: {result.stderr.decode('utf-8', 'replace')[-300:]}")
    host = Path(target_dir) / "yangmao-ops.exe"
    require(host.is_file() and host.stat().st_size > 1024 * 1024, "extracted host missing or implausibly small")
    return host


def prepare_reader_source(stage, workdir):
    """local_rollback expects reader_source carrying both the flat reader tree
    (src/, scripts/) and plugins/<id>/plugin.json. The snapshot ships reader/
    flat; adapt by copying the tree and laying plugin.json at the nested path."""
    src_root = Path(workdir) / "reader-source"
    stage_reader = Path(stage) / "src" / "reader"
    require((stage_reader / "plugin.json").is_file() and (stage_reader / "src").is_dir(),
            "snapshot reader/ source tree incomplete")
    shutil.copytree(stage_reader, src_root)
    nested = src_root / "plugins" / "yangmao.reader.pyaireader"
    nested.mkdir(parents=True, exist_ok=True)
    for name in ("plugin.json", "LICENSE"):
        if (stage_reader / name).is_file():
            shutil.copy2(stage_reader / name, nested / name)
    return src_root


def rehearse(prev, stage, out_dir, verify_key, opener, seven_zip, python_exe, snapshot):
    tag = f"v{prev}"
    doc, manifest_raw = verified_manifest(opener, verify_key, tag)
    setup_url = BASE + f"download/{tag}/{SETUP_ASSET}"
    with tempfile.TemporaryDirectory(prefix=f"rollback-rehearsal-{prev}-") as tmpname:
        tmp = Path(tmpname)
        setup = tmp / "setup.exe"
        raw = fetch(opener, setup_url)
        setup.write_bytes(raw)
        size_ok = len(raw) == doc["size"]
        digest = sha256_file(setup)
        require(size_ok and digest == doc["sha256"],
                f"{tag}: published Setup does not match signed manifest (sha256/size) - trust anchor failure, refusing rehearsal")
        unpack_dir = tmp / "unpack"
        unpack_dir.mkdir()
        host = extract_host(seven_zip, setup, unpack_dir)
        host_sha = sha256_file(host)
        reader_source = prepare_reader_source(stage, tmp)
        new_host = Path(stage) / "src" / "target" / "x86_64-pc-windows-msvc" / "release" / "yangmao-ops.exe"
        require(new_host.is_file(),
                "new host missing - rehearsal must reuse the exact cargo output that enters packaging")
        evidence_out = Path(out_dir) / f"rollback-evidence-{prev}.json"
        witness_out = Path(out_dir) / f"rollback-witness-{prev}.json"
        harness = Path(stage) / "src" / "checks" / "local_rollback.py"
        require(harness.is_file(), "versioned harness checks/local_rollback.py missing from snapshot")
        temp_root = tmp / "rehearsal-temp"
        temp_root.mkdir(exist_ok=True)
        cmd = [python_exe, str(harness),
               "--old-binary", str(host), "--new-binary", str(new_host),
               "--reader-source", str(reader_source), "--temp-root", str(temp_root),
               "--old-version", prev, "--new-version", "9.0.0"]
        env = dict(os.environ)
        env["PYTHONIOENCODING"] = "utf-8"
        proc = subprocess.run(cmd, capture_output=True, timeout=2400, env=env)
        stderr = proc.stderr.decode("utf-8", "replace")
        stdout = proc.stdout.decode("utf-8", "replace")
        require(proc.returncode == 0,
                f"{tag}: rehearsal execution failed (rc={proc.returncode}): {stderr[-400:]} {stdout[-200:]}")
        witness_raw = stdout.encode("utf-8")
        require(0 < len(witness_raw) <= HARNESS_LIMIT, "rehearsal witness output empty or oversized")
        witness_out.write_bytes(witness_raw)
        result = json.loads(stdout)
        require(result.get("reopened_core") == prev and result.get("rollback_host_exited_cleanly") is True
                and result.get("saved_record_retained") is True and result.get("config_retained") is True
                and result.get("second_reopen_stayed_rolled_back") is True,
                f"{tag}: rehearsal not proven - old host reopen, data retention, rollback persistence must all be true")
        require(result.get("setup_launched") is False, "rehearsal must never run the real installer")
        require(result.get("new_host", {}).get("sha256") == sha256_file(new_host),
                "harness-tested new host differs from the cargo output entering the package")
        evidence = {
            "schema": "workbench.rollback-evidence.v1",
            "previous": prev,
            "snapshot": snapshot,
            "old_host_reopened": True,
            "post_upgrade_writes_preserved": True,
            "new_reader_ran_with_saved_config": True,
            "receipt_ref": f"file:{witness_out.as_posix()}",
            "receipt_witness_sha256": sha(witness_raw),
            "old_host_sha256": host_sha,
            "new_host_sha256": result["new_host"]["sha256"],
            "old_host_size": host.stat().st_size,
            "old_host_source": {
                "kind": "github-release-asset", "tag": tag, "setup_url": setup_url,
                "setup_sha256": doc["sha256"], "setup_size": doc["size"],
                "manifest_sha256": sha(manifest_raw),
                "setup_bytes_verified_against_signed_manifest": True,
                "extracted_member": HOST_MEMBER,
            },
            "reader_version_after_rollback": result.get("reader_live"),
            "scope": result.get("scope"),
        }
        evidence_out.write_text(json.dumps(evidence, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
        return {"previous": prev, "evidence": str(evidence_out), "witness": str(witness_out),
                "old_host_sha256": host_sha, "setup_sha256": doc["sha256"]}


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage", type=Path, required=True,
                        help="build stage root (src/ is the snapshot tree, target holds the signed new host)")
    parser.add_argument("--versions", required=True,
                        help="comma-separated rollback_from version list (build-request.rollback_from)")
    parser.add_argument("--snapshot", required=True, help="this release's acceptance snapshot SHA")
    parser.add_argument("--out", type=Path, required=True, help="evidence output directory")
    parser.add_argument("--seven-zip", default=None, help="7z.exe path, default well-known location/PATH")
    args = parser.parse_args()

    versions = [v.strip() for v in args.versions.split(",") if v.strip()]
    require(versions, "rollback_from empty - a release without rollback sources must not reach rehearsal")
    for label in versions:
        require(re.fullmatch(r"(0|[1-9][0-9]{0,8})(\.(0|[1-9][0-9]{0,8})){2}", label),
                f"invalid rollback source version label: {label}")

    seven_zip = args.seven_zip or shutil.which("7z") or shutil.which("7z.exe")
    if not seven_zip:
        for candidate in (r"C:\Program Files\7-Zip\7z.exe", r"C:\Program Files (x86)\7-Zip\7z.exe"):
            if Path(candidate).is_file():
                seven_zip = candidate
                break
    require(seven_zip, "7-Zip not found - NSIS unpacking depends on it; register it as a build input")

    key_path = Path(args.stage) / "src" / "packaging" / "update-public-key.txt"
    require(key_path.is_file(), "snapshot missing packaging/update-public-key.txt")
    verify_key = public(key_path.read_text(encoding="utf-8").strip())

    proxy = {}
    for scheme in ("https", "http"):
        value = os.environ.get(f"{scheme.upper()}_PROXY") or os.environ.get(f"{scheme}_proxy")
        if value:
            proxy[scheme] = value
    opener = build_opener(ProxyHandler(proxy))

    args.out.mkdir(parents=True, exist_ok=True)
    outcomes = []
    for prev in versions:
        outcomes.append(rehearse(prev, args.stage, args.out, verify_key, opener, seven_zip,
                                 sys.executable, args.snapshot))
    print(json.dumps({"status": "rehearsed", "cases": outcomes}, ensure_ascii=False, indent=1))


if __name__ == "__main__":
    try:
        main()
    except SystemExit:
        raise
    except Exception as exc:  # noqa: BLE001 - build-chain step hard-fails with a readable cause
        print(json.dumps({"status": "blocked", "error": str(exc)}, ensure_ascii=False))
        sys.exit(2)