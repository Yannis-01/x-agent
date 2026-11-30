#!/usr/bin/env python3
"""Generate core-wire DTOs from the two OpenAPI 3.1 documents."""
import argparse
from collections import defaultdict, deque
import json
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1] / "crates/core/wire/core-wire/src"
CATEGORIES = ("requests", "responses", "events")
METHODS = {"get", "post", "put", "patch", "delete", "head", "options", "trace"}
RUST_KEYWORDS = set("""
    as async await break const continue dyn else enum extern false fn for gen if impl in
    let loop match mod move mut pub ref return self static struct super trait true try
    type union unsafe use where while abstract become box do final macro override priv
    typeof unsized virtual yield crate
""".split())


def load_document(path):
    document = json.loads(path.read_text(encoding="utf-8"))
    schemas = document["components"]["schemas"]
    for name, schema in schemas.items():
        if isinstance(schema, dict) and schema.get("$id") == f"#/components/schemas/{name}":
            del schema["$id"]
    event = schemas.get("Event", {})
    if "oneOf" in event:
        seen = set()
        branches = []
        for branch in event["oneOf"]:
            if isinstance(branch, dict) and set(branch) == {"$ref"}:
                ref = branch["$ref"]
                if ref in seen:
                    continue
                seen.add(ref)
            branches.append(branch)
        event["oneOf"] = branches
    for name in ("ConfigPatch", "ConfigInfo"):
        config = schemas.get(name, {}).get("properties", {})
        if "$schema" in config:
            config["$schema"].pop("const", None)
        port = config.get("server", {}).get("properties", {}).get("port")
        if port:
            port["maximum"] = min(port.get("maximum", 65535), 65535)
        enterprise = config.get("enterprise", {}).get("properties", {})
        providers = enterprise.get("providers", {}).get("additionalProperties", {}).get("properties", {})
        for provider in (enterprise, providers):
            routes = provider.get("autoModels", {}).get("items", {}).get("properties", {})
            language_routes = routes.get("languageRoutes", {}).get("additionalProperties", {})
            language_routes.pop("required", None)
        marketplaces = (
            config.get("extraKnownMarketplaces", {}).get("additionalProperties", {})
            .get("properties", {}).get("source", {}),
            config.get("strictKnownMarketplaces", {}).get("items", {}),
        )
        for marketplace in marketplaces:
            for branch in marketplace.get("oneOf", []):
                fields = branch.get("properties", {})
                if fields.get("source", {}).get("const") == "settings":
                    source = fields["plugins"]["items"]["properties"]["source"]
                    source["anyOf"] = [choice for choice in source["anyOf"] if choice.get("type") != "string"]
        handling = config.get("modelErrorHandling", {}).get("properties", {})
        retry = handling.get("retry", {})
        switch = handling.get("modelSwitch", {})
        for section in (retry, switch, switch.get("properties", {}).get("switchBack", {})):
            if "required" in section:
                required = [
                    field for field in section["required"]
                    if "default" not in section.get("properties", {}).get(field, {})
                ]
                if required:
                    section["required"] = required
                else:
                    del section["required"]
    queued = schemas.get("AcceptedPromptResponse")
    if queued and "commandUuid" in queued.get("properties", {}):
        queued["properties"]["commandUuid"]["minLength"] = 1
        queued["if"] = {"properties": {"status": {"const": "queued"}}, "required": ["status"]}
        queued["then"] = {"required": ["commandUuid"]}
        queued["else"] = {"not": {"required": ["commandUuid"]}}
    return document


def identifier(value, pascal=False):
    value = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", value)
    value = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", value)
    words = re.findall(r"[A-Za-z0-9]+", value)
    if pascal:
        name = "".join(word.capitalize() for word in words) or "Empty"
        return f"Value{name}" if name[0].isdigit() or name == "Self" else name
    name = "_".join(word.lower() for word in words) or "empty"
    return f"field_{name}" if name[0].isdigit() or name in RUST_KEYWORDS else name


def string(value):
    return json.dumps(value, ensure_ascii=False)


def ref_name(schema):
    prefix = "#/components/schemas/"
    ref = schema["$ref"]
    if not ref.startswith(prefix):
        raise ValueError(f"Unsupported reference {ref}")
    return ref[len(prefix):].replace("~1", "/").replace("~0", "~")


def references(schema):
    if isinstance(schema, dict):
        if "$ref" in schema and isinstance(schema["$ref"], str):
            yield ref_name(schema)
        for child in schema.values():
            yield from references(child)
    elif isinstance(schema, list):
        for child in schema:
            yield from references(child)


def doc_lines(description, indent=""):
    if not description:
        return []
    # Keep multiline descriptions intact in one Rust doc attribute.
    return [f"{indent}#[doc = {string(description)}]"]


def unique_name(base, reserved):
    name = base
    suffix = 2
    while name in reserved:
        name = f"{base}{suffix}"
        suffix += 1
    reserved.add(name)
    return name


def split_null(schema):
    if isinstance(schema, bool):
        return schema, False
    if schema.get("type") == "null":
        return None, True
    kinds = schema.get("type")
    if isinstance(kinds, list) and "null" in kinds:
        kinds = [kind for kind in kinds if kind != "null"]
        kind = kinds[0] if len(kinds) == 1 else kinds
        return dict(schema, type=kind), True
    for key in ("anyOf", "oneOf"):
        options = schema.get(key, [])
        if any(isinstance(x, dict) and x.get("type") == "null" for x in options):
            rest = [x for x in options if not (isinstance(x, dict) and x.get("type") == "null")]
            return (rest[0] if len(rest) == 1 else dict(schema, **{key: rest})), True
    return schema, False


def rewrite_references(schema, names):
    if isinstance(schema, list):
        return [rewrite_references(item, names) for item in schema]
    if isinstance(schema, dict):
        result = {key: rewrite_references(value, names) for key, value in schema.items()}
        if "$ref" in schema and isinstance(schema["$ref"], str):
            target = names[ref_name(schema)].replace("~", "~0").replace("/", "~1")
            result["$ref"] = f"#/components/schemas/{target}"
        return result
    return schema


def merge_components(documents):
    v1, v2 = [doc["components"]["schemas"] for doc in documents]
    shared = {name for name in v1.keys() & v2.keys() if v1[name] == v2[name]}
    # A parent whose referenced types differ also needs two definitions.
    while True:
        stable = {name for name in shared if set(references(v1[name])) <= shared}
        if stable == shared:
            break
        shared = stable

    variants = (v1.keys() & v2.keys()) - shared
    reserved = (v1.keys() | v2.keys()) - variants
    merged = {}
    original_names = {}
    mappings = []
    for version, schemas in enumerate((v1, v2), 1):
        names = {
            name: unique_name(f"{name}V{version}", reserved) if name in variants else name
            for name in schemas
        }
        mappings.append(names)
        for name, schema in schemas.items():
            merged[names[name]] = rewrite_references(schema, names)
            original_names[names[name]] = name
    return merged, original_names, mappings


class Generator:
    def __init__(self, documents):
        if any(not doc["openapi"].startswith("3.1.") for doc in documents):
            raise ValueError("Expected OpenAPI 3.1")
        self.schemas, self.original_names, mappings = merge_components(documents)
        self.names = {}
        self.homes = {}
        self.paths = {}
        self.emitted = defaultdict(list)
        self.used = defaultdict(set)
        operations = defaultdict(dict)
        for version, (document, names) in enumerate(zip(documents, mappings), 1):
            self.roots = defaultdict(list)
            self.collect_operations(document["paths"])
            for home, entries in self.roots.items():
                for name, schema, description in entries:
                    key = (home[0], name)
                    if version in operations[key]:
                        raise ValueError(f"Duplicate operation type {name}")
                    operations[key][version] = (
                        home, rewrite_references(schema, names), description
                    )

        self.roots = defaultdict(list)
        self.operation_names = {}
        self.operation_paths = {}
        for (category, name), versions in operations.items():
            if len(versions) == 2 and versions[1][1] != versions[2][1]:
                for version, (home, schema, description) in versions.items():
                    suffixed = f"{name}V{version}"
                    self.operation_names[category, name, version] = (home, suffixed)
                    self.add(home, suffixed, schema, description)
            else:
                home, schema, description = versions[max(versions)]
                for version in versions:
                    self.operation_names[category, name, version] = (home, name)
                self.add(home, name, schema, description)

        self.assign_components()
        self.recursive = self.recursive_refs()

    def add(self, home, name, schema, description):
        self.roots[home].append((name, schema, description))

    def collect_operations(self, paths):
        for path, item in paths.items():
            for method, operation in item.items():
                if method not in METHODS:
                    continue
                operation_id = operation["operationId"]
                domain = identifier(operation.get("tags", ["common"])[0])
                name = identifier(operation_id, pascal=True)
                location = f"{method.upper()} {path} (`{operation_id}`)."
                params = {(p["in"], p["name"]): p for p in item.get("parameters", [])}
                params.update({(p["in"], p["name"]): p for p in operation.get("parameters", [])})
                for where in ("path", "query", "header", "cookie"):
                    items = [p for (kind, _), p in params.items() if kind == where]
                    if not items:
                        continue
                    schema = {
                        "type": "object",
                        "properties": {
                            p["name"]: dict(p["schema"], **(
                                {"description": p["description"]} if "description" in p else {}
                            ))
                            for p in items
                        },
                        "required": [p["name"] for p in items if p.get("required")],
                        "additionalProperties": False,
                    }
                    self.add(("requests", domain), f"{name}{where.capitalize()}", schema, location)
                body = operation.get("requestBody", {})
                for media, details in body.get("content", {}).items():
                    suffix = "" if media == "application/json" else identifier(media, pascal=True)
                    self.add(("requests", domain), f"{name}Body{suffix}", details["schema"], location)
                for status, response in operation["responses"].items():
                    contents = response.get("content", {})
                    if not contents:
                        self.add(("responses", domain), f"{name}Response{status.title()}", {"type": "null"}, location)
                    for media, details in contents.items():
                        suffix = "" if media == "application/json" else identifier(media, pascal=True)
                        category = "events" if media == "text/event-stream" else "responses"
                        kind = "Event" if category == "events" else "Response"
                        description = f"{location} {status} {media}. {response['description']}"
                        self.add((category, domain), f"{name}{kind}{status.title()}{suffix}", details["schema"], description)

    def assign_components(self):
        # Tagged SSE variants stay with the event's namespace. Other components
        # belong to the nearest operation that references them.
        for name, schema in self.schemas.items():
            field = schema.get("properties", {}).get("type") if isinstance(schema, dict) else None
            tag = field.get("const") if isinstance(field, dict) else None
            original = self.original_names[name]
            if original in {"Event", "GlobalEvent"}:
                self.homes[name] = ("events", "event" if original == "Event" else "global")
            elif name.startswith("Event") and isinstance(tag, str):
                self.homes[name] = ("events", identifier(tag.split(".")[0]))
        roots = deque(self.homes.items())
        priority = {"requests": 0, "responses": 1, "events": 2}
        for home in sorted(self.roots, key=lambda home: (priority[home[0]], home[1])):
            for _, schema, _ in self.roots[home]:
                roots.extend((name, home) for name in references(schema))
        visited = set()
        while roots:
            name, home = roots.popleft()
            home = self.homes.setdefault(name, home)
            if name not in visited:
                visited.add(name)
                roots.extend((dep, home) for dep in references(self.schemas[name]))
        standalone_domains = {"File": "file", "Mcp": "mcp", "Project": "workspace"}
        for name in self.schemas:
            if name not in self.homes:
                domain = next((domain for prefix, domain in standalone_domains.items()
                               if name.startswith(prefix)), "common")
                self.homes[name] = ("responses", domain)
            home = self.homes[name]
            rust_name = unique_name(identifier(name, pascal=True), self.used[home])
            self.names[name] = rust_name
            self.paths[name] = f"crate::{home[0]}::{home[1]}::{rust_name}"

    def recursive_refs(self):
        graph = {name: set(references(schema)) for name, schema in self.schemas.items()}
        result = set()
        for name, neighbors in graph.items():
            for neighbor in neighbors:
                stack = [neighbor]
                visited = set()
                while stack:
                    current = stack.pop()
                    if current == name:
                        result.add((name, neighbor))
                        break
                    if current not in visited:
                        visited.add(current)
                        stack.extend(graph[current] - visited)
        return result

    def rust_type(self, schema, suggested, home, owner):
        if schema is True or schema == {}:
            return "::serde_json::Value"
        if schema is False or schema.get("not") == {}:
            return "::std::convert::Infallible"
        inner, nullable = split_null(schema)
        if nullable:
            if inner is None:
                return "()"
            return f"Option<{self.rust_type(inner, suggested, home, owner)}>"
        if "$ref" in schema:
            name = ref_name(schema)
            rust = self.paths[name]
            return f"Box<{rust}>" if (owner, name) in self.recursive else rust
        kind = schema.get("type")
        if "const" in schema and isinstance(schema["const"], bool):
            value = str(schema["const"]).lower()
            return f"crate::LiteralBool<{value}>"
        if any(key in schema for key in ("properties", "enum", "const", "anyOf", "oneOf")) or isinstance(kind, list):
            name = unique_name(suggested, self.used[home])
            self.define(name, schema, home, owner)
            return name
        if kind == "array" or "items" in schema or "prefixItems" in schema:
            if "prefixItems" in schema:
                items = [self.rust_type(item, f"{suggested}Item{i}", home, owner)
                         for i, item in enumerate(schema["prefixItems"], 1)]
                return f"({', '.join(items)},)"
            item = self.rust_type(schema.get("items", {}), f"{suggested}Item", home, owner)
            return f"Vec<{item}>"
        if kind == "object" or "additionalProperties" in schema:
            extra = schema.get("additionalProperties", True)
            value = self.rust_type(extra, f"{suggested}Value", home, owner)
            return f"::std::collections::BTreeMap<String, {value}>"
        if kind == "boolean":
            return "bool"
        if kind == "string":
            return "String"
        if kind == "integer":
            return "i64"
        if kind == "number":
            return "f64"
        if kind is None and set(schema) <= {"description", "title", "default", "examples", "example", "deprecated"}:
            return "::serde_json::Value"
        raise ValueError(f"Unsupported schema for {suggested}: {schema}")

    def nullable_reference(self, schema):
        visited = set()
        while isinstance(schema, dict) and "$ref" in schema:
            name = ref_name(schema)
            if name in visited:
                return False
            visited.add(name)
            schema = self.schemas[name]
        inner, nullable = split_null(schema)
        return nullable and inner is not None

    def define(self, name, schema, home, owner=None, description=None):
        if isinstance(schema, bool):
            rust = self.rust_type(schema, name, home, owner)
            self.emitted[home].append("\n".join(doc_lines(description) + [f"pub type {name} = {rust};"]))
            return
        lines = doc_lines(description or schema.get("description"))
        _, nullable = split_null(schema)
        kind = schema.get("type")
        enum = schema.get("enum")
        literal = schema.get("const")
        variants = schema.get("oneOf", schema.get("anyOf"))
        props = schema.get("properties")
        derive = "#[derive(Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize)]"
        if not nullable and (enum is not None or isinstance(literal, str)):
            lines += [derive, f"pub enum {name} {{"]
            used = set()
            for value in enum if enum is not None else [literal]:
                variant = unique_name(identifier(value, pascal=True), used)
                lines += [f"    #[serde(rename = {string(value)})]", f"    {variant},"]
            lines.append("}")
        elif not nullable and (variants is not None or isinstance(kind, list)):
            lines += [derive, "#[serde(untagged)]", f"pub enum {name} {{"]
            used = set()
            options = variants if variants is not None else [{"type": k} for k in kind]
            entries = list(enumerate(options, 1))
            if len(options) == 2 and all(isinstance(option, dict) for option in options):
                free_string, restricted_string = options
                if free_string == {"type": "string"} and restricted_string.get("type") == "string" and "enum" in restricted_string:
                    entries.reverse()
            for i, variant in entries:
                if isinstance(variant, dict) and "$ref" in variant:
                    hint = self.names[ref_name(variant)]
                else:
                    discriminator = next((f.get("const") for f in (variant.get("properties", {}) if isinstance(variant, dict) else {}).values()
                                          if isinstance(f, dict) and isinstance(f.get("const"), str)), None)
                    hint = identifier(discriminator or f"Variant{i}", pascal=True)
                rust_name = unique_name(hint, used)
                # A JSON number in a mixed-value union may be an exact integer.
                if variant == {"type": "number"}:
                    rust = "::serde_json::Number"
                else:
                    rust = self.rust_type(variant, f"{name}{rust_name}", home, owner)
                lines.append(f"    {rust_name}({rust}),")
            lines.append("}")
        elif not nullable and props is not None:
            redacted = {"api_key", "key", "password", "token", "x_auth_token", "refresh_token",
                        "access_token", "secret", "client_secret", "env", "authorization", "headers"}
            if name.startswith("MfaLoginRequest"):
                redacted.add("code")
            debug_fields = []
            additional = schema.get("additionalProperties", True)
            redact_debug = additional is not False or any(
                identifier(wire) in redacted for wire in props
            )
            lines.append(derive.replace("Debug, ", "") if redact_debug else derive)
            if additional is False:
                lines.append("#[serde(deny_unknown_fields)]")
            lines.append(f"pub struct {name} {{")
            used = set()
            required = set(schema.get("required", []))
            for wire, prop in props.items():
                field = unique_name(identifier(wire), used)
                if identifier(wire) not in redacted:
                    debug_fields.append(field)
                rust = self.rust_type(prop, f"{name}{identifier(wire, pascal=True)}", home, owner)
                lines += doc_lines(prop.get("description") if isinstance(prop, dict) else None, "    ")
                attrs = [f"rename = {string(wire)}"] if field != wire else []
                if wire not in required:
                    attrs += ['default', 'skip_serializing_if = "Option::is_none"',
                              'deserialize_with = "crate::openapi_support::present"']
                    rust = f"Option<{rust}>"
                elif not rust.startswith("Box<") and (rust.startswith("Option<") or self.nullable_reference(prop)):
                    attrs += ['deserialize_with = "crate::openapi_support::nullable"']
                if name == "PreemptCancelRequest" and wire == "commandUuids":
                    attrs.append('with = "crate::openapi_support::command_uuids"')
                if attrs:
                    lines.append(f"    #[serde({', '.join(attrs)})]")
                lines.append(f"    pub {field}: {rust},")
            if additional is not False:
                field = unique_name("additional_properties", used)
                value = self.rust_type(additional, f"{name}AdditionalProperty", home, owner)
                map_type = f"::std::collections::BTreeMap<String, {value}>"
                lines += [f'    #[serde(flatten, serialize_with = "{name}::serialize_additional_properties")]',
                          f"    pub {field}: {map_type},"]
            lines.append("}")
            if additional is not False:
                keys = ", ".join(string(wire) for wire in props)
                lines += [
                    f"impl {name} {{",
                    f"    fn serialize_additional_properties<S: ::serde::Serializer>(fields: &{map_type}, serializer: S) -> Result<S::Ok, S::Error> {{",
                    f"        crate::openapi_support::serialize_additional_properties(fields, &[{keys}], serializer)",
                    "    }",
                    "}",
                ]
            if redact_debug:
                lines += [
                    f"impl ::std::fmt::Debug for {name} {{",
                    "    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {",
                    f"        formatter.debug_struct({string(name)})",
                    *(f"            .field({string(field)}, &self.{field})" for field in debug_fields),
                    "            .finish_non_exhaustive()",
                    "    }",
                    "}",
                ]
        else:
            rust = self.rust_type(schema, f"{name}Value", home, owner)
            lines.append(f"pub type {name} = {rust};")
        self.emitted[home].append("\n".join(lines))

    def files(self):
        for name, schema in self.schemas.items():
            self.define(self.names[name], schema, self.homes[name], name)
        for home, operations in self.roots.items():
            for name, schema, description in operations:
                rust_name = unique_name(name, self.used[home])
                self.define(rust_name, schema, home, description=description)
                category, domain = home
                self.operation_paths[home, name] = f"core_wire::{category}::{domain}::{rust_name}"
        for (category, domain), blocks in self.emitted.items():
            yield Path(category) / domain, "\n\n".join(blocks)


HEADER = "// @generated by scripts/generate_openapi_wire.py.\n"


def generate_documents(documents):
    bodies = dict(Generator(documents).files())
    files = {}
    for category in CATEGORIES:
        root = Path(category)
        domains = {relative.name for relative in bodies if relative.parent == root}
        natives = {native.parent.name for native in (ROOT / root).glob("*/native.rs")}
        for domain in sorted(domains | natives):
            directory = root / domain
            sections = []
            if domain in natives:
                sections.append("mod native;\npub use native::*;")
            if directory in bodies:
                sections.append(bodies[directory])
            files[directory / "mod.rs"] = HEADER + "\n\n".join(sections) + "\n"
        files[root / "mod.rs"] = HEADER + "".join(
            f"pub mod {domain};\n" for domain in sorted(domains | natives)
        )
    return files


def publish_rust_files(root, files, stale=()):
    """Format all generated files before changing any destination."""
    with tempfile.TemporaryDirectory(dir=root.parent) as temporary:
        staging = Path(temporary)
        for relative, content in sorted(files.items()):
            target = staging / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(content, encoding="utf-8")
        subprocess.run(
            ["rustfmt", "--edition", "2024", "--config", "skip_children=true",
             *(str(staging / relative) for relative in sorted(files))],
            check=True,
        )
        for relative in sorted(files):
            target = root / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            (staging / relative).replace(target)
        for path in stale:
            path.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("v1", type=Path)
    parser.add_argument("v2", type=Path)
    args = parser.parse_args()
    documents = [load_document(path) for path in (args.v1, args.v2)]
    files = generate_documents(documents)
    stale = [
        existing
        for category in CATEGORIES
        for existing in (ROOT / category).rglob("*.rs")
        if existing.relative_to(ROOT) not in files and existing.read_bytes().startswith(HEADER.encode("ascii"))
    ]
    publish_rust_files(ROOT, files, stale)
    print(f"Generated {len(files)} Rust files from {len(documents)} OpenAPI documents.")


if __name__ == "__main__":
    main()
