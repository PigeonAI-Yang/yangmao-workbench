# -*- coding: utf-8 -*-
"""Fake gh CLI for offline GitHub Releases origin fixture (flat layout, CTO 2026-12-08 verdict).
State lives in the JSON file named by GH_FIXTURE_STATE; download URLs point
at GH_FIXTURE_DOWNLOAD_BASE (a local HTTP server run by the test harness).
Implements the subset of `gh api` the GitHubReleasesOrigin adapter uses:
- releases/tags/<tag> GET: published (non-draft) releases only, drafts invisible
- releases GET list: everything including drafts
- releases POST create: draft or published per fields
- releases/<id> PATCH: publish draft atomically (draft=false), sets published_at ordering
- releases/<id>/assets POST upload: stores bytes locally, records sha256 digest
- releases/assets/<id> DELETE
latest.json download URL is generated as .../download/<tag>/latest.json; the harness
simulates GitHub's /releases/latest/ redirect by serving the newest published release.
"""
import json, os, sys
import hashlib
from pathlib import Path
from urllib.parse import urlparse, parse_qs

state_path = Path(os.environ["GH_FIXTURE_STATE"])
download_base = os.environ.get("GH_FIXTURE_DOWNLOAD_BASE", "http://127.0.0.1:18777")

def load():
    if state_path.exists():
        return json.loads(state_path.read_text(encoding="utf-8"))
    return {"next_release_id": 1, "next_asset_id": 1, "publish_seq": 0, "releases": {}}

def save(s):
    state_path.write_text(json.dumps(s), encoding="utf-8")

def fail(msg, code=1):
    sys.stderr.write(msg + "\n")
    sys.exit(code)

args = sys.argv[1:]
if not args or args[0] != "api":
    fail("fixture gh only implements api")

rest = args[1:]
hostname = None
method = "GET"
endpoint = None
fields = {}
input_file = None
paginate = False
i = 0
while i < len(rest):
    a = rest[i]
    if a == "--hostname":
        hostname = rest[i + 1]; i += 2
    elif a == "--method":
        method = rest[i + 1]; i += 2
    elif a == "--paginate":
        paginate = True; i += 1
    elif a in ("-f", "-F"):
        k, _, v = rest[i + 1].partition("=")
        fields[k] = v; i += 2
    elif a == "-H":
        i += 2
    elif a == "--input":
        input_file = rest[i + 1]; i += 2
    elif endpoint is None:
        endpoint = a; i += 1
    else:
        i += 1

if endpoint is None:
    fail("missing endpoint")

# full-URL endpoint (uploads.github.com 完整 URL 形状,PR#6 起的生产形状)——
# gh api 原样使用完整 URL,fixture 剥掉 scheme/host 还原 API 路径;host 必须是
# 合法 GitHub 端点,未知 host 如实拒绝(防测试环境静默测错对象)。
if endpoint.startswith("http"):
    parsed = urlparse(endpoint)
    host = (parsed.hostname or "").lower()
    if host not in ("github.com", "api.github.com", "uploads.github.com"):
        fail(f"fixture gh: unknown host {host}")
    endpoint = parsed.path + ("?" + parsed.query if parsed.query else "")

# any -f/-F field implies POST per gh semantics
if fields and method == "GET":
    method = "POST"

state = load()
parts = endpoint.split("?")[0].strip("/").split("/")
query = parse_qs(urlparse(endpoint).query)

# failure-injection config(重试/foreign-write 场景):GH_FIXTURE_BEHAVIOR 指向 JSON,
# 按资产名登记行为——fail_once(首次失败不落资产,重试成功)、drop_after_commit
# (资产已提交但响应丢失)、fail_always(两次都失败不落资产)、foreign_bytes
# (服务端落不同字节后响应失败)。行为消费一次即清(fail_once/drop 类)。
behavior_path = os.environ.get("GH_FIXTURE_BEHAVIOR")
behavior = {}
if behavior_path and Path(behavior_path).exists():
    behavior = json.loads(Path(behavior_path).read_text(encoding="utf-8"))

# repos/x/y/releases/tags/<tag> — published only (drafts invisible, like real GitHub)
if len(parts) == 6 and parts[0] == "repos" and parts[3] == "releases" and parts[4] == "tags":
    tag = parts[5]
    rel = state["releases"].get(tag)
    if rel is None or rel.get("draft") is True or method != "GET":
        sys.stderr.write("HTTP 404\n")
        sys.exit(1)
    sys.stdout.write(json.dumps(rel))
    sys.exit(0)

# repos/x/y/releases  GET list — everything including drafts
if len(parts) == 4 and parts[0] == "repos" and parts[3] == "releases" and method == "GET":
    # PR#11 格二镜像纪律:LIST 端点不携带可信资产清单——夹具按最坏新鲜度建模,
    # 内嵌 assets 一律剥空,逼迫生产代码走逐候选 GET 权威路径。任何退回 LIST
    # 内嵌资产的实现在本夹具下立即暴露为误判。
    stripped = []
    for r in state["releases"].values():
        copy = dict(r)
        copy["assets"] = []
        stripped.append(copy)
    sys.stdout.write(json.dumps(stripped))
    sys.exit(0)

# repos/x/y/releases  POST create
if len(parts) == 4 and parts[0] == "repos" and parts[3] == "releases" and method == "POST":
    tag = fields.get("tag_name")
    if not tag:
        fail("tag_name required")
    # untagged 占位替换建模(PR#11 格四镜像):同名 tag 已被其他 release 占用时,
    # GitHub 实际行为是把重复者的 tag_name 静默替换为 untagged-<hash>(v0.1.4 事故
    # 实证形状;精确机理未归因但元数据可观测)。夹具按此建模,触发格四防御。
    effective_tag = tag
    colliding = any(r.get("tag_name") == tag for r in state["releases"].values())
    # 环境旋钮 GH_FIXTURE_UNTAGGED_NEXT:强制下一次创建走 untagged 占位替换——
    # v0.1.4 事故实证平台存在此行为但机理未归因,旋钮建模「任何时候都可能发生」
    # 的最坏情况,验证格四防御不依赖碰撞时序。
    if behavior.pop("__untagged_next__", None) is not None:
        colliding = True
        if behavior_path:
            Path(behavior_path).write_text(json.dumps(behavior), encoding="utf-8")
    if colliding:
        effective_tag = f"untagged-{state['next_release_id']:08x}"
        tag = effective_tag
    rel = {"id": state["next_release_id"], "tag_name": effective_tag, "name": fields.get("name", tag),
           "assets": [], "upload_url": f"https://upload.github.com/repos/x/y/releases/{state['next_release_id']}/assets{{?name}}",
           "draft": fields.get("draft") == "true", "prerelease": False, "publish_seq": None}
    state["next_release_id"] += 1
    state["releases"][tag] = rel
    save(state)
    sys.stdout.write(json.dumps(rel))
    sys.exit(0)

# repos/x/y/releases/<id>  GET — authoritative snapshot incl. assets
# (PR#11 格二镜像:生产侧逐候选 GET 取权威资产清单,LIST 内嵌不可信)
if len(parts) == 5 and parts[0] == "repos" and parts[3] == "releases" and method == "GET":
    rel_id = int(parts[4])
    rel = next((r for r in state["releases"].values() if r["id"] == rel_id), None)
    if rel is None:
        sys.stderr.write("HTTP 404\n")
        sys.exit(1)
    sys.stdout.write(json.dumps(rel))
    sys.exit(0)

# repos/x/y/releases/<id>  PATCH — atomic publish
if len(parts) == 5 and parts[0] == "repos" and parts[3] == "releases" and method == "PATCH":
    rel_id = int(parts[4])
    rel = next((r for r in state["releases"].values() if r["id"] == rel_id), None)
    if rel is None:
        sys.stderr.write("HTTP 404\n")
        sys.exit(1)
    if fields.get("draft") == "false":
        # PR#11 格一镜像:生产 PATCH 必须显式带 tag_name。缺失时按 v0.1.4 事故形状
        # 建模——tag 静默保持 untagged 占位,发布后无可补救;测试可观测地失真。
        if "tag_name" not in fields:
            rel["tag_name"] = f"untagged-nofield-{rel['id']:08x}"
        elif fields["tag_name"] != rel.get("name") and fields["tag_name"] != rel.get("tag_name"):
            # 显式 tag_name 与草稿身份不符:如实落进状态(生产侧 require 会拒)
            rel["tag_name"] = fields["tag_name"]
        else:
            rel["tag_name"] = fields["tag_name"]
        if rel.get("publish_seq") is None:
            state["publish_seq"] += 1
            rel["publish_seq"] = state["publish_seq"]
        rel["draft"] = False
    save(state)
    sys.stdout.write(json.dumps(rel))
    sys.exit(0)

# repos/x/y/releases/<id>/assets  POST upload
if len(parts) == 6 and parts[0] == "repos" and parts[3] == "releases" and parts[5] == "assets" and method == "POST":
    rel_id = int(parts[4])
    rel = next((r for r in state["releases"].values() if r["id"] == rel_id), None)
    if rel is None:
        fail("release not found")
    name = (query.get("name") or [None])[0]
    if not name:
        fail("asset name required")
    if any(a["name"] == name for a in rel["assets"]):
        sys.stderr.write("already_exists\n")
        sys.exit(1)
    data = Path(input_file).read_bytes() if input_file else b""
    act = behavior.get(name)
    if act:
        kind = act.get("kind")
        count = act.get("count", 0)
        if kind == "fail_once" and count == 0:
            act["count"] = 1
            if behavior_path:
                Path(behavior_path).write_text(json.dumps(behavior), encoding="utf-8")
            sys.stderr.write("connection reset\n")
            sys.exit(1)
        if kind == "fail_always":
            sys.stderr.write("connection reset\n")
            sys.exit(1)
        if kind == "drop_after_commit" and count == 0:
            act["count"] = 1
            if behavior_path:
                Path(behavior_path).write_text(json.dumps(behavior), encoding="utf-8")
            asset = {"id": state["next_asset_id"], "name": name,
                     "browser_download_url": f"{download_base}/download/{rel['tag_name']}/{name}",
                     "size": len(data), "digest": "sha256:" + hashlib.sha256(data).hexdigest(),
                     "state": "uploaded"}
            state["next_asset_id"] += 1
            rel["assets"].append(asset)
            blobdir = state_path.parent / "blobs" / rel["tag_name"]
            blobdir.mkdir(parents=True, exist_ok=True)
            (blobdir / name).write_bytes(data)
            save(state)
            # 响应丢失:退出码非零,stderr 模拟传输中断,但资产已在服务端
            sys.stderr.write("connection reset after commit\n")
            sys.exit(1)
        if kind == "foreign_bytes":
            other = bytes.fromhex(act["bytes_hex"]) if act.get("bytes_hex") else b"foreign"
            asset = {"id": state["next_asset_id"], "name": name,
                     "browser_download_url": f"{download_base}/download/{rel['tag_name']}/{name}",
                     "size": len(other), "digest": "sha256:" + hashlib.sha256(other).hexdigest(),
                     "state": "uploaded"}
            state["next_asset_id"] += 1
            rel["assets"].append(asset)
            blobdir = state_path.parent / "blobs" / rel["tag_name"]
            blobdir.mkdir(parents=True, exist_ok=True)
            (blobdir / name).write_bytes(other)
            save(state)
            behavior.pop(name, None)
            if behavior_path:
                Path(behavior_path).write_text(json.dumps(behavior), encoding="utf-8")
            sys.stderr.write("connection reset\n")
            sys.exit(1)
    asset = {"id": state["next_asset_id"], "name": name,
             "browser_download_url": f"{download_base}/download/{rel['tag_name']}/{name}",
             "size": len(data), "digest": "sha256:" + hashlib.sha256(data).hexdigest(),
             "state": "uploaded"}
    state["next_asset_id"] += 1
    rel["assets"].append(asset)
    # persist bytes for the local HTTP server, keyed by tag/name so versions never collide
    blobdir = state_path.parent / "blobs" / rel["tag_name"]
    blobdir.mkdir(parents=True, exist_ok=True)
    (blobdir / name).write_bytes(data)
    save(state)
    sys.stdout.write(json.dumps(asset))
    sys.exit(0)

# repos/x/y/releases/assets/<asset_id>  DELETE
if len(parts) == 6 and parts[0] == "repos" and parts[3] == "releases" and parts[4] == "assets" and method == "DELETE":
    asset_id = int(parts[5])
    for rel in state["releases"].values():
        before = len(rel["assets"])
        hit = next((a for a in rel["assets"] if a["id"] == asset_id), None)
        rel["assets"] = [a for a in rel["assets"] if a["id"] != asset_id]
        if len(rel["assets"]) != before:
            blob = state_path.parent / "blobs" / rel["tag_name"] / hit["name"]
            if blob.exists():
                blob.unlink()
            save(state)
            sys.stdout.write("")
            sys.exit(0)
    sys.stderr.write("HTTP 404\n")
    sys.exit(1)

fail(f"fixture gh: unsupported {method} {endpoint}")
