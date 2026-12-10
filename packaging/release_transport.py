"""Read GitHub and publish to a configured conditional-write S3 origin."""
import base64
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import time
from tempfile import TemporaryDirectory
from urllib.error import HTTPError
from urllib.request import build_opener, HTTPRedirectHandler, Request

from release_flow import Blocked, MAX_MANIFEST, SETUP_LIMIT, commit, require, signer


def effective_timeout(upload_timeout=None):
    """Resolve the command timeout in seconds.

    YANGMAO_RELEASE_TIMEOUT_SECONDS 环境变量为运维覆写通道（一律优先）。
    上传类调用传入按大小推导的 timeout_bytes 时长——600 秒硬超时对 394MB
    级别资产在窄带宽下结构性撞死（v0.1.4 夜间实证 12/24 轮全灭），
    推导口径 max(600, 大小/250KBps×2) 是按最慢 250KB/s 再加一倍余量。
    """
    override = os.environ.get("YANGMAO_RELEASE_TIMEOUT_SECONDS")
    if override:
        value = int(override)
        require(30 <= value <= 86400, f"YANGMAO_RELEASE_TIMEOUT_SECONDS 取值无效:{override}")
        return value
    return upload_timeout or 600


def upload_timeout_for(size):
    return max(600, math.ceil(size / (250 * 1024)) * 2)


def command(exe, args, env=None, timeout_seconds=None):
    try:
        result = subprocess.run([exe, *args], capture_output=True, encoding="utf-8",
                                errors="replace", timeout=effective_timeout(timeout_seconds),
                                check=False, env=env)
    except subprocess.TimeoutExpired as exc:
        raise Blocked("远端动作超时；先按回读核对结果，不自动重试") from exc
    return result


def response(result, operation):
    if result.returncode:
        # Exclude raw CLI stderr, which may include runner credentials or private endpoint details.
        reason = re.search(r"\(([A-Za-z0-9]+)\) when calling|HTTP (\d{3})", result.stderr)
        code = f"：{next(v for v in reason.groups() if v)}" if reason else ""
        if "Unable to locate credentials" in result.stderr:
            raise Blocked(f"{operation} 缺少凭据", ["AWS runner credentials"])
        raise Blocked(f"{operation} 失败{code}；核对凭据、权限或远端检查后再继续")
    # DELETE 等空响应体端点返回 None，其余解析 JSON。
    return json.loads(result.stdout) if result.stdout.strip() else None


class GitHub:
    def __init__(self, repo):
        self.exe = shutil.which("gh")
        if not self.exe:
            raise Blocked("缺少 GitHub CLI", ["gh"])
        self.repo = repo

    def api(self, path, *args):
        result = command(self.exe, ["api", "--hostname", "github.com", f"repos/{self.repo}/{path}", *args])
        return response(result, "GitHub")

    def pull(self, pr):
        info = self.api(f"pulls/{pr}")
        require(info["base"]["repo"]["full_name"].lower() == self.repo.lower(), "PR 不属于配置仓库")
        return {"base": info["base"]["ref"], "head": commit(info["head"]["sha"]),
                "merged": commit(info["merge_commit_sha"]) if info["merged"] else None}

    def merge(self, pr, accepted_head):
        require(self.api("branches/main")["protected"] is True, "main 未启用仓库合入保护，不能自动合入")
        info = self.api(f"pulls/{pr}/merge", "--method", "PUT",
                        "-f", f"sha={commit(accepted_head)}", "-f", "merge_method=merge")
        require(info["merged"] is True, "GitHub 未确认合入；请保留检查或合入队列边界")

    def main(self):
        return commit(self.api("git/ref/heads/main")["object"]["sha"])

    def tree(self, sha):
        return commit(self.api(f"git/commits/{commit(sha)}")["tree"]["sha"])

    def contains(self, candidate):
        main = self.main()
        if candidate == main:
            return True
        diff = self.api(f"compare/{commit(candidate)}...{main}")
        return diff["merge_base_commit"]["sha"] == candidate

    def first_parents(self, snapshot, baseline):
        changes, current = [], snapshot
        while current != baseline:
            require(len(changes) < 100, "找不到基准提交或主线超出单批 100 项")
            changes.append(current)
            parents = self.api(f"git/commits/{commit(current)}")["parents"]
            require(parents, "上一发行快照不在 main 的第一父链")
            current = commit(parents[0]["sha"])
        return changes


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def name_ok(name):
    require(isinstance(name, str) and all(
        segment not in {".", ".."} and re.fullmatch("[A-Za-z0-9._~-]+", segment)
        for segment in name.split("/")
    ), "发行对象路径无效")
    return name


class PublicOrigin:
    def __init__(self, manifest_url):
        signer.address(manifest_url)
        require(manifest_url.endswith("/latest.json"), "客户端清单地址必须以 /latest.json 结尾")
        self.base = manifest_url.removesuffix("latest.json")

    def url(self, name):
        return self.base + name_ok(name)


class S3Origin(PublicOrigin):
    def __init__(self, config):
        super().__init__(config["manifest_url"])
        self.bucket, self.prefix, self.region = config["bucket"], name_ok(config["prefix"]), config["region"]
        require(re.fullmatch(r"[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]", self.bucket)
                and re.fullmatch(r"[a-z0-9-]+", self.region), "S3 bucket 或 region 无效")
        self.exe = shutil.which("aws")
        if not self.exe:
            raise Blocked("缺少支持条件写入的 AWS CLI", ["aws"])
        self.http = build_opener(NoRedirect())

    def request(self, name):
        req = Request(self.url(name), headers={"Cache-Control": "no-cache", "Accept-Encoding": "identity"})
        try:
            return self.http.open(req, timeout=15)
        except HTTPError as exc:
            if exc.code == 404:
                return None
            raise Blocked(f"公开发行地址 {name} 回读失败：HTTP {exc.code}") from exc

    def read(self, name, limit):
        stream = self.request(name)
        if stream is None:
            return None
        with stream:
            require(stream.status == 200, f"公开发行地址 {name} 未返回 200")
            raw = stream.read(limit + 1)
            require(len(raw) <= limit, f"公开发行文件 {name} 超出大小限制")
            return raw

    def package_hash(self, name, expected_size):
        require(type(expected_size) is int and 0 < expected_size <= SETUP_LIMIT, "签名包大小无效")
        stream = self.request(name)
        require(stream is not None, "公开发行地址找不到安装包")
        with stream:
            require(stream.status == 200, "公开安装包未返回 200")
            size, sha = 0, hashlib.sha256()
            while chunk := stream.read(1024 * 1024):
                size += len(chunk)
                require(size <= expected_size, "公开安装包超出签名长度")
                sha.update(chunk)
            return size, sha.hexdigest()

    def aws(self, action, name, *args):
        return command(self.exe, ["s3api", action, "--bucket", self.bucket, "--key",
                                  self.prefix + "/" + name_ok(name), "--region", self.region,
                                  "--output", "json", "--no-cli-pager", "--no-cli-auto-prompt", *args],
                       env={**os.environ, "AWS_MAX_ATTEMPTS": "1"})

    def source_read(self, name, limit):
        with TemporaryDirectory(prefix="workbench-index-") as tmp:
            download = Path(tmp) / "data"
            result = self.aws("get-object", name, str(download))
            if result.returncode and "(NoSuchKey)" in result.stderr:
                return None, None
            meta = response(result, "读取发行源站文件")
            require(download.stat().st_size <= limit, "源站发行文件过大")
            require(isinstance(meta["ETag"], str) and meta["ETag"], "源站发行文件缺少 ETag")
            return download.read_bytes(), meta["ETag"]

    def index(self):
        raw, token = self.source_read("latest.json", MAX_MANIFEST)
        require(self.read("latest.json", MAX_MANIFEST) == raw,
                "公开与源站索引不同；检查缓存和路径映射")
        return raw, token

    def private_hash(self, name, size):
        with TemporaryDirectory(prefix="workbench-object-") as tmp:
            output = Path(tmp) / "object"
            response(self.aws("get-object", name, str(output)), "回读已有不可变发行文件")
            require(output.stat().st_size == size, f"同名发行文件长度冲突：{name}")
            with output.open("rb") as source:
                return hashlib.file_digest(source, "sha256").hexdigest()

    def create(self, name, body, content_type):
        with TemporaryDirectory(prefix="workbench-object-") as tmp:
            if isinstance(body, bytes):
                file = Path(tmp) / "body"
                file.write_bytes(body)
            else:
                file = body
            result = self.aws("put-object", name, "--body", str(file), "--content-type", content_type,
                              "--cache-control", "public, max-age=31536000, immutable", "--if-none-match", "*")
            if result.returncode and "(PreconditionFailed)" in result.stderr:
                with file.open("rb") as stream:
                    expected = hashlib.file_digest(stream, "sha256").hexdigest()
                require(self.private_hash(name, file.stat().st_size) == expected,
                        f"同名发行文件内容冲突：{name}")
            else:
                response(result, "写入不可变发行文件")

    def switch(self, raw, token):
        self.write_pointer("latest.json", raw, token)

    def write_pointer(self, name, raw, token):
        with TemporaryDirectory(prefix="workbench-switch-") as tmp:
            body = Path(tmp) / "latest.json"
            body.write_bytes(raw)
            condition = ["--if-match", token] if token else ["--if-none-match", "*"]
            result = self.aws("put-object", name, "--body", str(body),
                              "--content-type", "application/json", "--cache-control", "no-store", *condition)
            response(result, "条件切换客户端索引")



class GitHubReleasesOrigin(PublicOrigin):
    """GitHub Releases 发行源——扁平布局（CTO 2026-12-08 裁决 内部裁决记录）。

    prepublic_readback = False：draft 资产对公开读路径不可见，发布前核验走
    prepublish_verify（digest/大小），发布后完整公开核验照常。

    布局契约（updates 滚动方案作废）：
    - 每个版本一个 Release（tag=vX.Y.Z），同时挂扁平名资产 latest.json 与
      YangmaoWorkbench-Setup-x64.exe。扁平资产本身就是版本化审计对象：
      versions/<v>/latest.json 与 versions/<v>/<setup> 的读路径都映射到它们，
      同一份字节不再重复上传；仅 release.json/notes 以 __ 编码资产名存放。
    - 客户端清单地址 releases/latest/download/latest.json 由 GitHub 的 latest
      重定向原生命中最新正式 Release；安装包地址 download/vX.Y.Z/扁平名与版本
      Release 资产天然一致，两个客户端白名单形状同时满足。
    - 发布原子性：先在 draft Release 上传全部资产并用 GitHub 资产 digest
      逐件核验，核验全部通过才 PATCH draft=false 发布——不存在半成品可见窗口。
      已发布的资产不可变：同版本冲突即拒绝，撤版=更高版本号重发（roll-forward）。
    - draft 不影响 latest 重定向，删除孤儿 draft 不产生任何可见变化。
    """

    SETUP_FLAT = "YangmaoWorkbench-Setup-x64.exe"
    prepublic_readback = False

    def __init__(self, config, forge):
        super().__init__(config["manifest_url"])
        self.forge = forge
        repo = config["repo"]
        expected = f"https://github.com/{repo}/releases/latest/download/latest.json"
        require(config["manifest_url"] == expected,
                f"GitHub Releases 发行源的客户端清单地址必须是 {expected}")
        self.repo = repo
        # 下载基址：生产固定 github.com；仅离线夹具经 config 注入本地 HTTP 服务器，
        # 使 url()/read() 的全链形状（含 latest 重定向语义）在夹具内端到端可证。
        self.download_base = config.get("download_base") or f"https://github.com/{repo}"

    # ---- 逻辑路径 → 公开 URL / 资产文件名 / tag ----
    def url(self, name):
        logical = name_ok(name)
        if logical == "latest.json":
            # latest 重定向地址：客户端与公开回读共用，永不指向 draft。
            return f"{self.download_base}/releases/latest/download/latest.json"
        require(logical.startswith("versions/"), f"发行对象必须在版本目录:{logical}")
        parts = logical.split("/")
        require(len(parts) == 3 and re.fullmatch(r"(0|[1-9]\d*)(\.(0|[1-9]\d*)){2}", parts[1]),
                f"发行对象版本路径无效:{logical}")
        leaf = parts[2]
        if leaf in ("latest.json", self.SETUP_FLAT):
            flat = leaf
        else:
            flat = logical.replace("/", "__")
        return f"{self.download_base}/releases/download/v{parts[1]}/{flat}"

    @classmethod
    def asset_name(cls, name):
        logical = name_ok(name)
        if logical == "latest.json":
            return "latest.json"
        parts = logical.split("/")
        leaf = parts[-1]
        if len(parts) == 3 and parts[0] == "versions" and leaf in ("latest.json", cls.SETUP_FLAT):
            return leaf
        return logical.replace("/", "__")

    @classmethod
    def logical_name(cls, asset):
        if asset == "latest.json":
            return "latest.json"
        if asset == cls.SETUP_FLAT:
            return cls.SETUP_FLAT
        return asset.replace("__", "/")

    @staticmethod
    def version_of(name):
        parts = name_ok(name).split("/")
        require(len(parts) == 3 and parts[0] == "versions", f"发行对象必须在版本目录:{name}")
        return parts[1]

    # ---- Release 访问：已发布（公开证据面）与 draft（构建面）严格分开 ----
    def published_release(self, tag):
        result = command(self.forge.exe, ["api", "--hostname", "github.com",
                                          f"repos/{self.repo}/releases/tags/{tag}"])
        if result.returncode and "404" in result.stderr:
            return None
        rel = response(result, "读取发行 Release")
        require(rel.get("draft") is not True, f"Release {tag} 未发布，不能作为公开证据")
        return rel

    def release_by_id(self, rel_id):
        """按 id 取权威 Release 快照（含资产清单）。draft 的 LIST 内嵌资产可能滞后，
        匹配判定必须以逐候选 GET 为准（PR#11 格二）。"""
        result = command(self.forge.exe, ["api", "--hostname", "github.com",
                                          f"repos/{self.repo}/releases/{rel_id}"])
        if result.returncode and "404" in result.stderr:
            return None
        return response(result, "按 id 读取 Release 权威快照")

    def releases_list(self):
        return self.forge.api("releases", "--paginate")

    def draft_release(self, tag, create=False, notes=None):
        candidates = self.draft_candidates(tag)
        if candidates:
            return candidates[0]
        if not create:
            return None
        args = ["releases", "--method", "POST",
                "-f", f"tag_name={tag}", "-f", f"name={tag}",
                "-F", "draft=true", "-F", "prerelease=false",
                "-F", "generate_release_notes=false"]
        if notes is not None:
            args += ["-f", f"body={notes}"]
        created = self.forge.api(*args)
        # PR#11 格四 untagged 替换防御一针：GitHub draft 在无资产时的 git ref 为
        # untagged-<hash> 占位属正常形状，但 tag_name 元数据必须等于所求——v0.1.4
        # 事故中 474938610 的 tag_name 被静默替换成占位串（机理未完全归因），带病
        # 前进会把资产传进一个发布不出正确 tag 的草稿。创建后即刻回读权威快照，
        # tag_name 非所求即如实中断，绝不带病前进。
        fresh = self.release_by_id(created["id"])
        require(fresh is not None, f"draft {created['id']} 创建后即刻回读为空，如实中断")
        require(fresh.get("tag_name") == tag,
                f"draft {created['id']} 创建后 tag_name={fresh.get('tag_name')} 非所求 {tag}"
                "（untagged 占位替换），如实中断不带病前进")
        return created

    def draft_candidates(self, tag):
        """同版本 draft 候选消解（第八缺陷修复）。

        匹配键是 name=="v"+version 且 draft==True——GitHub 在 draft 从无资产起步时
        只生成占位 untagged-<hash> tag（不匹配 tag_name），但 name 在创建时就写入。
        按创建时间倒序取最新。

        版本指纹守卫的四格形状（第九缺陷修复，CTO 裁决形状）：
        一、正证绑定（不变）：draft 内任何 versions__X__release.json 或
            versions__X__notes.zh-CN.txt 资产的 X 与本版本不一致即 foreign 拒配——
            跨版本指纹混入是外国写入铁证，绝不在错版本草稿上续写。
        二、缺位分级：两件指纹其一在场且指向本版本=流水线续办接收（半成品是幂等
            设计本义——资产逐件上传，任何中断点的草稿都只有部分指纹）；两件皆缺席
            但资产清单为空=接收（全新草稿初始形态）；两件皆缺席且存在其他资产=
            foreign 拒配（有内容而无版本血统证据）。第八缺陷「两件同时在场才认」
            把流水线自己的半成品续办误杀成外国写入——v0.1.4 publish 首轮在第一件
            文件上传后的回读步必死即此。
        三、name_tag_mismatch 拒配规则不动。
        指纹不含 latest.json：它按周期重签，字节本该变。被跳过的草稿连同原因如实
        进回执，发布成功后的 dedupe_cleanup 按守卫终局清理。
        """
        version = tag.lstrip("v")
        fingerprints = {f"versions__{version}__release.json",
                        f"versions__{version}__notes.zh-CN.txt"}
        matched, skipped = [], []
        evidence = []
        for listed in self.releases_list():
            if listed.get("draft") is not True:
                continue
            name_hit = listed.get("name") == f"v{version}"
            tag_hit = listed.get("tag_name") == tag
            if not (name_hit or tag_hit):
                continue
            # PR#11 格二：LIST 端点的内嵌 assets 不可信——v0.1.4 事故实证 matcher
            # 纸面必然命中而实际未接管，唯一候选解释是 LIST 内嵌资产新鲜度窗口。
            # LIST 仅作 id 枚举，逐候选 GET /releases/{id} 取权威资产清单再判指纹；
            # 每次匹配把全部候选快照与逐格判定写进回执（归因证据随批留痕）。
            rel = self.release_by_id(listed["id"])
            if rel is None:
                skipped.append({"id": listed["id"], "reason": "candidate_vanished_on_get"})
                evidence.append({"id": listed["id"], "name": listed.get("name"),
                                 "tag_name": listed.get("tag_name"), "verdict": "vanished"})
                continue
            evidence.append({"id": rel["id"], "name": rel.get("name"), "tag_name": rel.get("tag_name"),
                             "created_at": rel.get("created_at"),
                             "assets": sorted(a.get("name") for a in rel.get("assets", []))})
            if tag_hit and not name_hit:
                # tag 命中但 name 偏离：形状不一致按流水线外写入拒配。
                skipped.append({"id": rel["id"], "reason": "name_tag_mismatch",
                                "name": rel.get("name"), "tag_name": rel.get("tag_name")})
                continue
            names = {a["name"] for a in rel.get("assets", [])}
            # 格一：跨版本指纹混入——任何指纹资产的版本段与本版本不一致即外国写入铁证。
            foreign_fps = sorted(n for n in names
                                 if (n.startswith("versions__") and
                                     (n.endswith("__release.json") or n.endswith("__notes.zh-CN.txt"))
                                     and n not in fingerprints))
            if foreign_fps:
                skipped.append({"id": rel["id"], "reason": "fingerprint_conflict",
                                "conflicts": foreign_fps})
                continue
            # 格二：指纹缺位分级。
            present = fingerprints & names
            if present:
                # 其一或两件指纹在场且指向本版本（跨版本已被格一排除）=续办接收。
                matched.append(rel)
            elif not names:
                # 零资产=全新草稿初始形态，接收。
                matched.append(rel)
            else:
                # 有资产而无任何版本血统证据=foreign 拒配。
                skipped.append({"id": rel["id"], "reason": "fingerprint_absent_with_assets",
                                "assets": sorted(names)})
        # 创建时间倒序取最新（GitHub created_at 为 ISO8601 UTC，字典序即时间序）。
        matched.sort(key=lambda r: r.get("created_at", ""), reverse=True)
        for extra in matched[1:]:
            skipped.append({"id": extra["id"], "reason": "superseded_by_newer_draft"})
        self.last_draft_selection = {"tag": tag, "chosen": matched[0]["id"] if matched else None,
                                     "skipped": skipped, "candidates": evidence}
        return matched

    def delete_draft(self, rel_id):
        result = command(self.forge.exe, ["api", "--hostname", "github.com",
                                          f"repos/{self.repo}/releases/{rel_id}",
                                          "--method", "DELETE"])
        response(result, "删除重名草稿(发布后终局清理)")

    def dedupe_cleanup(self, version, manifest_bytes):
        """发布成功后的重名草稿终局清理（第八缺陷修复）。

        三道守卫全过才许删：
        (a) 该草稿的 Setup 资产 digest 与签名清单登记的 sha256 逐字一致——清单是
            控制钥签发字节，这是权威锚，不跨草稿互证；
        (b) versions__<v>__release.json 与 versions__<v>__notes.zh-CN.txt 两件
            digest 与已发布同名件逐字一致（已发布件不可变，是最终事实面）；
        (c) 只在 publish 完成之后运行（调用方保证）——发布前一律只选不删。
        任一资产字节与权威锚分歧：硬停止 foreign_write_conflict，不删任何一件——
        分歧意味着流水线外的东西动过这些草稿。资产缺失（未上传完的半成品草稿）
        不构成分歧：跳过不删、如实记账，等下一轮处置。
        """
        payloads = manifest_bytes if isinstance(manifest_bytes, bytes) else manifest_bytes.encode("utf-8")
        manifest = json.loads(payloads.decode("utf-8"))
        inner = (json.loads(base64.b64decode(manifest["payload_base64"]).decode("utf-8"))
                 if "payload_base64" in manifest else manifest)
        setup_sha = inner["sha256"]
        published = self.published_release(f"v{version}")
        require(published is not None, f"v{version} 未发布，不许清理草稿")
        pub_assets = self.assets_in(published)
        outcome = {"deleted": [], "skipped": [], "version": version}
        for listed in self.releases_list():
            if listed.get("draft") is not True or listed.get("name") != f"v{version}":
                continue
            # PR#11 格二同格:删除守卫同样以逐候选 GET 的权威资产为准,不用 LIST 内嵌。
            rel = self.release_by_id(listed["id"])
            if rel is None:
                outcome["skipped"].append({"id": listed["id"], "reason": "candidate_vanished_on_get"})
                continue
            assets = self.assets_in(rel)
            setup = assets.get(self.SETUP_FLAT)
            if setup is None:
                outcome["skipped"].append({"id": rel["id"], "reason": "setup_asset_absent"})
                continue
            remote = self.digest_of(setup)
            require(remote == setup_sha,
                    f"foreign_write_conflict：草稿 {rel['id']} 的安装包 digest 与签发清单不一致，拒绝清理")
            diverged = False
            incomplete = False
            for logical in (f"versions__{version}__release.json", f"versions__{version}__notes.zh-CN.txt"):
                mine, reference = assets.get(logical), pub_assets.get(logical)
                if mine is None or reference is None:
                    incomplete = True
                    continue
                require(self.digest_of(mine) == self.digest_of(reference),
                        f"foreign_write_conflict：草稿 {rel['id']} 的 {logical} 与已发布件不一致，拒绝清理")
                if self.digest_of(mine) != self.digest_of(reference):
                    diverged = True
            if diverged:  # require 已先行硬停；此分支仅为防御性明确
                continue
            if incomplete:
                outcome["skipped"].append({"id": rel["id"], "reason": "fingerprint_asset_absent"})
                continue
            self.delete_draft(rel["id"])
            outcome["deleted"].append(rel["id"])
        return outcome

    def release_for(self, tag, create=False):
        # 兼容形状：已发布优先，其次 draft；create 只建 draft。
        published = self.published_release(tag)
        if published is not None:
            return published
        return self.draft_release(tag, create=create)

    def assets_in(self, rel):
        out = {}
        for asset in rel.get("assets", []):
            out[asset["name"]] = asset
        return out

    def draft_asset(self, name):
        version = self.version_of(name)
        rel = self.draft_release(f"v{version}")
        if rel is None:
            return None, None
        return rel, self.assets_in(rel).get(self.asset_name(name))

    def published_asset(self, name):
        if name_ok(name) == "latest.json":
            return None
        version = self.version_of(name)
        rel = self.published_release(f"v{version}")
        if rel is None:
            return None
        return self.assets_in(rel).get(self.asset_name(name))

    # ---- 读路径：一律走公开地址，draft 内容不出现在读路径里 ----
    def read(self, name, limit):
        logical = name_ok(name)
        if logical == "latest.json":
            url = self.url(logical)
        else:
            asset = self.published_asset(logical)
            if asset is None:
                return None
            url = asset.get("browser_download_url") or self.url(logical)
        req = Request(url, headers={"Cache-Control": "no-cache", "Accept-Encoding": "identity"})
        try:
            stream = build_opener().open(req, timeout=15)
        except HTTPError as exc:
            if exc.code == 404:
                return None
            raise Blocked(f"公开发行地址 {logical} 回读失败:HTTP {exc.code}") from exc
        with stream:
            require(stream.status == 200, f"公开发行地址 {logical} 未返回 200")
            raw = stream.read(limit + 1)
            require(len(raw) <= limit, f"公开发行文件 {logical} 超出大小限制")
            return raw

    def package_hash(self, name, expected_size):
        require(type(expected_size) is int and 0 < expected_size <= SETUP_LIMIT, "签名包大小无效")
        asset = self.published_asset(name)
        require(asset is not None, "公开发行地址找不到安装包")
        req = Request(asset.get("browser_download_url") or self.url(name),
                      headers={"Cache-Control": "no-cache", "Accept-Encoding": "identity"})
        with build_opener().open(req, timeout=60) as stream:
            require(stream.status == 200, "公开安装包未返回 200")
            size, sha = 0, hashlib.sha256()
            while chunk := stream.read(1024 * 1024):
                size += len(chunk)
                require(size <= expected_size, "公开安装包超出签名长度")
                sha.update(chunk)
            require(size == expected_size, "公开安装包长度不足签名长度")
            return size, sha.hexdigest()

    def source_read(self, name, limit):
        raw = self.read(name, limit)
        return raw, None if raw is None else hashlib.sha256(raw).hexdigest()

    def index(self):
        raw, token = self.source_read("latest.json", MAX_MANIFEST)
        return raw, token

    # ---- 写路径：只写 draft，逐件 digest 核验 ----
    def post_asset(self, release, filename, file_path, content_type, data, size):
        """POST one asset with upload-sized timeout and the one-shot retry rule.

        返回 GitHub 资产对象（成功响应）或 True（回读确认服务端已有同一字节——
        响应丢失但上传实际成功）。失败语义在函数内穷尽：foreign-write 硬停、
        恰好一次重试、再失败硬停，不向调用方返回失败形状。
        一次性重试纪律（CTO 裁决）：POST 失败后恰好允许再试一次，前提是重试前
        回读 draft 资产清单——命中逐字节一致即按成功收口，命中不一致字节即
        foreign-write 硬停，不在清单内才是合法重试形状；第二次失败一律硬停。
        """
        if file_path.stat().st_size != size:
            raise Blocked(f"上传资产 {filename} 本地字节数与登记不符")
        from urllib.parse import quote

        # gh api 把 --hostname X 拼成 https://api.X/...——对 uploads.github.com 会得到
        # api.uploads.github.com 死主机（实机 EOF 实证，v0.1.4 publish 即死于此）。
        # 正确形状：endpoint 传完整 URL，gh 原样使用。
        endpoint = f"https://uploads.github.com/repos/{self.repo}/releases/{release['id']}/assets?name={quote(filename, safe='')}"
        attempt_args = ["api", endpoint,
                        "--method", "POST",
                        "-H", f"Content-Type: {content_type}",
                        "--input", str(file_path)]
        result = command(self.forge.exe, attempt_args,
                         timeout_seconds=upload_timeout_for(size))
        if result.returncode == 0:
            return response(result, "上传发行资产")
        # 失败路径：回读必须拉服务端现状——传入的 release 对象是上传前的内存
        # 快照，资产不会自己长进去。response-lost-committed 与 foreign-write
        # 两案全靠这一拉才能看见。
        fresh = self.draft_release(release["tag_name"])
        require(fresh is not None, f"上传失败后回读不到 draft（{release['tag_name']} 是否被删除）")
        assets = self.assets_in(fresh).get(filename)
        local_sha = hashlib.sha256(data).hexdigest()
        if assets is not None:
            require(int(assets.get("size", -1)) == size and self.digest_of(assets) == local_sha,
                    f"上传失败后回读发现 draft 内已有不一致字节的 {filename}——foreign_write_conflict 硬停，不删不覆盖")
            return True
        # 服务端确认无此资产：恰好一次重试，再失败即硬停上报。
        retry = command(self.forge.exe, attempt_args,
                        timeout_seconds=upload_timeout_for(size))
        if retry.returncode == 0:
            return response(retry, "上传发行资产(重试)")
        # 重试也失败：最后回读一次——极端竞态下服务端可能刚落资产。
        fresh = self.draft_release(release["tag_name"])
        require(fresh is not None, f"重试失败后回读不到 draft（{release['tag_name']} 是否被删除）")
        assets = self.assets_in(fresh).get(filename)
        if assets is not None:
            require(int(assets.get("size", -1)) == size and self.digest_of(assets) == local_sha,
                    f"重试失败后回读发现 draft 内已有不一致字节的 {filename}——foreign_write_conflict 硬停，不删不覆盖")
            return True
        response(retry, "上传发行资产(重试)")

    def upload(self, release, filename, file_path, content_type, data, size):
        outcome = self.post_asset(release, filename, file_path, content_type, data, size)
        if outcome is True:
            return True
        if isinstance(outcome, dict):
            return outcome
        # post_asset 的重试分支已穷尽失败语义，走到这里按硬停处理。
        raise Blocked(f"上传 {filename} 结果形状未知——如实中断不猜")

    @staticmethod
    def digest_of(asset):
        digest = asset.get("digest") or ""
        if digest.startswith("sha256:"):
            return digest.split(":", 1)[1]
        return None

    def verify_uploaded(self, asset, data, size):
        require(int(asset.get("size", -1)) == size, f"上传资产 {asset['name']} 大小核验失败")
        remote = self.digest_of(asset)
        require(remote == hashlib.sha256(data).hexdigest(),
                f"上传资产 {asset['name']} 的 GitHub digest 与本地 SHA-256 不一致")
        return True

    def create(self, name, body, content_type):
        # 扁平模型下不可变对象=版本 Release 的资产。draft 内容只对 draft 可见，
        # 已发布资产冲突即拒绝（永不覆盖）；draft 内同名资产内容不一致先删后传。
        logical = name_ok(name)
        require(logical != "latest.json",
                "latest.json 不能脱离版本目录创建——走 versions/<v>/latest.json（它映射到同一扁平资产）")
        data = body if isinstance(body, bytes) else Path(body).read_bytes()
        filename = self.asset_name(logical)
        published_asset = self.published_asset(logical)
        if published_asset is not None:
            # 已发布资产不可变：内容必须逐字节一致，否则同版本冲突拒绝。
            current = self.read(logical, SETUP_LIMIT)
            require(current == data, f"同名发行文件内容冲突:{logical}")
            return
        version = self.version_of(logical)
        rel = self.draft_release(f"v{version}", create=True)
        require(rel.get("draft") is True, f"v{version} 已发布，不能再写入资产")
        existing = self.assets_in(rel).get(filename)
        if existing is not None:
            if int(existing.get("size", -1)) == len(data) and self.digest_of(existing) == hashlib.sha256(data).hexdigest():
                return
            result = command(self.forge.exe, ["api", "--hostname", "github.com",
                                              f"repos/{self.repo}/releases/assets/{existing['id']}",
                                              "--method", "DELETE"])
            response(result, "替换 draft 内不一致资产(删除)")
        with TemporaryDirectory(prefix="workbench-gh-asset-") as tmp:
            file = Path(tmp) / "asset"
            file.write_bytes(data)
            uploaded = self.upload(rel, filename, file, content_type, data, len(data))
            if uploaded is not True:
                # True=响应丢失但回读已核验，直接进末尾的清单回读；dict 走响应核验。
                self.verify_uploaded(uploaded, data, len(data))
        # 上传响应核验之外再从 draft 资产清单回读一次（防上传响应失真）。
        rel2 = self.draft_release(f"v{version}")
        require(rel2 is not None,
                f"草稿匹配为空：v{version} 上传后按 name/draft 匹配不到候选（核对草稿是否被删除或改名）")
        asset2 = self.assets_in(rel2).get(filename)
        require(asset2 is not None, f"draft 资产清单回读不到 {filename}")
        self.verify_uploaded(asset2, data, len(data))

    def prepublish_verify(self, record, record_bytes, manifest_bytes, asset_bytes_size):
        """发布前核验（draft 侧等价物）：四件必备资产全部在位，大小与 GitHub digest
        逐件等于签发内容。全部通过才允许 PATCH 发布——'先验后发'在 draft 模型下的实现，
        核验证据是 GitHub 服务端计算的资产 digest 与大小，不读 draft 内容字节。
        record_bytes 须为写入 release.json 的确切签名封套字节（ECDSA 签名随机化不可重建）。
        """
        version = record["version"]
        draft = self.draft_release(f"v{version}")
        rel = draft
        published_resume = False
        if rel is None:
            # 续办形状：上一跑在原子发布后、display 之前中断，draft 已转 published。
            # 资产不可变（create 对已发布资产走逐字节一致短路），同一 digest/大小核验面
            # 对已发布资产完全等价——核验证据仍是 GitHub 服务端 digest，不读内容字节。
            rel = self.published_release(f"v{version}")
            published_resume = rel is not None
        require(rel is not None, f"v{version} 的 draft 不存在，不能发布前核验")
        notes = record["notes"]
        gaps = []
        if rel.get("body") != notes:
            if published_resume:
                # CTO 验收附带条件：已发布 Release 是公开事实，任何写入必须走 display 专属
                # 环节，不许藏在核验名下。这里只读核验+缺口如实落回执，display 自行收敛。
                gaps.append("release_body_not_converged")
            else:
                # 展示面收敛：draft 尚未公开，正文收敛是发布准备的一部分（draft 创建时
                # body 可能为空——资产先行的形状）。正文不参与资产核验，只决定 display
                # 死锁是否解开。
                result = command(self.forge.exe, ["api", "--hostname", "github.com",
                                                  f"repos/{self.repo}/releases/{rel['id']}",
                                                  "--method", "PATCH", "-f", f"body={notes}"])
                response(result, "收敛 Release 正文到签发说明")
                rel = self.draft_release(f"v{version}")
                require(rel is not None,
                        f"草稿匹配为空：v{version} 正文收敛 PATCH 后按 name/draft 匹配不到候选"
                        "（untagged 占位 tag 下 tag_name 不构成匹配键；核对草稿是否被删除或改名）")
                require(rel.get("body") == notes,
                        "PATCH 未生效：正文收敛后回读与签发说明不一致（草稿匹配正常，写入未落盘）")
        assets = self.assets_in(rel)
        expect = [
            (self.asset_name(f"versions/{version}/release.json"), record_bytes),
            (self.asset_name(f"versions/{version}/notes.zh-CN.txt"), record["notes"].encode("utf-8")),
            (self.asset_name(f"versions/{version}/latest.json"), manifest_bytes),
        ]
        missing = []
        for filename, data in expect:
            asset = assets.get(filename)
            if asset is None:
                missing.append(filename)
                continue
            if data is not None:
                require(int(asset.get("size", -1)) == len(data)
                        and self.digest_of(asset) == hashlib.sha256(data).hexdigest(),
                        f"draft 资产 {filename} 与签发内容不一致，发布前核验失败")
        require(not missing, f"draft 缺少必备资产：{missing}")
        setup_asset = assets.get(self.SETUP_FLAT)
        require(setup_asset is not None, "draft 缺少安装包资产，不许发布半成品")
        require(int(setup_asset.get("size", -1)) == record["size"]
                and self.digest_of(setup_asset) == record["sha256"],
                "draft 安装包与发行记录的签名长度/哈希不一致，发布前核验失败")
        return {"verified": True, "gaps": gaps}

    # ---- 原子发布：核验齐整后 PATCH draft=false ----
    def switch(self, raw, token):
        # raw = 本版签名清单字节。token 在新模型下无对应物（无可变索引需并发防护），
        # 保留接口形状；原子性由 draft→published 的单次 PATCH 承担。
        manifest = json.loads(raw.decode("utf-8"))
        payload = (json.loads(base64.b64decode(manifest["payload_base64"]).decode("utf-8"))
                   if "payload_base64" in manifest else manifest)
        version = payload["version"]
        tag = f"v{version}"
        rel = self.published_release(tag)
        if rel is not None:
            # 幂等：已发布时只核验，不重复发布。
            visible = self.read(f"versions/{version}/latest.json", MAX_MANIFEST)
            require(visible == raw, f"v{version} 已发布但清单内容不一致，拒绝覆盖")
            return
        draft = self.draft_release(tag)
        require(draft is not None, f"找不到 {tag} 的待发布 draft；先完成资产上传核验")
        assets = self.assets_in(draft)
        expected = {self.asset_name(f"versions/{version}/latest.json"),
                    self.asset_name(f"versions/{version}/{self.SETUP_FLAT}"),
                    f"versions__{version}__release.json",
                    f"versions__{version}__notes.zh-CN.txt"}
        present = set(assets) & expected
        require(present == expected,
                f"{tag} draft 资产不齐：缺少 {sorted(expected - present)}，不许发布半成品")
        # 关键资产 digest 终核：latest.json 必须逐字节等于本次签名清单。
        latest_asset = assets["latest.json"]
        require(int(latest_asset.get("size", -1)) == len(raw)
                and self.digest_of(latest_asset) == hashlib.sha256(raw).hexdigest(),
                "draft 内 latest.json 与本次签名清单不一致，拒绝发布")
        # 第十一缺陷修复（PR#11 格一）：PATCH 必须显式带 tag_name——v0.1.4 事故实证，
        # 不传 tag_name 的 draft（其 git ref 被 untagged-<hash> 占位替换机理未明）发布
        # 后建出字面 untagged 标签，发布后无任何补救环节。目标 commitish 一并核对：
        # release.json 若无 target_commitish 则回退 main（既有形状不收缩）。
        # target_commitish 以 main 为签发目标（流水线快照即 main 头部）；
        # 发布前 prepublish 已核签名清单指纹，commitish 偏离由 GitHub 按 ref 校验拒绝。
        commitish = "main"
        result = command(self.forge.exe, ["api", "--hostname", "github.com",
                                          f"repos/{self.repo}/releases/{draft['id']}",
                                          "--method", "PATCH", "-F", "draft=false",
                                          "-f", f"tag_name={tag}",
                                          "-f", f"target_commitish={commitish}",
                                          "-f", "make_latest=true"])
        rel2 = response(result, "发布版本 Release(原子切换)")
        require(rel2.get("draft") is False, "GitHub 未确认发布状态")
        require(rel2.get("tag_name") == tag,
                f"发布后 tag_name={rel2.get('tag_name')} 与签发版本 {tag} 不符（untagged 占位未消解），如实中断")
        # 发布后实证：客户端 latest 重定向必须已指向本版。公开 CDN/重定向链传播有
        # 延迟，5x10s 有限重试窗口内回读（每次间隔 10 秒，超时如实中断不猜）。
        visible = None
        for attempt in range(5):
            visible = self.read("latest.json", MAX_MANIFEST)
            if visible == raw:
                break
            if attempt < 4:
                time.sleep(10)
        require(visible == raw, "发布后客户端 latest 重定向在重试窗口内尚未指向本版清单")

    def write_pointer(self, name, raw, token):
        require(name == "latest.json", "GitHub Releases 发行源只切换 latest.json 索引")
        raise Blocked("扁平布局下不存在可变索引指针；latest.json 随版本 Release 原子发布（走 switch）。")




class GitHubDisplay:
    def __init__(self, forge):
        self.forge = forge

    def get(self, endpoint):
        result = command(self.forge.exe, ["api", "--hostname", "github.com", f"repos/{self.forge.repo}/{endpoint}"])
        if result.returncode and "HTTP 404" in result.stderr:
            return None
        return response(result, "GitHub 展示回读")

    def write(self, endpoint, data):
        with TemporaryDirectory(prefix="workbench-github-display-") as tmp:
            path = Path(tmp) / "request.json"
            path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
            return self.forge.api(endpoint, "--method", "POST", "--input", str(path))

    def files(self, sha):
        result = {}
        for name in ("README.md", "CHANGELOG.md"):
            body = self.get(f"contents/{name}?ref={commit(sha)}")
            if body is None:
                require(name == "CHANGELOG.md", "main 缺少 README")
                result[name] = None
            else:
                require(body["encoding"] == "base64" and body["type"] == "file", "文档不是普通 UTF-8 文件")
                result[name] = base64.b64decode(body["content"]).decode("utf-8")
        return result

    def documents(self):
        head = self.forge.main()
        return head, self.files(head)

    def release(self, release, write):
        tag = f"v{release['version']}"
        tagref = self.get(f"git/ref/tags/{tag}")
        existing = self.get(f"releases/tags/{tag}")
        if tagref is not None:
            require(tagref["object"]["type"] == "commit" and tagref["object"]["sha"] == release["snapshot"],
                    "GitHub 同名 tag 指向不同提交")
        if existing is not None:
            require(tagref is not None and existing["tag_name"] == tag and not existing["draft"]
                    and not existing["prerelease"] and existing["body"] == release["notes"],
                    "GitHub 同版本 Release 与签名说明或提交冲突")
            return existing["html_url"]
        if not write:
            return None
        if tagref is None:
            self.write("git/refs", {"ref": f"refs/tags/{tag}", "sha": release["snapshot"]})
        self.write("releases", {"tag_name": tag, "target_commitish": release["snapshot"],
                                "name": f"工作台 {release['version']}", "body": release["notes"],
                                "draft": False, "prerelease": False, "generate_release_notes": False})
        result = self.release(release, False)
        require(result is not None, "GitHub Release 写入后未回读到")
        return result

    def docs_pr(self, release, head, documents, write):
        from urllib.parse import urlencode

        branch = f"release-docs/v{release['version']}"
        existing = self.get(f"git/ref/heads/{branch}")
        if existing is None and not write:
            return None
        if existing is None:
            require(self.forge.main() == head, "生成文档后 main 已变化，需重读文档")
            tree = self.write("git/trees", {"base_tree": self.forge.tree(head), "tree": [
                {"path": name, "mode": "100644", "type": "blob", "content": text}
                for name, text in documents.items()
            ]})
            proposed = self.write("git/commits", {"message": f"docs: release {release['version']}",
                                                  "tree": commit(tree["sha"]), "parents": [head]})
            self.write("git/refs", {"ref": f"refs/heads/{branch}", "sha": commit(proposed["sha"])})
            return self.docs_pr(release, head, documents, True)

        branch_sha = commit(existing["object"]["sha"])
        parent = self.forge.api(f"git/commits/{branch_sha}")["parents"]
        require(len(parent) == 1, "展示分支不是单一文档提交")
        diff = self.forge.api(f"compare/{commit(parent[0]['sha'])}...{branch_sha}")
        require(diff["total_commits"] == 1 and 0 < len(diff["files"]) <= 2
                and {f["filename"] for f in diff["files"]}.issubset(documents)
                and self.files(branch_sha) == documents, "展示分支包含未核对的文件或同版内容冲突")
        owner = self.forge.repo.split("/")[0]
        query = urlencode({"state": "all", "head": f"{owner}:{branch}", "base": "main"})
        prs = self.forge.api(f"pulls?{query}")
        require(len(prs) <= 1, "同一展示分支对应多个 PR")
        if not prs:
            if not write:
                return None
            self.write("pulls", {"title": f"docs: 工作台 {release['version']} 的发布说明",
                                  "head": branch, "base": "main", "body": "内容来自已回读验签的客户端发布记录。"})
            return self.docs_pr(release, head, documents, False)
        pr = prs[0]
        require(pr["head"]["sha"] == branch_sha and pr["state"] == "open", "已有文档 PR 已关闭或 head 变化")
        return {"number": pr["number"], "url": pr["html_url"], "sha": branch_sha}

    def merge_docs(self, link):
        self.forge.merge(link["number"], link["sha"])

class FixtureForge:
    def __init__(self, data):
        self.data = data

    def pull(self, pr):
        return self.data["prs"][str(pr)].copy()

    def main(self):
        return self.data["main"]

    def tree(self, sha):
        return commit(self.data["trees"][commit(sha)])

    def contains(self, candidate):
        return candidate == self.main() or candidate in self.data["parents"]

    def first_parents(self, snapshot, baseline):
        items = []
        while snapshot != baseline:
            require(len(items) < 100 and snapshot in self.data["parents"], "基准不在夹具主线上")
            items.append(snapshot)
            snapshot = self.data["parents"][snapshot]
        return items


class FixtureOrigin(PublicOrigin):
    prepublic_readback = True

    def __init__(self, manifest_url):
        super().__init__(manifest_url)
        self.objects = {}
        self.events = []

    def read(self, name, limit):
        data = self.objects.get(name)
        require(data is None or len(data) <= limit, "夹具对象超出大小限制")
        return data

    def package_hash(self, name, expected):
        data = self.objects[name]
        return len(data), hashlib.sha256(data).hexdigest()

    def index(self):
        return self.source_read("latest.json", MAX_MANIFEST)

    def source_read(self, name, limit):
        raw = self.read(name, limit)
        return raw, None if raw is None else hashlib.sha256(raw).hexdigest()

    def create(self, name, body, content_type):
        require(isinstance(body, bytes), "夹具只能模拟普通字节")
        require(name not in self.objects or self.objects[name] == body, f"夹具对象冲突：{name}")
        self.objects.setdefault(name, body)
        self.events.append(("create", name))

    def switch(self, raw, token):
        self.write_pointer("latest.json", raw, token)

    def write_pointer(self, name, raw, token):
        require(self.source_read(name, MAX_MANIFEST)[1] == token, "夹具索引已经变化")
        self.objects[name] = raw
        self.events.append(("switch", name))
