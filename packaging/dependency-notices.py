from pathlib import Path
import json, re, shutil, sys

stage, project = map(Path, sys.argv[1:])
dest = stage / "licenses"
results = {}
for build in ("host", "shell"):
    meta = json.loads((stage / f"metadata-{build}.json").read_text(encoding="utf8"))
    for item in meta["packages"]:
        if item["source"] is None:
            continue
        name = f"{item['name']}-{item['version']}"
        if name in results:
            continue
        package = Path(item["manifest_path"]).parent
        declared = item.get("license_file")
        names = [declared] if declared is not None else []
        names.extend(p.name for p in package.iterdir() if p.is_file() and re.match(
            r"(?i)(licen[sc]e|copying|copyright|notice|authors)([._-].*|$)", p.name))
        results[name] = {"license": item["license"], "source": item["repository"], "texts": sorted(set(names))}
        for filename in set(names):
            if (package / filename).is_file():
                out = dest / "rust" / name / Path(filename).name
                out.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(package / filename, out)

lock = json.loads((project / "package-lock.json").read_text(encoding="utf8"))["packages"]
for relative, entry in lock.items():
    if not relative or not (project / relative).is_dir():
        continue
    package = project / relative
    name = re.sub(r"[^A-Za-z0-9._-]", "-", relative.removeprefix("node_modules/"))
    names = [p.name for p in package.iterdir() if p.is_file() and re.match(r"(?i)(license|copying|notice)", p.name)]
    results["npm:" + name] = {"license": entry.get("license"),
                              "source": entry.get("resolved"), "texts": sorted(set(names))}
    for filename in names:
        out = dest / "npm" / name / filename
        out.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(package / filename, out)
(dest / "packages.json").write_text(json.dumps(results, indent=2, ensure_ascii=False) + "\n", encoding="utf8")
for name, item in sorted(results.items()):
    if not item["texts"] or not item["license"]:
        print(name, item["license"], len(item["texts"]))
print(len(results), "dependency records")
