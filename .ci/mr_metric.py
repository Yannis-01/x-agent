"""Compare whole-workspace BotMetric results against the actual Jenkins pre-merge base."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def checked(args, cwd, env=None):
    return subprocess.run(args, cwd=cwd, env=env, check=True)


def check_report(root, output):
    # Exit 1 means the check found blocking findings; the report is still usable.
    rc = subprocess.run(["bot-metric", "check", "--manifest-path", "Cargo.toml",
                         "--config", "bot-metric.toml", "--format", "json", "--output", output],
                        cwd=root).returncode
    report = read_json(output)
    if rc not in (0, 1) or report.get("status") != "complete":
        raise ValueError(f"BotMetric 全仓分析不完整（退出码 {rc}，状态 {report.get('status')}）")
    return report, rc


def checkout_base(root, base, sha):
    # A local clone reads existing objects without writing to the live index or its worktree list.
    checked(["git", "clone", "--quiet", "--shared", "--no-checkout", "--", root, base], root)
    checked(["git", "checkout", "--quiet", "--detach", sha], base)
    # The Rust SDK is generated before the live check. Generate the matching SDK from the base.
    # Keep cargo run's build products on the managed workspace disk instead of the sandbox tmpfs.
    cargo_target = Path(os.environ.get("CARGO_TARGET_DIR") or "target")
    env = {**os.environ, "CARGO_TARGET_DIR": str((root / cargo_target).resolve())}
    for script in ("scripts/export_openapi.py", "scripts/generate_rust_sdk.py"):
        if (base / script).is_file():
            checked([sys.executable, "-B", script], base, env)


def match_findings(report, keys, root):
    """Attach readable diagnostics to BotMetric's native baseline identity strings."""
    packages = sorted(((Path(p["manifest_path"]).parent, p["name"]) for p in report["input"]["packages"]),
                      key=lambda pair: len(pair[0].parts), reverse=True)

    def location(path):
        path = Path(path)
        for directory, package in packages:
            if path.is_relative_to(directory):
                return package, path.relative_to(directory).as_posix()
        return "standalone", path.as_posix()

    def relative(path):
        path = Path(path)
        return path.relative_to(root).as_posix() if path.is_relative_to(root) else path.as_posix()

    groups = {}
    for key in keys:
        obj = json.loads(key)
        physical = obj["location_kind"] in ("source_span", "file", "directory")
        signature = (obj["rule"], obj["subject"], obj["location_kind"],
                     (obj["package"], obj["path"]) if physical else None,
                     tuple((r["path"], r["location_kind"], tuple(r["span"] or ())) for r in obj["related_locations"]))
        groups.setdefault(signature, []).append((key, obj["owners"]))
    matched = {}
    for finding in report["findings"]:
        related = []
        for loc in finding.get("related_locations", []):
            span = loc.get("span")
            related.append((location(loc["path"])[1], loc["location_kind"],
                            (span["start_byte"], span["end_byte"]) if span else ()))
        signature = (finding["rule_id"], finding["stable_subject"], finding["location_kind"],
                     location(finding["path"]) if finding.get("path") else None, tuple(related))
        candidates = groups.get(signature, [])
        if finding.get("view"):
            candidates = [(key, owners) for key, owners in candidates if owners == [finding["view"]]]
        if len(candidates) != 1:
            raise ValueError("BotMetric 的发现条目无法与基线标识唯一匹配")
        key = candidates[0][0]
        # Native baseline comparison counts unique identities, including when views overlap.
        finding = dict(finding)
        if finding.get("path"):
            finding["path"] = relative(finding["path"])
        if finding.get("related_locations"):
            finding["related_locations"] = [dict(r, path=relative(r["path"])) for r in finding["related_locations"]]
        matched.setdefault(key, finding)
    if set(matched) != keys:
        raise ValueError("BotMetric 报告未包含基线比较中的所有发现条目")
    return matched


def compare(root, base, sha, temp, current):
    baseline = temp / "baseline.json"
    checked(["bot-metric", "baseline", "create", "Cargo.toml", "--config", "bot-metric.toml",
             "--output", baseline], base)
    diff = json.loads(subprocess.check_output(["bot-metric", "baseline", "compare", "Cargo.toml",
                          "--config", "bot-metric.toml", "--baseline", baseline, "--format", "json"], cwd=root))
    previous = set(read_json(baseline)["findings"])
    added, resolved = set(diff["added_findings"]), set(diff["resolved_findings"])
    existing = previous - resolved
    current_map = match_findings(current, existing | added, root)
    old_map = {}
    if resolved:
        old_report, _ = check_report(base, temp / "base-report.json")
        old_map = match_findings(old_report, previous, base)
    return {"status": "compared", "base_sha": sha, "metric_deltas": diff["metric_deltas"],
            "added_findings": [current_map[k] for k in sorted(added)],
            "existing_findings": [current_map[k] for k in sorted(existing)],
            "resolved_findings": [old_map[k] for k in sorted(resolved)]}


def run(root, output, prepared_base=None):
    output.mkdir(parents=True, exist_ok=True)
    sha = None
    rc = 2
    try:
        current, rc = check_report(root, output / "metric.json")
        # Jenkins checks out its selected master commit as HEAD, then merges the MR with --no-commit.
        sha = subprocess.check_output(["git", "rev-parse", "--verify", "HEAD^{commit}"], cwd=root, text=True).strip()
        with tempfile.TemporaryDirectory(prefix="mr-metric-") as td:
            temp = Path(td).resolve()
            if prepared_base is None:
                base = temp / "base"
                checkout_base(root, base, sha)
            else:
                base = prepared_base(sha)
            comparison = compare(root, base, sha, temp, current)
    except (OSError, subprocess.CalledProcessError, KeyError, TypeError, ValueError) as error:
        if isinstance(error, subprocess.CalledProcessError):
            command = [Path(error.cmd[0]).name, *error.cmd[1:3]]
            reason = f"{' '.join(map(str, command))} 退出码 {error.returncode}，详见构建日志"
        elif isinstance(error, OSError):
            reason = f"无法读取比较所需的工具或文件（{error.strerror}）"
        else:
            reason = str(error)
        comparison = {"status": "unavailable", "base_sha": sha, "reason": reason}
        print(f"[BotMetric] 未完成基线比较：{reason}", file=sys.stderr)
    (output / "metric-comparison.json").write_text(json.dumps(comparison, ensure_ascii=False), encoding="utf-8")
    return rc


if __name__ == "__main__":
    sys.exit(run(Path.cwd(), Path(sys.argv[1]).resolve()))
