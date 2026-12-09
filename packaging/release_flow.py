"""Coordinate acceptance, a main snapshot and signed desktop publication."""
import argparse
import base64
from datetime import datetime, timezone
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import shutil
import sqlite3
import sys
from contextlib import closing, contextmanager
from tempfile import TemporaryDirectory

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, utils

MODULE = importlib.util.spec_from_file_location("workbench_update_manifest", Path(__file__).with_name("update-manifest.py"))
signer = importlib.util.module_from_spec(MODULE)
MODULE.loader.exec_module(signer)

MAX_MANIFEST = 32 * 1024
MAX_META = 512 * 1024
SETUP_LIMIT = 1024**3
KIND = {"internal": 0, "fix": 1, "feature": 2, "breaking": 3}
TEXT = {"fix": "修复", "feature": "新增", "breaking": "不兼容变更"}


class Blocked(ValueError):
    def __init__(self, message, missing=()):
        super().__init__(message)
        self.missing = list(missing)


class Unconfirmed(Blocked):
    pass


def require(ok, message):
    if not ok:
        raise Blocked(message)


def configured(values):
    missing = [name for name, value in values.items() if not value]
    if missing:
        raise Blocked("缺少本次动作所需的配置或回执", missing)


def wire(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode("utf-8")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def public(encoded):
    raw = base64.b64decode(encoded, validate=True)
    require(len(raw) == 64, "验签公钥必须是 P-256 的 X||Y")
    return ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), b"\x04" + raw)


def opened(key, raw, limit=MAX_META):
    require(len(raw) <= limit, "签名记录超出大小限制")
    envelope = json.loads(raw)
    require(isinstance(envelope, dict) and set(envelope) == {"payload_base64", "signature_base64"},
            "缺少合法签名信封")
    payload = base64.b64decode(envelope["payload_base64"], validate=True)
    sig = base64.b64decode(envelope["signature_base64"], validate=True)
    require(len(sig) == 64, "签名格式无效")
    try:
        key.verify(utils.encode_dss_signature(int.from_bytes(sig[:32], "big"), int.from_bytes(sig[32:], "big")),
                   payload, ec.ECDSA(hashes.SHA256()))
    except InvalidSignature as exc:
        raise Blocked("签名校验失败") from exc
    value = json.loads(payload)
    require(isinstance(value, dict), "签名载荷必须是对象")
    return value


def version(s):
    require(isinstance(s, str) and re.fullmatch(r"(0|[1-9][0-9]{0,8})(\.(0|[1-9][0-9]{0,8})){2}", s),
            "版本号无效")
    return tuple(map(int, s.split(".")))


def bump(previous, level):
    old = list(version(previous))
    changed = 3 - level
    old[changed] += 1
    for i in range(changed + 1, 3):
        old[i] = 0
    result = ".".join(map(str, old))
    version(result)
    return result


def commit(s):
    require(isinstance(s, str) and re.fullmatch("[0-9a-f]{40}", s), "需要完整 Git 提交 SHA")
    return s


def digest(s):
    require(isinstance(s, str) and re.fullmatch("[0-9a-f]{64}", s), "需要完整 SHA-256")
    return s


def ref(s):
    require(isinstance(s, str) and len(s.strip()) > 0 and len(s) <= 512, "缺少可追溯回执")
    return s


def user_line(s):
    value = ref(s)
    require(all(char.isprintable() for char in value), "更新说明每条须为单行可显示文字")
    require("<!--" not in value and "-->" not in value, "更新说明不得包含文档管理标记")
    return value


def tagged(s):
    require(isinstance(s, str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,79}", s), "需求或批次编号无效")
    return s


def repository(s):
    require(isinstance(s, str) and re.fullmatch(r"[A-Za-z0-9_-]+/[A-Za-z0-9_-][A-Za-z0-9_.-]*", s),
            "GitHub 仓库配置无效")
    return s


def notes_for(release, requests):
    lines = [f"工作台 {release}"]
    for kind in ("breaking", "feature", "fix"):
        entries = [r for r in requests if r["kind"] == kind]
        if entries:
            lines.extend(["", TEXT[kind]])
            for row in entries:
                lines.append(f"• {row['note']}")
                if row.get("migration"):
                    lines.append(f"  迁移：{row['migration']}")
    notes = "\n".join(lines)
    require(len(notes.encode("utf-8")) <= 4096, "中文更新说明超出客户端上限 4096 字节")
    return notes


def check_expiry(batch):
    expires = datetime.fromisoformat(batch["expires_at"].replace("Z", "+00:00"))
    require(expires.tzinfo is not None and expires > datetime.now(timezone.utc), "本次授权已过期")


def check_batch(batch, repo, for_snapshot, *, enforce_expiry=True):
    require(batch["schema"] == "workbench.release-intent.v1" and batch["repo"] == repo,
            "需求批次不是此工作台仓库的受信回执")
    tagged(batch["batch"])
    if enforce_expiry:
        check_expiry(batch)
    requests = batch["requests"]
    require(isinstance(requests, list) and 0 < len(requests) <= 100, "批次必须包含 1 至 100 条需求")
    ids, prs = set(), set()
    for row in requests:
        identifier = tagged(row["id"])
        require(row["source"] == "owner" and identifier not in ids, "一期只接收站主需求且编号不得重复")
        ids.add(identifier)
        ref(row["request_ref"])
        pr = row["pr"]
        require(type(pr) is int and pr > 0 and pr not in prs, "批次中的 PR 编号无效或重复")
        prs.add(pr)
        commit(row["accepted_head"])
        ref(row["acceptance_ref"])
        require(row["accepted"] is True, f"需求 {identifier} 未验收通过")
        require(row["kind"] in KIND, f"需求 {identifier} 缺少版本分类")
        if row["kind"] != "internal":
            require(any("\u4e00" <= char <= "\u9fff" for char in user_line(row["note"])),
                    f"需求 {identifier} 缺少中文用户说明")
        if row["kind"] == "breaking":
            user_line(row.get("migration"))
        if row.get("migration"):
            user_line(row["migration"])
        for action, authorization in row["authorization"].items():
            require(action in {"merge", "package", "publish", "github_release", "push_release_docs", "merge_release_docs"},
                    "未知的授权动作")
            if authorization is not None:
                ref(authorization)
    if for_snapshot:
        commit(batch["snapshot"])
        ref(batch["snapshot_acceptance_ref"])


def approvals(batch, *actions):
    return [f"{r['id']}:{a}" for r in batch["requests"] for a in actions if not r["authorization"].get(a)]


def content_id(batch):
    return sha(wire({"repo": batch["repo"], "snapshot": batch["snapshot"],
                     "requests": sorted(
                         ({k: row[k] for k in ("id", "pr", "accepted_head", "kind")} |
                          {"note": row.get("note"), "migration": row.get("migration")}
                          for row in batch["requests"]), key=lambda r: r["id"])}))


def read_release(origin, key, release):
    version(release)
    name = f"versions/{release}/release.json"
    raw = origin.read(name, MAX_META)
    require(raw is not None, f"缺少 {name}；不能推断发行历史")
    record = opened(key, raw)
    require(record["schema"] == "workbench.release-record.v1" and record["version"] == release,
            "远端发行记录与版本目录不符")
    manifest = opened(key, wire(record["manifest"]), MAX_MANIFEST)
    require(manifest["version"] == release and manifest["setup_url"] == origin.url(record["asset"])
            and manifest["notes"] == record["notes"]
            and manifest["sha256"] == record["sha256"] and manifest["size"] == record["size"],
            "版本记录与客户端签名清单不一致")
    require(record["asset"].startswith(f"versions/{release}/"), "安装包不在对应的不可变版本目录")
    if record["previous"] is not None:
        require(version(record["previous"]) < version(release), "发行历史未按版本递增")
    commit(record["snapshot"])
    return record


def verify_delivery(origin, record):
    release = record["version"]
    require(origin.read(f"versions/{release}/latest.json", MAX_MANIFEST) == wire(record["manifest"]),
            "版本清单无法原样回读")
    notes = origin.read(f"versions/{release}/notes.zh-CN.txt", 4096)
    require(notes == record["notes"].encode("utf-8"), "公开地址回读的中文说明不一致")
    actual = origin.package_hash(record["asset"], record["size"])
    require(actual == (record["size"], record["sha256"]), "公开安装包长度或 SHA-256 校验失败")


def history(origin, key, index):
    if index is None:
        return []
    latest = opened(key, index, MAX_MANIFEST)
    require(latest["schema_version"] == 1 and latest["platform"] == "windows-x64", "客户端索引格式无效")
    releases, following = [], latest["version"]
    while following is not None:
        entry = read_release(origin, key, following)
        releases.append(entry)
        following = entry["previous"]
    require(wire(releases[0]["manifest"]) == wire(json.loads(index)), "客户端索引与当前发行记录不一致")
    return releases


def verify_pr(forge, row):
    pr = forge.pull(row["pr"])
    require(pr["base"] == "main" and pr["head"] == row["accepted_head"],
            f"PR #{row['pr']} 的目标分支或提交已经变化，须重新验收")
    return pr


def merge(batch, forge, *, read_existing=False):
    rows = [(r, verify_pr(forge, r)) for r in batch["requests"]] if read_existing else None
    missing = ([
        f"{r['id']}:merge" for r, before in rows if before["merged"] is None and not r["authorization"].get("merge")
    ] if read_existing else approvals(batch, "merge"))
    if missing:
        raise Blocked("缺少本次合入授权", missing)
    if rows is None:
        rows = [(r, verify_pr(forge, r)) for r in batch["requests"]]
    merged = []
    for row, prior in rows:
        if prior["merged"] is None:
            check_expiry(batch)
            forge.merge(row["pr"], row["accepted_head"])
        receipt = verify_pr(forge, row)
        merged_commit = commit(receipt["merged"])
        require(forge.contains(merged_commit), f"PR #{row['pr']} 的合入提交尚未在 main 回读到")
        merged.append({"pr": row["pr"], "accepted_head": row["accepted_head"],
                       "merge_commit": merged_commit})
    return {"status": "merged", "merged": True, "repo": batch["repo"], "merges": merged,
            "published": False, "machine_verified": False}


def coverage(batch, forge, baseline):
    require(forge.main() == batch["snapshot"], "远端 main 已变化，须核对并验收新的发行快照")
    included = {}
    for row in batch["requests"]:
        pr = verify_pr(forge, row)
        require(pr["merged"], f"PR #{row['pr']} 还未合入远端 main")
        merged = commit(pr["merged"])
        require(merged not in included, "不同需求不能重复绑定同一个合入提交")
        included[merged] = row["id"]
    changes = forge.first_parents(batch["snapshot"], baseline)
    require(set(changes) == set(included), "发行快照包含未列入验收单的提交，或有验收项未包含")
    return [{"pr": row["pr"], "id": row["id"], "accepted_head": row["accepted_head"],
             "merge_commit": next(k for k, v in included.items() if v == row["id"])}
            for row in sorted(batch["requests"], key=lambda r: r["id"])]


def prepare(batch, config, forge, origin, update_key):
    from release_withdrawal import withdrawn

    index, index_token = origin.index()
    past = history(origin, update_key, index)
    visible_version = past[0]["version"] if past else None
    revoked, _ = withdrawn(origin, update_key, index=index)
    marked = {row["revoked"] for row in revoked["entries"]}
    if visible_version in marked:
        raise Blocked("当前问题版的撤回尚待回读；先续办原撤回任务")
    # 撤回重定基：被撤版本的代码仍在 main 里（撤回是分发事件不是代码回退），
    # 覆盖率基线必须取撤回峰值的快照，否则曾随被撤版本发布的提交会被当成未验收新提交。
    # 两种触发形状：可变指针世界的 peak 高于可见版；roll-forward 世界的可见版本身
    # 携带 withdrawal 元数据（其版本号高于峰值，单纯比版本号会漏判）。
    visible_meta = past[0].get("withdrawal") if past else None
    rebase = revoked["peak"] is not None and (
        version(revoked["peak"]) > version(visible_version) or isinstance(visible_meta, dict))
    if rebase:
        peak = read_release(origin, update_key, revoked["peak"])
        past = history(origin, update_key, wire(peak["manifest"]))
    fingerprint = content_id(batch)
    old = past[0] if past else None
    known = {r["id"] for entry in past for r in entry["requests"]}
    for entry in past:
        if entry["batch"] == batch["batch"]:
            require(entry["intent_sha256"] == fingerprint, "同一批次已发布不同内容")
            verify_delivery(origin, entry)
            status = "withdrawn" if entry["version"] in marked else "already_published"
            return {"status": status, **receipt(origin, entry, current=(entry["version"] == visible_version))}, index_token
    require(not known.intersection(r["id"] for r in batch["requests"]), "批次引用了已发布需求；请移除重复项")
    if old is None:
        configured({"initial_base": config.get("initial_base"), "initial_version": config.get("initial_version")})
    baseline = old["snapshot"] if old else commit(config["initial_base"])
    covered = coverage(batch, forge, baseline)
    level = max(KIND[r["kind"]] for r in batch["requests"])
    if level == 0:
        return {"status": "no_desktop_release", "published": False, "snapshot": batch["snapshot"]}, index_token
    # 版本号必须高于全链已存在的一切版本：roll-forward 撤回后链头（重发版）高于
    # 重定基后的 old（被撤峰值），只按 old 递升会与已占用的重发版本号冲突。
    if old:
        floor = max(version(old["version"]), version(visible_version)) if visible_version else version(old["version"])
        release_version = bump(".".join(str(x) for x in floor), level)
    else:
        release_version = config["initial_version"]
    release = release_version
    version(release)
    return {"status": "candidate", "batch": batch["batch"], "version": release, "published": False, "merged": True,
            "previous": old["version"] if old else None, "snapshot": batch["snapshot"], "requests": covered,
            "rollback_from": sorted({v for v in (old["version"] if old else None, visible_version) if v}, key=version),
            "intent_sha256": fingerprint,
            "notes": notes_for(release, sorted(batch["requests"], key=lambda r: r["id"])),
            "missing_authorizations": approvals(batch, "package", "publish")}, index_token


def receipt(origin, record, current):
    return {**{k: record[k] for k in ("batch", "version", "snapshot", "requests", "notes", "sha256", "size")},
            "manifest_url": origin.url("latest.json" if current else f"versions/{record['version']}/latest.json"),
            "manifest_sha256": sha(wire(record["manifest"])),
            "read_back_at": datetime.now(timezone.utc).isoformat(),
            "setup_url": origin.url(record["asset"]), "published": True, "merged": True, "current": current,
            "machine_verified": False}


def publish(batch, plan, token, origin, update_key, private, sign_asset, asset, asset_name):
    missing = approvals(batch, "package", "publish")
    if missing:
        raise Blocked("缺少本次打包或发行授权", missing)
    check_expiry(batch)
    return _deliver_release(plan, token, origin, update_key, private, sign_asset, asset, asset_name,
                            batch_check=lambda: check_expiry(batch))


def _deliver_release(plan, token, origin, update_key, private, sign_asset, asset, asset_name, batch_check):
    """发布写路径的唯一实现：版本记录→清单/说明/安装包写入→发布前核验→原子切换→公开核验。
    publish（常规发行）与 withdrawal（roll-forward 重发）共用，保证两路的核验顺序与
    幂等续办语义完全一致。batch_check 在每次不可逆动作前复核批次/任务时限。
    """
    name = f"versions/{plan['version']}/{asset_name}"
    # This signs the pre-existing artifact; the release flow never runs packaging commands.
    envelope = sign_asset(origin.url(name), plan["notes"])
    payload = opened(update_key, wire(envelope), MAX_MANIFEST)
    require(payload["schema_version"] == 1 and payload["platform"] == "windows-x64"
            and payload["version"] == plan["version"] and payload["setup_url"] == origin.url(name)
            and payload["notes"] == plan["notes"], "签发内容与定版计划不一致")
    require(type(payload["size"]) is int and 0 < payload["size"] <= SETUP_LIMIT, "签名包大小无效")
    digest(payload["sha256"])
    common = {k: v for k, v in plan.items() if k not in ("status", "published", "missing_authorizations")}
    common.update(schema="workbench.release-record.v1", asset=name, size=payload["size"], sha256=payload["sha256"])
    root = f"versions/{plan['version']}"
    record_path = f"{root}/release.json"
    raw, _ = origin.source_read(record_path, MAX_META)
    if raw is None:
        raw = wire(signer.seal(private, {**common, "manifest": envelope}))
        require(len(raw) <= MAX_META, "版本记录超出大小限制")
        origin.create(record_path, raw, "application/json")
        # 新写入：draft 模型源公开读路径还回读不到——解析刚写入的封套字节，
        # 字段一致性照常校验；公开证据核验（verify_delivery）在原子发布后照常进行。
        record = json.loads(base64.b64decode(json.loads(raw.decode("utf-8"))["payload_base64"]).decode("utf-8"))
    else:
        # 续办/幂等：版本记录已发布可公开回读，走完整 read_release 链。
        record = read_release(origin, update_key, plan["version"])
    require({k: v for k, v in record.items() if k != "manifest"} == common, "同版本已经绑定不同提交或文件，拒绝覆盖")
    manifest = wire(record["manifest"])
    origin.create(f"{root}/notes.zh-CN.txt", plan["notes"].encode("utf-8"), "text/plain; charset=utf-8")
    origin.create(f"{root}/latest.json", manifest, "application/json")
    origin.create(name, asset, "application/octet-stream")
    # 先验后发：公开即时回读型源（S3/夹具）走完整公开核验；draft 模型源（GitHub）
    # 走 prepublish_verify 的 digest/大小等价核验——两种形状都在发布动作之前完成，
    # 核验不过则版本对用户不可见。
    prepublish_gaps = []
    if getattr(origin, "prepublic_readback", True):
        verify_delivery(origin, record)
    else:
        preverify = origin.prepublish_verify(record, raw, manifest, len(asset) if isinstance(asset, bytes) else 0)
        if isinstance(preverify, dict):
            prepublish_gaps = list(preverify.get("gaps") or [])
    batch_check()
    try:
        origin.switch(manifest, token)
        opened(update_key, manifest, MAX_MANIFEST)
        verify_delivery(origin, record)
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise Unconfirmed(f"未确认索引变更结果：{exc}。请重读原批次，勿另定版本") from exc
    result = {"status": "published", **receipt(origin, record, current=True)}
    # 重名草稿终局清理（第八缺陷修复）：只在发布成功后运行，守卫三道全过才删。
    # foreign_write_conflict 硬停止如实上报——分歧意味着流水线外的东西动过草稿。
    dedupe = getattr(origin, "dedupe_cleanup", None)
    if dedupe is not None:
        outcome = dedupe(plan["version"], manifest)
        if outcome["deleted"] or outcome["skipped"]:
            result["draft_dedupe"] = outcome
    if prepublish_gaps:
        # 核验期缺口如实落回执（如已发布正文未收敛，display 环节专属收敛）。
        result["prepublish_gaps"] = prepublish_gaps
    return result


def verified_build(config, batch, plan, receipt_path, *, fixture=False):
    builder_key = public(config["builder_public_key"])
    require(builder_key.public_numbers() != public(config["update_public_key"]).public_numbers(),
            "构建回执不能用发行密钥签发")
    build = opened(builder_key, receipt_path.read_bytes())
    schema = "workbench.fixture-build-receipt.v1" if fixture else "workbench.build-receipt.v1"
    require(build["schema"] == schema and build["repo"] == batch["repo"]
            and build["snapshot"] == plan["snapshot"] and build["batch"] == batch["batch"]
            and build["authenticode_verified"] is (not fixture), "缺少绑定当前快照的可信构建回执")
    digest(build["sha256"])
    require(type(build["size"]) is int and 0 < build["size"] <= SETUP_LIMIT, "构建回执的安装包长度无效")
    require(build["version"] == plan["version"], "已构建的版本号与定版计划不同")
    if not fixture:
        require(build.get("rollback_contract") == "workbench-data.v1", "构建未声明稳定版回退合同")
        digest(build["bundle_sha256"])
        evidence = build.get("rollback_evidence", [])
        verified = set()
        for case in evidence:
            require(case["snapshot"] == plan["snapshot"] and case["old_host_reopened"] is True
                    and case["post_upgrade_writes_preserved"] is True and case["new_reader_ran_with_saved_config"] is True,
                    "回退验收必须实测旧宿主、新 Reader 和新增数据")
            ref(case["receipt_ref"])
            verified.add(case["previous"])
        require(verified == set(plan["rollback_from"]), "缺少本次发行对应稳定版的保数据回退验收")
    return build


def publish_build(config, batch, plan, token, origin, update_key, private, build, bundle, artifact):
    require(private.public_key().public_numbers() == update_key.public_numbers(), "发行密钥与客户端公钥不匹配")
    bundle_bytes = bundle.read_bytes()
    require(sha(bundle_bytes) == build["bundle_sha256"], "随版清单与签名构建回执不符")
    metadata = json.loads(bundle_bytes)
    require(metadata["version"] == plan["version"] and metadata.get("rollback_contract") == "workbench-data.v1",
            "bundle.json 版本或保数据回退合同不符")
    with TemporaryDirectory(prefix="workbench-release-") as tmp:
        setup = Path(tmp) / "setup-bytes"
        require(artifact.stat().st_size == build["size"], "Setup 长度与构建回执不符")
        shutil.copyfile(artifact, setup)

        def sign_asset(url, notes):
            envelope = signer.signed(private, bundle, setup, config["manifest_url"], url, notes)
            manifest = opened(update_key, wire(envelope), MAX_MANIFEST)
            require(manifest["sha256"] == build["sha256"] and manifest["size"] == build["size"],
                    "Setup 字节与构建回执不符")
            return envelope

        return publish(batch, plan, token, origin, update_key, private, sign_asset, setup,
                       "YangmaoWorkbench-Setup-x64.exe")


@contextmanager
def locked(path):
    # A shared lock file belongs to the one authorized runner, outside its checkout.
    with closing(sqlite3.connect(path, timeout=2)) as database:
        with database:
            database.execute("BEGIN IMMEDIATE")
            yield


def main():
    from release_transport import GitHub, FixtureForge, S3Origin, FixtureOrigin, GitHubReleasesOrigin

    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["dev", "release"])
    parser.add_argument("action", choices=["merge", "prepare", "publish", "seal", "resume"])
    parser.add_argument("--intent", type=Path)
    parser.add_argument("--config", type=Path)
    parser.add_argument("--fixture", type=Path)
    parser.add_argument("--task", help="resume: task ID in the trusted runner inbox")
    parser.add_argument("--lock", type=Path)
    parser.add_argument("--key", type=Path)
    parser.add_argument("--prompt-key-password", action="store_true")
    parser.add_argument("--bundle", type=Path)
    parser.add_argument("--setup", type=Path)
    parser.add_argument("--build-receipt", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    try:
        if args.action == "resume":
            import os
            from release_resume import resume
            config_path = args.config or os.environ.get("YANGMAO_RELEASE_CONFIG")
            configured({"--config or YANGMAO_RELEASE_CONFIG": config_path, "--task": args.task})
            outcome = resume(Path(config_path), args.mode, args.task, args.fixture)
            if args.mode == "dev":
                outcome.update(simulated=True, fixture_published=outcome.get("published"), published=False)
            print(json.dumps(outcome, ensure_ascii=False, indent=2))
            return
        if args.action == "seal":
            require(args.mode == "release", "seal 只用于授权签名环境；隔离检查使用内存测试密钥")
            configured({"--intent": args.intent, "--key": args.key, "--output": args.output})
            raw = args.intent.read_bytes()
            key = signer.key_from(args)
            document = json.loads(raw)
            require(document.get("schema") in {"workbench.release-intent.v1", "workbench.build-receipt.v1",
                                               "workbench.snapshot-acceptance.v1", "workbench.release-withdrawal.v1"},
                    "只能签发需求批次、快照验收或构建回执")
            with args.output.open("xb") as stream:
                stream.write(wire(signer.seal(key, document)))
            return
        configured({"--intent": args.intent, "--config": args.config})
        if args.output and args.output.exists():
            raise Blocked("输出回执已经存在，请使用新路径")
        config = json.loads(args.config.read_bytes())
        repository(config["repo"])
        if args.mode == "dev":
            require(args.action == "prepare", "开发模式只生成候选；隔离发行见定向演练")
            configured({"--fixture": args.fixture})
            batch = json.loads(args.intent.read_bytes())
            check_batch(batch, config["repo"], for_snapshot=True)
            forge = FixtureForge(json.loads(args.fixture.read_bytes()))
            origin = FixtureOrigin(config["manifest_url"])
            outcome, _ = prepare(batch, config, forge, origin, None)
            outcome["mode"] = "dev"
        else:
            configured({"control_public_key": config.get("control_public_key")})
            control = public(config["control_public_key"])
            batch = opened(control, args.intent.read_bytes())
            check_batch(batch, config["repo"], for_snapshot=args.action != "merge")
            if args.action == "merge":
                missing = approvals(batch, "merge")
                if missing:
                    raise Blocked("缺少本次合入授权", missing)
                outcome = merge(batch, GitHub(config["repo"]))
            else:
                use_github = config.get("origin") == "github" or (
                    not config.get("bucket") and "github.com" in str(config.get("manifest_url") or ""))
                prerequisites = {"--lock": args.lock, "manifest_url": config.get("manifest_url"),
                                 "update_public_key": config.get("update_public_key")}
                if not use_github:
                    prerequisites.update({"bucket": config.get("bucket"),
                                          "prefix": config.get("prefix"), "region": config.get("region")})
                if args.action == "publish":
                    prerequisites.update({"--key": args.key, "--bundle": args.bundle, "--setup": args.setup,
                                          "--build-receipt": args.build_receipt,
                                          "builder_public_key": config.get("builder_public_key")})
                    prerequisites.update({item: False for item in approvals(batch, "package", "publish")})
                configured(prerequisites)
                update_key = public(config["update_public_key"])
                require(control.public_numbers() != update_key.public_numbers(), "授权签名与客户端发行公钥必须分开")
                forge = GitHub(config["repo"])
                # 发行源定案(站长 12-07):GitHub Releases,不要 S3。config.origin="github"
                # 或未配 bucket 且 manifest_url 指向 github.com 时走 GitHub 适配器;
                # S3Origin 保留为适配器不回撤。
                origin = GitHubReleasesOrigin(config, forge) if use_github else S3Origin(config)
                with locked(args.lock):
                    outcome, token = prepare(batch, config, forge, origin, update_key)
                    if args.action == "publish" and outcome["status"] == "candidate":
                        private = signer.key_from(args)
                        build = verified_build(config, batch, outcome, args.build_receipt)
                        outcome = publish_build(config, batch, outcome, token, origin, update_key,
                                                private, build, args.bundle, args.setup)
            outcome["mode"] = "release"
            outcome["task_evidence"] = [
                {k: r[k] for k in ("id", "request_ref", "acceptance_ref", "authorization")}
                for r in batch["requests"]
            ]
            if args.action != "merge":
                outcome["snapshot_acceptance_ref"] = batch["snapshot_acceptance_ref"]
        print(json.dumps(outcome, ensure_ascii=False, indent=2))
        if args.output:
            try:
                with args.output.open("xb") as stream:
                    stream.write(wire(outcome))
            except OSError:
                print(json.dumps({"status": "receipt_write_failed", "published": outcome["published"],
                                  "message": "动作结果已输出到 stdout；回执文件写入失败"}, ensure_ascii=False),
                      file=sys.stderr)
                raise SystemExit(2) from None
    except (Blocked, OSError, ValueError, KeyError, TypeError, sqlite3.Error) as exc:
        uncertain = isinstance(exc, Unconfirmed)
        print(json.dumps({"status": "unconfirmed" if uncertain else "blocked",
                          "published": None if uncertain else False, "error": str(exc),
                          "missing": getattr(exc, "missing", [])}, ensure_ascii=False), file=sys.stderr)
        raise SystemExit(1) from None


if __name__ == "__main__":
    # Transport imports the same helpers when executed as a script.
    sys.modules.setdefault("release_flow", sys.modules[__name__])
    main()
