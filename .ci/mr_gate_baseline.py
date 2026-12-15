"""Collect a like-for-like BotGate report from the pinned MR target."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import mr_gate
import mr_metric
from mr_gate_cargo import enrich_reports
from mr_gate_diff import compare_reports


@contextmanager
def baseline_directory():
    # Jenkins gives every sandbox a private /tmp. A stable checkout path also
    # keeps cached Cargo diagnostics valid on later builds on the same node.
    path = Path(tempfile.gettempdir()) / "core-mr-quality-base"
    try:
        path.mkdir(mode=0o700)
    except FileExistsError:
        # Two local test runs can share /tmp; never reuse another run's source.
        with tempfile.TemporaryDirectory(prefix="core-mr-quality-base-") as directory:
            yield Path(directory)
    else:
        try:
            yield path
        finally:
            shutil.rmtree(path)


def gate_report(output):
    report = mr_metric.read_json(output / "report.json")
    if (not isinstance(report, dict) or not isinstance(report.get("steps"), list)
            or not all(isinstance(step, dict) for step in report["steps"])):
        raise ValueError("BotGate 报告格式异常")
    return report


def baseline_report(root, base, profile, output, current_rc, sha):
    if current_rc not in (0, 1):
        raise ValueError(f"BotGate 当前扫描异常退出（退出码 {current_rc}）")
    current = gate_report(output)
    scope = mr_metric.read_json(output / "gate-scope.json")
    packages = scope["packages"]
    if (not isinstance(packages, list) or not all(isinstance(p, str) and p for p in packages)
            or scope["mode"] != ("packages" if packages else "workspace")):
        raise ValueError("无法确定当前扫描使用的包范围")

    # Different check policies cannot establish whether a code diagnostic is new.
    policies = ["bot-gate.toml", "clippy.toml", ".clippy.toml", "rustfmt.toml", ".rustfmt.toml",
                "rust-toolchain", "rust-toolchain.toml", ".cargo/config", ".cargo/config.toml"]
    changed = subprocess.check_output(["git", "diff", "--cached", "--name-only", "-z", sha, "--",
                                       *[":(glob)**/" + policy for policy in policies]], cwd=root)
    if changed:
        raise ValueError("本次变更修改了 BotGate 或 Rust 检查配置，两侧规则不同")

    report_dir = base / ".botgate"
    if report_dir.exists():
        raise ValueError("基线检出已含 BotGate 输出目录，无法确认报告属于本次扫描")
    # The cache rotates with the existing target cache and is separate from the
    # MR's check/clippy/doc outputs. Never reuse a previous diagnostic report.
    target = (root / (os.environ.get("CARGO_TARGET_DIR") or "target")).resolve() / "mr-gate-baseline"
    args = mr_gate.gate_command(["run", profile, "--out-dir", report_dir, "--locked", "--strict-artifacts"], packages)
    print(f"[BotGate] checking base {sha} ({', '.join(packages) or 'full workspace'})", flush=True)
    rc = subprocess.run(args, cwd=base, env={**mr_gate.gate_environment(), "CARGO_TARGET_DIR": str(target)}).returncode
    if rc not in (0, 1):
        raise ValueError(f"BotGate 基线扫描异常退出（退出码 {rc}）")
    baseline = gate_report(report_dir)
    enrich_reports(current, baseline, output, report_dir, root, base, target, workspace=not packages)
    return compare_reports(current, baseline, root, base, sha)


def run(root, output, profile, current_rc, metric_available):
    sha = None
    try:
        with baseline_directory() as directory:
            base = directory / "source"
            preparation_error = None
            try:
                sha = subprocess.check_output(["git", "rev-parse", "--verify", "HEAD^{commit}"],
                                              cwd=root, text=True).strip()
                mr_metric.checkout_base(root, base, sha)
            except (OSError, ValueError, subprocess.CalledProcessError) as exc:
                preparation_error = exc

            def prepare(pinned):
                if preparation_error is not None:
                    raise preparation_error
                if sha != pinned:
                    raise ValueError("构建基线在检查过程中发生变化")
                return base

            # Read Metric before running custom Gate tasks in the baseline
            # checkout. Both tools share the same commit and generated SDK.
            if metric_available:
                mr_metric.run(root, output, prepared_base=prepare)
            result = baseline_report(root, prepare(sha), profile, output, current_rc, sha)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.CalledProcessError) as exc:
        if isinstance(exc, subprocess.CalledProcessError):
            reason = f"{Path(exc.cmd[0]).name} 退出码 {exc.returncode}，详见构建日志"
        elif isinstance(exc, OSError):
            reason = f"无法读取基线所需的工具或报告（{exc.strerror}）"
        else:
            reason = str(exc)
        result = {"status": "unavailable", "base_sha": sha, "reason": reason}
        print(f"[BotGate] 未完成基线比较：{reason}", file=sys.stderr)
    output.mkdir(parents=True, exist_ok=True)
    (output / "gate-comparison.json").write_text(json.dumps(result, ensure_ascii=False), encoding="utf-8")
    return result


if __name__ == "__main__":
    run(Path.cwd(), Path(sys.argv[1]).resolve(), sys.argv[2], int(sys.argv[3]), int(sys.argv[4]) == 0)
