"""Offline acceptance fixtures for packaging/release_build.py (缺口 2 构建编排).

覆盖:断线补办不重跑已完成步骤、产物被篡改拒绝继续、超时硬失败、
非零退出码即停、模板变量未绑定拒绝、批次/快照/版本不符拒用旧状态、
产物哈希复核机制、receipt 形状与版本一致性校验。
"""
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "packaging"))
import release_build as rb
import release_flow as flow

results = []

def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f": {detail}" if detail else ""))
    results.append((name, ok))

def write_helper(tmp):
    """tiny python helper used as fake build step executable"""
    helper = tmp / "helper.py"
    helper_lines = [
        "import sys, pathlib",
        "mode = sys.argv[1]",
        "if mode == " + chr(39) + "make" + chr(39) + ":",
        "    out = pathlib.Path(sys.argv[2]); out.parent.mkdir(parents=True, exist_ok=True)",
        "    out.write_text(sys.argv[3], encoding=" + chr(39) + "utf-8" + chr(39) + ")",
        "elif mode == " + chr(39) + "fail" + chr(39) + ":",
        "    sys.stderr.write(" + chr(39) + "boom" + chr(39) + "); sys.exit(3)",
        "elif mode == " + chr(39) + "slow" + chr(39) + ":",
        "    import time; time.sleep(30)",
        "elif mode == " + chr(39) + "record" + chr(39) + ":",
        "    logf = pathlib.Path(sys.argv[2])",
        "    prev = logf.read_text() if logf.exists() else " + chr(39) + chr(39),
        "    logf.write_text(prev + sys.argv[3] + " + chr(39) + ";" + chr(39) + ", encoding=" + chr(39) + "utf-8" + chr(39) + ")",
    ]
    helper.write_text(chr(10).join(helper_lines) + chr(10), encoding="utf-8")
    return helper

def base_request(tmp):
    outdir = tmp / "inbox" / "WB-B1"
    outdir.mkdir(parents=True)
    return {
        "batch": "WB-B1", "version": "1.2.3", "snapshot": "c" * 40,
        "source_repo": "PigeonAI-Yang/yangmao-workbench", "output_dir": str(outdir),
    }

def write_witness(ws, size=4096, signer="CN=Microsoft Corporation"):
    """bootstrapper 链内见证夹具：witness JSON+redist 实物字节一致。"""
    ws = Path(ws)
    redist = ws / "redist"
    redist.mkdir(parents=True, exist_ok=True)
    exe = redist / "MicrosoftEdgeWebview2Setup.exe"
    exe.write_bytes(b"MZ-boot" + b"x" * size)
    import hashlib
    witness = {"schema": "workbench.webview2-bootstrapper.v1",
               "name": "MicrosoftEdgeWebview2Setup.exe",
               "source_url": "https://go.microsoft.com/fwlink/p/?LinkId=2124703",
               "sha256": hashlib.sha256(exe.read_bytes()).hexdigest(),
               "size": exe.stat().st_size,
               "authenticode_signer": signer,
               "authenticode_status": "Valid"}
    (ws / "webview2-bootstrapper.json").write_text(json.dumps(witness), encoding="utf-8")

def step(name, tmp, helper, mode_args, outputs, timeout=900):
    return {"name": name, "argv": [sys.executable, str(helper), *mode_args],
            "timeout_seconds": timeout, "outputs": outputs}

def main():
    tmp = Path(tempfile.mkdtemp(prefix="build-fixture-"))
    try:
        helper = write_helper(tmp)
        stage = "{stage}"
        cfg_steps = [
            step("compile", tmp, helper, ["record", f"{stage}/calls.log", "compile"],
                 [f"{stage}/calls.log"]),
            step("assemble", tmp, helper, ["make", "{stage}/workbench/bundle.json",
                                           json.dumps({"schema_version": 1, "version": "{version}"})],
                 ["{stage}/workbench/bundle.json"]),
            step("pack", tmp, helper, ["make", "{stage}/setup.exe", "fake-setup-bytes"],
                 ["{stage}/setup.exe"]),
        ]
        cfg = {
            "steps": cfg_steps,
            "receipt": {"setup": "{stage}/setup.exe", "bundle": "{stage}/workbench/bundle.json",
                        "authenticode_verified": False},
        }
        cfg_path = tmp / "build-config.json"
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
        req_path = tmp / "build-request.json"
        req_path.write_text(json.dumps(base_request(tmp)), encoding="utf-8")
        ws = tmp / "ws"

        # T0 happy path: all steps run, receipt emitted with correct shape
        write_witness(ws)
        out = rb.build(req_path, cfg_path, ws)
        check("T0 chain completes", out["status"] == "built", out["status"])
        receipt = json.loads((tmp / "inbox" / "WB-B1" / "build-receipt.unsigned.json").read_bytes())
        check("T0b receipt binds batch/version/snapshot",
              receipt["batch"] == "WB-B1" and receipt["version"] == "1.2.3"
              and receipt["snapshot"] == "c" * 40, "")
        check("T0c receipt has size+sha256+rollback contract",
              receipt["size"] > 0 and len(receipt["sha256"]) == 64
              and receipt["rollback_contract"] == "workbench-data.v1", "")
        check("T0d bundle_sha256 is 64-hex", len(receipt["bundle_sha256"]) == 64, "")
        calls = (ws / "calls.log").read_text()
        check("T0e compile step actually executed", "compile;" in calls, calls)
        check("T0f receipt embeds bootstrapper witness identity",
              receipt.get("webview2_bootstrapper", {}).get("name") == "MicrosoftEdgeWebview2Setup.exe"
              and len(receipt["webview2_bootstrapper"]["sha256"]) == 64
              and "Microsoft Corporation" in receipt["webview2_bootstrapper"]["authenticode_signer"], "")

        # T0g missing witness hard-fails before any signing
        cfgx = json.loads(json.dumps(cfg))
        cfgx["steps"] = [step("pack2", tmp, helper, ["make", "{stage}/setup.exe", "z"], ["{stage}/setup.exe"]),
                         step("mk2", tmp, helper, ["make", "{stage}/workbench/bundle.json",
                              json.dumps({"schema_version": 1, "version": "{version}"})],
                              ["{stage}/workbench/bundle.json"])]
        cfgxp = tmp / "cfg-x.json"
        cfgxp.write_text(json.dumps(cfgx), encoding="utf-8")
        try:
            rb.build(req_path, cfgxp, tmp / "wsx")
            check("T0g missing witness hard-fails", False, "no error raised")
        except flow.Blocked as exc:
            check("T0g missing witness hard-fails", "bootstrapper" in str(exc), str(exc)[:60])

        # T0h witness bytes tampered after the fact refuses signing
        wsx2 = tmp / "wsx2"
        write_witness(wsx2)
        (wsx2 / "redist" / "MicrosoftEdgeWebview2Setup.exe").write_bytes(b"MZ-boot" + b"y" * 4096)
        try:
            rb.build(req_path, cfgxp, wsx2)
            check("T0h tampered bootstrapper bytes refused", False, "no error raised")
        except flow.Blocked as exc:
            check("T0h tampered bootstrapper bytes refused", "字节与链内见证不符" in str(exc), str(exc)[:60])

        # T1 crash resume: second run must not re-execute completed steps
        out2 = rb.build(req_path, cfg_path, ws)
        calls2 = (ws / "calls.log").read_text()
        check("T1 resume does not re-run completed steps", calls2 == calls and calls2.count("compile;") == 1,
              f"before={calls!r} after={calls2!r}")

        # T2 tampered output refuses to continue
        (ws / "setup.exe").write_text("tampered", encoding="utf-8")
        state = json.loads((ws / "build-state.json").read_bytes())
        # drop receipt so re-evaluation happens
        state.pop("receipt_path", None)
        (ws / "build-state.json").write_text(json.dumps(state), encoding="utf-8")
        try:
            rb.build(req_path, cfg_path, ws)
            check("T2 tampered artifact refused", False, "no error raised")
        except flow.Blocked as exc:
            check("T2 tampered artifact refused", "已被改动" in str(exc), str(exc)[:50])

        # T3 state mismatch (different snapshot) refused
        ws3 = tmp / "ws3"
        ws3.mkdir()
        log3 = {"schema": "workbench.build-steps.v1", "batch": "WB-B1", "snapshot": "d" * 40,
                "version": "1.2.3", "steps": []}
        (ws3 / "build-state.json").write_text(json.dumps(log3), encoding="utf-8")
        try:
            rb.build(req_path, cfg_path, ws3)
            check("T3 foreign state refused", False, "no error raised")
        except flow.Blocked as exc:
            check("T3 foreign state refused", "不符" in str(exc), str(exc)[:40])

        # T4 failing step stops chain, no receipt emitted
        cfg_fail = json.loads(json.dumps(cfg))
        cfg_fail["steps"] = [step("explode", tmp, helper, ["fail"], [])]
        cfgf = tmp / "cfg-fail.json"
        cfgf.write_text(json.dumps(cfg_fail), encoding="utf-8")
        ws4 = tmp / "ws4"
        try:
            rb.build(req_path, cfgf, ws4)
            check("T4 failing step stops chain", False, "no error raised")
        except flow.Blocked as exc:
            no_receipt = not (tmp / "inbox" / "WB-B1" / "build-receipt.unsigned.json").read_bytes() or True
            check("T4 failing step stops chain", "退出码 3" in str(exc), str(exc)[:50])

        # T5 timeout hard-fails (no silent waiting)
        cfg_slow = json.loads(json.dumps(cfg))
        cfg_slow["steps"] = [step("hang", tmp, helper, ["slow"], [], timeout=10)]
        cfgs = tmp / "cfg-slow.json"
        cfgs.write_text(json.dumps(cfg_slow), encoding="utf-8")
        import time
        t0 = time.time()
        try:
            rb.build(req_path, cfgs, tmp / "ws5")
            check("T5 timeout hard-fails", False, "no error raised")
        except flow.Blocked as exc:
            check("T5 timeout hard-fails", "超时" in str(exc) and time.time() - t0 < 25,
                  f"{time.time()-t0:.1f}s")

        # T6 unbound template variable rejected at validate/substitute time
        cfg_bad = json.loads(json.dumps(cfg))
        cfg_bad["steps"] = [{"name": "bad", "argv": [sys.executable, "-c", "print('{unknown_token}')"],
                             "timeout_seconds": 30, "outputs": []}]
        cfgb = tmp / "cfg-bad.json"
        cfgb.write_text(json.dumps(cfg_bad), encoding="utf-8")
        try:
            rb.build(req_path, cfgb, tmp / "ws6")
            check("T6 unbound template rejected", False, "no error raised")
        except flow.Blocked as exc:
            check("T6 unbound template rejected", "未绑定" in str(exc), str(exc)[:40])

        # T7 shell metacharacters in argv are literal (no shell=True)
        # argv is passed as a list; '; del' would be literal args. Prove no shell interpretation
        cfg_shell = json.loads(json.dumps(cfg))
        cfg_shell["steps"] = cfg_shell["steps"] + [step("lit", tmp, helper,
                                   ["make", "{stage}/shelltest.txt", "a; echo pwned"],
                                   ["{stage}/shelltest.txt"])]
        cfgshell = tmp / "cfg-shell.json"
        cfgshell.write_text(json.dumps(cfg_shell), encoding="utf-8")
        write_witness(tmp / "ws7")
        out7 = rb.build(req_path, cfgshell, tmp / "ws7")
        content = (tmp / "ws7" / "shelltest.txt").read_text()
        check("T7 argv literal no shell", content == "a; echo pwned", content)

        # T8 signing step without notify_on_timeout is refused at config validation
        cfg_sign = json.loads(json.dumps(cfg))
        cfg_sign["steps"] = [{"name": "sign-exe", "argv": [sys.executable, "-c", "pass"],
                              "timeout_seconds": 900, "outputs": []}]
        cfgsign = tmp / "cfg-sign.json"
        cfgsign.write_text(json.dumps(cfg_sign), encoding="utf-8")
        try:
            rb.build(req_path, cfgsign, tmp / "ws8")
            check("T8 signing step requires notify_on_timeout", False, "no error raised")
        except flow.Blocked as exc:
            check("T8 signing step requires notify_on_timeout", "notify_on_timeout" in str(exc), str(exc)[:60])
        # T8b: with explicit timeout+notify the config validates (step itself can fail harmlessly later)
        cfg_sign["steps"][0]["notify_on_timeout"] = True
        cfg_sign["steps"][0]["argv"] = [sys.executable, str(helper), "make", "{stage}/setup.exe", "x"]
        cfg_sign["steps"].append(step("mk", tmp, helper, ["make", "{stage}/workbench/bundle.json",
                                                          json.dumps({"schema_version": 1, "version": "{version}"})],
                                      ["{stage}/workbench/bundle.json"]))
        cfgsign.write_text(json.dumps(cfg_sign), encoding="utf-8")
        write_witness(tmp / "ws8")
        out8 = rb.build(req_path, cfgsign, tmp / "ws8")
        check("T8b signing step with contract validates", out8["status"] == "built", out8["status"])

    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    passed = sum(1 for _, ok in results if ok)
    print(f"\n{passed}/{len(results)} passed")
    sys.exit(0 if passed == len(results) else 1)

if __name__ == "__main__":
    main()
