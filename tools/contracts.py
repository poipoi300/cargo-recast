"""Check the gate registry, build entry points and workspace boundaries."""

import json
import subprocess
import tomllib
from pathlib import Path

import yaml


def load(name):
    return Path(name).read_text(encoding="utf-8")


def check_gates():
    cfg = yaml.safe_load(load(".pre-commit-config.yaml"))
    public, local = cfg["repos"]
    manifest = tomllib.loads(load("forge.project.toml"))
    ci = yaml.safe_load(load(".github/workflows/ci.yml"))["jobs"]["gates"]
    rev = public["rev"]
    assert rev == manifest["forge"]["template_revision"]
    assert ci["uses"] == f"poipoi300/forge/.github/workflows/gates.yml@{rev}"
    assert ci["with"]["rust"] and ci["with"]["scanners"]
    # install-action falls back to cargo-binstall for cargo-deny on Windows, and
    # that installer needs unzip, which the Git Bash on the runner lacks.
    assert "unzip" in ci["with"]["choco-packages"].split()
    hooks = public["hooks"] + local["hooks"]
    registry = {item["id"]: item for item in manifest["checks"]}
    assert len(hooks) == len(registry) == len(manifest["checks"])
    for hook in hooks:
        name = hook["id"]
        stage = (
            "push"
            if name in {"gitleaks", "osv-scanner", "semgrep", "tests-and-diff-coverage"}
            else "commit"
        )
        if hook in local["hooks"]:
            (encoded,) = hook.get("stages", cfg["default_stages"])
            stage = encoded.removeprefix("pre-")
        assert registry[name]["stage"] == stage
        assert registry[name]["argv"] == [
            "uv",
            "run",
            "--locked",
            "pre-commit",
            "run",
            name,
            "--hook-stage",
            f"pre-{stage}",
            "--all-files",
        ]
    assert any(
        h["id"] == "tests-and-diff-coverage" and h["args"] == ["--rust"] for h in hooks
    )


def check_boundaries():
    result = subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--no-deps"]
    )
    packages = json.loads(result)["packages"]
    allowed = {
        "cargo-recast": {"recast-core"},
        "recast-core": set(),
        "recast-state": set(),
    }
    assert {p["name"] for p in packages} == allowed.keys()
    for package in packages:
        direct = {d["name"] for d in package["dependencies"] if d["name"] in allowed}
        assert direct == allowed[package["name"]]
        if package["name"] == "recast-state":
            assert not package["dependencies"]


if __name__ == "__main__":
    check_gates()
    check_boundaries()
