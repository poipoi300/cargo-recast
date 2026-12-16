"""Compare two release builds on identical local Git updates and previews.

python3 tools/measure_follow.py --baseline /path/to/earlier/cargo-recast
"""

import argparse
import json
import os
import platform
import subprocess
import tempfile
import threading
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

import measure


def git(root, *args):
    return measure.execute(root, ["git", *args])


@contextmanager
def session(tool, root, rules, same_file=False):
    measure.fixture(root, rules, same_file)
    git(root, "init", "-q", "-b", "main")
    git(root, "config", "user.name", "Recast benchmark")
    git(root, "config", "user.email", "benchmark@example.org")
    git(root, "add", "src", "Cargo.toml", "Cargo.lock")
    git(root, "commit", "-qm", "Initial version")
    with subprocess.Popen(
        [
            tool,
            "--offline",
            "--locked",
            "--follow",
            "main",
            "--",
            "walk 9",
            "volume 81",
        ],
        cwd=root,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as proc:
        try:
            first = measure.read_frame(proc)
            value, pid = first.rsplit("  pid=", 1)
            assert value == "Sound  x=49  page=settings/audio/device  volume=81", first
            cache = root / ".git/cargo-recast"
            directory = cache / json.loads((cache / "current").read_bytes())
            yield tool, root, proc, directory, pid
        finally:
            if proc.poll() is None:
                proc.stdin.write(b"quit\n")
                proc.stdin.flush()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.terminate()
        assert proc.returncode == 0
    assert not directory.exists()


def update(app, iteration):
    tool, root, proc, directory, pid = app

    def cpu(operation):
        total = measure.child_cpu()
        if operation == "live":
            total += measure.process_cpu(proc.pid) + measure.process_cpu(int(pid))
        return total

    title = f"change{iteration:04d}"
    target = root / "src/view.rs"
    original = target.read_text()
    previous = "Sound" if iteration == 0 else f"change{iteration - 1:04d}"
    assert original.count(previous) == 1
    target.write_text(original.replace(previous, title))
    head = git(root, "rev-parse", "HEAD")
    git(root, "add", "src/view.rs")
    tree = git(root, "write-tree")
    commit = git(root, "commit-tree", tree, "-p", head, "-m", title)
    for operation, args in [
        ("check", [tool, "check", "--json"]),
        ("preview", [tool, "preview", "--from-live", "--", "walk 2", "volume 5"]),
        ("live", ["git", "update-ref", "refs/heads/main", commit, head]),
    ]:
        before = cpu(operation)
        start = time.monotonic()
        output = measure.execute(root, args)
        if operation == "live":
            output = measure.read_frame(proc)
        end = time.monotonic()
        prepare_ms = None
        if operation == "check":
            info = json.loads(output)
            assert info["status"] == "checked" and info["running"] == head, info
            assert info["functions"] == ["view::title"] and str(info["pid"]) == pid, (
                info
            )
        elif operation == "preview":
            value, child = output.rsplit("  pid=", 1)
            assert child != pid
            assert value == f"{title}  x=51  page=settings/audio/device  volume=5", (
                output
            )
        else:
            assert (
                output
                == f"{title}  x=49  page=settings/audio/device  volume=81  pid={pid}"
            ), output
            prepare_ms = measure.receipt(directory, iteration + 1)
            assert (
                json.loads((directory / "status.json").read_bytes())["running"]
                == commit
            )
        yield {
            "operation": operation,
            "elapsed_ms": (end - start) * 1000,
            "cpu_ms": cpu(operation) - before,
            "prepare_and_load_ms": prepare_ms,
            "start": start,
            "end": end,
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--rules", type=int, default=8000)
    parser.add_argument(
        "--same-file",
        action="store_true",
        help="Put all generated functions in the file being edited",
    )
    parser.add_argument("--count", type=int, default=16)
    args = parser.parse_args()
    assert 1 <= args.count <= 500 and args.rules >= 0
    os.environ.pop("CARGO_TARGET_DIR", None)
    os.environ["GIT_CONFIG_NOSYSTEM"] = "1"
    os.environ["GIT_CONFIG_GLOBAL"] = os.devnull
    os.environ["RUSTUP_TOOLCHAIN"] = measure.execute(
        measure.ROOT, ["rustup", "show", "active-toolchain"]
    ).split()[0]
    tools = {"before": args.baseline.resolve(), "after": measure.TOOL}
    info = {
        "rustc": measure.execute(measure.ROOT, ["rustc", "--version"]),
        "binary_sha256": {
            name: measure.binary_id(tool) for name, tool in tools.items()
        },
        "same_file": args.same_file,
        "platform": platform.platform(),
        "tick_ms": 1000 / measure.TICKS,
        "logical_cpus": os.cpu_count(),
        "extra_rules": args.rules,
        "samples": [],
    }
    with ExitStack() as stack:
        base = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        apps = {
            name: stack.enter_context(
                session(tool, base / name, args.rules, args.same_file)
            )
            for name, tool in tools.items()
        }
        stop = threading.Event()
        activity = []
        worker = threading.Thread(target=measure.observe, args=(stop, activity))
        worker.start()
        try:
            for i in range(args.count + 2):
                order = ["before", "after"] if i % 2 == 0 else ["after", "before"]
                for arm in order:
                    for row in update(apps[arm], i):
                        if i >= 2:
                            info["samples"].append(
                                dict(arm=arm, iteration=i - 2, **row)
                            )
        finally:
            stop.set()
            worker.join()
    for row in info["samples"]:
        row["host_busy_pct"] = measure.busy(activity, row.pop("start"), row.pop("end"))
    print(json.dumps(info, indent=2))


if __name__ == "__main__":
    main()
