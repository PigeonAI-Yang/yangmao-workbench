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

# any -f/-F field implies POST per gh semantics
if fields and method == "GET":
    method = "POST"

state = load()
parts = endpoint.split("?")[0].strip("/").split("/")
query = parse_qs(urlparse(endpoint).query)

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
    sys.stdout.write(json.dumps(list(state["releases"].values())))
    sys.exit(0)

# repos/x/y/releases  POST create
if len(parts) == 4 and parts[0] == "repos" and parts[3] == "releases" and method == "POST":
    tag = fields.get("tag_name")
    if not tag:
        fail("tag_name required")
    if tag in state["releases"]:
        fail("release exists")
    rel = {"id": state["next_release_id"], "tag_name": tag, "name": fields.get("name", tag),
           "assets": [], "upload_url": f"https://upload.github.com/repos/x/y/releases/{state['next_release_id']}/assets{{?name}}",
           "draft": fields.get("draft") == "true", "prerelease": False, "publish_seq": None}
    state["next_release_id"] += 1
    state["releases"][tag] = rel
    save(state)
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
