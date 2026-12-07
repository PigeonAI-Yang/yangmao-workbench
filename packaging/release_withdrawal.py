"""Withdraw an issued client version without changing its immutable history."""
from pathlib import Path
from types import SimpleNamespace

import release_flow as flow


POINTER = "withdrawn.json"


def withdrawn(origin, public):
    raw, token = origin.source_read(POINTER, flow.MAX_META)
    flow.require(origin.read(POINTER, flow.MAX_META) == raw, "撤回记录源站与公开回读不一致")
    if raw is None:
        return {"schema": "workbench.withdrawals.v1", "peak": None, "entries": []}, token
    state = flow.opened(public, raw)
    flow.require(state["schema"] == "workbench.withdrawals.v1" and state["entries"], "撤回记录无效")
    seen = set()
    for row in state["entries"]:
        flow.tagged(row["batch"])
        flow.require(row["revoked"] not in seen and flow.version(row["stable"]) < flow.version(row["revoked"]),
                     "撤回版本关系无效")
        seen.add(row["revoked"])
    flow.require(state["peak"] == max(seen, key=flow.version), "撤回历史的最高已发版本无效")
    return state, token


def withdraw(task, repo, origin, public, private):
    flow.require(task["schema"] == "workbench.release-withdrawal.v1" and task["repo"] == repo
                 and task["source"] == "owner", "撤回任务不属于已授权工作台")
    flow.tagged(task["batch"])
    flow.ref(task["authorization_ref"])
    flow.user_line(task["reason"])
    revoked, stable = task["revoked"], task["stable"]
    flow.require(flow.version(stable) < flow.version(revoked), "稳定版须比撤回版早")
    state, mark_token = withdrawn(origin, public)
    row = {"batch": task["batch"], "revoked": revoked, "stable": stable, "reason": task["reason"]}
    existing = next((e for e in state["entries"] if e["revoked"] == revoked or e["batch"] == task["batch"]), None)
    flow.require(existing is None or existing == row, "该撤回任务或版本已有不同记录")
    flow.require(stable not in {e["revoked"] for e in state["entries"]}, "不能切回已撤下的问题版本")
    index, token = origin.index()
    flow.require(index is not None, "当前没有可撤的公开版本")
    live = flow.opened(public, index, flow.MAX_MANIFEST)["version"]
    if existing and live not in (revoked, stable):
        visible = flow.history(origin, public, index)[0]
        flow.require(live not in {e["revoked"] for e in state["entries"]}, "当前版本另有未完成的撤回")
        flow.verify_delivery(origin, visible)
        return {"status": "already_withdrawn", "revoked": revoked, "stable_visible": live,
                "batch": task["batch"], "published": False, "withdrawal_verified": True,
                "already_installed_changed": False, "recovery_version_must_exceed": state["peak"],
                "machine_verified": False}
    flow.require(live == revoked or (existing and live == stable), "已公开版本已变化，不能撤回别的版本")
    initial = flow.read_release(origin, public, revoked)
    past = flow.history(origin, public, flow.wire(initial["manifest"]))
    target = next((e for e in past if e["version"] == stable), None)
    flow.require(target is not None, "候选稳定版不在已发行且签名的版本链")
    flow.verify_delivery(origin, target)
    destination = flow.wire(target["manifest"])
    if live == revoked:
        flow.check_expiry(task)
        flow.require(private is not None and private.public_key().public_numbers() == public.public_numbers(),
                     "撤回需要配套的可信发行签发环境")
        try:
            if not existing:
                state["entries"].append(row)
                state["peak"] = max((e["revoked"] for e in state["entries"]), key=flow.version)
                raw = flow.wire(flow.signer.seal(private, state))
                flow.require(len(raw) <= flow.MAX_META, "撤回记录超出限制")
                origin.write_pointer(POINTER, raw, mark_token)
                flow.require(withdrawn(origin, public)[0] == state, "撤回记录写入后未核对到")
            origin.switch(destination, token)
            flow.require(origin.index()[0] == destination, "稳定索引未回读到")
        except (ValueError, KeyError, OSError) as exc:
            raise flow.Unconfirmed(f"撤索引尚未确认，先续办原撤回任务：{exc}") from exc
    else:
        flow.require(index == destination, "回读的稳定索引与签名记录不一致")
    return {"status": "withdrawn", "revoked": revoked, "stable_visible": stable, "batch": task["batch"],
            "published": False, "withdrawal_verified": True, "already_installed_changed": False,
            "recovery_version_must_exceed": state["peak"], "machine_verified": False}


def resume_withdrawal(task, config, repo, origin, public):
    key = config.get("update_key_path")
    private = None
    if key and Path(key).is_file() and not config.get("prompt_key_password"):
        private = flow.signer.key_from(SimpleNamespace(key=Path(key), prompt_key_password=False))
    return withdraw(task, repo, origin, public, private)
