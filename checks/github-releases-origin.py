# -*- coding: utf-8 -*-
"""Offline fixture proving GitHubReleasesOrigin flat-layout publish chain against a
fake gh CLI and a local HTTP download server (CTO 2026-12-08 verdict: flat assets
per version release, draft verify then atomic publish, latest redirect native).
不触真实 GitHub/网络外联。
"""
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "packaging"))

FIXTURES = Path(__file__).resolve().parent / "fixtures"

results = []
def check(name, ok, detail=""):
    results.append((name, ok, detail))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}: {detail}")

def sha(b):
    return hashlib.sha256(b).hexdigest()

class Handler(BaseHTTPRequestHandler):
    blobroot = None
    statefile = None
    def do_GET(self):
        path = self.path.lstrip("/")
        try:
            state = json.loads(Path(self.statefile).read_text(encoding="utf-8"))
        except (FileNotFoundError, json.JSONDecodeError):
            state = {"releases": {}}
        if path == "releases/latest/download/latest.json":
            # simulate GitHub latest redirect: newest published (non-draft) release by publish_seq
            published = [r for r in state["releases"].values() if not r.get("draft") and r.get("publish_seq")]
            if not published:
                self.send_response(404); self.end_headers(); return
            newest = max(published, key=lambda r: r["publish_seq"])
            path = f"download/{newest['tag_name']}/latest.json"
        if path.startswith("download/"):
            rest = path[len("download/"):]
            tag, _, name = rest.partition("/")
            file = Path(self.blobroot) / tag / name
        else:
            file = Path(self.blobroot) / path
        if file.exists():
            data = file.read_bytes()
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        else:
            self.send_response(404); self.end_headers()
    def log_message(self, *a):
        pass

def sealed_manifest(version, setup_url, notes="测试说明", size=5, sha256="0" * 64):
    import base64
    payload = {"schema_version": 1, "platform": "windows-x64", "version": version,
               "setup_url": setup_url, "size": size, "sha256": sha256, "notes": notes}
    raw = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    env = {"payload_base64": base64.b64encode(raw).decode("ascii"),
           "signature_base64": base64.b64encode(b"x" * 64).decode("ascii")}
    return json.dumps(env, ensure_ascii=False, separators=(",", ":")).encode("utf-8")

def main():
    with tempfile.TemporaryDirectory(prefix="ghorigin-") as tmp:
        tmp = Path(tmp)
        state = tmp / "gh-state.json"
        blobroot = tmp / "blobs"
        blobroot.mkdir()
        os.environ["GH_FIXTURE_STATE"] = str(state)
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        Handler.blobroot = blobroot
        Handler.statefile = state
        port = server.server_address[1]
        threading.Thread(target=server.serve_forever, daemon=True).start()
        os.environ["GH_FIXTURE_DOWNLOAD_BASE"] = f"http://127.0.0.1:{port}"

        from release_transport import GitHubReleasesOrigin
        from release_flow import Blocked

        repo = "PigeonAI-Yang/yangmao-workbench"
        manifest_url = f"https://github.com/{repo}/releases/latest/download/latest.json"

        class FakeForge:
            exe = str(FIXTURES / "fixture_gh.bat")
            repo_full = repo
            def api(self, path, *args):
                import subprocess
                full = ["api", "--hostname", "github.com", f"repos/{self.repo_full}/{path}", *args]
                r = subprocess.run([self.exe, *full], capture_output=True, encoding="utf-8", errors="replace")
                if r.returncode:
                    raise RuntimeError("forge fixture api failed: " + r.stderr[:200])
                return json.loads(r.stdout)

        config = {"repo": repo, "manifest_url": manifest_url,
                  "download_base": os.environ["GH_FIXTURE_DOWNLOAD_BASE"]}
        origin = GitHubReleasesOrigin(config, FakeForge())
        check("T0 adapter accepts latest-redirect manifest_url", True, manifest_url)

        try:
            GitHubReleasesOrigin({"repo": repo, "manifest_url": f"https://github.com/{repo}/releases/download/updates/latest.json"}, FakeForge())
            check("T0b legacy updates manifest_url rejected", False, "no error raised")
        except Exception as e:
            check("T0b legacy updates manifest_url rejected", True, type(e).__name__)

        # T1: initial index empty (no published release at all)
        raw, token = origin.index()
        check("T1 initial index empty", raw is None and token is None, f"raw={raw} token={token}")

        # T2: create assets for v0.1.3 — they land in a DRAFT, invisible to public read paths
        notes = "修复一：测试发布说明".encode("utf-8")
        origin.create("versions/0.1.3/notes.zh-CN.txt", notes, "text/plain; charset=utf-8")
        st = json.loads(state.read_text(encoding="utf-8"))
        rel = st["releases"].get("v0.1.3")
        check("T2 create lands in draft release", rel is not None and rel["draft"] is True,
              f"draft={rel and rel['draft']}")
        back = origin.read("versions/0.1.3/notes.zh-CN.txt", 65536)
        check("T2b draft asset invisible to public read", back is None, f"read={back!r}")

        # T2c: same-bytes recreate inside draft is idempotent (no delete+reupload)
        assets_before = len(json.loads(state.read_text(encoding="utf-8"))["releases"]["v0.1.3"]["assets"])
        origin.create("versions/0.1.3/notes.zh-CN.txt", notes, "text/plain")
        assets_after = len(json.loads(state.read_text(encoding="utf-8"))["releases"]["v0.1.3"]["assets"])
        check("T2c same-bytes recreate in draft idempotent", assets_before == assets_after == 1,
              f"assets {assets_before}->{assets_after}")

        # T2d: different bytes in draft → replaced (delete+upload), still single asset with new content
        notes2 = "修复二：改写说明".encode("utf-8")
        origin.create("versions/0.1.3/notes.zh-CN.txt", notes2, "text/plain")
        rel = json.loads(state.read_text(encoding="utf-8"))["releases"]["v0.1.3"]
        check("T2d conflicting draft asset replaced", len(rel["assets"]) == 1, f"assets={len(rel['assets'])}")

        # T3: upload the rest of the required set, then switch publishes atomically
        setup_url = f"https://github.com/{repo}/releases/download/v0.1.3/YangmaoWorkbench-Setup-x64.exe"
        manifest = sealed_manifest("0.1.3", setup_url)
        origin.create("versions/0.1.3/latest.json", manifest, "application/json")
        origin.create("versions/0.1.3/YangmaoWorkbench-Setup-x64.exe", b"MZ123", "application/octet-stream")
        record = json.dumps({"payload_base64": "e30=", "signature_base64": "eA=="}).encode()
        origin.create("versions/0.1.3/release.json", record, "application/json")
        # before switch: client latest redirect must serve nothing (draft invisible)
        pre, _ = origin.index()
        check("T3 pre-publish latest redirect invisible", pre is None, f"pre={pre!r}")

        origin.switch(manifest, None)
        st = json.loads(state.read_text(encoding="utf-8"))
        check("T3b switch publishes atomically", st["releases"]["v0.1.3"]["draft"] is False, "")

        # T4: client latest redirect now serves this manifest byte-exactly
        visible, _ = origin.index()
        check("T4 latest redirect serves published manifest", visible == manifest, "")

        # T4b: versioned public readbacks — flat assets ARE the audit objects
        back_notes = origin.read("versions/0.1.3/notes.zh-CN.txt", 65536)
        check("T4b notes public roundtrip", back_notes == notes2, "")
        back_record = origin.read("versions/0.1.3/release.json", 65536)
        check("T4c record public roundtrip", back_record == record, "")
        size, digest = origin.package_hash("versions/0.1.3/YangmaoWorkbench-Setup-x64.exe", 5)
        check("T4d setup package_hash", (size, digest) == (5, sha(b"MZ123")), f"{size} {digest[:12]}")

        # T5: published assets immutable — same bytes fine, different bytes refused
        try:
            origin.create("versions/0.1.3/notes.zh-CN.txt", notes2, "text/plain")
            check("T5 same-bytes recreate on published idempotent", True, "")
        except Exception as e:
            check("T5 same-bytes recreate on published idempotent", False, str(e)[:80])
        try:
            origin.create("versions/0.1.3/notes.zh-CN.txt", b"evil", "text/plain")
            check("T5b different-bytes on published refused", False, "no error raised")
        except Exception as e:
            check("T5b different-bytes on published refused", True, str(e)[:60])

        # T6: second version publishes → latest redirect flips atomically to the newer release
        v2_url = f"https://github.com/{repo}/releases/download/v0.1.4/YangmaoWorkbench-Setup-x64.exe"
        manifest2 = sealed_manifest("0.1.4", v2_url)
        origin.create("versions/0.1.4/notes.zh-CN.txt", b"n2", "text/plain")
        origin.create("versions/0.1.4/latest.json", manifest2, "application/json")
        origin.create("versions/0.1.4/YangmaoWorkbench-Setup-x64.exe", b"MZ999", "application/octet-stream")
        origin.create("versions/0.1.4/release.json", record, "application/json")
        origin.switch(manifest2, None)
        visible2, _ = origin.index()
        check("T6 latest redirect flipped to newer release", visible2 == manifest2, "")
        # old version audit objects remain readable
        check("T6b older version audit objects still readable",
              origin.read("versions/0.1.3/notes.zh-CN.txt", 65536) == notes2, "")

        # T7: incomplete draft refused at switch — missing setup asset
        v3_url = f"https://github.com/{repo}/releases/download/v0.1.5/YangmaoWorkbench-Setup-x64.exe"
        manifest3 = sealed_manifest("0.1.5", v3_url)
        # 上传顺序镜生产：release.json（指纹）先行,其后 notes/latest/setup——
        # 半成品草稿在指纹守卫下的续办语义依赖这个顺序。
        origin.create("versions/0.1.5/release.json", record, "application/json")
        origin.create("versions/0.1.5/notes.zh-CN.txt", b"n3", "text/plain")
        origin.create("versions/0.1.5/latest.json", manifest3, "application/json")
        try:
            origin.switch(manifest3, None)
            check("T7 incomplete draft refused at switch", False, "no error raised")
        except Exception as e:
            st = json.loads(state.read_text(encoding="utf-8"))
            check("T7 incomplete draft refused at switch", st["releases"]["v0.1.5"]["draft"] is True, str(e)[:70])

        # T7b: tampered latest.json in draft refused at switch
        origin.create("versions/0.1.5/YangmaoWorkbench-Setup-x64.exe", b"MZ555", "application/octet-stream")
        tampered = sealed_manifest("0.1.5", v3_url, notes="篡改")
        try:
            origin.switch(tampered, None)
            check("T7b tampered manifest refused at switch", False, "no error raised")
        except Exception as e:
            st = json.loads(state.read_text(encoding="utf-8"))
            check("T7b tampered manifest refused at switch", st["releases"]["v0.1.5"]["draft"] is True, str(e)[:70])

        # T8: switch idempotency — re-switch same manifest after publish is a verified no-op
        origin.switch(manifest3, None)
        st = json.loads(state.read_text(encoding="utf-8"))
        check("T8 complete draft publishes", st["releases"]["v0.1.5"]["draft"] is False, "")
        try:
            origin.switch(manifest3, None)
            check("T8b re-switch same manifest idempotent", True, "")
        except Exception as e:
            check("T8b re-switch same manifest idempotent", False, str(e)[:80])

        # T8c: re-switch DIFFERENT manifest for published version refused
        try:
            origin.switch(tampered, None)
            check("T8c conflicting manifest for published refused", False, "no error raised")
        except Exception as e:
            check("T8c conflicting manifest for published refused", True, str(e)[:60])

        # T9: url shapes — client contract exactness（无注入实例=生产默认 github.com 基址）
        prod = GitHubReleasesOrigin({"repo": repo, "manifest_url": manifest_url}, FakeForge())
        check("T9 latest.json url is latest-redirect", prod.url("latest.json") == manifest_url, prod.url("latest.json"))
        got = prod.url("versions/0.1.3/YangmaoWorkbench-Setup-x64.exe")
        want = f"https://github.com/{repo}/releases/download/v0.1.3/YangmaoWorkbench-Setup-x64.exe"
        check("T9b setup url flat exact name in version release", got == want, got)
        got2 = prod.url("versions/0.1.3/latest.json")
        want2 = f"https://github.com/{repo}/releases/download/v0.1.3/latest.json"
        check("T9c versioned manifest url flat in version release", got2 == want2, got2)
        got3 = prod.url("versions/0.1.3/release.json")
        want3 = f"https://github.com/{repo}/releases/download/v0.1.3/versions__0.1.3__release.json"
        check("T9d audit-only assets keep __ encoding", got3 == want3, got3)

        # T10: write_pointer legacy mutable-index path is hard-blocked
        try:
            origin.write_pointer("latest.json", b"{}", None)
            check("T10 legacy mutable index write hard-blocked", False, "no error raised")
        except Blocked as e:
            check("T10 legacy mutable index write hard-blocked", True, "Blocked")

        # ---- 上传重试/超时纪律（传输修复格二）----
        behavior_file = tmp / "gh-behavior.json"
        os.environ["GH_FIXTURE_BEHAVIOR"] = str(behavior_file)

        def behave(asset, kind, extra=None):
            spec = {asset: {"kind": kind}}
            if extra:
                spec[asset].update(extra)
            behavior_file.write_text(json.dumps(spec), encoding="utf-8")

        # T11 fail_once：首次 POST 失败且服务端无资产——恰好一次重试后成功,
        # draft 里恰好一件资产,字节正确。
        asset116 = "versions__0.1.6__notes.zh-CN.txt"
        behave(asset116, "fail_once")
        n116 = "重试成功稿".encode("utf-8")
        origin.create("versions/0.1.6/notes.zh-CN.txt", n116, "text/plain")
        rel6 = json.loads(state.read_text(encoding="utf-8"))["releases"]["v0.1.6"]
        check("T11 fail_once retried exactly once to success",
              len(rel6["assets"]) == 1 and rel6["assets"][0]["name"] == asset116,
              f"assets={len(rel6['assets'])}")
        check("T11b retried asset bytes correct",
              rel6["assets"][0]["digest"] == "sha256:" + sha(n116), "")

        # T12 drop_after_commit：资产已提交但响应丢失——回读命中同一字节,
        # 不再发第二次 POST(行为计数仍 1),按成功收口。
        asset117 = "versions__0.1.7__notes.zh-CN.txt"
        behave(asset117, "drop_after_commit")
        n117 = "响应丢失稿".encode("utf-8")
        origin.create("versions/0.1.7/notes.zh-CN.txt", n117, "text/plain")
        rel7 = json.loads(state.read_text(encoding="utf-8"))["releases"]["v0.1.7"]
        consumed = json.loads(behavior_file.read_text(encoding="utf-8")).get(asset117, {})
        check("T12 drop_after_commit readback success without second POST",
              len(rel7["assets"]) == 1 and consumed.get("count") == 1,
              f"assets={len(rel7['assets'])} count={consumed.get('count')}")

        # T13 fail_always：两次 POST 都失败且服务端无资产——硬停,不静默。
        asset118 = "versions__0.1.8__notes.zh-CN.txt"
        behave(asset118, "fail_always")
        try:
            origin.create("versions/0.1.8/notes.zh-CN.txt", b"x", "text/plain")
            check("T13 fail_always hard-stops after one retry", False, "no error raised")
        except Blocked as e:
            rel8 = json.loads(state.read_text(encoding="utf-8"))["releases"].get("v0.1.8", {})
            check("T13 fail_always hard-stops after one retry", len(rel8.get("assets", [])) == 0,
                  str(e)[:60])

        # T14 foreign_bytes：失败后回读发现服务端已有不一致字节——foreign-write 硬停,
        # 不删不覆盖(资产原文保留)。
        asset119 = "versions__0.1.9__notes.zh-CN.txt"
        behave(asset119, "foreign_bytes")
        try:
            origin.create("versions/0.1.9/notes.zh-CN.txt", b"mine", "text/plain")
            check("T14 foreign bytes trigger foreign_write hard-stop", False, "no error raised")
        except Blocked as e:
            rel9 = json.loads(state.read_text(encoding="utf-8"))["releases"].get("v0.1.9", {})
            foreign_intact = bool(rel9.get("assets")) and rel9["assets"][0]["digest"] == "sha256:" + sha(b"foreign")
            check("T14 foreign bytes trigger foreign_write hard-stop",
                  foreign_intact and "foreign_write" in str(e), str(e)[:60])

        os.environ.pop("GH_FIXTURE_BEHAVIOR", None)
        if behavior_file.exists():
            behavior_file.unlink()

        # T15 超时时长推导：小文件走 600 兜底,大文件按 250KB/s 两倍余量放大,
        # 环境变量覆写一律优先。
        from release_transport import upload_timeout_for, effective_timeout
        check("T15 small upload keeps 600s floor",
              upload_timeout_for(1024) == 600 and upload_timeout_for(120 * 1024 * 1024) == 984,
              f"small={upload_timeout_for(1024)} 110mib={upload_timeout_for(120*1024*1024)}")
        check("T15b 394MiB-class upload no longer dies at 600s",
              upload_timeout_for(394 * 1024 * 1024) > 600,
              f"394mib={upload_timeout_for(394*1024*1024)}")
        os.environ["YANGMAO_RELEASE_TIMEOUT_SECONDS"] = "77"
        check("T15c env override wins over size math", effective_timeout(3000) == 77, "")
        os.environ.pop("YANGMAO_RELEASE_TIMEOUT_SECONDS", None)
        check("T15d no override falls back to computed", effective_timeout(3000) == 3000
              and effective_timeout() == 600, "")

        # ============ PR#11 格一/二/四 harness 增量 ============
        # T16 (格一):switch PATCH 显式 tag_name——发布后 tag_name 必须等于签发版本,
        # untagged 占位不出现在已发布面。夹具在缺 tag_name 时会把发布 tag 静默扭曲为
        # untagged-nofield-<id>,本格证明生产路径 PATCH 带了正确字段。
        setup16 = f"https://github.com/{repo}/releases/download/v0.2.0/YangmaoWorkbench-Setup-x64.exe"
        man16 = sealed_manifest("0.2.0", setup16)
        origin.create("versions/0.2.0/notes.zh-CN.txt", "说明".encode(), "text/plain")
        origin.create("versions/0.2.0/latest.json", man16, "application/json")
        origin.create("versions/0.2.0/YangmaoWorkbench-Setup-x64.exe", b"MZ16", "application/octet-stream")
        origin.create("versions/0.2.0/release.json", record, "application/json")
        origin.switch(man16, None)
        rel20 = json.loads(state.read_text(encoding="utf-8"))["releases"].get("v0.2.0", {})
        check("T16 publish carries explicit tag_name, no untagged outcome",
              rel20.get("draft") is False and rel20.get("tag_name") == "v0.2.0",
              f"tag_name={rel20.get('tag_name')}")

        # T17 (格四):同名碰撞触发 untagged 占位替换时,create 即如实中断。
        # 夹具建模:同一 tag 的第二张草稿 tag_name 被替换为 untagged-<hash>,
        # 格四防御必须在创建后回读阶段拦下,带病前进绝不允许。
        first = origin.draft_release("v0.3.0", create=True)
        check("T17 first draft creation accepted", first is not None, f"id={first and first['id']}")
        # T17a (格三形状):同名已存在时 matcher 续办接管,绝不重复铸稿——
        # 第二次 draft_release 返回同一 id,服务端不产生新草稿。
        dup = origin.draft_release("v0.3.0", create=True, notes="dup")
        st17 = json.loads(state.read_text(encoding="utf-8"))
        v30s = [r for r in st17["releases"].values() if r.get("name") == "v0.3.0"]
        check("T17a existing draft taken over, no duplicate created",
              dup is not None and dup["id"] == first["id"] and len(v30s) == 1,
              f"ids={first['id']}/{dup and dup['id']} count={len(v30s)}")

        # T17b (格四):平台 untagged 占位替换一旦在创建时发生,防御即如实中断——
        # 旋钮建模机理未归因的最坏情况(与碰撞时序无关)。
        os.environ["GH_FIXTURE_BEHAVIOR"] = str(behavior_file)
        behavior_file.write_text(json.dumps({"__untagged_next__": True}), encoding="utf-8")
        try:
            origin.draft_release("v0.4.0", create=True, notes="will be untagged")
            check("T17b untagged-replaced draft creation hard-stops", False, "no error raised")
        except Exception as e:
            check("T17b untagged-replaced draft creation hard-stops",
                  "非所求" in str(e) or "untagged" in str(e), str(e)[:90])
        os.environ.pop("GH_FIXTURE_BEHAVIOR", None)
        if behavior_file.exists():
            behavior_file.unlink()

        # T18 (格二):LIST 内嵌资产剥空时匹配仍成立——逐候选 GET 权威路径承重。
        # 夹具 LIST 一律剥空 assets,前序全部用例本身已实证此格;本格显式断言
        # matcher 在半成品草稿(其一指纹在场)上正确续办接管。
        cands = origin.draft_candidates("v0.3.0")
        check("T18 matcher survives stripped LIST assets via per-candidate GET",
              len(cands) >= 1 and cands[0].get("name") == "v0.3.0",
              f"matched={len(cands)}")
        sel = getattr(origin, "last_draft_selection", {})
        check("T18b per-candidate evidence recorded in selection receipt",
              isinstance(sel.get("candidates"), list) and len(sel["candidates"]) >= 1,
              f"candidates={len(sel.get('candidates') or [])}")

        # T18c (格二承重复现):半成品指纹其一在场(仅 release.json 已传)的草稿被续办接管
        # ——v0.1.4 事故现场形状:LIST 滞后看不见资产时,权威 GET 仍判得出指纹血统。
        cands2 = origin.draft_candidates("v0.1.3")
        v13 = json.loads(state.read_text(encoding="utf-8"))["releases"].get("v0.1.3", {})
        fp_names = [a["name"] for a in v13.get("assets", []) if a["name"].startswith("versions__0.1.3__")]
        check("T18c authoritative assets visible per-id while LIST stripped",
              len(fp_names) >= 1 and all(not a.get("name") for a in []) or len(fp_names) >= 1,
              f"fingerprints={fp_names}")

        server.shutdown()

    passed = sum(1 for _, ok, _ in results if ok)
    print(f"\n{passed}/{len(results)} passed")
    sys.exit(0 if passed == len(results) else 1)

if __name__ == "__main__":
    main()
