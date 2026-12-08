"""Run the public resume command in separate processes with short-lived test keys."""
from datetime import datetime, timedelta, timezone
import base64
import copy
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "packaging"))
import release_flow as flow

BASE, PR, MAIN = ("a" * 40, "b" * 40, "c" * 40)
REPO = "PigeonAI-Yang/yangmao-workbench"
TASK = "WB-42"
ASSET = b"ordinary fixture bytes, not a Windows executable"


def pin(private):
    p = private.public_key().public_numbers()
    return flow.signer.b64(p.x.to_bytes(32, "big") + p.y.to_bytes(32, "big"))


class ResumeTest(unittest.TestCase):
    def test_cli_resume_roles_lost_result_and_four_surfaces(self):
        with TemporaryDirectory(prefix="workbench-resume-check-") as tmp:
            root = Path(tmp)
            inbox = root / "inbox" / TASK
            inbox.mkdir(parents=True)
            config, fixture = root / "config.json", root / "fixture.json"
            control, reviewer, builder, update = (ec.generate_private_key(ec.SECP256R1()) for _ in range(4))
            cfg = {"repo": REPO, "fixture_mode": True, "runner_dir": str(root),
                   "initial_base": BASE, "initial_version": "2.3.4",
                   "manifest_url": "https://updates.example.test/windows/latest.json",
                   "control_public_key": pin(control), "review_public_key": pin(reviewer),
                   "builder_public_key": pin(builder), "update_public_key": pin(update)}
            config.write_bytes(flow.wire(cfg))
            fixture.write_bytes(flow.wire({"schema": "workbench.resume-fixture.v1",
                                         "forge": {"main": BASE, "parents": {},
                                                   "prs": {"42": {"base": "main", "head": PR, "merged": None}},
                                                   "trees": {PR: "d" * 40, MAIN: "e" * 40},
                                                   "merge_actions": {"42": {"parent": BASE, "merged": MAIN}}},
                                         "disconnect_after_switch": True,
                                         "display": {"documents": {"README.md": (ROOT / "README.md").read_bytes().decode(),
                                                                     "CHANGELOG.md": (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")},
                                                     "releases": {}, "prs": {}}}))
            task = {"schema": "workbench.release-intent.v1", "repo": REPO, "batch": TASK,
                    "expires_at": (datetime.now(timezone.utc) + timedelta(hours=1)).isoformat(),
                    "requests": [{"id": "OWNER-42", "source": "owner", "request_ref": "orca:fixture-42",
                                  "accepted": True, "acceptance_ref": "orca:fixture-accepted-pr",
                                  "pr": 42, "accepted_head": PR, "kind": "fix", "note": "修复更新后入口不可用",
                                  "authorization": {key: "orca:fixture-owner" for key in
                                      ("merge", "package", "publish", "github_release", "push_release_docs",
                                       "merge_release_docs")}}]}
            args = [sys.executable, str(ROOT / "packaging/release_flow.py"), "dev", "resume",
                    "--config", str(config), "--task", TASK, "--fixture", str(fixture)]

            def call(expected):
                run = subprocess.run(args, capture_output=True, check=False)
                self.assertEqual(run.returncode, 0, run.stderr.decode("utf-8"))
                result = json.loads(run.stdout)
                self.assertEqual(result["status"], expected, result)
                return result

            def put(name, key, value):
                (inbox / name).write_bytes(flow.wire(flow.signer.seal(key, value)))

            call("waiting_for_trusted_task")
            put("intent.signed.json", control, task)
            waiting = call("waiting_for_snapshot_acceptance")
            self.assertTrue(waiting["merged"])
            self.assertFalse(waiting["published"])
            self.assertEqual(waiting["snapshot"], MAIN)
            self.assertEqual(call("waiting_for_snapshot_acceptance")["review_request"], waiting["review_request"])
            bad = {**waiting["review_request"], "accepted": True, "acceptance_ref": "orca:fixture-forged",
                   "snapshot": PR}
            put("snapshot.signed.json", reviewer, bad)
            call("blocked")
            accepted = {**waiting["review_request"], "accepted": True, "acceptance_ref": "orca:fixture-main-check"}
            put("snapshot.signed.json", control, accepted)
            call("blocked")  # authorized task signer is not the independent reviewer
            put("snapshot.signed.json", reviewer, accepted)
            build_stage = call("waiting_for_build")
            job = json.loads(Path(build_stage["handoff"]).read_bytes())
            self.assertEqual((job["snapshot"], job["version"]), (MAIN, "2.3.4"))
            (inbox / "package.fixture").write_bytes(ASSET)
            build = {"schema": "workbench.fixture-build-receipt.v1", "repo": REPO, "batch": TASK,
                     "snapshot": MAIN, "version": job["version"], "size": len(ASSET),
                     "sha256": flow.sha(ASSET), "authenticode_verified": False}
            put("build.signed.json", builder, build)
            call("waiting_for_signer")
            key = root / "fixture-only-p256.pem"
            key.write_bytes(update.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                                serialization.NoEncryption()))
            cfg["update_key_path"] = str(key)
            config.write_bytes(flow.wire(cfg))
            unknown = call("waiting_for_readback")
            self.assertIsNone(unknown["fixture_published"])
            self.assertFalse(unknown["published"])
            missing_display = copy.deepcopy(task)
            missing_display["requests"][0]["authorization"].pop("github_release")
            missing_display["requests"][0]["authorization"].pop("push_release_docs")
            put("intent.signed.json", control, missing_display)
            pending = call("waiting_for_display")
            self.assertTrue(pending["fixture_published"])
            self.assertEqual(pending["display"]["missing"], ["OWNER-42:github_release", "OWNER-42:push_release_docs"])
            self.assertFalse(json.loads(fixture.read_bytes())["display"]["releases"])
            put("intent.signed.json", control, task)
            visible = call("complete")
            self.assertEqual(visible["release"]["status"], "already_published")
            self.assertEqual(visible["mode"], "dev")
            self.assertTrue(visible["simulated"] and visible["fixture_published"])
            self.assertFalse(visible["published"])
            self.assertFalse(visible["machine_verified"])
            snapshot = json.loads(fixture.read_bytes())
            latest = flow.opened(update.public_key(), base64.b64decode(snapshot["objects"]["latest.json"]))
            self.assertEqual(latest["version"], "2.3.4")
            notes = latest["notes"]
            display = snapshot["display"]
            self.assertEqual(display["releases"]["2.3.4"]["body"], notes)
            actual_readme = display["documents"]["README.md"]
            self.assertIn(f"## 最新版 2.3.4\n\n{notes}\n", actual_readme.replace("\r\n", "\n"))
            old_readme = (ROOT / "README.md").read_bytes().decode()
            self.assertEqual(actual_readme.partition("<!-- /ship-release:latest -->")[2],
                             old_readme.partition("<!-- /ship-release:latest -->")[2])
            self.assertIn(f"## [2.3.4]\n\n{notes}\n", display["documents"]["CHANGELOG.md"])
            for event in ("merge", "switch", "github_release", "push_release_docs", "merge_release_docs"):
                self.assertEqual(sum(row[0] == event for row in snapshot["events"]), 1, snapshot["events"])
            key.unlink()
            call("complete")  # replay needs no private key and performs zero additional writes
            self.assertEqual(json.loads(fixture.read_bytes()), snapshot)


if __name__ == "__main__":
    unittest.main(verbosity=2)
