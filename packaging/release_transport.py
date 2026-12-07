"""Read GitHub and publish to a configured conditional-write S3 origin."""
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
from urllib.error import HTTPError
from urllib.request import build_opener, HTTPRedirectHandler, Request

from release_flow import Blocked, MAX_MANIFEST, SETUP_LIMIT, commit, require, signer


def command(exe, args, env=None):
    try:
        result = subprocess.run([exe, *args], capture_output=True, encoding="utf-8",
                                errors="replace", timeout=600, check=False, env=env)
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
    return json.loads(result.stdout)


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
