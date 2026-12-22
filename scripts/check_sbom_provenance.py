"""SBOM provenance gate for product definitions (checklist 后续治理项).

Authority: architecture-constraint-checklist「企业实现来源接入 SBOM 校验，未声明
企业来源包 0」and 部署视图 §2.1（产品制品构建期确定插件集合与发布区，企业插件随
Core 制品编译）。Every implementation package referenced by a product definition
must resolve to a declared, commit-locked source: a Core workspace member, or a
package from the locked enterprise_plugins / agent_core git source. An implementation
that cannot be traced to a declared source is an undeclared enterprise package and
blocks.

This generates a per-product SBOM (package -> source -> locked commit) and verifies
provenance. Exit codes: 0 = all traced, 1 = undeclared package, 2 = input error.
"""

import argparse
import importlib.util
import json
from pathlib import Path
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
DEFINITIONS = ROOT / "contracts/product-definitions"

_spec = importlib.util.spec_from_file_location(
    "plugin_boundaries", Path(__file__).resolve().parent / "check_plugin_boundaries.py")
PB = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(PB)


def workspace_package_names():
    names = {}
    for member, _ in PB.workspace_members(ROOT):
        manifest = tomllib.loads((member / "Cargo.toml").read_text(encoding="utf-8-sig"))
        pkg = manifest.get("package", {}).get("name")
        if pkg:
            names[pkg] = member.relative_to(ROOT).as_posix()
    return names


def normalize_git_url(url):
    """Canonical repo identity: strip git+ prefix, .git suffix, trailing slash, fragment."""
    url = url.split("#", 1)[0]
    if url.startswith("git+"):
        url = url[4:]
    url = url.rstrip("/")
    if url.endswith(".git"):
        url = url[:-4]
    return url


def split_source(source):
    """Return (normalized_repo, commit) for a git source string."""
    if "#" in source:
        repo, commit = source.rsplit("#", 1)
    else:
        repo, commit = source, ""
    return normalize_git_url(repo), commit


def locked_git_packages():
    """Packages from git sources in Cargo.lock. A package name may resolve from
    multiple sources; keep all of them rather than overwriting by name."""
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    out = {}
    for pkg in lock.get("package", []):
        source = pkg.get("source", "")
        if source.startswith("git+"):
            out.setdefault(pkg["name"], []).append(source)
    return out


def check_product(path, workspace_names, git_packages):
    doc = tomllib.loads(path.read_text(encoding="utf-8-sig"))
    sources = doc.get("sources", {})
    enterprise_source = sources.get("enterprise_plugins", "")
    core_source = sources.get("agent_core", "")
    findings, sbom = [], []
    for entry in doc.get("plugins", []):
        pid = entry.get("plugin_id", "?")
        impl = entry.get("implementation")
        if not impl:
            findings.append(f"{path.name}: {pid} has no implementation package")
            continue
        if impl in workspace_names:
            sbom.append({"plugin_id": pid, "package": impl,
                         "source": "agent_core", "location": workspace_names[impl]})
        elif impl in git_packages:
            declared_sources = [d for d in (enterprise_source, core_source) if d]
            declared_pairs = [split_source(d) for d in declared_sources]
            matched = None
            for src in git_packages[impl]:
                repo, commit = split_source(src)
                # exact repo identity AND exact locked commit must match a declared source
                for drepo, dcommit in declared_pairs:
                    if repo == drepo and commit and commit == dcommit:
                        matched = src
                        break
                if matched:
                    break
            if matched:
                sbom.append({"plugin_id": pid, "package": impl, "source": matched})
            else:
                findings.append(f"{path.name}: {pid} implementation {impl} source {git_packages[impl]} "
                                f"does not exactly match any declared locked source {declared_sources}")
        else:
            findings.append(f"{path.name}: {pid} implementation {impl} not traced to any declared source "
                            f"(not a workspace member nor a locked git package)")
    return findings, sbom


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args(argv)
    try:
        workspace_names = workspace_package_names()
        git_packages = locked_git_packages()
        all_findings, sboms = [], {}
        for path in sorted(DEFINITIONS.glob("codeagent.*.toml")):
            findings, sbom = check_product(path, workspace_names, git_packages)
            all_findings.extend(findings)
            sboms[path.stem] = sbom
    except (OSError, ValueError, tomllib.TOMLDecodeError) as error:
        print(f"sbom error: {error}", file=sys.stderr)
        return 2
    for f in all_findings:
        print(f"[undeclared-source] {f}")
    total = sum(len(s) for s in sboms.values())
    print(f"SBOM provenance: {total} implementations traced across {len(sboms)} products, "
          f"{len(all_findings)} undeclared")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({"sbom": sboms, "findings": all_findings},
                                          ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return int(bool(all_findings))


if __name__ == "__main__":
    sys.exit(main())
