"""Measure a release yax lsp over stdio. Uses only the Python standard library."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import queue
import resource
import shlex
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager

ROOT = Path(__file__).resolve().parents[1]
FLEET = (ROOT / "tests/fixtures/row-parameters.yax").read_text()
HOSTS = 256
SAMPLES = 32
BURSTS = 16
EDITS = 8
FEATURES = 32

# Absolute p95 limits and minimum meaningful changes in the same-runner median.
# Milliseconds; the CPU metric is the amortized mean per burst.
BUDGETS = {
    "format_during_nix": (40, 3),
    "tokens_after_edit": (50, 4),
    "hover_warm": (15, 2),
    "family_definition_after_edit": (75, 5),
    "last_edit_to_diagnostics": (650, 25),
    "cpu_per_edit_burst": (60, 4),
    "cold_option_diagnostics": (2000, 100),
    "reopened_option_diagnostics": (650, 25),
}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


class Client:
    def __init__(self, server, directory, env=None):
        self.proc = subprocess.Popen(
            [server, "lsp"], cwd=directory, env=env, start_new_session=True,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        )
        self.inbox = queue.Queue()
        self.next_id = 0
        self.reader = threading.Thread(target=self.read_frames, daemon=True)
        self.reader.start()

    def read_frames(self):
        try:
            while True:
                headers = {}
                while True:
                    line = self.proc.stdout.readline()
                    if not line:
                        raise EOFError("server closed stdout")
                    if line == b"\r\n":
                        break
                    name, value = line.split(b":", 1)
                    headers[name.strip().lower()] = value.strip()
                self.inbox.put(json.loads(self.proc.stdout.read(int(headers[b"content-length"]))))
        except Exception as error:
            self.inbox.put(error)

    def send(self, method, params, request_id=None):
        msg = {"jsonrpc": "2.0", "method": method, "params": params}
        if request_id is not None:
            msg["id"] = request_id
        body = json.dumps(msg, separators=(",", ":")).encode()
        self.proc.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
        self.proc.stdin.flush()

    def until(self, matches, description):
        deadline = time.monotonic() + 8
        while True:
            try:
                msg = self.inbox.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty:
                raise RuntimeError(f"timed out waiting for {description}") from None
            if isinstance(msg, Exception):
                raise RuntimeError(f"{description}: {msg}")
            if matches(msg):
                return msg

    def request(self, method, params):
        self.next_id += 1
        self.send(method, params, self.next_id)
        msg = self.until(lambda m: m.get("id") == self.next_id, method)
        require("result" in msg, f"{method}: {msg.get('error')}")
        return msg["result"]

    def open(self, path, text):
        doc = {"uri": path.as_uri()}
        self.send("textDocument/didOpen", {"textDocument": {**doc, "version": 1,
                  "languageId": "yax", "text": text}})
        return doc

    def change(self, doc, version, text):
        self.send("textDocument/didChange", {"textDocument": {**doc, "version": version},
                  "contentChanges": [{"text": text}]})

    def diagnostics(self, doc, version):
        def matches(msg):
            if msg.get("method") != "textDocument/publishDiagnostics":
                return False
            params = msg["params"]
            return params["uri"] == doc["uri"] and params.get("version") == version

        return self.until(matches, f"diagnostics v{version}")["params"]["diagnostics"]


def check_initial_diagnostics(client, document, label):
    diagnostics = client.diagnostics(document, 1)
    require(not diagnostics, f"{label}: {diagnostics}")


@contextmanager
def session(server, directory, env=None):
    c = Client(server, directory, env)
    try:
        capabilities = {"textDocument": {"hover": {"contentFormat": ["markdown"]}}}
        c.request("initialize", {"rootUri": directory.as_uri(), "capabilities": capabilities})
        c.send("initialized", {})
        yield c
        c.request("shutdown", None)
        c.send("exit", None)
        require(c.proc.wait(timeout=5) == 0, "server failed on exit")
    finally:
        if c.proc.poll() is None:
            os.killpg(c.proc.pid, signal.SIGKILL)
            c.proc.wait()
        c.proc.stdin.close()
        c.reader.join(timeout=2)
        c.proc.stdout.close()


def elapsed(start):
    return (time.perf_counter_ns() - start) / 1_000_000


def inventory():
    rows = [f'  Host {{ name:"host-{i:03}", enabled:true }},' for i in range(HOSTS)]
    return "\n".join(["struct Host { name: str, enabled: bool }", "[", *rows, "]"])


def busy_format(server, directory, samples):
    # The gate stays closed through *every* sample, including the first request
    # after Nix starts. An editor blocked on the evaluator fails the deadline.
    shim = directory / "nix"
    shim.write_text("#!/bin/sh\n: > evaluating\nwhile [ ! -f release ]; do sleep 0.05; done\n"
                    "printf '{}\\n'\n")
    shim.chmod(0o755)
    (directory / "nix-instantiate").symlink_to(shim)
    (directory / "eval.nix").write_text('_: { options.hostname = { _type = "option"; type.name = "str"; }; }')
    env = {**os.environ, "PATH": str(directory) + os.pathsep + os.environ["PATH"],
           "XDG_CACHE_HOME": str(directory / "cache")}
    with session(server, directory, env) as c:
        doc = c.open(directory / "fleet.yax", FLEET)
        check_initial_diagnostics(c, doc, "fleet fixture")
        editor = c.open(directory / "editor.yax", 'module Editor { hostname: "laptop" }\n'
                        'evalModulesWith(import ./eval.nix, { modules: [Editor] })')
        try:
            deadline = time.monotonic() + 8
            while not (directory / "evaluating").exists():
                require(time.monotonic() < deadline, "Nix option evaluation never started")
                time.sleep(0.005)
            for i in range(SAMPLES):
                document, expected = (editor, "module Editor") if i % 2 == 0 else (doc, "family Systems")
                start = time.perf_counter_ns()
                edits = c.request("textDocument/formatting",
                                  {"textDocument": document, "options": {"tabSize": 2, "insertSpaces": True}})
                samples["format_during_nix"].append(elapsed(start))
                require(edits and expected in edits[0]["newText"], "missing formatting edit")
        finally:
            (directory / "release").touch()


def option_reopen(server, directory, samples):
    calls = directory / "calls"
    calls.touch()
    for name in ("nix", "nix-instantiate"):
        real = shutil.which(name)
        require(real, f"missing {name}")
        shim = directory / name
        shim.write_text(f'#!/bin/sh\necho eval >> calls\nexec {shlex.quote(real)} "$@"\n')
        shim.chmod(0o755)
    (directory / "eval.nix").write_text('_: { options.hostname = import ./type.nix; }')
    (directory / "type.nix").write_text('{ _type = "option"; type.name = "str"; }')
    source = 'module Editor { hostname: "laptop" }\nevalModulesWith(import ./eval.nix, { modules: [Editor] })'
    env = {**os.environ, "PATH": str(directory) + os.pathsep + os.environ["PATH"],
           "XDG_CACHE_HOME": str(directory / "cache")}
    counts = {}
    for metric in ("cold_option_diagnostics", "reopened_option_diagnostics"):
        before = len(calls.read_text().splitlines())
        with session(server, directory, env) as c:
            start = time.perf_counter_ns()
            doc = c.open(directory / "fleet.yax", source)
            check_initial_diagnostics(c, doc, metric)
            samples[metric].append(elapsed(start))
        counts[metric] = len(calls.read_text().splitlines()) - before
    require(counts["cold_option_diagnostics"] > 0, "cold option benchmark never reached Nix")
    return counts


def editing(server, directory, samples):
    source = inventory()
    with session(server, directory) as c:
        doc = c.open(directory / "inventory.yax", source)
        check_initial_diagnostics(c, doc, "inventory fixture")
        at = {"line": 2, "character": source.splitlines()[2].index("enabled")}
        for i in range(SAMPLES + 1):
            start = time.perf_counter_ns()
            hover = c.request("textDocument/hover", {"textDocument": doc, "position": at})
            duration = elapsed(start)
            require(hover and hover["contents"]["kind"] == "markdown" and "\nbool\n" in hover["contents"]["value"],
                    "incorrect inventory hover")
            if i:
                samples["hover_warm"].append(duration)
        for i in range(SAMPLES):
            # Change the buffer before every request so the full-token cache is cold.
            c.change(doc, i + 2, source + f"\n# revision {i}")
            start = time.perf_counter_ns()
            tokens = c.request("textDocument/semanticTokens/full", {"textDocument": doc})
            samples["tokens_after_edit"].append(elapsed(start))
            require(len(tokens["data"]) >= 5 * HOSTS * 5, "incomplete inventory tokens")


def family_navigation(server, directory, samples):
    types, modules = FLEET.split("module Login", 1)
    login, rest = modules.split("module Desktop", 1)
    feature = "import type { User } from pkg::fleet;\npub module pkg::features::Login" + login
    fleet = (types + "module Desktop" + rest).replace("struct User", "pub struct User").replace("[Login]", "[pkg::features::Login]").replace(
        "entrypoint: Login", "entrypoint: pkg::features::Login")
    (directory / "package.yax").write_text("pub mod fleet; pub recursive mod features; { outputs: i => {} }")
    (directory / "fleet.yax").write_text(fleet)
    features = directory / "features"
    features.mkdir()
    (features / "login.yax").write_text(feature)
    for i in range(FEATURES):
        (features / f"service{i}.yax").write_text(f"pub module pkg::features::Service{i} {{}}")
    use_line = next(i for i, line in enumerate(feature.splitlines()) if "contribute Systems" in line)
    target_line = next(i for i, line in enumerate(fleet.splitlines()) if "family Systems" in line)
    use = {"line": use_line, "character": feature.splitlines()[use_line].index("Systems")}
    target_column = fleet.splitlines()[target_line].index("Systems")

    with session(server, directory) as c:
        doc = c.open(directory / "fleet.yax", fleet)
        check_initial_diagnostics(c, doc, "fleet package")
        dep = c.open(features / "login.yax", feature)
        for i in range(SAMPLES):
            # The use is in a different file from the unsaved declaration.
            shift = 1 + i % 2
            c.change(doc, i + 2, "\n" * shift + fleet)
            start = time.perf_counter_ns()
            loc = c.request("textDocument/definition", {"textDocument": dep, "position": use})
            samples["family_definition_after_edit"].append(elapsed(start))
            require(loc and loc["uri"] == doc["uri"] and loc["range"]["start"] ==
                    {"line": target_line + shift, "character": target_column}, "incorrect family definition")


def child_cpu_ms():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return (usage.ru_utime + usage.ru_stime) * 1000


def typing(server, directory, samples):
    source = inventory()
    invalid = source.replace(f'name:"host-{HOSTS - 1:03}"', "name:false")
    before = child_cpu_ms()
    with session(server, directory) as c:
        doc = c.open(directory / "inventory.yax", source)
        check_initial_diagnostics(c, doc, "inventory fixture")
        version = 1
        for burst in range(BURSTS):
            erroneous = burst % 2 == 0
            for _ in range(EDITS):
                version += 1
                text = (invalid if erroneous else source) + f"\n# revision {version}"
                start = time.perf_counter_ns()
                c.change(doc, version, text)
            diagnostics = c.diagnostics(doc, version)
            samples["last_edit_to_diagnostics"].append(elapsed(start))
            require(any(d.get("severity") == 1 for d in diagnostics) == erroneous,
                    f"incorrect diagnostics after edit v{version}")
    # RUSAGE_CHILDREN is charged on exit. Only this server ran in the interval.
    samples["cpu_per_edit_burst"].append((child_cpu_ms() - before) / BURSTS)


def report(samples, baseline):
    metrics = {}
    failures = []
    print("| LSP benchmark | Samples | Typical ms | p95 ms | Max ms | Budget ms | Base typical ms |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: |")
    for name, values in samples.items():
        if not values:
            continue
        typical = statistics.median(values)
        limit, floor = BUDGETS[name]
        metrics[name] = {"samples_ms": values, "budget_ms": limit}
        if name == "cpu_per_edit_burst":
            # One process-wide CPU reading amortized over completed edit bursts.
            measure = "mean_ms"
            budget_value = typical
            tail = "— | —"
        else:
            measure = "median_ms"
            p95 = sorted(values)[math.ceil(len(values) * 0.95) - 1]
            maximum = max(values)
            metrics[name].update(p95_ms=p95, max_ms=maximum)
            budget_value = p95
            tail = f"{p95:.2f} | {maximum:.2f}"
            if name == "format_during_nix" and maximum > 250:
                failures.append(f"one format request exceeded 250 ms ({maximum:.2f} ms)")
        metrics[name][measure] = typical
        if budget_value > limit:
            failures.append(f"{name} exceeded its {limit} ms budget ({budget_value:.2f} ms)")
        previous = baseline[name][measure] if baseline else None
        if previous is not None and typical - previous > max(floor, previous * 0.5):
            failures.append(f"{name} increased from {previous:.2f} to {typical:.2f} ms")
        base = "—" if previous is None else f"{previous:.2f}"
        print(f"| {name} | {len(values)} | {typical:.2f} | {tail} | {limit} | {base} |")
    return metrics, failures


def scenario_timeout(_signum, _frame):
    # A stopped server can also block a write to its stdin before a request deadline starts.
    raise TimeoutError("scenario exceeded 45 seconds")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", help="path to the yax executable or its name on PATH")
    parser.add_argument("--json", type=Path, help="write raw samples, timings and failures")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--record-only", action="store_true", help="record a baseline even if timing budgets are exceeded")
    mode.add_argument("--baseline", type=Path, help="compare medians from the same workload and runner")
    args = parser.parse_args()
    server = shutil.which(args.server)
    if not server:
        parser.error(f"cannot find executable {args.server}")
    server = Path(server).resolve()
    workload = hashlib.sha256(Path(__file__).read_bytes() + FLEET.encode()).hexdigest()
    baseline = {}
    if args.baseline:
        prior = json.loads(args.baseline.read_text())
        if prior.get("workload") != workload or prior.get("errors") or set(prior.get("metrics", {})) != set(BUDGETS):
            parser.error("baseline must be a complete run of the same benchmark and fixture")
        baseline = prior["metrics"]
    samples = {name: [] for name in BUDGETS}
    errors = []
    option_evaluations = {}
    signal.signal(signal.SIGALRM, scenario_timeout)
    for run in (busy_format, editing, family_navigation, typing, option_reopen):
        try:
            signal.alarm(45)
            with tempfile.TemporaryDirectory(prefix="yax-bench-") as directory:
                counts = run(server, Path(directory).resolve(), samples)
                if counts is not None:
                    option_evaluations = counts
        except (OSError, RuntimeError, ValueError, KeyError, subprocess.TimeoutExpired) as error:
            errors.append(f"{run.__name__}: {error}")
        finally:
            signal.alarm(0)
    metrics, failures = report(samples, baseline)
    if option_evaluations:
        cold = option_evaluations["cold_option_diagnostics"]
        warm = option_evaluations["reopened_option_diagnostics"]
        print(f"\nOption evaluations across editor sessions: {cold} cold, {warm} after reopening.")
        if warm:
            failures.append(f"unchanged editor reopen ran {warm} Nix option evaluations (budget 0)")
    if args.json:
        args.json.write_text(json.dumps({"workload": workload, "metrics": metrics, "errors": errors,
                                         "option_evaluations": option_evaluations, "budget_failures": failures}, indent=2) + "\n")
    for error in errors + failures:
        print(f"\n**Benchmark failed** — {error}", flush=True)
    return bool(errors or (failures and not args.record_only))


if __name__ == "__main__":
    sys.exit(main())
