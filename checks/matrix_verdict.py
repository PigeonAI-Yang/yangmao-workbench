# -*- coding: utf-8 -*-
"""Harness for PR#11 cells 5+6: matrix verdict gate and export augmentation semantics.

Drives the REAL modules (matrix_verdict.require_matrix_verdict,
release_export.export_intent/augmentation_diff) — no reimplementation.
"""
import json
import os
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "packaging"))

import matrix_verdict
import release_export
from release_flow import Blocked

results = []


def check(name, ok, detail=""):
    results.append((name, bool(ok), detail))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f": {detail}" if detail else ""))


def verdict_doc(batch="WB-T", verdict="pass"):
    return {"schema": "workbench.matrix-verdict.v1", "batch": batch, "verdict": verdict,
            "states": {"A": {"ok": True}, "B": {"ok": True}},
            "signed_off": "CTO Astra", "issued_at": "2026-12-11T02:00:00Z"}


def main():
    with tempfile.TemporaryDirectory(prefix="pr11h-") as tmp:
        root = Path(tmp)
        inbox = root / "inbox" / "WB-T"
        inbox.mkdir(parents=True)

        # ---- Cell 5: matrix verdict gate ----
        try:
            matrix_verdict.require_matrix_verdict(root, "WB-T")
            check("M1 missing artifact refuses publish", False, "no error raised")
        except Blocked as e:
            check("M1 missing artifact refuses publish", "缺席" in str(e), str(e)[:60])

        (inbox / "matrix-verdict.json").write_text(json.dumps(verdict_doc()), encoding="utf-8")
        doc = matrix_verdict.require_matrix_verdict(root, "WB-T")
        check("M2 pass artifact accepted", doc["verdict"] == "pass", "")

        bad = verdict_doc(verdict="conditional")
        (inbox / "matrix-verdict.json").write_text(json.dumps(bad), encoding="utf-8")
        try:
            matrix_verdict.require_matrix_verdict(root, "WB-T")
            check("M3 non-pass verdict refuses", False, "no error raised")
        except Blocked as e:
            check("M3 non-pass verdict refuses", "pass" in str(e), str(e)[:60])

        wrong = verdict_doc(batch="WB-OTHER")
        (inbox / "matrix-verdict.json").write_text(json.dumps(wrong), encoding="utf-8")
        try:
            matrix_verdict.require_matrix_verdict(root, "WB-T")
            check("M4 batch mismatch refuses", False, "no error raised")
        except Blocked as e:
            check("M4 batch mismatch refuses", "批次不符" in str(e), str(e)[:60])

        nostate = verdict_doc()
        del nostate["states"]["B"]
        (inbox / "matrix-verdict.json").write_text(json.dumps(nostate), encoding="utf-8")
        try:
            matrix_verdict.require_matrix_verdict(root, "WB-T")
            check("M5 missing B-state evidence refuses", False, "no error raised")
        except Blocked as e:
            check("M5 missing B-state evidence refuses", "两态" in str(e), str(e)[:60])

        # ---- Cell 6: augmentation diff pure logic (drives real function) ----
        base_row = {"id": "R1", "source": "owner", "request_ref": "item:x", "pr": 1,
                    "accepted_head": "a" * 40, "accepted": True, "acceptance_ref": "ref",
                    "kind": "fix", "note": "说明文字",
                    "authorization": {"merge": "auth", "package": "auth", "publish": "auth"}}
        base = {"schema": "workbench.acceptance-record.v1", "repo": "PigeonAI-Yang/yangmao-workbench",
                "batch": "WB-T", "expires_at": "2026-12-31T00:00:00Z", "requests": [base_row]}

        import copy
        aug = copy.deepcopy(base)
        aug["requests"][0]["authorization"]["push_release_docs"] = "auth2"
        diff = release_export.augmentation_diff(base, aug)
        check("A1 display key addition is augmentable",
              diff == [{"id": "R1", "action": "push_release_docs"}], f"diff={diff}")

        drift = copy.deepcopy(base)
        drift["requests"][0]["accepted_head"] = "b" * 40
        check("A2 accepted_head drift not augmentable",
              release_export.augmentation_diff(base, drift) is None, "")

        drift2 = copy.deepcopy(base)
        drift2["requests"][0]["authorization"]["publish"] = "different"
        check("A3 existing key value drift not augmentable",
              release_export.augmentation_diff(base, drift2) is None, "")

        drift3 = copy.deepcopy(base)
        drift3["requests"][0]["authorization"]["merge"] = None
        drift3["requests"][0]["authorization"].pop("merge")
        drift3["requests"][0]["authorization"]["push_release_docs"] = "x"
        # removing a key = nauth lacks it -> pauth key not in nauth -> mismatch caught
        check("A4 key removal not augmentable",
              release_export.augmentation_diff(base, drift3) is None, "")

        drift4 = copy.deepcopy(base)
        drift4["snapshot"] = "c" * 40
        check("A5 snapshot drift not augmentable",
              release_export.augmentation_diff(base, drift4) is None, "")

        drift5 = copy.deepcopy(base)
        drift5["requests"][0]["authorization"]["evil_unknown_action"] = "x"
        check("A6 unknown action key not augmentable",
              release_export.augmentation_diff(base, drift5) is None, "")

        drift6 = copy.deepcopy(base)
        drift6["requests"].append(dict(base_row, id="R2"))
        check("A7 row count change not augmentable",
              release_export.augmentation_diff(base, drift6) is None, "")

        aug2 = copy.deepcopy(base)
        aug2["requests"][0]["authorization"]["merge_release_docs"] = "m"
        aug2["requests"][0]["authorization"]["github_release"] = "g"
        diff2 = release_export.augmentation_diff(base, aug2)
        check("A8 multiple display keys augmentable together",
              diff2 is not None and len(diff2) == 2, f"diff={diff2}")

    passed = sum(1 for _, ok, _ in results if ok)
    print(f"\n{passed}/{len(results)} passed")
    sys.exit(0 if passed == len(results) else 1)


if __name__ == "__main__":
    main()
