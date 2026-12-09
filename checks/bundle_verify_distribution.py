"""Offline regression fixtures for checks/bundle-verify.py (PR#10 regression 补强).

驱动真实 bundle-verify.py 源码(子进程 python 调用,非抄写副本)跑最小发行暂存形状。
承重承诺:守门 required 清单与打包实际内容(bootstrapper 而非离线安装器)一致性——
PR#9 漏改本文件的教训是这类「链外独立步骤的输入清单耦合」无任何 harness 覆盖,
本用例钉死为验收必检项(CTO msg_00d529dd8516 第一节裁决形状)。
覆盖:bootstrapper 在场 PASS(含 nsis inventory 含 redist 路径)、仅旧离线安装器 FAIL 且报错点名
bootstrapper 不误指旧名、零 redist FAIL、非 MZ bootstrapper FAIL、双件在场 PASS。
"""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BUNDLE_VERIFY = ROOT / "checks" / "bundle-verify.py"

results = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f": {detail}" if detail else ""))
    results.append((name, ok))


def seed_db(path):
    path.parent.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(path)
    conn.executescript(
        "CREATE TABLE snapshots(day TEXT PRIMARY KEY, body TEXT NOT NULL, rev INTEGER NOT NULL);"
        "INSERT INTO snapshots VALUES ('2026-12-09','{}',1);")
    conn.close()


def make_stage(base, redist_shape="bootstrapper", mz=True):
    """最小合法发行暂存形状;redist_shape: bootstrapper / legacy / none / legacy_plus。"""
    stage = Path(base)
    wb = stage / "workbench"
    for rel, content in [
        ("yangmao-ops-shell.exe", b"MZ-shell"),
        ("workbench/yangmao-ops.exe", b"MZ-host"),
        ("workbench/runtime/python.exe", b"MZ-py"),
        ("workbench/runtime/uv.exe", b"MZ-uv"),
    ]:
        target = stage / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(content)
    (wb / "bundle.json").write_text(json.dumps({
        "schema_version": 1, "version": "0.1.4", "reader_version": "0.1.0",
        "rollback_contract": "workbench-data.v1"}), encoding="utf-8")
    seed_db(wb / "seed" / "ops.sqlite3")
    reader = wb / "plugins" / "yangmao.reader.pyaireader" / "0.1.0"
    reader.mkdir(parents=True, exist_ok=True)
    (reader / "plugin.json").write_text(json.dumps({
        "id": "yangmao.reader.pyaireader", "version": "0.1.0", "kind": "required-reader",
        "protocol": {"schema_version": "yangmao.reader.sidecar.v1"}}), encoding="utf-8")
    (reader / "src" / "pyaireader").mkdir(parents=True, exist_ok=True)
    (reader / "src" / "pyaireader" / "sidecar.py").write_text("# fixture", encoding="utf-8")
    (reader / "scripts").mkdir(exist_ok=True)
    (reader / "scripts" / "reader_preflight.py").write_text("# fixture", encoding="utf-8")
    docs = wb / "site" / "docs" / "operations"
    docs.mkdir(parents=True, exist_ok=True)
    (docs / "windows-build.md").write_text("# fixture", encoding="utf-8")
    assets = wb / "assets"
    assets.mkdir(parents=True, exist_ok=True)
    (assets / "index.html").write_text(
        '<!doctype html><meta name="application-name" content="Yangmao Workbench Next">'
        '<script src="/assets/index-fixture.js"></script>', encoding="utf-8")
    (assets / "assets").mkdir(exist_ok=True)
    (assets / "assets" / "index-fixture.js").write_text(
        "// 插件中心 安装向导 /api/plugins/health /api/install/local-plugin capability_href", encoding="utf-8")
    redist = stage / "redist"
    head = b"MZ-boot" if mz else b"NO-MZ-bytes"
    if redist_shape in ("bootstrapper", "legacy_plus"):
        redist.mkdir(parents=True, exist_ok=True)
        (redist / "MicrosoftEdgeWebview2Setup.exe").write_bytes(head)
    if redist_shape in ("legacy", "legacy_plus"):
        redist.mkdir(parents=True, exist_ok=True)
        (redist / "MicrosoftEdgeWebView2RuntimeInstallerX64.exe").write_bytes(b"MZ-legacy")
    return stage


def run_verify(stage):
    return subprocess.run(
        [sys.executable, str(BUNDLE_VERIFY), "--distribution", str(stage),
         "--nsis-files", str(Path(stage) / "payload-files.nsh")],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=120)


def main():
    with tempfile.TemporaryDirectory(prefix="bundle-verify-fixture-") as tmp:
        # T1/T2 bootstrapper 在场:PASS,inventory 正常签发 workbench 负载
        stage = make_stage(Path(tmp) / "pass")
        proc = run_verify(stage)
        check("T1 bootstrapper 在场守门通过", proc.returncode == 0, proc.stderr.strip()[:160])
        inv_path = stage / "payload-files.nsh"
        inventory = inv_path.read_text(encoding="utf-8-sig") if inv_path.exists() else ""
        check("T2 inventory 正常签发 workbench 负载",
              "workbench\\yangmao-ops.exe" in inventory.replace("/", "\\") and len(inventory) > 200,
              inventory[:120].replace("\n", " "))

        # T3/T4/T5 redist 只有旧离线安装器:FAIL,报错点名 bootstrapper 且不点名旧名
        stage = make_stage(Path(tmp) / "legacy-only", redist_shape="legacy")
        proc = run_verify(stage)
        err = (proc.stderr or "") + (proc.stdout or "")
        check("T3 仅有旧离线安装器守门拒绝", proc.returncode != 0)
        check("T4 报错点名 bootstrapper 文件名", "MicrosoftEdgeWebview2Setup.exe" in err, err.strip()[-160:])
        check("T5 报错不误指旧离线安装器为缺失项", "WebView2RuntimeInstallerX64" not in err, err.strip()[-160:])

        # T6/T7 零 redist:FAIL 点名 bootstrapper
        stage = make_stage(Path(tmp) / "none", redist_shape="none")
        proc = run_verify(stage)
        err = (proc.stderr or "") + (proc.stdout or "")
        check("T6 零 redist 守门拒绝", proc.returncode != 0)
        check("T7 零 redist 报错点名 bootstrapper", "MicrosoftEdgeWebview2Setup.exe" in err, err.strip()[-160:])

        # T8 bootstrapper 非 MZ 头:FAIL
        stage = make_stage(Path(tmp) / "notmz", redist_shape="bootstrapper", mz=False)
        proc = run_verify(stage)
        check("T8 非 MZ bootstrapper 守门拒绝", proc.returncode != 0, (proc.stderr or "").strip()[:120])

        # T9 新旧两件同时在场:PASS(bootstrapper 为权威,legacy 在场不构成干扰)
        stage = make_stage(Path(tmp) / "both", redist_shape="legacy_plus")
        proc = run_verify(stage)
        check("T9 双件在场守门通过(权威为 bootstrapper)", proc.returncode == 0, proc.stderr.strip()[:120])

        # T10/T11 跨文件耦合钉死(生产承重承诺):真实 workbench.nsi 内嵌的 bootstrapper
        # 文件名必须与 bundle-verify.py 守门 required 清单逐字一致——PR#9 漏改正是此类耦合断裂。
        verify_src = BUNDLE_VERIFY.read_text(encoding="utf-8")
        nsi_src = (ROOT / "packaging" / "workbench.nsi").read_text(encoding="utf-8-sig", errors="replace")
        check("T10 守门 required 引用 bootstrapper 而非旧离线安装器",
              "redist/MicrosoftEdgeWebview2Setup.exe" in verify_src and "WebView2RuntimeInstallerX64" not in verify_src)
        check("T11 真实 nsi 引用与守门同一 bootstrapper 文件名",
              'redist\\MicrosoftEdgeWebview2Setup.exe' in nsi_src and "WebView2RuntimeInstallerX64" not in nsi_src)

        # T12 真实 assemble-stage.ps1 要求的 redist 输入文件名同轨
        assemble_src = (ROOT / "packaging" / "assemble-stage.ps1").read_text(encoding="utf-8-sig", errors="replace")
        check("T12 真实 assemble-stage 要求与守门同一 bootstrapper 文件名",
              "MicrosoftEdgeWebview2Setup.exe" in assemble_src and "WebView2RuntimeInstallerX64" not in assemble_src)

    failed = [name for name, ok in results if not ok]
    print(f"{'PASS' if not failed else 'FAIL'}: {len(results) - len(failed)}/{len(results)} checks passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
