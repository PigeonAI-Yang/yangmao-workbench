"""Exercise the request-to-release flow with signed records and in-memory publication."""
import copy
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from cryptography.hazmat.primitives.asymmetric import ec

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "packaging"))

from release_flow import (Blocked, Unconfirmed, approvals, bump, check_batch, locked, merge, opened,
                          prepare, publish, signer, wire)
from release_transport import FixtureForge, FixtureOrigin, S3Origin
from release_withdrawal import withdraw

REPO = "PigeonAI-Yang/yangmao-workbench"
ORIGIN = "https://updates.example.test/windows/latest.json"
DATA = b"fictional package bytes; no executable is generated"
BASE, FIRST, FIX, FEATURE = (x * 40 for x in ("0", "1", "2", "3"))
KEY = ec.generate_private_key(ec.SECP256R1())
TRUSTED = ec.generate_private_key(ec.SECP256R1())
CONFIG = {"repo": REPO, "manifest_url": ORIGIN, "initial_version": "2.3.4", "initial_base": BASE}


def pr_set(entries, main):
    return {"main": main, "prs": {
        str(n): {"base": "main", "head": accepted * 40, "merged": merged} for n, accepted, merged, _ in entries
    }, "parents": {merged: prior for _, _, merged, prior in entries if merged}}


def intent(batch_id, snapshot, number, accepted, kind):
    return {"schema": "workbench.release-intent.v1", "repo": REPO, "batch": batch_id,
            "expires_at": (datetime.now(timezone.utc) + timedelta(hours=1)).isoformat(),
            "snapshot": snapshot, "snapshot_acceptance_ref": f"orca:accept/{batch_id}-main",
            "requests": [{"id": f"OWNER-{number}", "source": "owner", "request_ref": f"orca:item/{number}",
                          "pr": number, "accepted_head": accepted * 40, "accepted": True,
                          "acceptance_ref": f"orca:accept/{number}", "kind": kind,
                          "note": {"fix": "修正重开后丢失浏览器设置", "feature": "可以看到签名更新的中文说明",
                                   "internal": "整理维护说明", "breaking": "停止支持旧式回执"}[kind],
                          "authorization": {"merge": "orca:owner/merge", "package": "orca:owner/package",
                                            "publish": "orca:owner/publish"}}]}


def sign_asset(plan, key=KEY, data=DATA):
    def build(url, notes):
        return signer.seal(key, {"schema_version": 1, "platform": "windows-x64",
                                 "version": plan["version"], "setup_url": url, "notes": notes,
                                 "sha256": hashlib.sha256(data).hexdigest(), "size": len(data)})
    return build


class RepairableOrigin(FixtureOrigin):
    break_asset = False
    lost_confirmation = False

    def package_hash(self, name, expected):
        if self.break_asset:
            return expected, "f" * 64
        return super().package_hash(name, expected)

    def switch(self, raw, token):
        super().switch(raw, token)
        if self.lost_confirmation:
            raise OSError("fixture connection dropped after commit")


class FlowTests(unittest.TestCase):
    def setUp(self):
        self.origin = RepairableOrigin(ORIGIN)
        self.entries = [(1, "a", FIRST, BASE), (2, "b", FIX, FIRST), (3, "c", FEATURE, FIX)]
        self.first = intent("initial", FIRST, 1, "a", "feature")
        self.fix = intent("fixes", FIX, 2, "b", "fix")
        self.feature = intent("feature", FEATURE, 3, "c", "feature")

    def prepare(self, batch, main=None):
        # Round-trip through real ECDSA signatures to exercise the same trust envelope as release mode.
        trusted = opened(TRUSTED.public_key(), wire(signer.seal(TRUSTED, batch)))
        check_batch(trusted, REPO, True)
        return prepare(trusted, CONFIG, FixtureForge(pr_set(self.entries, main or batch["snapshot"])),
                       self.origin, KEY.public_key())

    def execute(self, batch):
        plan, token = self.prepare(batch)
        return publish(batch, plan, token, self.origin, KEY.public_key(), KEY,
                       sign_asset(plan), DATA, "package.fixture")

    def test_fix_feature_repeat_and_one_chinese_log(self):
        for doc, wanted in ((self.first, "2.3.4"), (self.fix, "2.3.5"), (self.feature, "2.4.0")):
            receipt = self.execute(doc)
            self.assertTrue(receipt["published"])
            self.assertFalse(receipt["machine_verified"])
            self.assertEqual(wanted, receipt["version"])
            latest = opened(KEY.public_key(), self.origin.objects["latest.json"])
            self.assertEqual(latest["notes"], receipt["notes"])
            self.assertEqual(self.origin.objects[f"versions/{wanted}/notes.zh-CN.txt"].decode(), latest["notes"])
            self.assertEqual(self.origin.events[-1], ("switch", "latest.json"))
        writes = list(self.origin.events)
        replay, _ = self.prepare(self.fix, main=FEATURE)
        self.assertEqual((replay["status"], replay["version"], replay["current"]), ("already_published", "2.3.5", False))
        self.assertEqual(self.origin.events, writes)
        changed = copy.deepcopy(self.fix)
        changed["requests"][0]["note"] = "改成另一段发布说明"
        with self.assertRaisesRegex(Blocked, "不同内容"):
            self.prepare(changed)

    def test_acceptance_coverage_and_authorization_fail_closed(self):
        self.execute(self.first)
        baseline = dict(self.origin.objects)
        rejected = copy.deepcopy(self.fix)
        rejected["requests"][0]["accepted"] = False
        with self.assertRaisesRegex(Blocked, "未验收通过"):
            self.prepare(rejected)
        with self.assertRaisesRegex(Blocked, "远端 main 已变化"):
            self.prepare(self.fix, FEATURE)
        unlisted = copy.deepcopy(self.feature)
        with self.assertRaisesRegex(Blocked, "未列入验收单"):
            self.prepare(unlisted)
        unauthorized = copy.deepcopy(self.fix)
        del unauthorized["requests"][0]["authorization"]["publish"]
        plan, token = self.prepare(unauthorized)
        self.assertEqual(approvals(unauthorized, "publish"), ["OWNER-2:publish"])
        with self.assertRaisesRegex(Blocked, "缺少本次"):
            publish(unauthorized, plan, token, self.origin, KEY.public_key(), KEY,
                    sign_asset(plan), DATA, "package.fixture")
        self.assertEqual(baseline, self.origin.objects)

    def test_bad_signature_and_download_leave_index_untouched(self):
        self.execute(self.first)
        old = self.origin.objects["latest.json"]
        plan, token = self.prepare(self.fix)
        wrong_key = ec.generate_private_key(ec.SECP256R1())
        with self.assertRaisesRegex(Blocked, "签名校验失败"):
            publish(self.fix, plan, token, self.origin, KEY.public_key(), KEY, sign_asset(plan, wrong_key),
                    DATA, "package.fixture")
        self.assertEqual(self.origin.objects["latest.json"], old)
        self.assertNotIn("versions/2.3.5/release.json", self.origin.objects)
        self.origin.break_asset = True
        with self.assertRaisesRegex(Blocked, "公开安装包长度或 SHA-256"):
            publish(self.fix, plan, token, self.origin, KEY.public_key(), KEY, sign_asset(plan), DATA,
                    "package.fixture")
        self.assertEqual(self.origin.objects["latest.json"], old)
        self.origin.break_asset = False
        with self.assertRaisesRegex(Blocked, "同版本.*拒绝覆盖"):
            publish(self.fix, plan, token, self.origin, KEY.public_key(), KEY, sign_asset(plan, data=b"different"),
                    b"different", "package.fixture")
        receipt = self.execute(self.fix)
        self.assertEqual(receipt["version"], "2.3.5")

    def test_indeterminate_switch_is_recovered_from_original_batch(self):
        self.execute(self.first)
        self.origin.lost_confirmation = True
        with self.assertRaises(Unconfirmed):
            self.execute(self.fix)
        replay, _ = self.prepare(self.fix)
        self.assertEqual((replay["status"], replay["version"]), ("already_published", "2.3.5"))

    def test_withdraw_restores_stable_discovery_and_reserves_newer_recovery(self):
        self.execute(self.first)
        self.execute(self.fix)
        task = {"schema": "workbench.release-withdrawal.v1", "source": "owner", "repo": REPO,
                "batch": "withdraw-fix", "expires_at": self.fix["expires_at"], "authorization_ref": "orca:fixture-withdraw",
                "revoked": "2.3.5", "stable": "2.3.4", "reason": "撤下已确认的问题版本"}
        recovery = intent("recovery", FEATURE, 3, "c", "fix")
        result = withdraw(task, REPO, self.origin, KEY.public_key(), KEY)
        # roll-forward 语义（CTO 2026-12-08 裁决）：撤回 2.3.5 → 以更高版本号 2.3.6 重发
        # 稳定版 2.3.4 的载荷。客户端视 2.3.6 为普通升级，安装即回退；2.3.4/2.3.5 的
        # 历史发行不可变地留在链上。
        self.assertEqual(result["roll_forward_version"], "2.3.6")
        self.assertEqual(result["stable_payload"], "2.3.4")
        self.assertFalse(result["already_installed_changed"])
        self.assertEqual(opened(KEY.public_key(), self.origin.objects["latest.json"])["version"], "2.3.6")
        # roll-forward 资产字节逐字节等于稳定版原件（同一签名载荷重发）。
        self.assertEqual(self.origin.objects["versions/2.3.6/package.fixture"],
                         self.origin.objects["versions/2.3.4/package.fixture"])
        writes = list(self.origin.events)
        again = withdraw(task, REPO, self.origin, KEY.public_key(), KEY)
        self.assertEqual(again["status"], "already_withdrawn")
        self.assertEqual(self.origin.events, writes)
        issued, _ = self.prepare(self.fix, main=FEATURE)
        self.assertEqual((issued["status"], issued["current"]), ("withdrawn", False))
        plan, _ = self.prepare(recovery)
        # 重定基语义：覆盖率基线取被撤峰值 2.3.5 的快照（其代码仍在 main），
        # 版本号高于全链最高版 2.3.6 → 2.3.7；rollback_from 覆盖用户可能停留的
        # 被撤版 2.3.5 与当前可见的 roll-forward 版 2.3.6。
        self.assertEqual((plan["version"], plan["rollback_from"]), ("2.3.7", ["2.3.5", "2.3.6"]))

    def test_document_only_and_major_version(self):
        dev_only = intent("internal", FIRST, 1, "a", "internal")
        value, _ = self.prepare(dev_only)
        self.assertEqual(value["status"], "no_desktop_release")
        self.assertFalse(self.origin.objects)
        self.assertEqual(bump("2.3.4", 3), "3.0.0")

    def test_batch_uses_highest_change_level(self):
        self.execute(self.first)
        combined = copy.deepcopy(self.feature)
        combined["requests"] += self.fix["requests"]
        plan, _ = self.prepare(combined)
        self.assertEqual(plan["version"], "2.4.0")
        self.assertIn("修正重开后丢失浏览器设置", plan["notes"])
        self.assertIn("可以看到签名更新的中文说明", plan["notes"])

    def test_merge_needs_authorization_and_exact_accepted_head(self):
        batch = copy.deepcopy(self.first)
        data = pr_set(self.entries, FIRST)
        forge = FixtureForge(data)
        self.assertTrue(merge(batch, forge)["merged"])  # already merged, so no merge call
        del batch["requests"][0]["authorization"]["merge"]
        with self.assertRaisesRegex(Blocked, "缺少本次合入授权"):
            merge(batch, forge)
        data["prs"]["1"]["head"] = "f" * 40
        with self.assertRaisesRegex(Blocked, "提交已经变化"):
            merge(self.first, forge)

        class Pending(FixtureForge):
            calls = []
            def merge(self, pr, accepted):
                self.calls.append((pr, accepted))
                self.data["prs"][str(pr)]["merged"] = FIRST

        data["prs"]["1"] = {"base": "main", "head": "a" * 40, "merged": None}
        pending = Pending(data)
        self.assertTrue(merge(self.first, pending)["merged"])
        self.assertEqual(pending.calls, [(1, "a" * 40)])

    def test_lock_serializes_version_jobs(self):
        with TemporaryDirectory(prefix="request-release-check-") as tmp:
            path = Path(tmp) / "release-lock.sqlite"
            with locked(path), self.assertRaisesRegex(sqlite3.OperationalError, "locked"):
                with locked(path):
                    self.fail("the second runner acquired the same lock")
            with locked(path):
                pass

    def test_development_cli_and_real_mode_missing_source(self):
        with TemporaryDirectory(prefix="request-release-check-") as tmp:
            root = Path(tmp)
            conf, data, fixture = (root / name for name in ("config", "intent", "forge"))
            conf.write_bytes(wire(CONFIG))
            data.write_bytes(wire(self.first))
            fixture.write_bytes(wire(pr_set(self.entries, FIRST)))
            cli = [sys.executable, str(ROOT / "packaging/release_flow.py")]
            result = subprocess.run(cli + ["dev", "prepare", "--config", str(conf), "--intent", str(data),
                                           "--fixture", str(fixture)], capture_output=True, check=True)
            self.assertFalse(json.loads(result.stdout)["published"])
            key = TRUSTED.public_key().public_numbers()
            config = {"repo": REPO, "control_public_key": signer.b64(key.x.to_bytes(32, "big") + key.y.to_bytes(32, "big"))}
            conf.write_bytes(wire(config))
            data.write_bytes(wire(signer.seal(TRUSTED, self.first)))
            result = subprocess.run(cli + ["release", "publish", "--config", str(conf), "--intent", str(data)],
                                    capture_output=True, env={"PYTHONUTF8": "1", "PATH": str(Path(sys.executable).parent),
                                                              "SYSTEMROOT": os.environ.get("SYSTEMROOT", "")})
            self.assertEqual(result.returncode, 1)
            blocked = json.loads(result.stderr)
            self.assertFalse(blocked["published"])
            self.assertIn("manifest_url", blocked["missing"])
            self.assertIn("update_public_key", blocked["missing"])
            self.assertIn("--key", blocked["missing"])

    def test_s3_adapter_uses_immutable_upload_and_conditional_index(self):
        objects, writes = {}, []

        def fake_aws(exe, args, env):
            self.assertEqual(exe, "fixture-aws")
            self.assertEqual(env["AWS_MAX_ATTEMPTS"], "1")
            name = args[args.index("--key") + 1]
            previous = objects.get(name)
            match = None if previous is None else hashlib.sha256(previous).hexdigest()
            if args[1] == "get-object":
                if previous is None:
                    return SimpleNamespace(returncode=1, stderr="(NoSuchKey) when calling GetObject")
                Path(args[-1]).write_bytes(previous)
                return SimpleNamespace(returncode=0, stdout=json.dumps({"ETag": match}))
            condition = args[-2:]
            writes.append((name, condition))
            if (condition == ["--if-none-match", "*"] and previous is not None
                    or condition[0] == "--if-match" and condition[1] != match):
                return SimpleNamespace(returncode=1, stderr="(PreconditionFailed) when calling PutObject")
            objects[name] = Path(args[args.index("--body") + 1]).read_bytes()
            return SimpleNamespace(returncode=0, stdout="{}")

        with patch("release_transport.shutil.which", return_value="fixture-aws"):
            origin = S3Origin({"manifest_url": ORIGIN, "bucket": "fixture-bucket",
                               "prefix": "updates/windows", "region": "us-east-1"})
        with patch("release_transport.command", side_effect=fake_aws), patch.object(
            origin, "read", side_effect=lambda name, _: objects.get(f"updates/windows/{name}")
        ):
            self.assertEqual(origin.index(), (None, None))
            name = "versions/2.3.4/notes.zh-CN.txt"
            origin.create(name, b"first bytes", "text/plain")
            origin.create(name, b"first bytes", "text/plain")
            with self.assertRaisesRegex(Blocked, "同名发行文件"):
                origin.create(name, b"attempted overwrite", "text/plain")
            origin.switch(b"index A", None)
            _, etag = origin.index()
            origin.switch(b"index B", etag)
            with self.assertRaisesRegex(Blocked, "PreconditionFailed"):
                origin.switch(b"stale writer", etag)
            self.assertEqual(origin.index()[0], b"index B")
            self.assertEqual(writes[0], (f"updates/windows/{name}", ["--if-none-match", "*"]))
            self.assertEqual(writes[-1], ("updates/windows/latest.json", ["--if-match", etag]))


if __name__ == "__main__":
    unittest.main(verbosity=2)
