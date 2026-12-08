"""Resume one trusted workbench release task without minting approvals."""
import base64
import json
import os
from pathlib import Path
from tempfile import NamedTemporaryFile
from types import SimpleNamespace

import release_flow as flow
from release_transport import FixtureForge, FixtureOrigin, GitHub, S3Origin, GitHubReleasesOrigin


def atomic(path, value):
    raw = flow.wire(value)
    if path.is_file() and path.read_bytes() == raw:
        return
    with NamedTemporaryFile(dir=path.parent, delete=False) as out:
        temp = Path(out.name)
    try:
        temp.write_bytes(raw)
        os.replace(temp, path)
    finally:
        temp.unlink(missing_ok=True)


def slot(root, name):
    path = root / name
    flow.require(path.resolve().is_relative_to(root), f"续办路径越界：{name}")
    return path


class FixtureRun:
    def __init__(self, file, config):
        self.file = file
        self.data = json.loads(file.read_bytes())
        flow.require(self.data.get("schema") == "workbench.resume-fixture.v1", "缺少独立续办夹具")
        self.forge = FixtureForge(self.data["forge"])
        self.origin = FixtureOrigin(config["manifest_url"])
        self.origin.objects = {k: base64.b64decode(v, validate=True) for k, v in self.data.get("objects", {}).items()}
        self.origin.events = self.data.setdefault("events", [])

        self.forge.merge = self.merge
        self.origin.create = self.create
        self.origin.switch = self.switch
        self.origin.write_pointer = self.write_pointer
        from release_display import FixtureDisplay
        self.display = FixtureDisplay(self, self.persist, self.forge.main)

    def persist(self):
        self.data["objects"] = {k: flow.signer.b64(v) for k, v in self.origin.objects.items()}
        atomic(self.file, self.data)

    def merge(self, pr, expected):
        forge = self.forge.data
        action = forge["merge_actions"][str(pr)]
        flow.require(forge["prs"][str(pr)]["head"] == expected and forge["main"] == action["parent"],
                     "夹具合入条件不匹配")
        sha = flow.commit(action["merged"])
        forge["parents"][sha] = forge["main"]
        forge["main"] = sha
        forge["prs"][str(pr)]["merged"] = sha
        self.origin.events.append(("merge", pr))
        self.persist()

    def create(self, *args):
        FixtureOrigin.create(self.origin, *args)
        self.persist()

    def switch(self, raw, token):
        FixtureOrigin.switch(self.origin, raw, token)
        lost = self.data.pop("disconnect_after_switch", False)
        self.persist()
        if lost:
            raise OSError("夹具在索引提交后断开")

    def write_pointer(self, name, raw, token):
        FixtureOrigin.write_pointer(self.origin, name, raw, token)
        self.persist()

    def publish(self, batch, plan, token, key, private, build, artifact):
        with artifact.open("rb") as stream:
            raw = stream.read(build["size"] + 1)
        flow.require(len(raw) == build["size"] and flow.sha(raw) == build["sha256"], "夹具工件与签名回执不符")

        def sign_asset(url, notes):
            return flow.signer.seal(private, {"schema_version": 1, "platform": "windows-x64",
                                              "version": plan["version"], "setup_url": url, "notes": notes,
                                              "sha256": build["sha256"], "size": build["size"]})

        return flow.publish(batch, plan, token, self.origin, key, private, sign_asset, raw, "package.fixture")


def real_origin(config, forge):
    # 发行源定案(站长 12-07):GitHub Releases,不要 S3。config.origin="github"
    # 或未配 bucket 且 manifest_url 指向 github.com 时走 GitHub 适配器;
    # 与 release_flow.main 同一判定,保持单入口与续办入口行为一致。
    use_github = config.get("origin") == "github" or (
        not config.get("bucket") and "github.com" in str(config.get("manifest_url") or ""))
    return GitHubReleasesOrigin(config, forge) if use_github else S3Origin(config)


def s3_prerequisites_missing(config):
    # bucket/prefix/region 只在 S3 路径必填;GitHub Releases 发行不需要。
    use_github = config.get("origin") == "github" or (
        not config.get("bucket") and "github.com" in str(config.get("manifest_url") or ""))
    return [] if use_github else [name for name in ("bucket", "prefix", "region") if not config.get(name)]


def snapshot_proof(batch, sha, identity, inputs, config, keys, forge):
    if batch.get("snapshot") == sha and batch.get("snapshot_acceptance_ref"):
        return {"kind": "signed_task", "ref": flow.ref(batch["snapshot_acceptance_ref"]), "snapshot": sha}
    review = slot(inputs, "snapshot.signed.json")
    if review.is_file():
        review_key = flow.public(config.get("review_public_key") or "")
        flow.require(review_key.public_numbers() not in keys, "独立快照验收须使用独立的验收公钥")
        evidence = flow.opened(review_key, review.read_bytes())
        flow.require(evidence["schema"] == "workbench.snapshot-acceptance.v1" and evidence["repo"] == batch["repo"]
                     and evidence["batch"] == batch["batch"] and evidence["request_sha256"] == identity
                     and evidence["snapshot"] == sha and evidence["accepted"] is True,
                     "快照验收回执不通过或与本批、main 提交不符")
        return {"kind": "signed_review", "ref": flow.ref(evidence["acceptance_ref"]), "snapshot": sha}
    if len(batch["requests"]) == 1:
        accepted = batch["requests"][0]
        # Reuse the original acceptance only for a byte-identical source tree.
        if forge.tree(sha) == forge.tree(accepted["accepted_head"]):
            return {"kind": "identical_git_tree", "ref": accepted["acceptance_ref"], "snapshot": sha,
                    "accepted_head": accepted["accepted_head"]}
    return None


def resume(config_path, mode, task, fixture_path=None):
    from release_display import finish_display

    config = json.loads(config_path.read_bytes())
    repo = flow.repository(config["repo"])
    flow.tagged(task)
    flow.require((config.get("fixture_mode") is True) == (mode == "dev"),
                 "开发夹具与真实 runner 配置不能混用")
    flow.require((fixture_path is not None) == (mode == "dev"), "只有开发续办允许并必须提供 --fixture")
    flow.configured({"runner_dir": config.get("runner_dir"), "control_public_key": config.get("control_public_key")})
    root = Path(config["runner_dir"])
    flow.require(root.is_absolute() and root.is_dir(), "runner_dir 须是已有的受控绝对目录")
    root = root.resolve()
    inbox = slot(root, f"inbox/{task}").resolve()
    intent = slot(inbox, "intent.signed.json")
    if not intent.is_file():
        return {"status": "waiting_for_trusted_task", "batch": task, "next_role": "CTO / 受信任务导出", "input": str(intent),
                "published": False, "mode": mode}
    control = flow.public(config["control_public_key"])
    batch = flow.opened(control, intent.read_bytes())
    flow.require(batch["batch"] == task, "签名任务编号与续办任务不符")
    if batch.get("schema") == "workbench.release-withdrawal.v1":
        from release_withdrawal import resume_withdrawal
        required = ["manifest_url", "update_public_key"] + ([] if fixture_path else s3_prerequisites_missing(config))
        flow.configured({k: config.get(k) for k in required})
        with flow.locked(slot(root, "release-lock.sqlite")):
            fixture = FixtureRun(fixture_path, config) if fixture_path else None
            return {**resume_withdrawal(batch, config, repo, fixture.origin if fixture else real_origin(config, GitHub(repo)),
                                        flow.public(config["update_public_key"])), "mode": mode}
    flow.check_batch(batch, repo, for_snapshot=False, enforce_expiry=False)
    identity = flow.content_id({**batch, "snapshot": None})

    with flow.locked(slot(root, "release-lock.sqlite")):
        files = slot(root, f"state/{task}")
        files.mkdir(parents=True, exist_ok=True)
        checkpoint = slot(files.resolve(), "continuation.json")
        state = json.loads(checkpoint.read_bytes()) if checkpoint.is_file() else {"request_sha256": identity}
        flow.require(state["request_sha256"] == identity, "同一续办任务的需求、提交或说明已变；请由 CTO 核对新批次")
        merged = state.get("merged", False)
        previous = state.get("result", {})
        published = previous.get("published", False)

        def record(status, **details):
            outcome = {"batch": task, "mode": mode, "status": status, "merged": merged, "published": published,
                       "machine_verified": False, **details}
            state.update(merged=merged, result=outcome)
            atomic(checkpoint, state)
            return outcome

        def wait(stage, role, **details):
            return record(f"waiting_for_{stage}", next_role=role, **details)

        fixture = FixtureRun(fixture_path, config) if fixture_path else None
        forge = fixture.forge if fixture else GitHub(repo)
        try:
            hold = state.get("snapshot")
            if hold is None:
                # The kernel rereads every PR before merging; an already-merged PR is never merged twice.
                record("checking_merge")
                flow.merge(batch, forge, read_existing=True)
                merged = True
                hold = flow.commit(forge.main())
                state["snapshot"] = hold
                record("main_read_back", snapshot=hold)
            candidate = {**batch, "snapshot": hold}
            update_pin = config.get("update_public_key")
            update_key = flow.public(update_pin) if update_pin else None
            if update_key:
                flow.require(control.public_numbers() != update_key.public_numbers(), "授权签名与发行公钥必须分开")
            keys = [control.public_numbers()] + ([update_key.public_numbers()] if update_key else [])
            if config.get("builder_public_key"):
                keys.append(flow.public(config["builder_public_key"]).public_numbers())
            proof = snapshot_proof(batch, hold, identity, inbox, config, keys, forge)
            if proof is None:
                return wait("snapshot_acceptance", "独立验收", snapshot=hold,
                            input=str(slot(inbox, "snapshot.signed.json")),
                            review_request={"schema": "workbench.snapshot-acceptance.v1", "repo": repo, "batch": task,
                                            "snapshot": hold, "request_sha256": identity})
            candidate["snapshot_acceptance_ref"] = proof["ref"]
            missing = [name for name in ("update_public_key", "manifest_url") if not config.get(name)]
            if not fixture:
                missing.extend(s3_prerequisites_missing(config))
            if missing:
                return wait("release_config", "发行负责人", missing=missing, snapshot=hold)
            origin = fixture.origin if fixture else real_origin(config, forge)
            outcome, token = flow.prepare(candidate, config, forge, origin, update_key)
            if outcome["status"] == "no_desktop_release":
                return record("no_desktop_release", snapshot=hold)
            if outcome["status"] == "withdrawn":
                return record("withdrawn", release=outcome, published=False)
            if outcome["status"] != "already_published":
                flow.check_expiry(batch)
                plan = outcome
                signature = {"version": plan["version"], "snapshot": hold, "intent_sha256": plan["intent_sha256"]}
                flow.require(state.get("candidate", signature) == signature,
                             "此前交构建的候选版本已变；保留原单供 CTO 核对")
                needed = flow.approvals(batch, "package")
                if needed:
                    return wait("authorization", "站主 / CTO", missing=needed, candidate=signature)
                job = slot(files.resolve(), "build-request.json")
                atomic(job, {**plan, "source_repo": repo, "accepted_task": str(intent), "snapshot_evidence": proof,
                             "output_dir": str(inbox)})
                state["candidate"] = signature
                record("build_handoff", candidate=signature, handoff=str(job))
                build_receipt = slot(inbox, "build.signed.json")
                artifact = slot(inbox, "package.fixture" if fixture else "YangmaoWorkbench-Setup-x64.exe")
                bundle = slot(inbox, "bundle.json")
                required = [build_receipt, artifact] + ([] if fixture else [bundle])
                missing = [str(p) for p in required if not p.is_file()]
                if not config.get("builder_public_key"):
                    missing.append("builder_public_key")
                if missing:
                    return wait("build", "可信构建", handoff=str(job), missing=missing, candidate=signature)
                build = flow.verified_build(config, candidate, plan, build_receipt, fixture=bool(fixture))
                needed = flow.approvals(batch, "publish")
                if needed:
                    return wait("authorization", "站主 / CTO", missing=needed, candidate=signature)
                key = config.get("update_key_path")
                if not key or not Path(key).is_file() or config.get("prompt_key_password"):
                    return wait("signer", "发行签发", missing=["update_key_path"], candidate=signature)
                try:
                    private = flow.signer.key_from(SimpleNamespace(key=Path(key), prompt_key_password=False))
                except (TypeError, OSError):
                    return wait("signer", "发行签发", missing=["机器可用的发行密钥"], candidate=signature)
                flow.require(private.public_key().public_numbers() == update_key.public_numbers(), "发行密钥与客户端公钥不匹配")
                published = None
                record("publishing", candidate=signature)
                if fixture:
                    outcome = fixture.publish(candidate, plan, token, update_key, private, build, artifact)
                else:
                    outcome = flow.publish_build(config, candidate, plan, token, origin, update_key, private,
                                                 build, bundle, artifact)
            published = True
            record("client_read_back", release=outcome)
            # Display is downstream: a missing GitHub grant cannot erase a verified client delivery.
            release = outcome
            try:
                display = finish_display(candidate, outcome, forge, files.resolve(), fixture)
            except (ValueError, OSError, KeyError, TypeError) as exc:
                return wait("display", "发行展示", release=release, error=str(exc))
            if display["status"] == "pending":
                return wait("display", "发行展示", release=release, display=display)
            return record("complete", release=release, display=display)
        except flow.Unconfirmed as exc:
            published = None
            return wait("readback", "发行回读", error=str(exc), snapshot=state.get("snapshot"))
        except flow.Blocked as exc:
            if exc.missing and all(entry.endswith(":merge") for entry in exc.missing):
                return wait("authorization", "站主 / CTO", missing=exc.missing, error=str(exc))
            if published is None and state.get("result", {}).get("status") != "publishing":
                return wait("readback", "发行回读", missing=exc.missing, error=str(exc),
                            snapshot=state.get("snapshot"))
            if not isinstance(exc, flow.Unconfirmed) and state.get("result", {}).get("status") == "publishing":
                published = False
            return record("blocked", error=str(exc), missing=exc.missing, snapshot=state.get("snapshot"))
        except (OSError, KeyError, TypeError, ValueError) as exc:
            return record("blocked", error=str(exc), snapshot=state.get("snapshot"))
