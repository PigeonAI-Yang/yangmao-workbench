"""Verify the actual Vite entry point and, for release, the Windows input tree."""
import argparse
from html.parser import HTMLParser
import json
from pathlib import Path, PurePosixPath
import re
import sqlite3
import stat

LEGACY = (
    "销账（核实未发出）", "已在平台核实未发出", "核对原帖", "全部展开",
    "pagefit-item", "授权只读续核", "核对正文差异",
)
NEXT = ("插件中心", "安装向导", "/api/plugins/health")
FILE_PICKER = ("/api/install/local-plugin", "capability_href")


class Entry(HTMLParser):
    def __init__(self):
        super().__init__()
        self.assets = []
        self.scripts = []

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if tag == "script" and a.get("src"):
            self.assets.append(a["src"])
            self.scripts.append(a["src"])
        if tag == "link" and a.get("href") and a.get("rel") in ("stylesheet", "icon", "modulepreload"):
            self.assets.append(a["href"])


def check_assets(root, next_ui=False, distribution=False):
    html = (root / "index.html").read_text(encoding="utf-8")
    if next_ui and 'content="Yangmao Workbench Next"' not in html:
        raise ValueError("missing desktop frame application marker")
    entry = Entry()
    entry.feed(html)
    if not entry.scripts:
        raise ValueError("index.html declares no built JS")
    paths = {}
    for asset in entry.assets:
        rel = PurePosixPath(asset.lstrip("/"))
        if not asset.startswith("/assets/") or ".." in rel.parts:
            raise ValueError(f"release asset is not served by the host: {asset}")
        location = root.joinpath(*rel.parts)
        if not location.is_file():
            raise ValueError(f"missing asset: {asset}")
        paths[asset] = location
    bundle = "\n".join(paths[src].read_text(encoding="utf-8") for src in entry.scripts)
    required = (NEXT if next_ui else LEGACY) + (FILE_PICKER if distribution else ())
    missing = [word for word in required if word not in bundle]
    if missing:
        raise ValueError(f"missing frontend integration: {', '.join(missing)}")


def regular_tree(stage, root):
    if root.is_symlink() or getattr(root.lstat(), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError(f"release root is a link: {root}")
    for node in root.rglob("*"):
        attrs = getattr(node.lstat(), "st_file_attributes", 0)
        if node.is_symlink() or attrs & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError(f"link or reparse point in release: {node}")
        rel = node.relative_to(stage)
        if any(part.lower() in {".git", ".env", ".venv", "cookies", "login data", "local state", "profiles",
                                "__pycache__", "devtoolsactiveport"} for part in rel.parts):
            raise ValueError(f"private or generated state in release: {rel}")
        if node.is_file():
            if node.suffix.lower() in {".db", ".sqlite", ".sqlite3"} and rel.as_posix() != "workbench/seed/ops.sqlite3":
                raise ValueError(f"unexpected database in release: {rel}")
            yield rel


def distribution(stage):
    root = stage / "workbench"
    meta = json.loads((root / "bundle.json").read_text(encoding="utf-8-sig"))
    version = r"[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}"
    if set(meta) - {"rollback_contract"} != {"schema_version", "version", "reader_version"} or meta["schema_version"] != 1 or not all(
        isinstance(meta[key], str) and re.fullmatch(version, meta[key]) for key in ("version", "reader_version")
    ):
        raise ValueError("invalid bundle.json")
    if "rollback_contract" in meta and meta["rollback_contract"] != "workbench-data.v1":
        raise ValueError("invalid rollback contract")
    update_config = root / "update.json"
    if update_config.exists():
        cfg = json.loads(update_config.read_text(encoding="utf-8"))
        trusted_https = r"https://[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+(?::[0-9]{1,5})?(?:/[A-Za-z0-9_.~-]+)+"
        update_version = r"(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}"
        if (not isinstance(cfg, dict) or set(cfg) != {"manifest_url"}
                or not isinstance(cfg["manifest_url"], str)
                or not re.fullmatch(trusted_https, cfg["manifest_url"])
                or not re.fullmatch(update_version, meta["version"])):
            raise ValueError("invalid Windows update source or release version")
    reader = Path("workbench/plugins/yangmao.reader.pyaireader") / meta["reader_version"]
    required = [
        Path("yangmao-ops-shell.exe"), Path("workbench/yangmao-ops.exe"), Path("workbench/runtime/python.exe"),
        Path("workbench/runtime/uv.exe"), Path("workbench/seed/ops.sqlite3"),
        Path("redist/MicrosoftEdgeWebView2RuntimeInstallerX64.exe"),
        reader / "plugin.json", reader / "src/pyaireader/sidecar.py", reader / "scripts/reader_preflight.py",
    ]
    missing = [str(p) for p in required if not (stage / p).is_file()]
    if missing:
        raise ValueError(f"missing release inputs: {', '.join(missing)}")
    for p in required:
        if p.suffix == ".exe":
            with (stage / p).open("rb") as f:
                if f.read(2) != b"MZ":
                    raise ValueError(f"not a Windows executable: {p}")
    docs = root / "site/docs/operations"
    if not any(p.is_file() for p in docs.rglob("*")):
        raise ValueError("site operations documents are missing")
    seed = root / "seed/ops.sqlite3"
    if any(seed.with_name(seed.name + suffix).exists() for suffix in ("-wal", "-shm", "-journal")):
        raise ValueError("seed database has WAL or journal sidecars")
    c = sqlite3.connect(seed.absolute().as_uri() + "?mode=ro&immutable=1", uri=True)
    try:
        if c.execute("PRAGMA quick_check(1)").fetchone() != ("ok",):
            raise ValueError("invalid seed database")
        if not c.execute("SELECT 1 FROM snapshots WHERE CASE WHEN json_valid(body) THEN json_type(body)='object' ELSE 0 END LIMIT 1").fetchone():
            raise ValueError("seed database has no readable workbench snapshot")
    finally:
        c.close()
    manifest = json.loads((stage / reader / "plugin.json").read_text(encoding="utf-8-sig"))
    if (manifest.get("id"), manifest.get("version"), manifest.get("kind"),
        manifest.get("protocol", {}).get("schema_version")) != (
        "yangmao.reader.pyaireader", meta["reader_version"], "required-reader", "yangmao.reader.sidecar.v1"
    ):
        raise ValueError("bundled Reader contract or version does not match")
    files = [Path("yangmao-ops-shell.exe"), *regular_tree(stage, root)]
    check_assets(root / "assets", next_ui=True, distribution=True)
    return meta["version"], sorted(files)


def nsis_inventory(files, version):
    def clean(path):
        name = str(path).replace("/", "\\")
        if any(c in name for c in '$"*?<>|:\r\n'):
            raise ValueError(f"unsupported installer path: {name}")
        return name

    setup = [f'!define RELEASE_VERSION "{version}"', "!macro InstallPayload"]
    for file in files:
        parent = "" if file.parent == Path(".") else "\\" + clean(file.parent)
        setup.extend(["  ClearErrors", f'  SetOutPath "$INSTDIR{parent}"',
                      "  IfErrors 0 +2", "  Abort",
                      f'  File "${{INPUT_ROOT}}\\{clean(file)}"', "  IfErrors 0 +2", "  Abort"])
    setup.extend(["!macroend", "!macro UninstallPayload"])
    setup.extend(f'  Delete "$INSTDIR\\{clean(file)}"' for file in files if file != Path("yangmao-ops-shell.exe"))
    directories = {p for file in files for p in file.parents if p != Path(".")}
    ordered = sorted(directories, key=lambda p: (len(p.parts), str(p)))
    setup.extend(f'  RMDir "$INSTDIR\\{clean(p)}"' for p in reversed(ordered))
    setup.extend(["!macroend", "!macro VerifyPayloadDirectories"])
    setup.extend(f'  !insertmacro RefuseAlias "$INSTDIR\\{clean(p)}"' for p in ordered)
    return "\n".join([*setup, "!macroend", ""])


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--assets", type=Path, default=Path("dist"))
    p.add_argument("--next", action="store_true")
    p.add_argument("--distribution", type=Path)
    p.add_argument("--nsis-files", type=Path)
    args = p.parse_args()
    if args.nsis_files and not args.distribution:
        p.error("--nsis-files requires --distribution")
    try:
        if args.distribution:
            version, files = distribution(args.distribution.resolve())
            if args.nsis_files:
                args.nsis_files.write_text(nsis_inventory(files, version), encoding="utf-8-sig")
            print(f"Windows input verified: {version}, {len(files)} payload files")
        else:
            check_assets(args.assets, next_ui=args.next)
            print("Frontend bundle verified")
    except (ValueError, OSError, sqlite3.Error, KeyError) as e:
        p.exit(1, f"{e}\n")


if __name__ == "__main__":
    main()
