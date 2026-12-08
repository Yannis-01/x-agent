"""Generate both public API trees from the Core OpenAPI snapshots."""

import argparse
import json
import shutil
import subprocess
import sys
import tempfile
from importlib.resources import files
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REPO = ROOT.parent.parent.parent


def normalize(document):
    # Give inline union alternatives stable component references. Otherwise
    # openapi-python-client reparses nested models and reports duplicate names.
    schemas = document["components"]["schemas"]
    # Reserve SessionStatus for the named object union. Session.status is a
    # separate string enum whose default generated name would collide with it.
    lifecycle = "SessionLifecycleStatus"
    if lifecycle in schemas:
        raise ValueError(f"component name collision: {lifecycle}")
    session = schemas["Session"]["properties"]
    schemas[lifecycle] = session["status"]
    session["status"] = {"$ref": f"#/components/schemas/{lifecycle}"}
    for name, schema in list(schemas.items()):
        for index, branch in enumerate(schema.get("oneOf", [])):
            if branch.get("type") == "object":
                key = f"{name}Type{index}"
                if key in schemas:
                    raise ValueError(f"component name collision: {key}")
                schemas[key] = branch
                schema["oneOf"][index] = {"$ref": f"#/components/schemas/{key}"}


def prepare_templates(directory):
    """Customize the pinned generator at the two HTTP serialization sites."""
    source = files("openapi_python_client").joinpath("templates")
    directory.mkdir()
    replacements = {
        "endpoint_module.py.jinja": (
            (
                "from http import HTTPStatus",
                "from codeagent_sdk._http import path_segment, response_status",
            ),
            (
                "{{parameter.python_name}}={{parameter.python_name}},",
                "{{parameter.python_name}}=path_segment(str({{parameter.python_name}})),",
            ),
            (
                "HTTPStatus(response.status_code)",
                "response_status(response.status_code)",
            ),
        ),
        "types.py.jinja": (
            ("status_code: HTTPStatus", "status_code: HTTPStatus | int"),
        ),
    }
    for name, edits in replacements.items():
        template = source.joinpath(name).read_text(encoding="utf-8")
        for before, after in edits:
            if template.count(before) != 1:
                raise ValueError(f"Unexpected generator template {name}: {before}")
            template = template.replace(before, after)
        (directory / name).write_text(template, encoding="utf-8")


def generate(snapshots):
    with tempfile.TemporaryDirectory() as work:
        work = Path(work)
        templates = work / "templates"
        prepare_templates(templates)
        config = work / "config.json"
        config.write_text(json.dumps({"post_hooks": [], "literal_enums": True}))
        for version in ("v1", "v2"):
            document = json.loads((snapshots / f"openapi-{version}.json").read_bytes())
            normalize(document)
            source = work / f"{version}.json"
            source.write_text(json.dumps(document), encoding="utf-8")
            output = work / version
            subprocess.run(
                [
                    sys.executable,
                    "-m",
                    "openapi_python_client",
                    "generate",
                    "--path",
                    str(source),
                    "--custom-template-path",
                    str(templates),
                    "--meta",
                    "none",
                    "--fail-on-warning",
                    "--config",
                    str(config),
                    "--output-path",
                    str(output),
                ],
                check=True,
            )
            # The generator inlines union annotations in operations. Expose the
            # named public unions alongside their generated model classes.
            with (output / "models/__init__.py").open("a", encoding="utf-8") as models:
                for name in ("Event", "SessionStatus"):
                    variants = [
                        ref["$ref"].rsplit("/", 1)[1]
                        for ref in document["components"]["schemas"][name]["oneOf"]
                    ]
                    models.write(f"\n{name} = " + " | ".join(variants) + "\n")
                models.write("Message = UserMessage | AssistantMessage\n")
                models.write('__all__ += ("Event", "Message", "SessionStatus")\n')
            for route in document["paths"].values():
                for operation in route.values():
                    if (
                        isinstance(operation, dict)
                        and operation.get("x-codeagent-response-kind") == "sse"
                    ):
                        name = operation["operationId"].replace(".", "_")
                        matches = list((output / "api").glob(f"*/{name}.py"))
                        if len(matches) != 1:
                            raise ValueError(f"Missing SSE module for {name}")
                        module = matches[0]
                        # Keep generated path/query serialization. The standard
                        # response decoder buffers the body and cannot read SSE.
                        request, marker, _ = module.read_text(
                            encoding="utf-8"
                        ).partition("def _parse_response(")
                        if not marker or "def _get_kwargs(" not in request:
                            raise ValueError(
                                f"Unexpected generated SSE module for {name}"
                            )
                        module.write_text(
                            request + "\nfrom codeagent_sdk._sse import streams\n"
                            "stream, async_stream = streams(_get_kwargs)\n",
                            encoding="utf-8",
                        )
            # Generator templates rely on ruff to fix imports and format output.
            subprocess.run(
                [
                    sys.executable,
                    "-m",
                    "ruff",
                    "check",
                    "--isolated",
                    "--select",
                    "I,F401",
                    "--fix",
                    str(output),
                ],
                check=True,
            )
            subprocess.run(
                [sys.executable, "-m", "ruff", "format", "--isolated", str(output)],
                check=True,
            )
        for version in ("v1", "v2"):
            package = ROOT / "codeagent_sdk"
            if version == "v2":
                package /= "v2"
            for tree in ("api", "models"):
                target = package / tree
                if target.exists():
                    shutil.rmtree(target)
                shutil.copytree(work / version / tree, target)
            for file in ("types.py", "errors.py"):
                shutil.copyfile(work / version / file, package / file)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--snapshots", type=Path, default=REPO / "contracts/openapi")
    generate(parser.parse_args().snapshots)
