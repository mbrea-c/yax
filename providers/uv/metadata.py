"""Read local members without importing the project or running its build backend."""
import json
import os
from pathlib import Path
import sys
import tomllib

root = Path(sys.argv[1]).resolve()
text = Path(sys.argv[2]).read_text()
members = {}
default = ""
for entry in tomllib.loads(text)["package"]:
    source = entry["source"]
    local = source.get("editable", source.get("virtual"))
    if local is None:
        continue
    manifest = (root / local / "pyproject.toml").resolve(strict=True)
    if Path(local).is_absolute() or not manifest.is_relative_to(root):
        raise SystemExit("uv member outside the workspace")
    project = tomllib.loads(manifest.read_text())["project"]
    name = entry["name"]
    if "version" in project and project["version"] != entry["version"]:
        raise SystemExit(f"stale uv.lock for {name}")
    if manifest.parent == root:
        default = name
    members[name] = dict(version=entry["version"], scripts=sorted(project.get("scripts", {})))

files = {}
if path := os.environ.get("generatedFile"):
    files[path] = dict(key=os.environ["key"], text=text)
print(json.dumps(dict(facts=dict(default=default, packages=members), generated=files)))
