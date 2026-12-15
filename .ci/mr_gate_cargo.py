"""Recover Cargo's structured source diagnostics from BotGate 1.4 raw event logs."""
from bisect import bisect_left
import json
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import subprocess


EVENT = re.compile(rb"\[event seq=(\d+) stream=(stdout|stderr) at=[^\]]+\]\r?\n")


def stdout_chunks(stream):
    # Each event contains bytes from a pipe read plus one framing newline. A
    # single compiler-message can span several stdout events interleaved with stderr.
    stdout = False
    previous = b""
    next_seq = 0
    for line in stream:
        marker = EVENT.fullmatch(line)
        footer = line.startswith(b"exit_code: ")
        if marker or footer:
            if stdout:
                yield previous.removesuffix(b"\n")
            if footer:
                return
            if int(marker[1]) != next_seq:
                raise ValueError("Cargo 原始日志事件不连续")
            next_seq += 1
            stdout = marker[2] == b"stdout"
            previous = b""
        elif stdout:
            if previous:
                yield previous
            previous = line
    raise ValueError("Cargo 原始日志缺少结束记录")


def cargo_events(stream):
    pending = bytearray()
    for chunk in stdout_chunks(stream):
        *lines, tail = chunk.split(b"\n")
        for line in lines:
            pending.extend(line)
            if pending.startswith(b"{"):
                yield json.loads(pending)
            pending.clear()
        pending.extend(tail)
    if pending.startswith(b"{"):
        yield json.loads(pending)


def workspace_path(name, root, manifest=None):
    path = Path(name)
    if path.is_absolute():
        if not path.is_relative_to(root):
            return None
        path = path.relative_to(root)
    if not path.parts or ".." in path.parts:
        return None
    if manifest and not (root / path).exists():
        package_source = (root / manifest).parent / path
        if package_source.is_relative_to(root) and package_source.is_file():
            return package_source.relative_to(root).as_posix()
    return path.as_posix()


class CargoSources:
    """Relate build.rs outputs to their producing workspace package."""

    def __init__(self, root, target):
        self.root = root
        self.target = target.absolute()
        self.real_target = self.target.resolve()
        self.output_owners = {}
        self.members = {}
        self.files = {}

    def build_script(self, event):
        package, directory = event.get("package_id"), event.get("out_dir")
        if not package or not directory:
            return
        out = self.root / directory
        if (out.name != "out" or ".." in out.parts or not out.is_relative_to(self.target)
                or "build" not in out.relative_to(self.target).parts[:-1]):
            return
        actual = out.resolve()
        if actual.is_relative_to(self.real_target):
            self.output_owners[out] = (package, str(actual))

    def source(self, name, manifest=None, package=None):
        path = Path(name)
        if ".." in path.parts:
            return None
        absolute = self.root / path
        # rustc can display a workspace-relative `target/...` even when the
        # two builds store their Cargo output in different managed locations.
        if not absolute.is_relative_to(self.target) and path.parts[:1] == ("target",):
            absolute = self.target.joinpath(*path.parts[1:])
        if not absolute.is_relative_to(self.target):
            return workspace_path(name, self.root, manifest)
        for parent in absolute.parents:
            record = self.output_owners.get(parent)
            if not record:
                continue
            owner, physical = record
            if owner not in self.members or (manifest is not None and package != owner):
                break
            relative = absolute.relative_to(parent).as_posix()
            logical = (self.members[owner] / "$OUT_DIR" / relative).as_posix()
            self.files.setdefault(logical, set()).add((physical, relative))
            return logical
        return None


def key(diagnostic):
    return tuple(diagnostic.get(field) for field in ("file", "line", "column", "code", "level", "message"))


def target_id(event, root):
    manifest = workspace_path(event.get("manifest_path") or "", root)
    target = event.get("target") or {}
    name, kind = target.get("name"), target.get("kind")
    if not manifest or not name or not kind:
        return None
    # Cargo package IDs contain the absolute checkout URL. The manifest and
    # named Cargo target stay comparable between the two isolated checkouts.
    return json.dumps([manifest, name, sorted(kind)], separators=(",", ":"))


def absence_observed(row, opposite_step):
    """Did Cargo check enough of the opposite tree to assert absence here?"""
    coverage = opposite_step.get("cargoCoverage")
    if coverage is None:
        return "cargoTargets" not in row
    if coverage["success"]:
        return True
    # A failed build doesn't emit artifacts for every selected package. The
    # same source diagnostic can have been observed in several targets.
    completed = coverage["completedTargets"]
    targets = row.get("cargoTargets") or []
    for target in targets:
        index = bisect_left(completed, target)
        if index == len(completed) or completed[index] != target:
            return False
    return bool(targets)


def artifact_complete(event, component, all_targets, variants):
    info = event["target"]
    files = [PurePosixPath(name.replace("\\", "/")) for name in event.get("filenames", [])]
    if component == "doc-check":
        # cargo doc also compiles dependency metadata. Only this target's
        # generated rustdoc index shows that its documentation was checked.
        index = ("doc", info["name"].replace("-", "_"), "index.html")
        return any(path.parts[-3:] == index for path in files)
    # check/clippy emit rmeta for checked units. A linked build script or
    # proc-macro dependency alone does not establish lint coverage.
    if not any(path.suffix == ".rmeta" for path in files):
        return False
    # --all-targets can run both a regular library/binary/example and its
    # unit-test harness. Seeing only one unit cannot establish absence.
    if all_targets and info.get("test", True) and set(info["kind"]) - {"test", "bench", "custom-build"}:
        variants.add((event.get("profile") or {}).get("test"))
        return {False, True}.issubset(variants)
    return True


def detailed_diagnostics(step, output, root, cargo_target=None):
    if "rawLog" not in step or not step["rawLog"]:
        return None
    raw = Path(step["rawLog"])
    if raw.parent.name != "logs":
        return None
    path = output / "logs" / raw.name
    if not path.resolve().is_relative_to(output.resolve()):
        return None
    diagnostics = {}
    sources = CargoSources(root, cargo_target or root / "target")
    success = None
    observed = set()
    completed = set()
    variants = {}
    all_targets = "--all-targets" in (step.get("command") or [])
    try:
        with path.open("rb") as stream:
            for event in cargo_events(stream):
                reason = event.get("reason")
                if reason == "build-script-executed":
                    sources.build_script(event)
                    continue
                if reason == "build-finished":
                    success = event.get("success")
                if reason not in ("compiler-artifact", "compiler-message"):
                    continue
                manifest = workspace_path(event.get("manifest_path") or "", root)
                if not manifest:
                    continue
                manifest = Path(manifest)
                package = event.get("package_id")
                # Workspace members have path package IDs. A registry crate
                # vendored into the checkout still owns external outputs.
                if package and package.startswith("path+"):
                    sources.members[package] = manifest.parent
                target = target_id(event, root)
                if target:
                    observed.add(target)
                if reason == "compiler-artifact":
                    if target and artifact_complete(event, step.get("component"), all_targets,
                                                    variants.setdefault(target, set())):
                        completed.add(target)
                    continue
                message = event["message"]
                if message["level"] not in ("warning", "error", "failure-note"):
                    continue
                for span in message["spans"]:
                    if not span["is_primary"]:
                        continue
                    source = sources.source(span["file_name"], manifest, package)
                    if not source:
                        continue
                    item = dict(file=source, line=span["line_start"], column=span["column_start"],
                                code=(message.get("code") or {}).get("code"), level=message["level"],
                                message=message["message"])
                    entry = diagnostics.setdefault(key(item), dict(item, cargoTargets=set()))
                    if message.get("rendered"):
                        entry.setdefault("rendered", message["rendered"])
                    if target:
                        entry["cargoTargets"].add(target)
    except (OSError, ValueError, KeyError, TypeError):
        return None
    if not isinstance(success, bool):
        return None
    # BotGate can fail a step for warnings even when Cargo checked every target.
    # Only Cargo's build-finished record and process outcome establish coverage;
    # the gate's diagnostic policy must not erase a completed compilation.
    success = (success and step.get("exitCode", 0) == 0
               and step.get("status", "passed") in ("passed", "failed")
               and step.get("failureClass") not in
               ("timeout", "tool-missing", "infra-blocked", "network-failure", "flaky"))
    step["cargoCoverage"] = {"success": success, "observedTargets": sorted(observed),
                            "completedTargets": sorted(completed)}
    for item in diagnostics.values():
        item["cargoTargets"] = sorted(item["cargoTargets"])
    # Cargo writes some diagnostics (e.g. workspace manifest warnings) only to
    # stderr. Keep BotGate's parsed versions alongside individual compiler findings.
    for item in step.get("diagnostics") or []:
        file = item.get("file")
        if not file and diagnostics and re.match(r"^(?:error: )?could not (?:compile|document)\b",
                                                 item.get("message") or ""):
            continue
        normalized = {**item, "file": sources.source(file) if file else file}
        if file and normalized["file"] is None:
            continue
        # BotGate adds the symbol to rustdoc's missing_docs text. Keep the
        # compiler record with its Cargo target coverage for the same location.
        if file and item.get("line") and item.get("code") == "missing_docs":
            plain = re.sub(r": `[^`]+`$", "", item.get("message") or "")
            if key({**normalized, "message": plain}) in diagnostics:
                continue
        diagnostics.setdefault(key(normalized), normalized)
    step["cargoGeneratedFiles"] = {logical: [{"root": directory, "path": file} for directory, file in sorted(paths)]
                                  for logical, paths in sources.files.items()}
    return list(diagnostics.values())


def workspace_doc_command(step, root):
    """Recognize BotGate's expansion of the entire workspace, retaining every other flag."""
    command = step.get("command") or []
    try:
        args = shlex.split(command) if isinstance(command, str) else list(command)
        if args[:2] != ["cargo", "doc"]:
            return None
        remainder, packages = args[:2], []
        index = 2
        while index < len(args):
            arg = args[index]
            if arg in ("-p", "--package"):
                index += 1
                packages.append(args[index])
            elif arg.startswith("--package="):
                packages.append(arg.partition("=")[2])
            elif arg in ("--", "--workspace", "--all", "--exclude", "--manifest-path") or arg.startswith(
                    ("--exclude=", "--manifest-path=")):
                return None
            else:
                remainder.append(arg)
            index += 1
        if not packages or len(set(packages)) != len(packages):
            return None
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked", "--offline"],
            cwd=root, stderr=subprocess.PIPE, timeout=30))
        members = set(metadata["workspace_members"])
        names = {p["name"] for p in metadata["packages"] if p["id"] in members}
        if len(names) != len(members) or set(packages) != names:
            return None
        return [*remainder, "--workspace"]
    except (OSError, ValueError, KeyError, IndexError, TypeError, subprocess.SubprocessError):
        return None


def enrich_reports(current, baseline, current_out, baseline_out, root, base_root, baseline_target=None,
                   *, workspace=False):
    """Compare equivalent evidence on both sides, retaining native diagnostics on other steps."""
    for report in (current, baseline):
        for step in report.get("steps", []):
            step.pop("cargoGeneratedFiles", None)
            step.pop("cargoWorkspaceCommand", None)
    target = root / (os.environ.get("CARGO_TARGET_DIR") or "target")
    old_steps = {s["name"]: s for s in baseline.get("steps", []) if s.get("phase") == "run"}
    for step in current.get("steps", []):
        if step.get("phase") != "run" or step.get("component") not in ("check", "clippy", "doc-check"):
            continue
        other = old_steps.get(step["name"])
        if other is None:
            continue
        if workspace and step.get("component") == other.get("component") == "doc-check":
            # The pr profile expands workspace docs to -p for every member. Adding
            # a crate changes that spelling, although both runs still check all
            # of their own workspace. Verify the expansion against each checkout.
            now_command = workspace_doc_command(step, root)
            old_command = workspace_doc_command(other, base_root)
            if now_command is not None and old_command is not None:
                step["cargoWorkspaceCommand"] = now_command
                other["cargoWorkspaceCommand"] = old_command
        if not any(s.get("rawLog") or "--message-format=json" in str(s.get("command", ""))
                   for s in (step, other)):
            continue
        now = detailed_diagnostics(step, current_out, root, target)
        old = detailed_diagnostics(other, baseline_out, base_root, baseline_target)
        if now is not None:
            step["diagnostics"] = now
        if old is not None:
            other["diagnostics"] = old
        if now is None or old is None:
            step["comparisonUnavailable"] = "无法取得两侧完整的 Cargo 编译诊断日志。"
