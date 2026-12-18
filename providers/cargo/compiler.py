"""Cargo's RUSTC_WRAPPER and the builder of one sandboxed library derivation."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile


class Unsupported(Exception):
    """The parent build must execute this invocation normally."""


def require(condition):
    if not condition:
        raise Unsupported()


def option(args, name):
    values = [args[i + 1] for i, a in enumerate(args[:-1]) if a == name]
    values.extend(a.split("=", 1)[1] for a in args if a.startswith(name + "="))
    require(len(values) == 1)
    return values[0]


def store_root(path):
    parts = Path(path).parts
    require(parts[:3] == ("/", "nix", "store") and len(parts) >= 4 and ".." not in parts)
    return str(Path(*parts[:4]))


def build_path(value):
    path = Path(value)
    top = Path(os.environ["NIX_BUILD_TOP"])
    require(path.is_absolute() and path != top and path.is_relative_to(top))
    require(".." not in path.parts and path.resolve() == path)
    return path


def snapshot_dir(value, output):
    directory = build_path(value)
    require(directory.is_dir() and not output.is_relative_to(directory))
    # A symlink could silently refer to another workspace or build output.
    for entry in directory.rglob("*"):
        require(not entry.is_symlink() and (entry.is_file() or entry.is_dir()))
    return str(directory)


def index_path(path):
    key = hashlib.sha256(os.fsencode(path)).hexdigest()
    return Path(os.environ["NIX_BUILD_TOP"]) / ".yax-rustc" / key


def identity(path):
    st = path.stat()
    return [st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns]


def dependencies(args):
    """Use only artifacts we previously published, never the entire target/."""
    files = {}
    dirs = set()
    for i, arg in enumerate(args):
        if arg in ("-L", "--extern"):
            require(i + 1 < len(args))
        if arg == "-L":
            entry = args[i + 1]
            require(entry.startswith("dependency="))
            dirs.add(str(build_path(entry.split("=", 1)[1])))
        if arg == "--extern":
            _, sep, value = args[i + 1].partition("=")
            require(sep and value.endswith((".rlib", ".rmeta")))
            path = build_path(value)
            try:
                record = json.loads(index_path(path).read_text())
                require(record["identity"] == identity(path) and value in record["files"])
            except FileNotFoundError:
                # A proc macro, native or otherwise uncached dependency.
                raise Unsupported() from None
            for target, artifact in record["files"].items():
                require(str(build_path(target)) == target)
                require(Path(target).name == Path(artifact).name)
                require(files.setdefault(target, artifact) == artifact)
    return files, sorted(dirs)


def compiler_environment(command, auditable):
    # Rustc records env!/option_env! reads in dep-info. Unknown inputs
    # cause passthrough on restore, even on an otherwise valid cache hit.
    keys = {"CARGO_MANIFEST_DIR", "CARGO_MANIFEST_PATH", "CARGO_CRATE_NAME",
            "CARGO_PRIMARY_PACKAGE", "CARGO", "OUT_DIR"}
    keys.update("CARGO_PKG_" + field for field in (
        "VERSION", "VERSION_MAJOR", "VERSION_MINOR", "VERSION_PATCH", "VERSION_PRE",
        "AUTHORS", "NAME", "DESCRIPTION", "HOMEPAGE", "REPOSITORY", "LICENSE",
        "LICENSE_FILE", "RUST_VERSION", "README",
    ))
    if auditable:
        # nixpkgs wraps workspace crates. Preserve that exact tool, but
        # never copy arbitrary Cargo config overrides to the Nix store.
        require(command[0] == os.environ.get("RUSTC_WORKSPACE_WRAPPER"))
        try:
            options = json.loads(os.environ.get("CARGO_AUDITABLE_ORIG_ARGS", "{}"))
        except ValueError:
            raise Unsupported() from None
        require(isinstance(options, dict) and not options.get("config"))
        require(set(options) <= {"config", "offline", "locked", "frozen"})
        keys.update(("RUSTC_WORKSPACE_WRAPPER", "CARGO_AUDITABLE_IGNORE_UNSUPPORTED",
                     "CARGO_AUDITABLE_ORIG_ARGS"))
    return {k: os.environ[k] for k in sorted(keys) if k in os.environ}


def plan(system, command):
    # Cargo can put its own workspace wrapper between us and rustc.
    tools = 2 if Path(command[0]).name == "cargo-auditable" else 1
    require("NIX_BUILD_TOP" in os.environ and "CARGO_MANIFEST_DIR" in os.environ)
    require(len(command) > tools and Path(command[tools - 1]).name == "rustc")
    args = command[tools:]
    require(option(args, "--crate-type") in ("lib", "rlib"))
    name = option(args, "--crate-name")
    require(re.fullmatch(r"[a-zA-Z0-9_]{1,120}", name))
    emit = set(option(args, "--emit").split(","))
    require("dep-info" in emit and emit <= {"dep-info", "metadata", "link"})
    require("--test" not in args and "--print" not in args)
    require(not any(flag in args for flag in ("-Z", "--check-cfg-from-file", "--extern-private")))
    for arg in args:
        # Restrict path-bearing arguments to Cargo's known forms. In
        # particular, native search paths may contain build-script products.
        require(not arg.startswith(("@", "-Z", "-l", "--extern=", "--sysroot", "--link",
                                    "--out-dir=", "--remap-path-prefix", "-o")))
        require(arg == "-L" or not arg.startswith("-L"))
        require(not re.match(r"^(?:-C)?(?:incremental|link-arg|link-args|profile-use|profile-generate)=", arg))
    output = build_path(option(args, "--out-dir"))
    cwd = str(build_path(os.getcwd()))
    manifest = snapshot_dir(os.environ["CARGO_MANIFEST_DIR"], output)
    generated = snapshot_dir(os.environ["OUT_DIR"], output) if "OUT_DIR" in os.environ else None
    files, dirs = dependencies(args)
    binaries = [shutil.which(tool) for tool in command[:tools]]
    require(all(binaries))
    env = compiler_environment(command, tools == 2)
    python = sys.executable
    script = str(Path(__file__).absolute())
    refs = {store_root(p) for p in [python, script, *binaries, *files.values()]}
    if "CARGO" in env:
        refs.add(store_root(env["CARGO"]))
    for arg in args:
        if arg.startswith(("linker=", "-Clinker=")):
            refs.add(store_root(arg.split("=", 1)[1]))
    return dict(system=system, python=python, script=script, name=name, cwd=cwd,
                manifest=manifest, generated=generated, output=str(output), env=env,
                files=files, dirs=dirs, command=binaries + list(args), references=sorted(refs))


def compile_unit():
    """Inside the child. Recreate the parent's paths for file! and dep-info."""
    unit = json.loads(Path(os.environ["invocationPath"]).read_text())
    out = Path(os.environ["out"])
    out.mkdir()
    for key, label in [("manifest", "source"), ("generated", "generated")]:
        if unit[key]:
            shutil.copytree(os.environ[label], build_path(unit[key]))
    for directory in [unit["cwd"], unit["output"], *unit["dirs"]]:
        build_path(directory).mkdir(parents=True, exist_ok=True)
    for target, source in unit["files"].items():
        path = build_path(target)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.symlink_to(source)
    env = unit["env"] | {"TMPDIR": os.environ["TMPDIR"], "PWD": unit["cwd"]}
    if Path(unit["command"][0]).name == "cargo-auditable":
        env["PATH"] = str(Path(unit["command"][1]).parent)
        unit["command"][1] = "rustc"
    with (out / "stdout").open("wb") as stdout, (out / "stderr").open("wb") as stderr:
        result = subprocess.run(unit["command"], cwd=unit["cwd"], env=env,
                                stdout=stdout, stderr=stderr)
    if result.returncode:
        # A source may include files outside the crate. Never cache a
        # partial compilation or its diagnostics. The marker tells Cargo
        # to always compile this unit with the full parent environment.
        (out / "stdout").unlink()
        (out / "stderr").unlink()
        (out / "passthrough").touch()
        return
    artifacts = out / "artifacts"
    artifacts.mkdir()
    for item in Path(unit["output"]).iterdir():
        if not item.is_symlink():
            shutil.move(item, artifacts / item.name)


def restore(unit, result):
    require(not (result / "passthrough").exists())
    dest = Path(unit["output"])
    artifacts = list((result / "artifacts").iterdir())
    require(artifacts and all(a.is_file() and not a.is_symlink()
                              and a.suffix in (".rlib", ".rmeta", ".d") for a in artifacts))
    dep_info = [item for item in artifacts if item.suffix == ".d"]
    require(len(dep_info) == 1)
    for line in dep_info[0].read_bytes().splitlines():
        if line.startswith(b"# env-dep:"):
            key = line[len(b"# env-dep:"):].split(b"=", 1)[0].decode("utf8", "replace")
            require(key in unit["env"])
    # Publish all files and their transitive graph before replaying rustc's
    # JSON notifications. Cargo may schedule a consumer on the first .rmeta.
    files = unit["files"] | {str(dest / a.name): str(a) for a in artifacts if a.suffix != ".d"}
    dest.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest) as tmp:
        for artifact in artifacts:
            target = dest / artifact.name
            staged = Path(tmp) / artifact.name
            shutil.copyfile(artifact, staged)
            os.replace(staged, target)
            if artifact.suffix != ".d":
                index = index_path(target)
                index.parent.mkdir(exist_ok=True)
                staged.write_text(json.dumps(dict(identity=identity(target), files=files)))
                os.replace(staged, index)
    if os.environ.get("YAX_CRATE_CACHE_LOG") == "1":
        print(f"yax-rustc: {unit['name']} -> {result}", file=sys.stderr)
    for label, stream in [("stdout", sys.stdout.buffer), ("stderr", sys.stderr.buffer)]:
        with (result / label).open("rb") as handle:
            shutil.copyfileobj(handle, stream)


def intercept(nix, expression, system, *command):
    try:
        unit = plan(system, command)
        if not os.environ.get("NIX_REMOTE", "").startswith("unix://"):
            sys.exit("withCrateCache needs a sandboxed builder with recursive-nix enabled")
        with tempfile.NamedTemporaryFile(mode="w") as request:
            json.dump(unit, request)
            request.flush()
            proc = subprocess.run([
                nix, "--extra-experimental-features", "nix-command", "build",
                "--offline", "--no-link", "--print-out-paths", "--impure", "-L",
                "--file", expression, "--argstr", "request", request.name,
            ], capture_output=True)
        if proc.returncode:
            sys.stderr.buffer.write(proc.stderr)
            sys.exit("yax-rustc: nested build failed. Check recursive-nix support on the builder.")
        restore(unit, Path(os.fsdecode(proc.stdout.strip())))
    except Unsupported:
        os.execvp(command[0], command)


if __name__ == "__main__":
    if sys.argv[1:] == ["--compile"]:
        compile_unit()
    else:
        intercept(*sys.argv[1:])