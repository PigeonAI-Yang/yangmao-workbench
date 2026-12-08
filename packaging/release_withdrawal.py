"""Withdraw an issued client version without changing its immutable history.

扁平布局语义（CTO 2026-12-08 裁决 内部裁决记录）：撤版=上一个稳定版以更高版本号
重发（roll-forward），永不删 Release。撤回动作本身是一次常规发行：新版本号的 release
携带稳定版载荷（同一签名安装包字节、同一资产形状）与 withdrawal={revoked,stable,batch,
reason} 元数据；客户端把它当普通升级安装，实际回退到稳定版内容。审计链扫 withdrawal
元数据即得全量撤回历史，不存在可变撤回指针。
"""
import hashlib
from pathlib import Path
from types import SimpleNamespace

import release_flow as flow


def withdrawn(origin, public, index=None):
    """撤回状态是审计链的推导量：扫链读各 release.json 的 withdrawal 元数据。
    token 恒为 None（无可变对象需要并发防护）。
    """
    entries = []
    if index is not None:
        for record in flow.history(origin, public, index):
            meta = record.get("withdrawal")
            if isinstance(meta, dict):
                flow.tagged(meta["batch"])
                flow.require(flow.version(meta["stable"]) < flow.version(meta["revoked"]),
                             "撤回版本关系无效")
                entries.append({"batch": meta["batch"], "revoked": meta["revoked"],
                                "stable": meta["stable"], "reason": meta.get("reason", "")})
    seen = set()
    deduped = []
    for row in reversed(entries):  # 链是新的在前；同一 revoked 只认最早一次记录
        if row["revoked"] not in seen:
            seen.add(row["revoked"])
            deduped.append(row)
    deduped.reverse()
    peak = max((e["revoked"] for e in deduped), key=flow.version) if deduped else None
    return {"schema": "workbench.withdrawals.v1", "peak": peak, "entries": deduped}, None


def withdraw(task, repo, origin, public, private):
    flow.require(task["schema"] == "workbench.release-withdrawal.v1" and task["repo"] == repo
                 and task["source"] == "owner", "撤回任务不属于已授权工作台")
    flow.tagged(task["batch"])
    flow.ref(task["authorization_ref"])
    flow.user_line(task["reason"])
    revoked, stable = task["revoked"], task["stable"]
    flow.require(flow.version(stable) < flow.version(revoked), "稳定版须比撤回版早")
    flow.require(private is not None and private.public_key().public_numbers() == public.public_numbers(),
                 "撤回需要配套的可信发行签发环境")
    index, token = origin.index()
    flow.require(index is not None, "当前没有可撤的公开版本")
    chain = flow.history(origin, public, index)
    live = chain[0]["version"]
    state, _ = withdrawn(origin, public, index=index)

    # 幂等续办：本批次 roll-forward 记录已在链上——不重写任何字节，核对交付后结案。
    mine = next((e for e in chain if e["batch"] == task["batch"]), None)
    if mine is not None:
        meta = mine.get("withdrawal") or {}
        flow.require(meta.get("revoked") == revoked and meta.get("stable") == stable,
                     "该撤回任务号已绑定不同的撤回参数")
        flow.verify_delivery(origin, mine)
        return {"status": "already_withdrawn", "revoked": revoked, "stable_visible": mine["version"],
                "roll_forward_version": mine["version"], "batch": task["batch"], "published": False,
                "withdrawal_verified": True, "already_installed_changed": False,
                "recovery_version_must_exceed": state["peak"], "machine_verified": False}

    flow.require(live == revoked, "已公开版本已变化，不能撤回别的版本")
    flow.require(stable not in {e["revoked"] for e in state["entries"]}, "不能切回已撤下的问题版本")
    target = next((e for e in chain if e["version"] == stable), None)
    flow.require(target is not None, "候选稳定版不在已发行且签名的版本链")
    flow.verify_delivery(origin, target)

    # 取回稳定版安装包确切字节（公开资产原样回读+签名哈希核对），roll-forward 原样重发。
    asset_bytes = origin.read(target["asset"], target["size"] + 1)
    flow.require(asset_bytes is not None and len(asset_bytes) == target["size"]
                 and hashlib.sha256(asset_bytes).hexdigest() == target["sha256"],
                 "稳定版安装包无法按签名记录原样取回，不许重发")

    roll = flow.bump(chain[0]["version"], 1)  # 链头即撤回对象（live==revoked），fix 级递升保持单调
    meta = {"batch": task["batch"], "revoked": revoked, "stable": stable, "reason": task["reason"]}
    notes = f"撤回 {revoked}：{task['reason']}。本版本内容与稳定版 {stable} 一致，安装即回退。"
    flow.require(len(notes.encode("utf-8")) <= 4096, "撤回说明超出限制")
    plan = {"batch": task["batch"], "version": roll, "snapshot": target["snapshot"],
            "requests": target["requests"], "previous": revoked, "rollback_from": target.get("rollback_from", []),
            "intent_sha256": target["intent_sha256"], "notes": notes, "withdrawal": meta}

    def sign_roll(url, notes_text):
        return flow.signer.seal(private, {"schema_version": 1, "platform": "windows-x64",
                                          "version": roll, "setup_url": url, "notes": notes_text,
                                          "sha256": target["sha256"], "size": target["size"]})

    flow.check_expiry(task)
    asset_name = target["asset"].rsplit("/", 1)[-1]
    result = flow._deliver_release(plan, token, origin, public, private, sign_roll, asset_bytes, asset_name,
                                   batch_check=lambda: flow.check_expiry(task))
    return {"status": "withdrawn", "revoked": revoked, "stable_visible": roll,
            "roll_forward_version": roll, "stable_payload": stable, "batch": task["batch"],
            "published": True, "withdrawal_verified": True, "already_installed_changed": False,
            "recovery_version_must_exceed": state["peak"], "machine_verified": False,
            "receipt": result}


def resume_withdrawal(task, config, repo, origin, public):
    key = config.get("update_key_path")
    private = None
    if key and Path(key).is_file() and not config.get("prompt_key_password"):
        private = flow.signer.key_from(SimpleNamespace(key=Path(key), prompt_key_password=False))
    return withdraw(task, repo, origin, public, private)
