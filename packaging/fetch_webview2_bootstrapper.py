"""Build-chain step: download the WebView2 evergreen bootstrapper, verify its
Authenticode signature (signer must be Microsoft Corporation), pin its sha256
into a chain witness file, and keep the redist directory authoritative.

Per the install-package slimming ruling: the 281MB offline runtime installer is
replaced by the ~2MB evergreen bootstrapper (MicrosoftEdgeWebview2Setup.exe).
The build chain downloads it before makensis — no network fetch happens inside
NSIS at install time beyond the bootstrapper's own documented behaviour.
The witness JSON is consumed by release_build.py and embedded into the build
receipt (byte identity + signer + size), so every release records exactly which
bootstrapper bytes went into the package.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from urllib.request import ProxyHandler, Request, build_opener

sys.path.insert(0, str(Path(__file__).resolve().parent))
from release_flow import require  # noqa: E402

# 微软官方 evergreen bootstrapper fwlink（定版文档登记的唯一合法来源）；
# 同一地址也是安装失败报错文案里给最终用户的手动下载指路。
BOOTSTRAPPER_URL = "https://go.microsoft.com/fwlink/p/?LinkId=2124703"
BOOTSTRAPPER_NAME = "MicrosoftEdgeWebview2Setup.exe"
LEGACY_NAME = "MicrosoftEdgeWebView2RuntimeInstallerX64.exe"
WITNESS_SCHEMA = "workbench.webview2-bootstrapper.v1"
SIZE_LIMIT = 32 * 1024 * 1024


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def fetch(opener, url, limit):
    req = Request(url, headers={"Accept-Encoding": "identity", "Cache-Control": "no-cache",
                                "User-Agent": "workbench-bootstrapper-fetch"})
    with opener.open(req, timeout=180) as response:
        require(response.status == 200, f"bootstrapper download failed (status not 200): {url}")
        data = response.read(limit + 1)
        require(0 < len(data) <= limit, f"bootstrapper download size out of bounds: {len(data)}")
        return data


def authenticode_verified(target):
    """The signer must be Microsoft Corporation and the signature valid."""
    # -File 调助手脚本：powershell -Command 传参时外层 shell 会先展开 $ 变量
    # 把脚本体撕碎（实机实证），脚本文件形状是干净通道。
    helper = Path(__file__).resolve().with_name("verify-authenticode.ps1")
    require(helper.is_file(), f"缺少签名核验助手脚本:{helper}")
    # 构建 runner 的 PSModulePath 混有 PowerShell 7 模块路径——PS 5.1 加载
    # Microsoft.PowerShell.Security 的类型数据时被 pwsh7 的重复定义撞死
    # （member already present，实机实证）。签名核验在干净 v1.0 模块面下跑。
    env = dict(os.environ)
    env["PSModulePath"] = (r"C:\Program Files\WindowsPowerShell\Modules;"
                           r"C:\WINDOWS\system32\WindowsPowerShell\v1.0\Modules")
    result = subprocess.run(
        ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(helper),
         "-Path", str(target)],
        env=env,
        capture_output=True, timeout=120)
    require(result.returncode == 0, "Authenticode 核验调用失败")
    report = result.stdout.decode("utf-8", "replace")
    signer_line = next((line.split("signer:", 1)[1].strip() for line in report.splitlines()
                        if line.startswith("signer:")), "")
    status_line = next((line.split("status:", 1)[1].strip() for line in report.splitlines()
                        if line.startswith("status:")), "")
    require("Microsoft Corporation" in signer_line,
            f"bootstrapper 签名者不是 Microsoft Corporation:{signer_line or '无签名'}")
    require(status_line == "Valid", f"bootstrapper Authenticode 状态无效:{status_line}")
    return signer_line


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--redist", type=Path, required=True,
                        help="redist directory inside the stage (authoritative output location)")
    parser.add_argument("--witness", type=Path, required=True,
                        help="witness JSON consumed by release_build.py for the build receipt")
    args = parser.parse_args()

    args.redist.mkdir(parents=True, exist_ok=True)
    target = args.redist / BOOTSTRAPPER_NAME
    legacy = args.redist / LEGACY_NAME

    proxy = {}
    for scheme in ("https", "http"):
        value = os.environ.get(f"{scheme.upper()}_PROXY") or os.environ.get(f"{scheme}_proxy")
        if value:
            proxy[scheme] = value
    opener = build_opener(ProxyHandler(proxy))

    data = fetch(opener, BOOTSTRAPPER_URL, SIZE_LIMIT)
    tmp = target.with_suffix(".tmp")
    tmp.write_bytes(data)
    signer = authenticode_verified(tmp)
    sha = sha256_file(tmp)
    os.replace(tmp, target)
    # redist 目录权威化：旧离线安装器体积约 281MB，混放会重新被 NSIS 打入包内。
    if legacy.is_file():
        legacy.unlink()
    witness = {
        "schema": WITNESS_SCHEMA,
        "name": BOOTSTRAPPER_NAME,
        "source_url": BOOTSTRAPPER_URL,
        "sha256": sha,
        "size": target.stat().st_size,
        "authenticode_signer": signer,
        "authenticode_status": "Valid",
        "manual_download_hint": BOOTSTRAPPER_URL,
    }
    args.witness.parent.mkdir(parents=True, exist_ok=True)
    tmpw = args.witness.with_suffix(".tmp")
    tmpw.write_text(json.dumps(witness, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    os.replace(tmpw, args.witness)
    print(json.dumps({"status": "bootstrapper-ready", "sha256": sha,
                      "size": witness["size"], "signer": signer}, ensure_ascii=False))


if __name__ == "__main__":
    try:
        main()
    except SystemExit:
        raise
    except Exception as exc:  # noqa: BLE001 - build-chain step hard-fails with a readable cause
        print(json.dumps({"status": "blocked", "error": str(exc)}, ensure_ascii=False))
        sys.exit(2)
