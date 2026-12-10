"""Trusted acceptance export: turn a CTO acceptance record into the signed release intent.

Implements 缺口 1 部件 A per CTO adjudication (2026-12-07, msg via CEO):
- single controlled entry: export validates the acceptance record, writes the intent
  deterministically, seals it into runner_dir/inbox/<batch>/intent.signed.json;
- repeated events seal exactly once (byte-identical re-export is a no-op);
- any content drift in the registry (accepted_head / snapshot / authorizations / notes)
  is refused loudly instead of overwriting;
- the control key is injected for the seal step only: material enters a private
  temporary directory outside any worktree, is shredded after use, never logged.
"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

import release_flow as flow
from release_flow import require, wire, Blocked

RECORD_SCHEMA = "workbench.acceptance-record.v1"
INTENT_SCHEMA = "workbench.release-intent.v1"

# 验收登记记录的字段集——机械导出的唯一输入,不多取不臆造。
RECORD_TOP = {"schema", "repo", "batch", "expires_at", "snapshot", "snapshot_acceptance_ref", "requests"}
REQUEST_KEYS = {"id", "source", "request_ref", "pr", "accepted_head", "accepted",
                "acceptance_ref", "kind", "note", "migration", "authorization"}


def record_sha256(document):
    return flow.sha(json.dumps(document, ensure_ascii=False, sort_keys=True).encode("utf-8"))


def validate_record(record, repo):
    """Strictly validate the acceptance record and return the normalized intent document.

    形状之外只做机械一致性核对:登记里的每个字段必须正是签发意图所需字段,
    未知字段拒绝(防止悄悄塞进未核内容),未知授权动作由 check_batch 拒绝。
    """
    require(isinstance(record, dict), "验收登记必须是 JSON 对象")
    require(record.get("schema") == RECORD_SCHEMA, "验收登记 schema 必须是 workbench.acceptance-record.v1")
    unknown = set(record) - RECORD_TOP
    require(not unknown, f"验收登记含未知字段:{sorted(unknown)}")
    require(record.get("repo") == repo, "验收登记仓库与配置不符")
    flow.tagged(record["batch"])
    require(isinstance(record.get("expires_at"), str) and record["expires_at"].strip(), "验收登记缺少截止时间")
    requests = record.get("requests")
    require(isinstance(requests, list) and requests, "验收登记缺少需求列表")
    rows = []
    for row in requests:
        require(isinstance(row, dict), "需求条目必须是对象")
        extra = set(row) - REQUEST_KEYS
        require(not extra, f"需求条目含未知字段:{sorted(extra)}")
        auth = row.get("authorization")
        require(isinstance(auth, dict) or auth is None, "authorization 必须是对象")
        rows.append({k: row[k] for k in row if k in REQUEST_KEYS})
    intent = {
        "schema": INTENT_SCHEMA,
        "repo": record["repo"],
        "batch": record["batch"],
        "expires_at": record["expires_at"],
        "requests": rows,
    }
    for key in ("snapshot", "snapshot_acceptance_ref"):
        if record.get(key):
            intent[key] = record[key]
    # 复用内核同一校验器——形状/编号/授权动作/中文说明规则不复制实现,不孪生漂移。
    flow.check_batch({**intent, "snapshot": intent.get("snapshot") or "0" * 40,
                      "snapshot_acceptance_ref": intent.get("snapshot_acceptance_ref") or "export"},
                     repo, for_snapshot=False)
    return intent


def export_key_dir(prefix="yangmao-control-key-"):
    """Create a private temp dir for key injection (owner-only ACL on Windows).

    只签发行步骤注入私钥:目录放系统临时区、工作树之外,仅当前身份可读。
    """
    path = Path(tempfile.mkdtemp(prefix=prefix))
    if os.name == "nt":
        user = os.environ.get("USERNAME", "")
        subprocess.run(["icacls", str(path), "/inheritance:d", "/remove", "Everyone", "Users",
                        "/grant:r", f"{user}:(OI)(CI)F"],
                       capture_output=True, check=False)
    else:
        os.chmod(path, 0o700)
    return path


def shred(path):
    try:
        if path.is_file():
            length = path.stat().st_size
            with path.open("r+b") as stream:
                stream.write(b"\x00" * length)
                stream.flush()
                os.fsync(stream.fileno())
            path.unlink()
    except OSError:
        pass


def inject_key_material(material):
    """Write PEM bytes into a private temp dir; caller must clean up."""
    directory = export_key_dir()
    pem = directory / "control.pem"
    pem.write_bytes(material)
    return directory, pem


def cleanup_key_dir(directory):
    for child in directory.glob("*"):
        shred(child)
    shutil.rmtree(directory, ignore_errors=True)


def cleanup_stale_key_dirs(base=None, max_age_seconds=3600):
    """Remove stale injection dirs left by an abnormal exit (重启清理)。"""
    import time
    base = Path(base or tempfile.gettempdir())
    now = time.time()
    removed = []
    for child in base.glob("yangmao-control-key-*"):
        try:
            if now - child.stat().st_mtime > max_age_seconds:
                shutil.rmtree(child, ignore_errors=True)
                removed.append(str(child))
        except OSError:
            pass
    return removed


# ---- 第十二缺陷增补语义(PR#11 格六,CTO 案卷定稿)----
# display/平台面三键允许同批次号增补重登记:0.1.4 事故实证登记一旦漏签
# push_release_docs/merge_release_docs 等键,发行链停 waiting_for_display 且
# 无任何补救路径(增补批次被「已发布需求」闸拒收、同批次重登记被反漂移闸拒、
# 空批次被 1-100 条闸拒)。增补通道只放行新增的授权键值,其余字段逐字一致。
# 生效时点鸡生蛋如实记账:导出器从冻结快照执行,本修复从「修复合入后的下一个
# 快照」起的批次生效;修复合入前已冻结的旧快照批次不受用。
AUGMENTABLE_ACTIONS = {"github_release", "push_release_docs", "merge_release_docs"}
IMMUTABLE_ROW_KEYS = {"id", "source", "request_ref", "pr", "accepted_head", "accepted",
                      "acceptance_ref", "kind", "note", "migration"}
IMMUTABLE_TOP_KEYS = {"schema", "repo", "batch", "expires_at", "snapshot", "snapshot_acceptance_ref"}


def augmentation_diff(prior_record, new_record):
    """若 new_record 相对 prior_record 仅是 authorization 增补,返回逐键增补清单;
    否则返回 None。增补形状:不可变字段逐字一致,authorization 只允许在
    display/平台面三键上「从无到出现/非空」,已有键值不得变动。"""
    for key in IMMUTABLE_TOP_KEYS:
        if prior_record.get(key) != new_record.get(key):
            return None
    prior_rows = prior_record.get("requests") or []
    new_rows = new_record.get("requests") or []
    if len(prior_rows) != len(new_rows) or not prior_rows:
        return None
    added = []
    for prow, nrow in zip(prior_rows, new_rows):
        for key in IMMUTABLE_ROW_KEYS:
            if prow.get(key) != nrow.get(key):
                return None
        pauth = prow.get("authorization") or {}
        nauth = nrow.get("authorization") or {}
        for key, value in pauth.items():
            if nauth.get(key) != value:
                return None  # 已有键值漂移照旧拒绝
        for key, value in nauth.items():
            if key in pauth:
                continue
            if key not in AUGMENTABLE_ACTIONS or not value:
                return None  # 只允许 display/平台面三键的非空新增
            added.append({"id": nrow.get("id"), "action": key})
    return added if added else None


def export_intent(record, runner_dir, *, key_pem_bytes=None, signer_pem_path=None, now=None):
    """Validate + seal one acceptance record into runner_dir/inbox/<batch>/intent.signed.json.

    幂等:已有同字节签发即 no-op;内容漂移(提交变化)拒绝覆盖。
    返回 dict(status=sealed|already_sealed, batch, intent_sha256, drift_refused=False)。
    """
    root = Path(runner_dir).resolve()
    require(root.is_absolute() and root.is_dir(), "runner_dir 须是已有的受控绝对目录")
    batch = record["batch"]
    inbox = (root / "inbox" / batch).resolve()
    require(str(inbox).startswith(str(root)), "批次编号不得逃逸 runner_dir")
    added_keys = None
    intent = validate_record(record, record["repo"])
    # 与 signer.seal 完全同一序列化(separators、非 sort_keys)——payload 哈希才能与
    # 已签信封逐字节比对,断线补办与幂等判定才有意义。
    intent_bytes = json.dumps(intent, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    digest = flow.sha(intent_bytes)

    existing = inbox / "intent.signed.json"
    marker = inbox / "export-record.json"
    if existing.is_file() and marker.is_file():
        prior = json.loads(marker.read_bytes())
        if prior.get("intent_sha256") == digest and prior.get("record_sha256") == record_sha256(record):
            return {"status": "already_sealed", "batch": batch, "intent_sha256": digest, "drift_refused": False}
        # 第十二缺陷增补通道(PR#11 格六):登记漂移首先核对是否纯 authorization 增补——
        # display/平台面三键允许同批次号增补重登记,不可变字段逐字一致且已有键值不动。
        # 增补成立则放行重新签发;任何其他漂移照旧拒绝。增补比对需要首次登记的完整
        # record,快照存放于 export-record-content.json(随首次签发落盘)。
        snapshot_path = inbox / "export-record-content.json"
        added = None
        if snapshot_path.is_file():
            prior_record = json.loads(snapshot_path.read_bytes())
            added = augmentation_diff(prior_record, record)
        if added is None:
            raise Blocked(f"批次 {batch} 的验收登记内容已变化(提交或授权漂移),拒绝覆盖签发;"
                          f"请由 CTO 核对后换批次登记 (prior={prior.get('intent_sha256')} now={digest})")
        # 增补成立:走正常签发路径覆盖 intent(新增授权键进签名意图),marker 与快照同步更新。
        # 日志形状:增补逐键清单随返回回执落账,归因证据随批留痕。
        added_keys = added
    if existing.is_file() and added_keys is None:
        # 断线补办:intent 已落盘但 marker 未写(上次在两者间中断)。
        # 绝不盲覆盖——解开已签信封比对 payload 内容;一致只补 marker,不一致按漂移拒。
        try:
            envelope = json.loads(existing.read_bytes())
            import base64 as _b64
            prior_payload = _b64.b64decode(envelope["payload_base64"])
            prior_digest = flow.sha(prior_payload)
        except (ValueError, KeyError, OSError) as exc:
            raise Blocked(f"批次 {batch} 的 inbox 里已有无法识别的 intent.signed.json,拒绝覆盖:{exc}")
        if prior_digest != digest:
            snapshot_path = inbox / "export-record-content.json"
            added = None
            if snapshot_path.is_file():
                added = augmentation_diff(json.loads(snapshot_path.read_bytes()), record)
            if added is None:
                raise Blocked(f"批次 {batch} 已签发的意图内容与本次登记不符(提交或授权漂移),拒绝覆盖;"
                              f"请由 CTO 核对后换批次登记 (prior={prior_digest} now={digest})")
            added_keys = added  # augmentation: fall through to seal
        if added_keys is not None:
            pass  # 增补成立:重签覆盖 intent,不做仅补 marker 的假恢复
        else:
            meta = {"batch": batch, "intent_sha256": digest, "record_sha256": record_sha256(record),
                "exported_at": __import__("datetime").datetime.now(__import__("datetime").timezone.utc).isoformat(),
                "recovered": True}
            tmpm = inbox / "export-record.json.tmp"
            tmpm.write_text(json.dumps(meta, ensure_ascii=False), encoding="utf-8")
            os.replace(tmpm, marker)
            return {"status": "already_sealed", "batch": batch, "intent_sha256": digest,
                    "drift_refused": False, "recovered_marker": True}

    if key_pem_bytes is None and signer_pem_path is None:
        raise Blocked("缺少控制钥注入材料:export 只接受一次性注入,不读常驻路径")
    directory = None
    try:
        if key_pem_bytes is not None:
            directory, pem_path = inject_key_material(key_pem_bytes)
        else:
            directory = export_key_dir()
            pem_path = directory / "control.pem"
            pem_path.write_bytes(Path(signer_pem_path).read_bytes())
        document = json.loads(intent_bytes)
        sealed = wire(flow.signer.seal(flow.signer.key_from(
            __import__("types").SimpleNamespace(key=pem_path, prompt_key_password=False)), document))
    finally:
        if directory is not None:
            cleanup_key_dir(directory)

    # 原子落盘:先写临时文件再替换,断线补办不留半个签发。
    inbox.mkdir(parents=True, exist_ok=True)
    tmp = inbox / "intent.signed.json.tmp"
    tmp.write_bytes(sealed.encode("utf-8") if isinstance(sealed, str) else sealed)
    os.replace(tmp, existing)
    meta = {"batch": batch, "intent_sha256": digest, "record_sha256": record_sha256(record),
            "exported_at": (now or __import__("datetime").datetime.now(__import__("datetime").timezone.utc)).isoformat()}
    tmpm = inbox / "export-record.json.tmp"
    tmpm.write_text(json.dumps(meta, ensure_ascii=False), encoding="utf-8")
    os.replace(tmpm, marker)
    # 增补语义凭据:完整登记随签发快照落盘——它是今后增补比对的唯一权威旧本,
    # 不靠 registry 侧重读(重登记后 registry 已是新本)。
    snapshot_tmp = inbox / "export-record-content.json.tmp"
    snapshot_tmp.write_text(json.dumps(record, ensure_ascii=False), encoding="utf-8")
    os.replace(snapshot_tmp, inbox / "export-record-content.json")
    outcome = {"status": "sealed", "batch": batch, "intent_sha256": digest, "drift_refused": False}
    if added_keys is not None:
        outcome["augmentation"] = added_keys
        outcome["status"] = "augmented_resealed"
    return outcome


def reconcile(registry_dir, runner_dir, *, key_pem_bytes=None, signer_pem_path=None):
    """单入口轮询对账:扫受信登记目录,已验收未签发的批次逐个导出。

    同一逻辑被 cron 与立即唤醒共用(方案一只作立即唤醒,不设第二签发路径)。
    """
    registry = Path(registry_dir)
    require(registry.is_dir(), "受信登记目录不存在")
    outcomes = []
    cleanup_stale_key_dirs()
    for file in sorted(registry.glob("*.json")):
        try:
            record = json.loads(file.read_bytes())
        except (ValueError, OSError) as exc:
            outcomes.append({"file": file.name, "status": "invalid_registry_file", "error": str(exc)})
            continue
        try:
            outcome = export_intent(record, runner_dir, key_pem_bytes=key_pem_bytes,
                                    signer_pem_path=signer_pem_path)
            outcomes.append({"file": file.name, **outcome})
        except Blocked as exc:
            outcomes.append({"file": file.name, "status": "blocked", "error": str(exc)})
    return outcomes


def main():
    import argparse
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["export", "reconcile"])
    parser.add_argument("--record", type=Path, help="export: acceptance record JSON file")
    parser.add_argument("--registry-dir", type=Path, help="reconcile: registry directory")
    parser.add_argument("--runner-dir", type=Path, required=True)
    parser.add_argument("--key-pem", type=Path, help="测试/注入用控制钥 PEM(生产由凭据存储注入)")
    parser.add_argument("--key-pem-env", help="从指定环境变量读 PEM 内容(注入式)")
    args = parser.parse_args()

    key_bytes = None
    pem_path = None
    if args.key_pem_env:
        material = os.environ.get(args.key_pem_env)
        require(material, f"环境变量 {args.key_pem_env} 为空")
        key_bytes = material.encode("utf-8")
    elif args.key_pem:
        pem_path = args.key_pem

    try:
        if args.action == "export":
            require(args.record and args.record.is_file(), "export 需要 --record")
            record = json.loads(args.record.read_bytes())
            outcome = export_intent(record, args.runner_dir, key_pem_bytes=key_bytes, signer_pem_path=pem_path)
            print(json.dumps(outcome, ensure_ascii=False, indent=2))
        else:
            require(args.registry_dir, "reconcile 需要 --registry-dir")
            outcomes = reconcile(args.registry_dir, args.runner_dir,
                                 key_pem_bytes=key_bytes, signer_pem_path=pem_path)
            print(json.dumps({"outcomes": outcomes}, ensure_ascii=False, indent=2))
    except Blocked as exc:
        print(json.dumps({"status": "blocked", "error": str(exc)}, ensure_ascii=False))
        sys.exit(2)


if __name__ == "__main__":
    main()
