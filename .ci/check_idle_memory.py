#!/usr/bin/env python3
"""Unpack the freshly built linux-x64 ZIP, launch real TUI in tmux, sample idle memory & capture screenshots."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
import zipfile

STABILIZE_SEC = 8.0
SAMPLE_COUNT = 5
SAMPLE_INTERVAL_SEC = 1.0
STARTUP_TIMEOUT_SEC = 30.0
TERM_COLS = 120
TERM_ROWS = 40


def _read_children(pid):
    kids = []
    task_dir = Path(f"/proc/{pid}/task")
    if not task_dir.is_dir():
        return kids
    for t in task_dir.iterdir():
        cf = t / "children"
        try:
            for tok in cf.read_text(encoding="ascii").split():
                if tok.isdigit():
                    kids.append(int(tok))
        except OSError:
            pass
    return kids


def _walk_tree(root_pid):
    seen, stack = [], [root_pid]
    while stack:
        pid = stack.pop(0)
        if pid in seen or not Path(f"/proc/{pid}").is_dir():
            continue
        seen.append(pid)
        stack.extend(_read_children(pid))
    return seen


def _read_cmdline(pid):
    try:
        raw = Path(f"/proc/{pid}/cmdline").read_bytes()
        return raw.replace(b"\x00", b" ").decode("utf-8", errors="replace").strip()
    except OSError:
        return ""


def _collect_app_pids(root_pid, app_dir):
    """Collect process tree under root_pid plus any daemonized/reparented app processes."""
    ordered = []
    seen = set()
    if root_pid:
        for pid in _walk_tree(root_pid):
            if pid not in seen:
                seen.add(pid)
                ordered.append(pid)
    marker = str(app_dir)
    proc_root = Path("/proc")
    if proc_root.is_dir():
        for entry in sorted(proc_root.iterdir(), key=lambda p: int(p.name) if p.name.isdigit() else 0):
            if not entry.name.isdigit():
                continue
            pid = int(entry.name)
            if pid in seen:
                continue
            if marker and marker in _read_cmdline(pid):
                seen.add(pid)
                ordered.append(pid)
    return ordered


def _proc_name(pid):
    try:
        return Path(f"/proc/{pid}/comm").read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return ""


def _proc_identity(name, cmdline):
    if name == "codeagent":
        if "resident-run" in cmdline:
            return "codeagent (resident)", "Core Daemon"
        return "codeagent", "CLI Launcher"
    if name == "codeagent-tui":
        return "codeagent-tui", "TUI"
    return name, name


def _sample_pid(pid):
    name = _proc_name(pid)
    if not name:
        return None
    cmdline = _read_cmdline(pid)
    smaps = {}
    try:
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text(encoding="utf-8", errors="replace").splitlines():
            if ":" in line:
                k, v = line.split(":", 1)
                parts = v.strip().split()
                if parts and parts[0].isdigit():
                    smaps[k.strip()] = int(parts[0])  # KiB
    except OSError:
        return None

    status = {}
    try:
        for line in Path(f"/proc/{pid}/status").read_text(encoding="utf-8", errors="replace").splitlines():
            if ":" in line:
                k, v = line.split(":", 1)
                parts = v.strip().split()
                if parts and parts[0].isdigit():
                    status[k.strip()] = int(parts[0])
    except OSError:
        pass

    pss_kib = smaps.get("Pss", 0) + smaps.get("SwapPss", 0)
    rss_kib = smaps.get("Rss", status.get("VmRSS", 0))
    hwm_kib = status.get("VmHWM", rss_kib)
    priv_kib = smaps.get("Private_Dirty", 0)
    key, role = _proc_identity(name, cmdline)
    return {
        "pid": pid,
        "name": name,
        "key": key,
        "role": role,
        "pss_mib": pss_kib / 1024.0,
        "rss_mib": rss_kib / 1024.0,
        "hwm_mib": hwm_kib / 1024.0,
        "private_dirty_mib": priv_kib / 1024.0,
        "threads": status.get("Threads", 1),
    }


def _render_screenshots(ansi_text, plain_text, out_dir):
    (out_dir / "screen.txt").write_text(plain_text, encoding="utf-8")
    (out_dir / "screen.ansi").write_text(ansi_text, encoding="utf-8")
    svg_path = out_dir / "tui-screenshot.svg"
    png_path = out_dir / "tui-screenshot.png"
    try:
        from rich.console import Console
        from rich.text import Text
        console = Console(record=True, width=TERM_COLS, force_terminal=True, color_system="truecolor")
        console.print(Text.from_ansi(ansi_text), end="")
        console.save_svg(str(svg_path), title="CodeAgent TUI (Idle Snapshot)")
        if shutil.which("rsvg-convert"):
            subprocess.run(["rsvg-convert", "-o", str(png_path), str(svg_path)], check=False, timeout=15)
    except Exception as exc:
        print(f"[idle-memory] warning: color screenshot skipped ({exc})", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zip-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--max-pss-mib", type=float, default=0.0)
    parser.add_argument("--max-hwm-mib", type=float, default=0.0)
    args = parser.parse_args()

    args.output.mkdir(parents=True, exist_ok=True)
    zips = sorted(args.zip_dir.glob("codeagent-*-linux-x64.zip"))
    if len(zips) != 1:
        sys.exit(f"Expected exactly 1 linux-x64 ZIP in {args.zip_dir}, found {len(zips)}")
    zip_path = zips[0]
    with zip_path.open("rb") as fh:
        zip_sha = hashlib.file_digest(fh, "sha256").hexdigest()

    report = {
        "passed": False,
        "zip_name": zip_path.name,
        "zip_sha256": zip_sha,
        "tui_ref": os.environ.get("CI_TUI_REF", ""),
        "tui_sha": os.environ.get("CI_TUI_SHA", ""),
        "samples": SAMPLE_COUNT,
        "processes": [],
        "total": {},
        "error": "",
    }

    if not shutil.which("tmux"):
        report["error"] = "tmux is not installed in sandbox"
        (args.output / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
        sys.exit(report["error"])

    sock = f"ci-mem-{os.getpid()}"
    session = "codeagent"

    with tempfile.TemporaryDirectory(prefix="ci-memcheck-") as td:
        base = Path(td)
        tmux_tmp = base / "tmux-tmp"
        tmux_tmp.mkdir()
        app = base / "app"
        home = base / "home"
        work = base / "work"
        app.mkdir()
        home.mkdir()
        work.mkdir()

        env = {
            "PATH": "/usr/local/bin:/usr/bin:/bin",
            "SHELL": "/bin/bash",
            "HOME": str(home),
            "TMUX_TMPDIR": str(tmux_tmp),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_DATA_HOME": str(home / ".local/share"),
            "XDG_STATE_HOME": str(home / ".local/state"),
            "XDG_CACHE_HOME": str(home / ".cache"),
            "TERM": "xterm-256color",
            "COLORTERM": "truecolor",
            "LANG": "C.UTF-8",
            "LC_ALL": "C.UTF-8",
        }

        def tmux(*targs, check=True):
            return subprocess.run(
                ["tmux", "-L", sock, *targs],
                env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=check,
            )

        with zipfile.ZipFile(zip_path) as zf:
            zf.extractall(app)
        entry = app / "bin" / "codeagent"
        tui_bin = app / "bin" / "tui" / "codeagent-tui"
        for p in (entry, tui_bin):
            if not p.is_file():
                report["error"] = f"ZIP missing {p.relative_to(app)}"
                (args.output / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
                sys.exit(report["error"])
            os.chmod(p, 0o755)

        started = time.monotonic()
        root_pid = None
        try:
            subprocess.run(
                [
                    "tmux", "-L", sock, "new-session", "-d", "-s", session,
                    "-x", str(TERM_COLS), "-y", str(TERM_ROWS), "-c", str(work), str(entry),
                    ";", "set-option", "-t", session, "remain-on-exit", "on",
                ],
                env=env, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            )
            pane_pid_out = tmux("list-panes", "-t", session, "-F", "#{pane_pid}").stdout.strip()
            root_pid = int(pane_pid_out.splitlines()[0])

            # Wait until both codeagent and codeagent-tui are alive and screen has rendered content.
            deadline = started + STARTUP_TIMEOUT_SEC
            ready_ms = None
            premature_error = None
            while time.monotonic() < deadline:
                pane_dead = tmux("list-panes", "-t", session, "-F", "#{pane_dead}", check=False).stdout.strip()
                if pane_dead != "0":
                    dead_status = tmux("list-panes", "-t", session, "-F", "#{pane_dead_status}", check=False).stdout.strip()
                    premature_error = f"codeagent exited prematurely (status {dead_status or 'unknown'})"
                    break
                pids = _collect_app_pids(root_pid, app)
                names = {_proc_name(p) for p in pids}
                plain = tmux("capture-pane", "-t", session, "-p", check=False).stdout
                if "codeagent-tui" in names and len(plain.strip()) >= 20:
                    ready_ms = round((time.monotonic() - started) * 1000)
                    break
                time.sleep(0.2)

            if ready_ms is None:
                plain = tmux("capture-pane", "-t", session, "-p", check=False).stdout
                ansi = tmux("capture-pane", "-t", session, "-p", "-e", check=False).stdout
                _render_screenshots(ansi, plain, args.output)
                report["error"] = premature_error or f"TUI did not become ready within {int(STARTUP_TIMEOUT_SEC)}s"
                (args.output / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
                sys.exit(report["error"])

            report["startup_ms"] = ready_ms

            # Stabilize idle state
            stab_end = time.monotonic() + STABILIZE_SEC
            while time.monotonic() < stab_end:
                if tmux("list-panes", "-t", session, "-F", "#{pane_dead}", check=False).stdout.strip() != "0":
                    raise RuntimeError("codeagent exited prematurely during stabilize window")
                time.sleep(0.5)

            # Sample process tree
            samples_by_key = {}
            roles_by_key = {}
            totals = {"pss": [], "rss": [], "hwm": []}
            for idx in range(SAMPLE_COUNT):
                pids = _collect_app_pids(root_pid, app)
                snap = [s for p in pids if (s := _sample_pid(p)) is not None]
                names = {s["name"] for s in snap}
                if "codeagent-tui" not in names:
                    raise RuntimeError("codeagent-tui exited during sampling")
                totals["pss"].append(sum(s["pss_mib"] for s in snap))
                totals["rss"].append(sum(s["rss_mib"] for s in snap))
                totals["hwm"].append(sum(s["hwm_mib"] for s in snap))
                per_sample_by_key = {}
                for s in snap:
                    key = s["key"]
                    roles_by_key[key] = s["role"]
                    agg = per_sample_by_key.setdefault(key, {"pss": 0.0, "rss": 0.0, "hwm": 0.0})
                    agg["pss"] += s["pss_mib"]
                    agg["rss"] += s["rss_mib"]
                    agg["hwm"] += s["hwm_mib"]
                for key, agg in per_sample_by_key.items():
                    bucket = samples_by_key.setdefault(key, {"pss": [], "rss": [], "hwm": []})
                    bucket["pss"].append(agg["pss"])
                    bucket["rss"].append(agg["rss"])
                    bucket["hwm"].append(agg["hwm"])
                if idx + 1 < SAMPLE_COUNT:
                    time.sleep(SAMPLE_INTERVAL_SEC)

            # Capture screenshots while idle and rendered
            plain = tmux("capture-pane", "-t", session, "-p", check=False).stdout
            ansi = tmux("capture-pane", "-t", session, "-p", "-e", check=False).stdout
            _render_screenshots(ansi, plain, args.output)

            # Verify graceful shutdown across both tmux pane tree and daemonized app processes
            for p in reversed(_collect_app_pids(root_pid, app)):
                try:
                    os.kill(p, signal.SIGTERM)
                except OSError:
                    pass
            exited_cleanly = False
            for _ in range(25):
                if not _collect_app_pids(root_pid, app):
                    exited_cleanly = True
                    break
                time.sleep(0.2)

            priority = {"codeagent (resident)": 0, "codeagent": 1, "codeagent-tui": 2}
            proc_rows = []
            for pkey in sorted(samples_by_key, key=lambda k: (priority.get(k, 3), k)):
                b = samples_by_key[pkey]
                proc_rows.append({
                    "name": pkey,
                    "role": roles_by_key.get(pkey, pkey),
                    "pss_mib": round(statistics.median(b["pss"]), 2),
                    "rss_mib": round(statistics.median(b["rss"]), 2),
                    "hwm_mib": round(max(b["hwm"]), 2),
                    "status": "正常存活 · 优雅退出" if exited_cleanly else "正常存活 · 强制清理",
                })

            total_pss = round(statistics.median(totals["pss"]), 2)
            total_rss = round(statistics.median(totals["rss"]), 2)
            total_hwm = round(max(totals["hwm"]), 2)
            report["processes"] = proc_rows
            report["total"] = {"pss_mib": total_pss, "rss_mib": total_rss, "hwm_mib": total_hwm}

            if args.max_pss_mib > 0 and total_pss > args.max_pss_mib:
                report["error"] = f"Idle PSS {total_pss:.1f} MiB exceeded limit {args.max_pss_mib:.1f} MiB"
            elif args.max_hwm_mib > 0 and total_hwm > args.max_hwm_mib:
                report["error"] = f"Peak HWM {total_hwm:.1f} MiB exceeded limit {args.max_hwm_mib:.1f} MiB"
            else:
                report["passed"] = True

            print(
                f"[idle-memory] zip={zip_path.name} startup={ready_ms}ms "
                f"total_pss={total_pss:.1f}MiB total_rss={total_rss:.1f}MiB peak_hwm={total_hwm:.1f}MiB "
                f"passed={report['passed']}",
                flush=True,
            )
        except Exception as exc:
            plain = tmux("capture-pane", "-t", session, "-p", check=False).stdout
            ansi = tmux("capture-pane", "-t", session, "-p", "-e", check=False).stdout
            if plain or ansi:
                _render_screenshots(ansi, plain, args.output)
            report["error"] = str(exc)
        finally:
            for p in reversed(_collect_app_pids(root_pid, app)):
                try:
                    os.kill(p, signal.SIGKILL)
                except OSError:
                    pass
            tmux("kill-server", check=False)

    (args.output / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    if not report["passed"]:
        sys.exit(report["error"] or "idle memory check failed")


if __name__ == "__main__":
    main()
