"""Offline acceptance fixtures for packaging/release_export.py (缺口 1 部件 A).

覆盖 CTO 裁决验收三件事:
  T1 断线补办 — intent 落盘后 marker 缺失时再次 export 不重复签发、只补 marker,
     且绝不覆盖内容不同的已有信封;
  T2 重复事件只发一次 — 同一登记两次导出,第二次 already_sealed,信封字节不变;
  T3 提交变化拒签 — accepted_head(或授权/说明)漂移时报漂移错,原信封原样保留。
另覆盖:未知字段拒绝、钥匙材料不落盘残留、原子落盘无 .tmp 残骸、登记与批次逃逸防护。
"""
import base64
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "packaging"))
import release_export as ex
import release_flow as flow
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives import serialization

REPO = "PigeonAI-Yang/yangmao-workbench"
SHA1 = "a" * 40
SHA2 = "b" * 40

results = []

def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f": {detail}" if detail else ""))
    results.append((name, ok))

def pem_bytes(key):
    return key.private_bytes(serialization.Encoding.PEM,
                             serialization.PrivateFormat.PKCS8,
                             serialization.NoEncryption())

def record(batch="WB-T1", head=SHA1):
    return {
        "schema": ex.RECORD_SCHEMA,
        "repo": REPO,
        "batch": batch,
        "expires_at": "2030-01-01T00:00:00Z",
        "requests": [{
            "id": "OWNER-1", "source": "owner", "request_ref": "orc-msg-owner-1",
            "pr": 42, "accepted_head": head, "accepted": True,
            "acceptance_ref": "orc-msg-cto-accept-1", "kind": "fix",
            "note": "修复重开后专用浏览器配置丢失",
            "authorization": {"merge": "auth-merge-1", "package": "auth-pkg-1", "publish": "auth-pub-1"},
        }],
    }

def main():
    tmp = Path(tempfile.mkdtemp(prefix="export-fixture-"))
    try:
        runner = tmp / "runner"
        runner.mkdir()
        key = ec.generate_private_key(ec.SECP256R1())
        pem = pem_bytes(key)
        rec = record()

        # --- first export seals ---
        out1 = ex.export_intent(rec, runner, key_pem_bytes=pem)
        check("T0 initial export seals", out1["status"] == "sealed", out1["status"])
        inbox = runner / "inbox" / "WB-T1"
        env1 = (inbox / "intent.signed.json").read_bytes()
        envelope = json.loads(env1)
        payload = json.loads(base64.b64decode(envelope["payload_base64"]))
        check("T0b payload is the normalized intent",
              payload["schema"] == "workbench.release-intent.v1" and payload["batch"] == "WB-T1"
              and payload["requests"][0]["accepted_head"] == SHA1, "")
        # signature verifies under the control public key
        verified = flow.opened(key.public_key(), env1)
        check("T0c signature verifies", verified["batch"] == "WB-T1", "")
        # no key material residue in temp injection dirs
        leftovers = [p for p in Path(tempfile.gettempdir()).glob("yangmao-control-key-*")]
        fresh = [p for p in leftovers if any((p / f).exists() for f in ("control.pem",))]
        check("T0d no key material left behind", len(fresh) == 0, str([str(p) for p in fresh]))
        # no atomic-write residue
        check("T0e no .tmp residue in inbox", not list(inbox.glob("*.tmp")), "")

        # --- T2 duplicate event seals once ---
        out2 = ex.export_intent(rec, runner, key_pem_bytes=pem)
        env2 = (inbox / "intent.signed.json").read_bytes()
        check("T2 duplicate event already_sealed", out2["status"] == "already_sealed", out2["status"])
        check("T2b envelope bytes unchanged", env2 == env1, "")

        # --- T1 crash-recovery: marker deleted, intent intact -> recover marker, no rewrite ---
        marker = inbox / "export-record.json"
        marker.unlink()
        mtime_before = (inbox / "intent.signed.json").stat().st_mtime_ns
        out3 = ex.export_intent(rec, runner, key_pem_bytes=pem)
        check("T1 crash-resume recovers marker only", out3.get("recovered_marker") is True, str(out3))
        check("T1b intent bytes untouched", (inbox / "intent.signed.json").read_bytes() == env1, "")
        check("T1c marker restored", marker.is_file(), "")
        # T1d: marker missing AND content drifted -> refuse, do not overwrite
        marker.unlink()
        drifted = record(head=SHA2)
        try:
            ex.export_intent(drifted, runner, key_pem_bytes=pem)
            check("T1d drifted content refused (no overwrite)", False, "no error raised")
        except flow.Blocked as exc:
            intact = json.loads(base64.b64decode(json.loads((inbox / "intent.signed.json").read_bytes())["payload_base64"]))
            check("T1d drifted content refused (no overwrite)",
                  "漂移" in str(exc) and intact["requests"][0]["accepted_head"] == SHA1, str(exc)[:60])
        # restore marker for next steps
        ex.export_intent(rec, runner, key_pem_bytes=pem)

        # --- T3 drift with intact marker refuses ---
        try:
            ex.export_intent(drifted, runner, key_pem_bytes=pem)
            check("T3 accepted_head drift refused", False, "no error raised")
        except flow.Blocked as exc:
            check("T3 accepted_head drift refused", "漂移" in str(exc) or "变化" in str(exc), str(exc)[:60])
        # authorization drift also refuses
        auth_drifted = record()
        auth_drifted["requests"][0]["authorization"]["publish"] = None
        try:
            ex.export_intent(auth_drifted, runner, key_pem_bytes=pem)
            check("T3b authorization drift refused", False, "no error raised")
        except flow.Blocked:
            check("T3b authorization drift refused", True, "")

        # --- unknown fields rejected ---
        bad = record(batch="WB-T2")
        bad["surprise"] = 1
        try:
            ex.export_intent(bad, runner, key_pem_bytes=pem)
            check("T4 unknown top-level field rejected", False, "no error raised")
        except flow.Blocked as exc:
            check("T4 unknown top-level field rejected", "未知字段" in str(exc), "")
        bad2 = record(batch="WB-T2")
        bad2["requests"][0]["backdoor"] = "x"
        try:
            ex.export_intent(bad2, runner, key_pem_bytes=pem)
            check("T4b unknown request field rejected", False, "no error raised")
        except flow.Blocked as exc:
            check("T4b unknown request field rejected", "未知字段" in str(exc), "")

        # --- batch id cannot escape runner dir ---
        evil = record(batch="..\..\evil")
        try:
            ex.export_intent(evil, runner, key_pem_bytes=pem)
            check("T5 batch escape rejected", False, "no error raised")
        except (flow.Blocked, Exception) as exc:
            check("T5 batch escape rejected", True, type(exc).__name__)

        # --- reconcile scans registry and is idempotent ---
        registry = tmp / "registry"
        registry.mkdir()
        (registry / "WB-T9.json").write_text(json.dumps(record(batch="WB-T9")), encoding="utf-8")
        outs1 = ex.reconcile(registry, runner, key_pem_bytes=pem)
        outs2 = ex.reconcile(registry, runner, key_pem_bytes=pem)
        check("T6 reconcile seals then idempotent",
              outs1[0]["status"] == "sealed" and outs2[0]["status"] == "already_sealed",
              f"{outs1[0]['status']}/{outs2[0]['status']}")

        # --- T7 增补通道(PR#11 格六):display 键缺失登记的增补重登记 ---
        # 0.1.4 事故形状复现:首次登记缺 push_release_docs,增补重登记补键——
        # 增补成立则重新签发,信封 payload 含新授权键,签名重新验过。
        base7 = record(batch="WB-T7")
        out7a = ex.export_intent(base7, runner, key_pem_bytes=pem)
        check("T7 initial seal of complete record", out7a["status"] == "sealed", out7a["status"])

        aug7 = record(batch="WB-T7")
        aug7["requests"][0]["authorization"]["push_release_docs"] = "auth-display-1"
        out7b = ex.export_intent(aug7, runner, key_pem_bytes=pem)
        check("T7a display-key augmentation reseals",
              out7b["status"] == "augmented_resealed"
              and out7b.get("augmentation") == [{"id": "OWNER-1", "action": "push_release_docs"}],
              str(out7b.get("status")))
        env7 = json.loads((runner / "inbox" / "WB-T7" / "intent.signed.json").read_bytes())
        payload7 = json.loads(base64.b64decode(env7["payload_base64"]))
        check("T7b resealed intent carries the new authorization key",
              payload7["requests"][0]["authorization"].get("push_release_docs") == "auth-display-1", "")
        verified7 = flow.opened(key.public_key(), (runner / "inbox" / "WB-T7" / "intent.signed.json").read_bytes())
        check("T7c resealed signature verifies", verified7["batch"] == "WB-T7", "")
        out7c = ex.export_intent(aug7, runner, key_pem_bytes=pem)
        check("T7d augmented record idempotent on repeat", out7c["status"] == "already_sealed", out7c["status"])

        # T7e: 非 display 键(merge/package/publish 核心授权)的新增不属于增补——
        # 首次登记缺 publish 的批次,补 publish 重登记必须照旧拒(防增补通道被滥用
        # 扩大核心授权面;publish 缺失的批次只能换号重登记)。
        core_lacking = record(batch="WB-T8")
        del core_lacking["requests"][0]["authorization"]["publish"]
        out8a = ex.export_intent(core_lacking, runner, key_pem_bytes=pem)
        check("T8 seal core-lacking baseline", out8a["status"] == "sealed", out8a["status"])
        core_aug = record(batch="WB-T8")  # full publish key present now
        try:
            ex.export_intent(core_aug, runner, key_pem_bytes=pem)
            check("T7e core authorization addition refused as drift", False, "no error raised")
        except flow.Blocked as exc:
            check("T7e core authorization addition refused as drift",
                  "漂移" in str(exc) or "变化" in str(exc), str(exc)[:60])


    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    passed = sum(1 for _, ok in results if ok)
    print(f"\n{passed}/{len(results)} passed")
    sys.exit(0 if passed == len(results) else 1)

if __name__ == "__main__":
    main()
