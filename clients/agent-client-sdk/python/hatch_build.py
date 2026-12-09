"""Include generated public bindings in wheels and self-contained source distributions."""

import subprocess
import sys
from pathlib import Path

from hatchling.builders.hooks.plugin.interface import BuildHookInterface


class CustomBuildHook(BuildHookInterface):
    def initialize(self, version, build_data):
        root = Path(self.root)
        repo = root.parent.parent.parent
        export = repo / "scripts/export_openapi.py"
        if export.is_file():
            snapshots = repo / "contracts/openapi"
            if not all(
                (snapshots / f"openapi-{v}.json").is_file() for v in ("v1", "v2")
            ):
                subprocess.run([sys.executable, str(export)], cwd=repo, check=True)
            subprocess.run(
                [sys.executable, str(root / "scripts/generate.py")], check=True
            )
        elif not all(
            (root / "codeagent_sdk" / v / "api/global_/global_health.py").is_file()
            for v in ("", "v2")
        ):
            raise RuntimeError(
                "Missing generated bindings; build from the Core checkout or SDK sdist"
            )
