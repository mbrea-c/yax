"""End-to-end cache checks. Run in nix develop after cargo build --locked.

The host daemon only supplies the declared inputs. Outer Cargo and all
nested rustc builds run sandboxed in an initially empty temporary Nix store.
"""
import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent


def run(*args, cwd=None, failure=None):
    result = subprocess.run(args, cwd=cwd, capture_output=True, text=True, timeout=600)
    if failure is not None:
        if result.returncode and failure in result.stderr:
            return result
    elif result.returncode == 0:
        return result
    raise RuntimeError(f"{args} (expected error: {failure})\n{result.stderr[-6000:]}")


def seed(store, drv):
    """Copy just this local derivation and its realised direct inputs."""
    data = json.loads(run("nix", "derivation", "show", drv).stdout)
    if "derivations" in data:
        inputs = next(iter(data["derivations"].values()))["inputs"]["drvs"]
        refs = [f"/nix/store/{p}^{','.join(v['outputs'])}" for p, v in inputs.items()]
    else:
        inputs = data[drv]["inputDrvs"]
        refs = [f"{p}^{','.join(v['outputs'])}" for p, v in inputs.items()]
    paths = run("nix", "build", "--no-link", "--print-out-paths", *refs).stdout.splitlines()
    # Locally built, unsigned inputs only go from our own store to a
    # disposable test store. No remote substituters in the test build.
    run("nix", "copy", "--no-check-sigs", "--to", store, drv, *paths)


def test(work, yax, jobs, compare):
    store = f"local?root={work}/store"
    project = work / "app"
    shutil.copytree(HERE / "cache", project, ignore=shutil.ignore_patterns("target", "yax.lock"))
    manifest = project / "package.yax"
    manifest.write_text(manifest.read_text().replace(
        '"../../providers/cargo"', json.dumps(str(ROOT / "providers/cargo"))))
    run(yax, "lock", cwd=project)
    saved = (project / "yax.lock").read_bytes()

    def build(label, expected, mode="default", failure=None):
        ref = run(yax, "flake-ref", cwd=project).stdout.strip()
        if mode == "crane":
            result = run("nix", "eval", "--impure", "--raw", "-f", HERE / "compiled.nix",
                         "--argstr", "source", project, "drvPath")
        else:
            result = run("nix", "eval", "--raw", f"{ref}#packages.x86_64-linux.{mode}.drvPath")
        drv = result.stdout.strip()
        # Timings cover the outer derivation, excluding input preparation
        # (in particular Crane's buildDepsOnly, which is seeded separately).
        seed(store, drv)
        start = time.monotonic()
        built = run("nix", "--extra-experimental-features", "nix-command recursive-nix",
                    "--store", store, "--option", "build-users-group", "",
                    "--option", "sandbox", "true", "--option", "sandbox-fallback", "false",
                    "--option", "extra-system-features", "recursive-nix",
                    "--option", "substituters", "", "--max-jobs", str(jobs),
                    "build", "--no-link", "--print-out-paths", "-L", drv + "^*", failure=failure)
        if failure is not None:
            print(f"{label}: expected rustc diagnostic preserved", flush=True)
            return
        out = work / "store" / built.stdout.strip().lstrip("/")
        actual = run(out / "bin/cache-test").stdout.strip()
        assert actual == expected, (actual, expected)
        paths = dict(re.findall(r"yax-rustc: (\w+) -> (/nix/store/\S+)", built.stderr))
        built_units = set(re.findall(r"building '/nix/store/\w+-yax-rustc-(\w+)\.drv'", built.stderr))
        stats = (f"{len(paths)} artifacts used, built {sorted(built_units)}"
                 if mode == "default" else "excludes input preparation")
        print(f"{label:20s} final build {time.monotonic()-start:.2f}s   {stats}", flush=True)
        return paths, built_units

    def change(file, old, new):
        path = project / file
        text = path.read_text()
        assert old in text, (path, old)
        path.write_text(text.replace(old, new))

    def controls(stage, expected):
        if compare:
            for mode in ("plain", "crane"):
                build(f"{mode} {stage}", expected, mode)

    first = 'Hello "Ada"'
    controls("cold", first)
    cold, compiled = build("crate cold", first)
    assert {"greeting", "message", "serde_json", "itoa"} <= cold.keys(), cold
    assert compiled == cold.keys(), compiled
    change("src/main.rs", "{}", "{}!")
    controls("edit", first + "!")
    warm, compiled = build("binary edit", first + "!")
    assert cold == warm and not compiled, (warm, compiled)

    # A second consumer has its own source and target, and the same locked
    # dependencies. No library should need to compile in its sandbox.
    change("Cargo.toml", 'name = "cache-test"', 'name = "second-consumer"')
    with (project / "Cargo.toml").open("a") as file:
        file.write('\n[[bin]]\nname = "cache-test"\npath = "src/main.rs"\n')
    change("Cargo.lock", 'name = "cache-test"', 'name = "second-consumer"')
    run(yax, "lock", cwd=project)
    other, compiled = build("second consumer", first + "!")
    assert other == cold and not compiled, (other, compiled)
    for path in ("Cargo.toml", "Cargo.lock"):
        shutil.copyfile(HERE / "cache" / path, project / path)

    # No change to either library's source. A different rustc flag for
    # message must still invalidate its dependent, but no registry crate.
    with (project / "Cargo.toml").open("a") as file:
        file.write('\n[profile.release.package.message]\nopt-level = 1\n')
    run(yax, "lock", cwd=project)
    flags, compiled = build("profile change", first + "!")
    assert {k for k in warm if flags[k] != warm[k]} == compiled == {"message", "greeting"}
    shutil.copyfile(HERE / "cache/Cargo.toml", project / "Cargo.toml")
    (project / "yax.lock").write_bytes(saved)

    # build.rs lives in message, its input does not. The changed OUT_DIR
    # must invalidate message and greeting, including through --extern.
    change("name.txt", "Ada", "Grace")
    changed, compiled = build("generated file", 'Hello "Grace"!')
    affected = {"message", "greeting"}
    assert {k for k in warm if changed[k] != warm[k]} == compiled == affected

    # An ambient variable is intentionally absent from the child. Even a
    # successful option_env! must be retried with the parent's actual value.
    change("greeting/src/lib.rs", 'format!("Hello {}", message::message())',
           'format!("{} {}", option_env!("CACHE_GREETING").unwrap_or("wrong"), message::message())')
    change("package.yax", 'env.YAX_CRATE_CACHE_LOG: "1",',
           'env.YAX_CRATE_CACHE_LOG: "1", env.CACHE_GREETING: "Welcome",')
    fallback, _ = build("untracked env", 'Welcome "Grace"!')
    assert "greeting" not in fallback and fallback["message"] == changed["message"]
    change("greeting/src/lib.rs", "pub fn greeting", 'compile_error!("crate-cache-diagnostic");\npub fn greeting')
    build("invalid Rust", "", failure="error: crate-cache-diagnostic")
    assert (project / "yax.lock").read_bytes() == saved


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--yax", type=Path, default=ROOT / "target/debug/yax")
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--compare", action="store_true", help="also build with nixpkgs and Crane")
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    with tempfile.TemporaryDirectory(prefix="yax-recursive-") as directory:
        test(Path(directory), args.yax.resolve(), args.jobs, args.compare)