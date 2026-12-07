"""Verify the HTTPS release as a Windows client before making any installation claim."""
import argparse
from contextlib import closing
from hashlib import sha256
import json
from pathlib import Path
from urllib.request import Request, build_opener, HTTPRedirectHandler, ProxyHandler
from urllib.parse import urlsplit
from release_flow import MAX_MANIFEST, opened, public, require

REPO = "PigeonAI-Yang/yangmao-workbench"
BASE = f"https://github.com/{REPO}/releases/"
INDEX = BASE + "latest/download/latest.json"
SETUP = "YangmaoWorkbench-Setup-x64.exe"


class ReleaseRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, url):
        previous, target = urlsplit(req.full_url), urlsplit(url)
        safe_cdn = (previous.netloc == "github.com" and req.full_url.startswith(BASE)
                    and target.scheme == "https" and target.netloc == "release-assets.githubusercontent.com"
                    and target.path.startswith("/github-production-release-asset/")
                    and target.query and not target.fragment)
        tagged = (req.full_url == INDEX and url.startswith(BASE + "download/v")
                  and url.endswith("/latest.json") and not target.query and not target.fragment)
        if not (safe_cdn or tagged):
            raise ValueError("Unexpected GitHub Release redirect")
        return super().redirect_request(req, fp, code, msg, headers, url)


def read_back(verify_key, tag, expected=None):
    opener = build_opener(ProxyHandler({}), ReleaseRedirect())
    def pull(url):
        return opener.open(Request(url, headers={"Accept-Encoding":"identity", "Cache-Control":"no-cache"}), timeout=60)
    with closing(pull(INDEX)) as response:
        require(response.status == 200, "Latest release index was not available")
        raw = response.read(MAX_MANIFEST + 1)
    if expected is not None:
        require(raw == expected, "Public index did not read back byte-for-byte.")
    doc = opened(verify_key, raw, MAX_MANIFEST)
    package_url = BASE + f"download/{tag}/{SETUP}"
    require(doc["version"] == tag[1:] and doc["platform"] == "windows-x64" and doc["schema_version"] == 1
            and doc["setup_url"] == package_url, "The public index does not identify this release")
    with closing(pull(BASE + f"download/{tag}/latest.json")) as response:
        require(response.status == 200 and response.read(MAX_MANIFEST + 1) == raw,
                "The version's index differs from the latest index.")
    digest = sha256()
    count = 0
    with closing(pull(package_url)) as response:
        require(response.status == 200, "Setup download did not return 200")
        for block in iter(lambda: response.read(1024 * 1024), b""):
            count += len(block)
            require(count <= doc["size"], "Setup exceeded its signed size")
            digest.update(block)
    require((count, digest.hexdigest()) == (doc["size"], doc["sha256"]), "Setup bytes failed the signed length/hash check")
    return {"url":BASE + f"tag/{tag}", "index":INDEX, "setup":package_url,
            "package_sha256":doc["sha256"], "bytes":count, "signed_manifest_sha256":sha256(raw).hexdigest(),
            "anonymous_https_readback":True, "machine_verified":False}


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--public-key", type=Path, required=True)
    p.add_argument("--tag", required=True)
    p.add_argument("--expected", type=Path)
    p.add_argument("--receipt", type=Path, required=True)
    args = p.parse_args()
    output = read_back(public(args.public_key.read_text().strip()), args.tag,
                       args.expected.read_bytes() if args.expected else None)
    raw = json.dumps(output, indent=2, ensure_ascii=False) + "\n"
    args.receipt.write_text(raw, encoding="utf-8")
    print(raw)
