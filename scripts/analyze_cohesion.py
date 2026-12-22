"""Analyze intra-crate cohesion: module islands, shared core types, pub fan-out.

Authority: AgentDesign 开发视图 §14.4 (session/permission 职责归位) and the
reviewed cohesion criteria — a crate is cohesive when its modules form one
connected component around shared core types. This script is diagnostic: it
reports per-crate cohesion metrics and flags crates whose top-level modules
form disconnected islands (a "拼盘" signal). It does not block on line count.

Metrics per crate (production src only, tests excluded):
- islands: connected components of the top-level module graph built from
  `use crate::<module>` edges. >1 means physically co-located but logically
  separate responsibilities.
- core_types: pub types referenced by >=2 top-level modules (shared nucleus).
- pub_fanout: distinct top-level modules re-exported at the crate root.
- lines: production source lines.

Exit codes: 0 = report written, 2 = source error. Blocking policy is applied
by the caller against a reviewed baseline, not by raw thresholds here.
"""

import argparse
from collections import defaultdict
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]

MOD_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;", re.MULTILINE)
# cfg(test) support/test modules are not production responsibilities.
TEST_MODULE_NAMES = {"support", "tests", "test_support", "fixtures"}
# descriptor/factory boilerplate every plugin carries; not a business island.
BOILERPLATE_MODULES = {"descriptor"}
USE_CRATE = re.compile(r"\buse\s+crate::\s*([A-Za-z_]\w*)", re.MULTILINE)
USE_CRATE_BRACE = re.compile(r"\buse\s+crate::\s*\{([^}]*)\}", re.MULTILINE)
# Root-scope `pub use` only: the item must start at column 0 (rustfmt keeps
# top-level items unindented), so a `pub use` inside an inline `mod {}` block is
# not mistaken for a crate-root re-export (MR868-008). Each explicit re-export
# records its *source module* for pub_fanout regardless of whether the exported
# name resolves to a single identifier (MR868-007); the item name (after `as`)
# is additionally recorded as a root-visible type owned by that module.
ROOT_REEXPORT = re.compile(r"^pub\s+use\s+(?:crate::)?([A-Za-z_]\w*)::([^;]+);", re.MULTILINE)
ROOT_GLOB = re.compile(r"^pub\s+use\s+(?:crate::)?([A-Za-z_]\w*)::\*", re.MULTILINE)
PUB_TYPE = re.compile(r"^\s*pub(?:\([^)]*\))?\s+(?:struct|enum|trait|type)\s+([A-Za-z_]\w*)", re.MULTILINE)
TYPE_REF = re.compile(r"\b([A-Z][A-Za-z0-9_]*)\b")


def strip_non_code(text):
    text = re.sub(r"//[^\n]*", "", text)
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    text = re.sub(r'"(?:\\.|[^"\\])*"', '""', text)
    # drop #[cfg(test)] mod blocks (single-line declarations and braced bodies)
    text = re.sub(r"#\[cfg\(test\)\]\s*(?:pub\s+)?mod\s+\w+\s*;", "", text)
    return text


def top_module_of(rel_parts):
    return rel_parts[0] if rel_parts else "<root>"


def analyze_crate(crate, root=None):
    """Analyze one crate; `root` is the workspace it is measured relative to."""
    root = Path(root) if root else ROOT
    src = crate / "src"
    if not src.is_dir():
        return None
    files = sorted(p for p in src.rglob("*.rs"))
    if not files:
        return None
    # top-level modules declared in lib.rs / main.rs / mod roots
    root_file = src / "lib.rs"
    if not root_file.is_file():
        root_file = src / "main.rs"
    top_mods = set()
    if root_file.is_file():
        top_mods.update(MOD_DECL.findall(strip_non_code(root_file.read_text(encoding="utf-8-sig"))))
    # root re-exports: type -> defining top module (mediates indirect coupling)
    root_type_owner = {}
    glob_modules = set()
    if root_file.is_file():
        root_text = strip_non_code(root_file.read_text(encoding="utf-8-sig"))
        root_fanout_modules = set()
        for module, items in ROOT_REEXPORT.findall(root_text):
            root_fanout_modules.add(module)
            if items.strip() == "*":
                glob_modules.add(module)
                continue
            inner = items.strip()
            if inner.startswith("{") and inner.endswith("}"):
                inner = inner[1:-1]
            for item in inner.split(","):
                item = item.strip()
                if not item or item == "*":
                    continue
                # `X as Y` exports Y; the defining module stays the owner.
                name = item.split(" as ")[-1].strip()
                if name.isidentifier():
                    root_type_owner.setdefault(name, module)
        glob_modules.update(ROOT_GLOB.findall(root_text))
    else:
        root_fanout_modules = set()
    # map each file to its top-level module
    file_mod = {}
    mod_types = defaultdict(set)      # top module -> pub types it defines
    mod_edges = defaultdict(set)      # top module -> top modules it uses
    type_definers = defaultdict(set)  # type name -> modules defining it
    lines = 0
    for p in files:
        rel = p.relative_to(src).parts
        top = top_module_of(rel)
        if top.endswith(".rs"):
            top = top[:-3]
        if top in TEST_MODULE_NAMES or top.endswith("_tests") or "tests" in rel:
            continue
        file_mod[p] = top
        text = strip_non_code(p.read_text(encoding="utf-8-sig"))
        lines += len(p.read_text(encoding="utf-8-sig").splitlines())
        for t in PUB_TYPE.findall(text):
            mod_types[top].add(t)
            type_definers[t].add(top)
        for m in USE_CRATE.findall(text):
            if m != top:
                mod_edges[top].add(m)
        for brace in USE_CRATE_BRACE.findall(text):
            for item in brace.split(","):
                m = item.strip().split("::")[0].strip()
                if m and m != top and m.isidentifier():
                    mod_edges[top].add(m)
    # glob re-exports put every pub type of those modules at the crate root
    for gm in glob_modules:
        for t in mod_types.get(gm, ()):
            root_type_owner.setdefault(t, gm)
    # indirect coupling through root-re-exported types: two modules using the
    # same root type are connected even without a direct module-to-module use.
    root_type_users = defaultdict(set)
    # the defining module is a user of its own root-visible type, so a single
    # consumer is coupled to the definer (alias re-exports included).
    for t, owner in root_type_owner.items():
        root_type_users[t].add(owner)
    for p, top in file_mod.items():
        text = strip_non_code(p.read_text(encoding="utf-8-sig"))
        for t in set(TYPE_REF.findall(text)):
            if t in root_type_owner:
                root_type_users[t].add(top)
    for users in root_type_users.values():
        users = sorted(users)
        for i in range(len(users) - 1):
            mod_edges[users[i]].add(users[i + 1])
    # restrict graph to declared top-level modules (ignore root-only items)
    nodes = sorted((top_mods | {m for m in file_mod.values() if m in top_mods})
                   - TEST_MODULE_NAMES - BOILERPLATE_MODULES)
    if not nodes:
        nodes = sorted(set(file_mod.values()) - TEST_MODULE_NAMES - BOILERPLATE_MODULES)
    # connected components (undirected)
    adj = defaultdict(set)
    for a, targets in mod_edges.items():
        for b in targets:
            if a in nodes and b in nodes:
                adj[a].add(b)
                adj[b].add(a)
    seen, components = set(), []
    for n in nodes:
        if n in seen:
            continue
        stack, comp = [n], []
        seen.add(n)
        while stack:
            cur = stack.pop()
            comp.append(cur)
            for nxt in adj[cur]:
                if nxt not in seen:
                    seen.add(nxt)
                    stack.append(nxt)
        components.append(sorted(comp))
    # shared core types: defined in one module, referenced by >=2 modules
    type_users = defaultdict(set)
    for p in files:
        if p not in file_mod:
            continue
        top = file_mod[p]
        text = strip_non_code(p.read_text(encoding="utf-8-sig"))
        for t in set(TYPE_REF.findall(text)):
            if t in type_definers:
                type_users[t].add(top)
    core_types = sorted(t for t, users in type_users.items() if len(users) >= 2)
    try:
        name = crate.relative_to(root).as_posix()
    except ValueError:
        name = crate.as_posix()
    # public surface fan-out: how many distinct top-level modules the crate root
    # re-exports from (explicit items + globs). A wide fan-out means the root is a
    # grab-bag facade; unlike line counts it cannot be improved by deleting comments.
    pub_fanout = len(root_fanout_modules | glob_modules)
    return {
        "crate": name,
        "lines": lines,
        "pub_fanout": pub_fanout,
        "modules": nodes,
        "islands": len(components),
        "components": components,
        "core_types": len(core_types),
        "core_type_names": core_types[:12],
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, default=Path("tmp/ci/cohesion-report.json"))
    parser.add_argument("--min-islands", type=int, default=2,
                        help="flag crates with at least this many islands")
    args = parser.parse_args(argv)
    results = []
    for manifest in sorted(ROOT.glob("crates/**/Cargo.toml")):
        if "target" in manifest.parts:
            continue
        try:
            r = analyze_crate(manifest.parent)
        except (OSError, UnicodeError) as error:
            print(f"cohesion error: {manifest.parent}: {error}", file=sys.stderr)
            return 2
        if r:
            results.append(r)
    results.sort(key=lambda r: (-r["islands"], -r["lines"]))
    flagged = [r for r in results if r["islands"] >= args.min_islands]
    for r in flagged:
        print(f"[islands={r['islands']}] {r['crate']}  ({r['lines']} lines, "
              f"{len(r['modules'])} modules, {r['core_types']} shared core types)")
        for comp in r["components"]:
            print(f"    island: {', '.join(comp)}")
    print(f"Cohesion: {len(results)} crates analyzed, {len(flagged)} with >= {args.min_islands} islands")
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(
        {"crates": results, "flagged": [r["crate"] for r in flagged]},
        ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
