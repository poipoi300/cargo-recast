"""Time actual changed output in the demo. Run on Linux after a release build.

    python3 tools/measure.py > timings.json

Uses throwaway projects, no network, two warmups and counterbalanced pairs.
A wrong label, skipped build, failed command or changed live PID fails the run.
"""

import argparse
import hashlib
import json
import os
import platform
import resource
import selectors
import shutil
import subprocess
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TOOL = ROOT / "target/release/cargo-recast"
EXAMPLE = ROOT / "examples/dashboard"
TICKS = os.sysconf("SC_CLK_TCK")
CARGO = ["cargo", "run", "--offline", "--locked", "--quiet", "--", "--once"]


def binary_id(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def fixture(path, rules, same_file=False):
    shutil.copytree(EXAMPLE / "src", path / "src")
    shutil.copy(EXAMPLE / "Cargo.lock", path)
    text = (EXAMPLE / "Cargo.toml").read_text()
    text = text.replace("../../crates/recast-state", str(ROOT / "crates/recast-state"))
    (path / "Cargo.toml").write_text(text + "\n[profile.dev]\ndebug = false\n")
    if not rules:
        return
    items = [
        f"fn rule{i}(x:u64)->u64 {{ x.wrapping_mul({2 * i + 1}).rotate_left({i % 63}) }}"
        for i in range(rules)
    ]
    items.append("pub fn calculate(x:u64)->u64 { let mut y=x;")
    items.extend(f"y=rule{i}(y);" for i in range(rules))
    items.append("y }")
    module = "view" if same_file else "rules"
    with (path / "src" / f"{module}.rs").open("a") as target:
        if same_file:
            target.write("\n")
        target.write("\n".join(items))
    main = path / "src/main.rs"
    text = main.read_text()
    if not same_file:
        text = text.replace("mod view;", "mod view;\nmod rules;")
    text = text.replace(
        "let session =",
        f"std::hint::black_box({module}::calculate(17));\n    let session =",
    )
    main.write_text(text)


def execute(path, command):
    return subprocess.check_output(command, cwd=path, text=True, timeout=90).strip()


def read_frame(proc):
    with selectors.DefaultSelector() as events:
        events.register(proc.stdout, selectors.EVENT_READ)
        if not events.select(timeout=30):
            raise TimeoutError("the live application produced no frame")
        frame = proc.stdout.readline().decode().strip()
        if not frame:
            raise RuntimeError(f"application ended with {proc.poll()}")
        return frame


def receipt(directory, number):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        report = json.loads((directory / "status.json").read_bytes())
        if report["error"]:
            raise RuntimeError(report)
        if report["loaded"] == number and report["functions"] == ["view::title"]:
            return report["elapsed_ms"]
        time.sleep(0.001)
    raise TimeoutError("the watcher did not confirm the exact changed function")


def process_cpu(pid):
    # Include reaped rustc and linker children. Linux exports these in ticks.
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return sum(map(int, fields[11:15])) * 1000 / TICKS


def child_cpu():
    record = resource.getrusage(resource.RUSAGE_CHILDREN)
    return 1000 * (record.ru_utime + record.ru_stime)


def observe(stop, activity):
    while not stop.is_set():
        values = list(
            map(int, Path("/proc/stat").read_text().splitlines()[0].split()[1:9])
        )
        activity.append(
            (time.monotonic(), sum(values), sum(values) - values[3] - values[4])
        )
        stop.wait(0.01)


def busy(activity, start, end):
    first = min(activity, key=lambda row: abs(row[0] - start))
    last = min(activity, key=lambda row: abs(row[0] - end))
    return round(100 * (last[2] - first[2]) / max(1, last[1] - first[1]), 1)


def run(root, rules, count, same_file=False):
    live, normal = root / "live", root / "normal"
    for path in (live, normal):
        fixture(path, rules, same_file)
    original = (live / "src/view.rs").read_text()
    baseline = execute(normal, CARGO).split("  pid=")[0]
    samples = []
    with subprocess.Popen(
        [TOOL, "--offline", "--locked"],
        cwd=live,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as proc:
        try:
            first = read_frame(proc)
            initial, pid = first.rsplit("  pid=", 1)
            assert initial == baseline and initial.startswith("Sound ")
            cache = live / "target/recast"
            directory = cache / json.loads((cache / "current").read_bytes())
            for iteration in range(count + 2):
                label = f"edit{iteration:04d}"
                expected = baseline.replace("Sound", label)
                turns = ["live", "cargo"] if iteration % 2 == 0 else ["cargo", "live"]
                for arm in turns:
                    path = live if arm == "live" else normal
                    target = path / "src/view.rs"
                    staging = path / "src/next.tmp"
                    staging.write_text(original.replace("Sound", label))
                    if arm == "live":
                        cpu_before = process_cpu(proc.pid) + process_cpu(int(pid))
                    else:
                        cpu_before = child_cpu()
                    start = time.monotonic()
                    staging.replace(target)
                    if arm == "live":
                        output = read_frame(proc)
                    else:
                        output = execute(normal, CARGO)
                    end = time.monotonic()
                    value, running = output.rsplit("  pid=", 1)
                    assert value == expected, output
                    compile_ms = None
                    if arm == "live":
                        assert running == pid
                        compile_ms = receipt(directory, iteration + 1)
                        cpu = process_cpu(proc.pid) + process_cpu(int(pid)) - cpu_before
                    else:
                        cpu = child_cpu() - cpu_before
                    if iteration >= 2:
                        samples.append(
                            {
                                "arm": arm,
                                "iteration": iteration - 2,
                                "start": start,
                                "end": end,
                                "elapsed_ms": 1000 * (end - start),
                                "cpu_ms": cpu,
                                "prepare_and_load_ms": compile_ms,
                            }
                        )
            proc.stdin.write(b"walk 9\nvolume 81\n")
            proc.stdin.flush()
            frame = read_frame(proc)
            if "volume=81" not in frame:
                frame = read_frame(proc)
            assert (
                "x=49" in frame
                and "volume=81" in frame
                and frame.endswith(f"pid={pid}")
            )
            for i in range(count + 2):
                before = child_cpu()
                start = time.monotonic()
                result = execute(
                    live, [TOOL, "preview", "--from-live", "--", "walk 2", "volume 5"]
                )
                end = time.monotonic()
                cpu = child_cpu() - before
                assert (
                    "x=51" in result
                    and "volume=5 " in result
                    and not result.endswith(f"pid={pid}")
                )
                assert result.startswith(label)
                if i >= 2:
                    samples.append(
                        {
                            "arm": "preview",
                            "iteration": i - 2,
                            "start": start,
                            "end": end,
                            "elapsed_ms": 1000 * (end - start),
                            "cpu_ms": cpu,
                        }
                    )
            proc.stdin.write(b"walk 1\n")
            proc.stdin.flush()
            frame = read_frame(proc)
            assert (
                "x=50" in frame
                and "volume=81" in frame
                and frame.endswith(f"pid={pid}")
            )
        finally:
            if proc.poll() is None:
                proc.stdin.write(b"quit\n")
                proc.stdin.flush()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.terminate()
        assert proc.returncode == 0
    assert not directory.exists(), directory
    return samples


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--count", type=int, default=16)
    parser.add_argument("--rules", type=int, nargs="+", default=[0, 800])
    parser.add_argument(
        "--same-file",
        action="store_true",
        help="Put all generated functions in the file being edited",
    )
    args = parser.parse_args()
    assert 1 <= args.count <= 500
    os.environ.pop("CARGO_TARGET_DIR", None)
    os.environ["RUSTUP_TOOLCHAIN"] = execute(
        ROOT, ["rustup", "show", "active-toolchain"]
    ).split()[0]
    stop = threading.Event()
    activity = []
    worker = threading.Thread(target=observe, args=(stop, activity))
    result = {
        "rustc": execute(ROOT, ["rustc", "--version"]),
        "binary_sha256": binary_id(TOOL),
        "same_file": args.same_file,
        "platform": platform.platform(),
        "tick_ms": 1000 / TICKS,
        "logical_cpus": os.cpu_count(),
        "cases": [],
    }
    worker.start()
    try:
        for rules in args.rules:
            with tempfile.TemporaryDirectory() as tmp:
                samples = run(Path(tmp), rules, args.count, args.same_file)
                for row in samples:
                    row["host_busy_pct"] = busy(
                        activity, row.pop("start"), row.pop("end")
                    )
                result["cases"].append({"extra_rules": rules, "samples": samples})
    finally:
        stop.set()
        worker.join()
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
