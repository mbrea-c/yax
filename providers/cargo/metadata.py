"""Project Cargo's machine-local paths and IDs into portable workspace facts."""
import json
import os
from pathlib import Path

root = Path("workspace").resolve()
data = json.loads(Path("metadata.json").read_text())
if Path(data["workspace_root"]) != root:
    raise SystemExit("use the workspace root Cargo.toml and select a member with package")


def local(path):
    file = Path(path).resolve(strict=True)
    if not file.is_file() or not file.is_relative_to(root):
        raise SystemExit(f"file outside the Cargo workspace: {path}")
    return file


members = {}
defaults = data.get("workspace_default_members", [])
default = ""
for package in data["packages"]:
    if package["id"] not in data["workspace_members"]:
        continue
    manifest = local(package["manifest_path"])
    if manifest == root / "Cargo.toml" or defaults == [package["id"]]:
        default = package["name"]
    bins = {}
    for target in package["targets"]:
        if "bin" in target["kind"]:
            local(target["src_path"])
            bins[target["name"]] = target.get("required-features", [])
    members[package["name"]] = {
        "bins": bins,
        "version": package["version"],
        "minimum": package.get("rust_version") or "0",
    }

if len(members) == 1:
    default = next(iter(members))
generated = os.environ.get("generatedFile")
facts = dict(default=default, packages=members, toolchain=json.loads(os.environ["selection"]))
files = {}
if generated:
    files[generated] = {"key": os.environ["key"], "text": (root / "Cargo.lock").read_text()}
print(json.dumps(dict(facts=facts, generated=files)))
