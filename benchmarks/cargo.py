"""Check what Cargo rebuilds. Run with a Yax executable as the first argument."""

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
YAX = sys.argv[1] if len(sys.argv) > 1 else "yax"


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def nix(*args):
    return output("nix", "--extra-experimental-features", "nix-command flakes", *args)


def check(root):
    system = nix("eval", "--offline", "--raw", "--impure", "--expr", "builtins.currentSystem")

    def derivations():
        ref = output(YAX, "flake-ref", root)
        pkg = f"{ref}#packages.{system}.default"
        app = nix("eval", "--offline", "--raw", pkg + ".drvPath")
        vendor = nix("eval", "--offline", "--raw", pkg + ".cargoDeps.drvPath")
        return app, vendor

    def build():
        path = output(YAX, "build", "--package", root, "--", "--offline", "--no-link", "--print-out-paths")
        return output(Path(path) / "bin/hello")

    lock = root / "yax.lock"
    before = lock.read_bytes()
    output(YAX, "lock", root)
    assert lock.read_bytes() == before, "moving the example invalidated its lock"
    assert build() == "Hello from Cargo"
    app, vendor = derivations()
    (root / "plugin.lua").write_text("return {}\n")
    assert derivations() == (app, vendor), "a file outside the workspace invalidated the build"

    (root / "hello/src/main.rs").write_text('fn main() { println!("Changed Rust"); }\n')
    changed, reused = derivations()
    assert changed != app, "editing main.rs did not invalidate the executable"
    assert reused == vendor, "editing main.rs invalidated the vendor directory"
    assert build() == "Changed Rust"
    assert lock.read_bytes() == before
    print("Cargo rebuilt only the executable derivation and reused", vendor)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir=ROOT) as tmp:
        example = Path(tmp) / "examples/cargo"
        shutil.copytree(ROOT / "examples/cargo", example)
        shutil.copytree(ROOT / "providers/cargo", Path(tmp) / "providers/cargo")
        check(example)
