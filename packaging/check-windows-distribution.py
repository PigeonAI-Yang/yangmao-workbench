"""Exercise the bundled public application with its own Python and a new data directory."""
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "checks"))
from installed import READER, serving


workbench, staging = map(Path, sys.argv[1:])
version = json.loads((workbench / "bundle.json").read_text(encoding="utf-8"))["version"]
with TemporaryDirectory(prefix="workbench-smoke-", dir=staging) as tmp:
    with serving(workbench, Path(tmp), workbench / "yangmao-ops.exe", desktop=True) as (call, _):
        assert "Yangmao Workbench Next" in call("/")
        assert call("/api/days")
        checks = {item["key"]: item["status"] for item in call("/api/install/preflight")["items"]}
        for key in ("reader_release", "python", "uv", "db"):
            assert checks[key] == "pass", checks
        assert call("/api/update")["current_version"] == version
        assert [(p["id"], p["state"]) for p in call("/api/plugins")["plugins"]] == [(READER, "disabled")]
        call(f"/api/plugins/{READER}/enable", body={})
        reader = next(p for p in call("/api/plugins/health")["plugins"] if p["id"] == READER)
        assert reader["status"] == "healthy" and reader["running"] and reader["reader"]["reported"], reader
        call(f"/api/plugins/{READER}/disable", body={})
        assert not next(p for p in call("/api/plugins/health")["plugins"] if p["id"] == READER)["running"]
print("Public host and bundled Reader verified")
