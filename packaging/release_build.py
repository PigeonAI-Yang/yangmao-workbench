"""Automated builder for trusted workbench release batches (缺口 2).

Consumes state/<batch>/build-request.json (written by release resume), executes the
documented build chain as a checkpointed series of steps, and emits build.signed.json
material for the caller to seal. Per CEO/CTO adjudication:

- steps come from a controlled build config, never from the batch or task fields;
- every step is atomic in the log: inputs, command digest, output hashes, duration;
- any failure stops the chain, leaves the checkpoint for operator inspection,
  and never retries blindly or emits partial receipts;
- Authenticode signing is executed through the configured signer command which may
  itself implement the CEO-click notification contract (签名确认弹窗流水线);
  the builder never waits silently — step timeouts are configurable and hard-fail.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

import release_flow as flow
from release_flow import require, Blocked

RECEIPT_SCHEMA = "workbench.build-receipt.v1"
STEP_LOG_SCHEMA = "workbench.build-steps.v1"


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sha256_tree(root):
    """Deterministic digest over relative paths + file digests (for directory inputs)."""
    entries = []
    for path in sorted(Path(root).rglob("*")):
        if path.is_file():
            entries.append(f"{path.relative_to(root).as_posix()}:{sha256_file(path)}")
    return flow.sha("\n".join(entries).encode("utf-8"))


def substitute(template, values):
    """Bind {snapshot} {version} {batch} {stage} tokens; refuse unknown tokens."""
    def repl(match):
        name = match.group(1)
        if name not in values:
            raise Blocked(f"构建配置含未绑定的模板变量:{name}")
        return str(values[name])
    return re.sub(r"\{([A-Za-z_]+)\}", repl, template)


def validate_step(step, index):
    require(isinstance(step, dict), f"步骤 {index} 必须是对象")
    require(isinstance(step.get("name"), str) and re.fullmatch(r"[a-z0-9][a-z0-9-]{1,60}", step["name"] or ""),
            f"步骤 {index} 名称无效")
    argv = step.get("argv")
    require(isinstance(argv, list) and argv and all(isinstance(a, str) for a in argv),
            f"步骤 {step.get('name')} 的 argv 必须是字符串数组(禁用 shell 拼接)")
    timeout = step.get("timeout_seconds", 900)
    require(type(timeout) is int and 10 <= timeout <= 14400, f"步骤 {step.get('name')} 超时配置无效")
    outputs = step.get("outputs", [])
    require(isinstance(outputs, list) and all(isinstance(o, str) for o in outputs),
            f"步骤 {step.get('name')} outputs 必须是路径数组")
    require(step.get("optional") in (True, False, None), f"步骤 {step.get('name')} optional 必须是布尔值")
    # 签名步骤强制遵守站长定案的弹窗通知契约(CEO 内部裁决记录):
    # 带 sign/签名 字样的步骤必须声明 notify_on_timeout,且超时必须显式给出,
    # 阈值默认可配置——不许沿用 900s 兜底后出现死等状态。
    if "sign" in step["name"] or "签名" in step["name"]:
        require(step.get("notify_on_timeout") is True,
                f"签名步骤 {step['name']} 必须声明 notify_on_timeout:true"
                "(超时即通知 CEO computer-use 点击通道,不许死等)")
        require("timeout_seconds" in step,
                f"签名步骤 {step['name']} 必须显式配置超时(默认 15 分钟,可配置,不硬编码)")
    notify = step.get("notify_on_timeout", False)
    require(notify in (True, False), f"步骤 {step.get('name')} notify_on_timeout 必须是布尔值")
    return {"name": step["name"], "argv": argv, "timeout_seconds": timeout,
            "outputs": outputs, "optional": step.get("optional", False),
            "cwd": step.get("cwd"), "notify_on_timeout": notify}


def run_step(step, values, workspace, log):
    """Execute one step with hard timeout; record outcome in log. No shell."""
    bound_argv = [substitute(arg, values) for arg in step["argv"]]
    cwd = substitute(step["cwd"], values) if step["cwd"] else str(workspace)
    exe = shutil.which(bound_argv[0])
    require(exe is not None, f"步骤 {step['name']} 的可执行程序不在 PATH:{bound_argv[0]}")
    entry = {"step": step["name"], "argv_digest": flow.sha("\x00".join(bound_argv).encode("utf-8")),
             "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
    log["steps"].append(entry)
    started = time.time()
    try:
        proc = subprocess.run([exe, *bound_argv[1:]], cwd=cwd, capture_output=True,
                              timeout=step["timeout_seconds"])
    except subprocess.TimeoutExpired:
        entry["status"] = "timeout"
        entry["duration_seconds"] = round(time.time() - started, 1)
        hint = (";按弹窗通知契约须立即通知 CEO computer-use 通道"
                "(窗口标题/按钮语义/证书指纹/坐标线索),不得静默等待"
                if step.get("notify_on_timeout") else "")
        raise Blocked(f"构建步骤 {step['name']} 超时({step['timeout_seconds']}s)——按纪律硬失败,不重试不静默等待{hint}")
    entry["duration_seconds"] = round(time.time() - started, 1)
    # stdout/stderr 只留摘要,不把环境噪音灌进回执
    entry["stdout_tail"] = proc.stdout.decode("utf-8", "replace")[-2000:]
    entry["stderr_tail"] = proc.stderr.decode("utf-8", "replace")[-2000:]
    require(proc.returncode == 0,
            f"构建步骤 {step['name']} 退出码 {proc.returncode}:{entry['stderr_tail'][-300:]}")
    hashed = {}
    for output in step["outputs"]:
        target = Path(substitute(output, values))
        require(target.exists(), f"步骤 {step['name']} 声称的产物不存在:{target}")
        hashed[str(target)] = sha256_tree(target) if target.is_dir() else sha256_file(target)
    entry["outputs"] = hashed
    entry["status"] = "ok"
    return entry


def build(request_path, build_config_path, workspace, state_path=None):
    """Run the chain for one build-request. Idempotent per step via checkpoint.

    workspace 是本次构建的专用暂存目录;断线补办按 state 文件跳过已完成步骤,
    但产物哈希每次重核——文件被改过即不一致,继续前如实报漂移。
    """
    request = json.loads(Path(request_path).read_bytes())
    for key in ("batch", "version", "snapshot", "output_dir"):
        require(request.get(key), f"build-request 缺少 {key}")
    flow.tagged(request["batch"])
    flow.version(request["version"])
    flow.commit(request["snapshot"])
    output_dir = Path(request["output_dir"]).resolve()

    config = json.loads(Path(build_config_path).read_bytes())
    steps = [validate_step(step, i) for i, step in enumerate(config.get("steps", []))]
    require(steps, "构建配置没有任何步骤")
    require(isinstance(config.get("receipt"), dict), "构建配置缺少 receipt 段")

    workspace = Path(workspace).resolve()
    workspace.mkdir(parents=True, exist_ok=True)
    values = {"snapshot": request["snapshot"], "version": request["version"],
              "batch": request["batch"], "stage": str(workspace)}

    state_path = Path(state_path or workspace / "build-state.json")
    if state_path.is_file():
        log = json.loads(state_path.read_bytes())
        require(log.get("schema") == STEP_LOG_SCHEMA and log.get("batch") == request["batch"]
                and log.get("snapshot") == request["snapshot"] and log.get("version") == request["version"],
                "构建状态与本次请求不符;请换干净 workspace 或先由发行负责人核对")
        # 重核已完成步骤的产物哈希——漂移即停,不拿旧产物继续签
        for entry in log["steps"]:
            if entry["status"] != "ok":
                continue
            for target, digest in entry.get("outputs", {}).items():
                actual = sha256_tree(target) if Path(target).is_dir() else (
                    sha256_file(target) if Path(target).is_file() else None)
                require(actual == digest, f"步骤 {entry['step']} 的产物 {target} 已被改动,拒绝继续签发")
    else:
        log = {"schema": STEP_LOG_SCHEMA, "batch": request["batch"], "snapshot": request["snapshot"],
               "version": request["version"], "steps": []}

    done = {entry["step"] for entry in log["steps"] if entry["status"] == "ok"}
    for step in steps:
        if step["name"] in done:
            continue
        run_step(step, values, workspace, log)
        tmp = state_path.with_suffix(".tmp")
        tmp.write_text(json.dumps(log, ensure_ascii=False, indent=1), encoding="utf-8")
        os.replace(tmp, state_path)

    # assemble the unsigned build receipt body (签发由受信环境完成——构建器只产出固定内容)
    receipt_cfg = config["receipt"]
    setup_path = Path(substitute(receipt_cfg["setup"], values)).resolve()
    bundle_path = Path(substitute(receipt_cfg["bundle"], values)).resolve()
    require(setup_path.is_file(), f"最终安装包不存在:{setup_path}")
    require(bundle_path.is_file(), f"随版 bundle.json 不存在:{bundle_path}")
    bundle = json.loads(bundle_path.read_bytes())
    require(bundle.get("version") == request["version"], "bundle.json 版本与定版不一致")
    receipt = {
        "schema": RECEIPT_SCHEMA,
        "repo": request.get("source_repo", "PigeonAI-Yang/yangmao-workbench"),
        "batch": request["batch"],
        "version": request["version"],
        "snapshot": request["snapshot"],
        "size": setup_path.stat().st_size,
        "sha256": sha256_file(setup_path),
        "authenticode_verified": bool(receipt_cfg.get("authenticode_verified", False)),
        "rollback_contract": "workbench-data.v1",
        "bundle_sha256": flow.sha(bundle_path.read_bytes()),
    }
    evidence = receipt_cfg.get("rollback_evidence", [])
    if evidence:
        receipt["rollback_evidence"] = evidence
    out = output_dir / "build-receipt.unsigned.json"
    tmp = out.with_suffix(".tmp")
    tmp.write_text(json.dumps(receipt, ensure_ascii=False, indent=1), encoding="utf-8")
    os.replace(tmp, out)
    log["receipt_path"] = str(out)
    tmp = state_path.with_suffix(".tmp")
    tmp.write_text(json.dumps(log, ensure_ascii=False, indent=1), encoding="utf-8")
    os.replace(tmp, state_path)
    return {"status": "built", "batch": request["batch"], "version": request["version"],
            "receipt": str(out), "steps_completed": len(done) + len([e for e in log["steps"] if e["status"] == "ok"]) - len(done),
            "step_log": str(state_path)}


def main():
    import argparse
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--request", type=Path, required=True)
    parser.add_argument("--build-config", type=Path, required=True)
    parser.add_argument("--workspace", type=Path, required=True)
    args = parser.parse_args()
    try:
        outcome = build(args.request, args.build_config, args.workspace)
        print(json.dumps(outcome, ensure_ascii=False, indent=2))
    except Blocked as exc:
        print(json.dumps({"status": "blocked", "error": str(exc)}, ensure_ascii=False))
        sys.exit(2)


if __name__ == "__main__":
    main()
