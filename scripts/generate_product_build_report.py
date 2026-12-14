"""Produce F07 release evidence from an existing artifact and Cargo resolution."""

import argparse
import hashlib
import json
import re
import sys
import tomllib
from pathlib import Path


def digest(data):
    return hashlib.sha256(data).hexdigest()


def package_key(package):
    return package["name"], package["version"], package.get("source")


def reachable_packages(metadata, lock, package_name):
    if metadata["version"] != 1:
        raise ValueError("expected Cargo metadata format version 1")
    members = set(metadata["workspace_members"])
    packages = {package["id"]: package for package in metadata["packages"]}
    roots = [key for key in members if packages[key]["name"] == package_name]
    if len(roots) != 1:
        raise ValueError(f"expected one workspace package named {package_name!r}")
    root, = roots
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    locked = {package_key(package): package for package in lock["package"]}
    workspace = Path(metadata["workspace_root"]).resolve()
    components = {}
    pending = [root]
    while pending:
        key = pending.pop()
        if key in components:
            continue
        package = packages[key]
        name, version, source = package_key(package)
        if (name, version, source) not in locked:
            raise ValueError(f"{name} {version} from {source} is missing from Cargo.lock")
        if source is None:
            try:
                local_manifest = Path(package["manifest_path"]).resolve().relative_to(workspace)
            except ValueError as error:
                raise ValueError(f"local package {name} is outside the metadata workspace") from error
            component_id = f"workspace:{local_manifest.as_posix()}#{name}@{version}"
        else:
            component_id = f"{source}::{name}@{version}"
        dependencies = {}
        for dep in nodes[key]["deps"]:
            kinds = set()
            for edge in dep["dep_kinds"]:
                kind = edge["kind"]
                if kind is None or kind == "build":
                    kinds.add(kind or "normal")
                elif kind != "dev":
                    raise ValueError(f"unsupported Cargo dependency kind {kind!r}")
            if kinds:
                dependencies.setdefault(dep["pkg"], set()).update(kinds)
        components[key] = {
            "id": component_id,
            "name": name,
            "version": version,
            "source": source,
            "license": package.get("license"),
            "checksum": locked[(name, version, source)].get("checksum"),
            "features": sorted(nodes[key]["features"]),
        }
        pending.extend(dependencies)
        components[key]["dependencies"] = dependencies

    for component in components.values():
        component["dependencies"] = sorted(
            ({"id": components[key]["id"], "kinds": sorted(kinds)}
             for key, kinds in component["dependencies"].items()),
            key=lambda dep: dep["id"],
        )
    return components[root]["id"], sorted(components.values(), key=lambda item: item["id"])


def generate(args):
    metadata_bytes = args.metadata.read_bytes()
    lock_bytes = args.lock.read_bytes()
    declared_bytes = args.manifest.read_bytes()
    manifest = json.loads(declared_bytes)
    if manifest["schema_version"] != 1 or not re.fullmatch(r"[0-9a-f]{64}", manifest["schema_hash"]):
        raise ValueError("expected a generated product manifest v1 with a SHA-256 schema hash")
    product = manifest["product"]
    if args.artifact_id not in product["artifacts"]:
        raise ValueError(f"artifact {args.artifact_id!r} is absent from the product declaration")
    root, components = reachable_packages(
        json.loads(metadata_bytes),
        tomllib.loads(lock_bytes.decode("utf-8-sig")),
        args.package,
    )
    with args.artifact.open("rb") as stream:
        artifact_hash = hashlib.file_digest(stream, "sha256").hexdigest()
        size = stream.tell()
    artifact = {"id": args.artifact_id, "filename": args.artifact.name, "sha256": artifact_hash, "size": size}
    sbom = {
        "format": "codeagent-product-cargo-sbom",
        "schema_version": 1,
        "artifact": artifact,
        "root": root,
        "components": components,
    }
    sbom_bytes = render(sbom)
    by_name = {}
    for component in components:
        by_name.setdefault(component["name"], []).append(component["id"])
    report = {
        "schema_version": 1,
        "product": product,
        "schema_hash": manifest["schema_hash"],
        "catalog_revision": manifest["catalog_revision"],
        "declared_sources": manifest["sources"],
        "plugins": [
            {**plugin, "resolved_components": by_name.get(plugin["implementation"], [])}
            for plugin in manifest["plugins"]
        ],
        "artifact": artifact,
        "cargo_package": args.package,
        "declared_target": args.target,
        "build_command": args.build_command,
        "input_sha256": {
            "cargo_metadata": digest(metadata_bytes),
            "cargo_lock": digest(lock_bytes),
            "product_manifest": digest(declared_bytes),
        },
        "sbom": {"filename": "sbom.json", "sha256": digest(sbom_bytes), "components": len(components)},
    }
    report_bytes = render(report)
    # Reserve a fresh directory so one variant cannot overwrite another's evidence.
    args.output.mkdir()
    written = []
    try:
        for name, content in [("sbom.json", sbom_bytes), ("build-report.json", report_bytes)]:
            path = args.output / name
            with path.open("xb") as stream:
                written.append(path)
                stream.write(content)
    except OSError:
        for path in written:
            path.unlink()
        args.output.rmdir()
        raise


def render(document):
    return (json.dumps(document, sort_keys=True, indent=2) + "\n").encode("utf-8")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="run fixture tests without Cargo")
    for flag in ("metadata", "lock", "manifest", "artifact", "output"):
        parser.add_argument(f"--{flag}", type=Path)
    for flag in ("artifact-id", "package", "target", "build-command"):
        parser.add_argument(f"--{flag}")
    args = parser.parse_args(argv)
    inputs = [key for key in vars(args) if key != "self_test"]
    if args.self_test:
        if any(getattr(args, key) is not None for key in inputs):
            parser.error("--self-test takes no generation inputs")
        import unittest
        suite = unittest.defaultTestLoader.discover(
            str(Path(__file__).parent / "tests"), pattern="test_generate_product_build_report.py"
        )
        return 0 if unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful() else 1
    missing = ["--" + key.replace("_", "-") for key in inputs if not getattr(args, key)]
    if missing:
        parser.error(f"required arguments: {', '.join(missing)}")
    try:
        generate(args)
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        print(f"product build report: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
