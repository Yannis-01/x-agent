"""Check Cargo workspace dependencies and ownership of Cordis adapters."""
import json
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PLUGIN_DOMAINS = {
    "context-management", "model-management", "tools-and-extensions",
    "execution-and-scheduling", "interfaces-and-services",
    "agent-permissions-and-security", "infrastructure", "observability",
}
WIRE_DEPENDENCIES = {"serde", "serde_json"}
NON_CODE = re.compile(
    r"//[^\n]*|/\*|(?P<raw>(?:br|cr|r)(?P<hashes>\#*)\")|(?:b|c)?\""
    r"|(?:b)?'(?:\\(?:u\{[^}]*\}|x..|.)|[^'\\])'"
)


def dependency_tables(manifest):
    yield manifest.get("dependencies", {})
    yield manifest.get("build-dependencies", {})
    yield manifest.get("build_dependencies", {})
    for target in manifest.get("target", {}).values():
        yield target.get("dependencies", {})
        yield target.get("build-dependencies", {})
        yield target.get("build_dependencies", {})


def workspace_members(root):
    """Cargo owns implicit path members, excludes, globs and package.workspace."""
    command = ["cargo", "metadata", "--manifest-path", str(root / "Cargo.toml"),
               "--no-deps", "--format-version", "1", "--offline"]
    if (root / "Cargo.lock").exists():
        command.append("--locked")
    result = subprocess.run(command, capture_output=True, text=True, encoding="utf-8", cwd=root)
    if result.returncode:
        raise ValueError("Cannot enumerate Cargo workspace members: " + result.stderr.strip())
    metadata = json.loads(result.stdout)
    packages = {package["id"]: package for package in metadata["packages"]}
    return sorted(((Path(packages[member]["manifest_path"]).parent, packages[member]["targets"])
                   for member in metadata["workspace_members"]), key=lambda item: item[0])


def skip_comment(source, position):
    depth = 1
    while position < len(source) and depth:
        pair = source[position:position + 2]
        if pair in {"/*", "*/"}:
            depth += 1 if pair == "/*" else -1
            position += 2
        else:
            position += 1
    return position


def skip_string(source, position):
    while position < len(source):
        character = source[position]
        position += 1
        if character == '"':
            break
        if character == "\\":
            position += 1
    return position


def rust_code(source):
    """Mask comments and literals, retaining items, lifetimes and import paths."""
    parts, position = [], 0
    while match := NON_CODE.search(source, position):
        parts.append(source[position:match.start()])
        position = match.end()
        if match.group() == "/*":
            position = skip_comment(source, position)
        elif match.group("raw"):
            end = source.find('"' + match.group("hashes"), position)
            position = len(source) if end < 0 else end + 1 + len(match.group("hashes"))
        elif match.group().endswith('"'):
            position = skip_string(source, position)
        parts.append(" ")
    parts.append(source[position:])
    return re.sub(r"\br#([A-Za-z_]\w*)", r"\1", "".join(parts))


def implements_plugin(source, namespaces):
    return scope_implements_plugin(rust_code(source), namespaces)


def split_scopes(code):
    """Separate lexical blocks while retaining grouped use items as one item."""
    parts, children, position = [], [], 0
    token = re.compile(r"\buse\s+[^;]+;|\{")
    while match := token.search(code, position):
        if match.group().startswith("use"):
            parts.append(code[position:match.end()])
            position = match.end()
            continue
        start, end, depth = match.end(), match.end(), 1
        while end < len(code) and depth:
            depth += (code[end] == "{") - (code[end] == "}")
            end += 1
        header = code[position:match.start()]
        module = bool(re.search(r"\bmod\s+\w+\s*$", header))
        parts.append(code[position:start] + "}")
        children.append((code[start:end - 1], module))
        position = end
    parts.append(code[position:])
    return "".join(parts), children


def use_paths(tree, prefix=""):
    """Expand grouped imports, including a group at the start of the use tree."""
    depth, start = 0, 0
    for index, character in enumerate(tree + ","):
        depth += (character == "{") - (character == "}")
        if character != "," or depth:
            continue
        item = tree[start:index].strip()
        start = index + 1
        if "{" in item:
            head, children = item.split("{", 1)
            yield from use_paths(children.rsplit("}", 1)[0], prefix + head.strip())
        elif item:
            yield re.sub(r"\s*::\s*", "::", prefix + item).lstrip(":")


def scope_implements_plugin(code, namespaces, inherited_names=()):
    code, children = split_scopes(code)
    imports = [path for item in re.findall(r"\buse\s+([^;]+);", code)
               for path in use_paths(item)]
    visible_namespaces = set(namespaces)
    for _ in range(len(imports) + 1):
        before = set(visible_namespaces)
        for item in imports:
            alias = re.fullmatch(r"(\w+)(?:::self)?\s+as\s+(\w+)", item)
            if alias and alias[1] in visible_namespaces:
                visible_namespaces.add(alias[2])
        if before == visible_namespaces:
            break
    names = set(inherited_names)
    for item in imports:
        match = re.fullmatch(r"(\w+)::(Plugin|\*)(?:\s+as\s+(\w+))?", item)
        if match and match[1] in visible_namespaces:
            names.add(match[3] or "Plugin")
    paths = [re.escape(name) for name in names]
    paths.extend(r"(?:::)?" + re.escape(name) + r"\s*::\s*Plugin" for name in visible_namespaces)
    pattern = r"\bimpl\b[^;{}]*?(?<![\w:])(?:" + "|".join(paths) + r")\s+for\b"
    return bool(re.search(pattern, code, re.DOTALL)) or any(
        scope_implements_plugin(child, namespaces if module else visible_namespaces,
                                () if module else names)
        for child, module in children)


def ownership_problems(location, manifest):
    if location.parts[0] != "plugins":
        return []
    problems = []
    ownership = manifest.get("package", {}).get("metadata", {}).get("codeagent", {})
    if len(location.parts) != 3 or location.parts[1] not in PLUGIN_DOMAINS:
        problems.append(f"{location}: plugins belong in plugins/<business-domain>/<crate>")
    elif ownership.get("domain") != location.parts[1]:
        problems.append(f"{location}: package.metadata.codeagent.domain must match its business directory")
    if not ownership.get("logical_plugins"):
        problems.append(f"{location}: declare the logical plugin responsibilities in package metadata")
    return problems


def dependency_problems(root, location, name, dependency, base):
    problems = []
    package = dependency.get("package", name) if isinstance(dependency, dict) else name
    if location == Path("commons/contracts/wire") and (
        package not in WIRE_DEPENDENCIES
        or (isinstance(dependency, dict) and ("path" in dependency or "git" in dependency))
    ):
        problems.append(f"{location}: wire DTOs only depend on serde and serde_json (found {package})")
    if not isinstance(dependency, dict) or "path" not in dependency:
        return problems
    target = (base / dependency["path"]).resolve()
    if not target.is_relative_to(root):
        return problems + [f"{location}: local production dependency {name} leaves the workspace"]
    destination, layer = target.relative_to(root), location.parts[0]
    if layer == "plugins" and destination.parts[0] in {"plugins", "app", "clients"}:
        problems.append(f"{location}: production dependency {name} must use commons/contracts instead of {destination}")
    if layer == "commons" and destination.parts[0] not in {"commons", "kernel"}:
        problems.append(f"{location}: shared code must not depend on {destination}")
    if layer == "kernel" and destination.parts[0] != "kernel":
        problems.append(f"{location}: the Cordis framework must not depend on CodeAgent layers")
    private_contracts = {Path("commons/contracts/services"), Path("commons/contracts/worker-host"), Path("commons/contracts/edge")}
    if layer == "clients" and (destination.parts[0] in {"plugins", "app", "kernel"} or destination in private_contracts):
        problems.append(f"{location}: clients must use public contracts instead of runtime implementations or Service slots")
    if destination.parts[0] == "kernel" and destination != Path("kernel/cordis-kernel"):
        problems.append(f"{location}: kernel/ only contains the Cordis framework")
    return problems


def adapter_problems(member, location, namespaces, targets):
    layer = location.parts[0]
    problems = []
    if layer == "plugins" and not (member / "src/plugin.rs").is_file():
        problems.append(f"{location}: Cordis adapters require src/plugin.rs")
    if layer in {"kernel", "examples", "codeagent-plugin-tutorial"}:
        return problems
    sources = set((member / "src").rglob("*.rs"))
    for target in targets:
        if set(target["kind"]) & {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro", "bin", "custom-build"}:
            entry = Path(target["src_path"])
            sources.add(entry)
            sources.update(source for source in entry.parent.rglob("*.rs")
                           if not set(source.relative_to(entry.parent).parts) & {"tests", "examples", "benches", "target"})
    for source in sorted(sources):
        if not implements_plugin(source.read_text(encoding="utf-8-sig"), namespaces):
            continue
        relative = source.relative_to(member)
        if layer != "plugins" or (relative != Path("src/plugin.rs") and relative.parts[:2] != ("src", "plugin")):
            problems.append(f"{location / relative}: Cordis lifecycle belongs in plugins/<business-domain>/<crate>/src/plugin.rs or src/plugin/")
    return problems


def check_boundaries(root):
    root = root.resolve()
    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8-sig"))["workspace"]
    inherited = workspace.get("dependencies", {})
    problems = []
    for member, targets in workspace_members(root):
        location = member.relative_to(root)
        manifest = tomllib.loads((member / "Cargo.toml").read_text(encoding="utf-8-sig"))
        problems.extend(ownership_problems(location, manifest))
        namespaces = {"cordis_kernel"}
        for table in dependency_tables(manifest):
            for name, dependency in table.items():
                base = member
                if isinstance(dependency, dict) and dependency.get("workspace"):
                    dependency, base = inherited[name], root
                package = dependency.get("package", name) if isinstance(dependency, dict) else name
                if package == "cordis-kernel":
                    namespaces.add(name.replace("-", "_"))
                problems.extend(dependency_problems(root, location, name, dependency, base))
        problems.extend(adapter_problems(member, location, namespaces, targets))
    return sorted({problem.replace("\\", "/") for problem in problems})


if __name__ == "__main__":
    violations = check_boundaries(ROOT)
    for violation in violations:
        print(violation)
    if violations:
        raise SystemExit(1)
    print("Plugin dependency boundaries are valid.")
