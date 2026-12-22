"""Verify the generated Rust client before parallel PR builds reuse it."""
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from generate_rust_sdk import INTERNAL_TYPES, OUTPUT, PUBLIC_TYPES, ROOT
from release_build import cargo_artifacts


def has_self_alias(source, namespace):
    # Only the two module levels and boxed aliases emitted by render_types + rustfmt.
    # A field of a recursive struct or an alias in another module is legitimate.
    category = domain = None
    for match in re.finditer(
        r"^pub mod (\w+) \{|^    pub mod (\w+) \{|"
        r"^        pub type (\w+) =\s*Box<([\w:]+)>;", source, re.MULTILINE
    ):
        outer, inner, name, target = match.groups()
        if outer:
            category, domain = outer, None
        elif inner:
            domain = inner
        elif target == f"{namespace}::{category}::{domain}::{name}":
            return True
    return False


def valid(root):
    if not all((root / name).is_file() for name in ("mod.rs", "v1.rs", "v2.rs")):
        return False
    for name, namespace in (("types.rs", PUBLIC_TYPES), ("internal_types.rs", INTERNAL_TYPES)):
        path = root / name
        if not path.is_file() or has_self_alias(path.read_text(encoding="utf-8"), namespace):
            return False
    return True


def rebuild(root):
    # Bootstrap from the exporter alone. CI's unified desktop build includes
    # ACP and therefore requires a working SDK even to run the exporter.
    result = subprocess.run(
        ["cargo", "build", "--locked", "-p", "codeagent-core", "--bin", "export-openapi",
         "--no-default-features", "--features", "openapi-export", "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8", check=True,
    )
    exporter = cargo_artifacts(result.stdout.splitlines(), {"export-openapi": "codeagent-core"})["export-openapi"]
    with tempfile.TemporaryDirectory() as tmp:
        snapshots = []
        for version in ("v1", "v2", "internal-types"):
            path = Path(tmp) / f"{version}.json"
            with path.open("wb") as output:
                subprocess.run([exporter, version], cwd=ROOT, stdout=output, check=True)
            snapshots.append(path)
        v1, v2, internal = snapshots
        subprocess.run(
            [sys.executable, "-B", "scripts/generate_rust_sdk.py", v1, v2,
             "--internal", internal, "--output", root], cwd=ROOT, check=True,
        )


def ensure(root):
    if not valid(root):
        print("Missing or recursive Rust SDK output. Regenerating from source.", flush=True)
        rebuild(root)
        if not valid(root):
            raise RuntimeError("Rust SDK output still invalid after regeneration")


if __name__ == "__main__":
    ensure(OUTPUT)
