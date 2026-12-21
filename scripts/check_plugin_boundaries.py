"""Check Cargo workspace dependencies, Cordis adapter ownership, and bootstrap scope."""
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
# Host-facing composition plugins that coordinate several domains sit directly under
# plugins/ instead of claiming one business domain. Their domain label is the directory name.
ROOT_LEVEL_PLUGINS = {"session-controller", "session-state", "task-jobs"}
WIRE_DEPENDENCIES = {"serde", "serde_json", "schemars"}
NON_CODE = re.compile(
    r"//[^\n]*|/\*|(?P<raw>(?:br|cr|r)(?P<hashes>\#*)\")|(?:b|c)?\""
    r"|(?:b)?'(?:\\(?:u\{[^}]*\}|x..|.)|[^'\\])'"
)
# Preserve recognizable legacy reads as a single token, without matching text
# inside Rust comments or strings. Only reads are eligible, never writes or enumeration.
LEGACY_READ = re.compile(
    r'(?<![\w:.])(?:std::)?env::var(?:_os)?\((?:\w+|"\w+")\)'
)
ENVIRONMENT_TOKENS = re.compile(NON_CODE.pattern + rf"|(?P<legacy_read>{LEGACY_READ.pattern})")
RUST_PATH = r"(?:::)?[A-Za-z_]\w*(?:\s*::\s*[A-Za-z_]\w*)*"


def dependency_tables(manifest):
    for scope in (manifest, *manifest.get("target", {}).values()):
        for section in ("dependencies", "build-dependencies", "build_dependencies"):
            yield scope.get(section, {}), True
        for section in ("dev-dependencies", "dev_dependencies"):
            yield scope.get(section, {}), False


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


def rust_code(source, *, keep_environment=False):
    """Mask comments and literals, retaining items, lifetimes and import paths."""
    parts, position = [], 0
    tokens = ENVIRONMENT_TOKENS if keep_environment else NON_CODE
    while match := tokens.search(source, position):
        parts.append(source[position:match.start()])
        position = match.end()
        if match.lastgroup == "legacy_read":
            parts.append(match.group())
            continue
        if match.group() == "/*":
            position = skip_comment(source, position)
        elif match.group("raw"):
            end = source.find('"' + match.group("hashes"), position)
            position = len(source) if end < 0 else end + 1 + len(match.group("hashes"))
        elif match.group().endswith('"'):
            position = skip_string(source, position)
            if keep_environment and re.search(r"#\s*\[\s*(?:unsafe\s*\(\s*)?link_name\s*=\s*$", parts[-1]):
                parts.append(source[match.end():position - 1])
        parts.append(" ")
    parts.append(source[position:])
    return re.sub(r"\br#([A-Za-z_]\w*)", r"\1", "".join(parts))


def rust_string_literals(source):
    """Yield string literal contents, skipping comments and character literals."""
    position = 0
    while match := NON_CODE.search(source, position):
        token = match.group()
        if token == "/*":
            position = skip_comment(source, match.end())
            continue
        if match.group("raw"):
            end = source.find('"' + match.group("hashes"), match.end())
            if end < 0:
                return
            yield source[match.end():end]
            position = end + 1 + len(match.group("hashes"))
            continue
        if token.startswith("//"):
            position = match.end()
            continue
        if token.endswith('"'):
            end = skip_string(source, match.end())
            yield source[match.end():end - 1]
            position = end
            continue
        position = match.end()


def implements_plugin(source, namespaces, trait_paths=()):
    return scope_implements_plugin(rust_code(source), namespaces, trait_paths=trait_paths)


def split_scopes(code):
    """Separate lexical blocks while retaining grouped use items as one item."""
    parts, children, position, skipped = [], [], 0, 0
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
        children.append((code[start:end - 1], module, match.start() - skipped))
        skipped += end - 1 - start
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


def scope_implements_plugin(code, namespaces, inherited_names=(), trait_paths=()):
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
    for item in imports:
        path, _, alias = item.partition(" as ")
        if path in trait_paths:
            names.add(alias.strip() or path.rsplit("::", 1)[-1])
        if path.endswith("::*"):
            names.update(value.rsplit("::", 1)[-1] for value in trait_paths
                         if value.rsplit("::", 1)[0] == path[:-3])
    paths = [re.escape(name) for name in names]
    paths.extend(re.escape(value) for value in trait_paths)
    paths.extend(r"(?:::)?" + re.escape(name) + r"\s*::\s*Plugin" for name in visible_namespaces)
    pattern = r"\bimpl\b[^;{}]*?(?<![\w:])(?:" + "|".join(paths) + r")\s+for\b"
    return bool(re.search(pattern, code, re.DOTALL)) or any(
        scope_implements_plugin(child, namespaces if module else visible_namespaces,
                                () if module else names, trait_paths)
        for child, module, _ in children)


PLUGIN_ROOT = ("crates", "core", "plugins")
PUBLIC_CONTRACTS = Path("crates/core/contracts")
PRIVATE_SERVICES = Path("crates/core/contracts/core-runtime-services")
BOOTSTRAP = Path("crates/core/bootstrap")
BOOTSTRAP_SOURCE = BOOTSTRAP / "src"
BOOTSTRAP_MANIFEST = BOOTSTRAP / "Cargo.toml"
BOOTSTRAP_RUNTIME = Path("crates/core/bootstrap-runtime")
BOOTSTRAP_RUNTIME_SOURCE = BOOTSTRAP_RUNTIME / "src"
BOOTSTRAP_RUNTIME_MANIFEST = BOOTSTRAP_RUNTIME / "Cargo.toml"
# Ratchet baselines: lower them when bootstrap code is removed. Raising a
# baseline requires a design review of the composition-root boundary.
BOOTSTRAP_API_LITERAL_BASELINE = 55
BOOTSTRAP_ROUTE_CALL_BASELINE = 14
BOOTSTRAP_STATE_FIELD_BASELINES = {
    "ServerState": (BOOTSTRAP_RUNTIME_SOURCE / "models.rs", 25),
    "LocalService": (BOOTSTRAP_RUNTIME_SOURCE / "service.rs", 37),
}
BOOTSTRAP_PATH_DEPENDENCY_PREFIXES = (
    Path("crates/core/bootstrap-agent-kernel"),
    Path("crates/core/plugins"),
    Path("crates/core/contracts"),
    Path("crates/common"),
    Path("crates/compatibility"),
    Path("crates/core/bootstrap-plan"),
    Path("crates/core/bootstrap-backup"),
    Path("crates/core/bootstrap-recovery"),
    Path("crates/core/bootstrap-transport"),
)
# Root-level names of the core-bootstrap facade. Keep this list in sync with the
# explicit re-exports in crates/core/bootstrap/src/lib.rs.
BOOTSTRAP_PUBLIC_NAMES = frozenset({
    # Composition-owned items.
    "AssembleError", "RunningCore", "assemble",
    # Signature closure and host embedding.
    "AssemblyContext", "AssemblyPlanError", "AssemblyRequest", "HostAssembly", "HostMount",
    "LocalService", "LocalServiceProfile", "ShutdownError", "ShutdownReason",
    # Default plan compatibility.
    "assembly_plan",
    # Runtime status and agent-kernel modules.
    "AgentKernelStartup", "ReasonCode", "RegisteredRoute", "ServiceState", "ServiceStatus",
    "StatusFile", "cutover", "dual_read", "host_adapter", "migration",
    "mount_sse_event_bus", "platform_login", "runtime_facade",
    # Builtin persistence and plugin operations.
    "BuiltinPersistenceAction", "BuiltinPersistencePhase", "BuiltinPersistencePreview",
    "BuiltinPersistenceStatus", "BuiltinPluginStatus", "BuiltinPluginTarget",
    "builtin_persistence_receipt", "builtin_persistence_status", "builtin_plugin_receipt",
    "builtin_plugin_status", "confirm_builtin_persistence", "confirm_builtin_plugin",
    "preview_builtin_persistence", "preview_builtin_plugin", "install_local_plugin",
    "revoke_local_plugin",
    # Worker, plugin inventory, and WASI bindings.
    "InstalledPluginInventory", "InstalledWorkerRuntime", "WorkerBinding",
    "initialize_local_worker_state", "confirm_local_session_recovery", "WasiMemoryBinding",
    "WasiTextBinding", "WasiTextCatalog", "WasiTextGateway", "VerifiedWorkerProvider",
    "VerifiedWorkerTextTool", "WorkerTextGateway",
    # Status observation.
    "ActivityObservation", "CordisObservation", "RuntimeObservations", "SqliteObservation",
    # Model catalog and persistence errors.
    "AuthorizedModelCatalogQuery", "ModelCatalogQuery", "TurnPersistenceError",
    # Side effects and tool fingerprints.
    "ArtifactGateway", "compose_fingerprints",
    # Wire and host models.
    "ApprovalRespondRequest", "BackupRecoveryReadiness", "BackupRecoveryTiming",
    "CancelTurnRequest", "CapabilitiesResponse", "CapabilityHttpRequest",
    "CreateSessionRequest", "ErrorResponse", "EventBatchResponse", "EventQuery", "EventView",
    "HealthResponse", "PolicyDecisionResponse", "RecoveryResponse", "ResumeTurnRequest",
    "SessionResponse", "SubmitTurnRequest", "TurnResponse", "ServiceStatusResponse",
    "SessionSnapshotResponse", "ServerState", "SharedState",
    # Public modules.
    "cli", "desktop_notifications", "device_credentials", "mock_runtime", "observability",
    "scheduler", "turn_runner",
    # Root functions.
    "router", "system_time",
})
# Use the same GitCode SSH URLs as the workspace so Cargo resolves one
# source for each repository, including transitive Cordis dependencies.
CORDIS_REPOSITORY = "ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git"
CORDIS_PACKAGES = {"cordis-rs", "cordis-plugin-sdk", "cordis-loader"}
CONTRACTS_REPOSITORY = "ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git"
CONTRACTS_PACKAGES = {
    "agent-core-spec",
    "core-contracts", "core-domain-events", "core-wire", "boundary-wire", "core-proto",
    "context-management-contracts", "agent-runtime-contracts", "tool-execution-contracts",
    "model-access-contracts", "configuration-and-feature-flags-contracts",
    "identity-and-credentials-contracts", "authorization-and-approval-contracts",
    "background-jobs-contracts", "observability-service-contracts", "storage-contracts",
    "fs-contracts", "plugin-framework-contracts", "sdk-integration-contracts",
    "task-jobs-contracts", "environment-management-contracts",
    "lightweight-memory-monitor-contracts",
    "session-controller-contracts",
}
FLAGHUB_PACKAGE = "codeagent-flaghub-sdk"
FLAGHUB_REPOSITORY = re.compile(
    r"(?:^|[/:@])gitcode\.com[/:]rit-cac/codeagent-flaghub-sdk(?:\.git)?(?:/?[?#]|/?$)",
    re.IGNORECASE,
)
FORBIDDEN_TOOL_ABSTRACTIONS = {
    "SearchBackend": "Glob/Grep must consume SubprocessExecutor directly",
}
FORBIDDEN_TOOL_PROCESS_NAMESPACES = {
    "std::process": "std::process::Command",
    "tokio::process": "tokio::process::Command",
}
ALLOWED_TOOL_PROCESS_PATHS = {
    "std::process": {"std::process::ExitCode"},
    "tokio::process": set(),
}
FORBIDDEN_TOOL_FILE_NAMESPACES = {
    "std::fs": "std::fs",
    "tokio::fs": "tokio::fs",
}
NON_PRODUCTION_TARGET_KINDS = {"test", "bench"}
NON_PRODUCTION_SOURCE_DIRECTORIES = {"tests", "benches", "target"}
LIFECYCLE_EXCLUDED_TARGET_KINDS = NON_PRODUCTION_TARGET_KINDS | {"example"}
LIFECYCLE_EXCLUDED_SOURCE_DIRECTORIES = NON_PRODUCTION_SOURCE_DIRECTORIES | {"examples"}
TOOL_RUNTIME = Path("crates/core/plugins/tools-and-extensions/tool-runtime")
WORKSPACE_MANAGEMENT = Path("crates/core/plugins/infrastructure/workspace-management")
SDK_INTEGRATION = Path("crates/core/plugins/interfaces-and-services/sdk-integration")
MODEL_SELECTION_STORAGE = Path("crates/core/model-management/model-selection-storage")
# 开发视图 §7: plugins reach isolated units only through the extension_management
# contract sub-crate; crates/compatibility holds the kernel extension subsystem.
COMPATIBILITY_ROOT = Path("crates/compatibility")
EXTERNAL_WIRE = COMPATIBILITY_ROOT / "external-wire"
# 开发视图 §7: the kernel extension subsystem depends only on contracts,
# external-wire and ecosystem-registry, never on Core plugin implementations.
EXTENSION_SUBSYSTEM_ALLOWED_TARGETS = {"contract", "external-contract"}
EXTENSION_SUBSYSTEM_ALLOWED_CRATES = {"ecosystem-registry"}


def layer_of(location):
    parts = location.parts
    if not parts:
        return "unknown"
    if parts[:1] == ("CodeAgentContracts",):
        return "contract"
    if parts[:3] == PLUGIN_ROOT:
        return "plugin"
    if parts[:3] == ("crates", "core", "contracts"):
        return "contract"
    if parts[:3] == ("crates", "core", "wire"):
        return "wire"
    if location.is_relative_to(BOOTSTRAP) or location.is_relative_to(BOOTSTRAP_RUNTIME):
        return "runtime"
    # The model domain owns the SQLite adapter; session storage calls it inside its transaction.
    if parts[:2] == ("crates", "common") or location == MODEL_SELECTION_STORAGE:
        return "common"
    if parts[:2] == ("crates", "compatibility"):
        return "external-contract" if location.name == "external-wire" else "adapter"
    if parts[0] == "apps":
        return "app"
    if parts[0] == "clients":
        return "client"
    if parts[:2] == ("examples", "plugins"):
        return "tutorial"
    return "unknown"


def ownership_problems(location, manifest):
    if layer_of(location) != "plugin":
        return []
    problems = []
    ownership = manifest.get("package", {}).get("metadata", {}).get("codeagent", {})
    if len(location.parts) == 4 and location.name in ROOT_LEVEL_PLUGINS:
        owner = location.name
    elif len(location.parts) == 5 and location.parts[3] in PLUGIN_DOMAINS:
        owner = location.parts[3]
    else:
        return [f"{location}: plugins belong in crates/core/plugins/<business-domain>/<L2>"]
    if ownership.get("domain") != owner:
        problems.append(f"{location}: package.metadata.codeagent.domain must match its business directory")
    expected = location.name.replace("-", "_")
    if ownership.get("plugin_id") != expected or ownership.get("logical_plugins") != [expected]:
        problems.append(f"{location}: one L2 crate must declare exactly its own plugin_id and logical_plugins")
    if manifest["package"]["name"] != "codeagent-plugin-" + location.name:
        problems.append(f"{location}: plugin packages use the codeagent-plugin-<L2> prefix")
    return problems


def dependency_identity(name, dependency):
    if isinstance(dependency, dict):
        return dependency.get("package", name), dependency.get("git", "")
    return name, ""


def is_flaghub_sdk(package, source=""):
    return package == FLAGHUB_PACKAGE or FLAGHUB_REPOSITORY.search(source) is not None


def dependency_problems(root, location, name, dependency, base):
    problems = []
    package = dependency.get("package", name) if isinstance(dependency, dict) else name
    if location == Path("crates/core/wire/core-wire") and (
        package not in WIRE_DEPENDENCIES
        or (isinstance(dependency, dict) and ("path" in dependency or "git" in dependency))
    ):
        problems.append(f"{location}: wire DTOs only depend on {', '.join(sorted(WIRE_DEPENDENCIES))} (found {package})")
    if not isinstance(dependency, dict):
        return problems
    layer = layer_of(location)
    if "git" in dependency:
        repository = dependency["git"]
        if repository.rstrip("/") == CORDIS_REPOSITORY and package in CORDIS_PACKAGES:
            destination, target_layer = Path("CodeAgent-Cordis") / package, "cordis"
        elif package in CONTRACTS_PACKAGES and repository.rstrip("/") == CONTRACTS_REPOSITORY:
            destination, target_layer = Path("CodeAgentContracts") / package, "contract"
        else:
            return problems + [
                f"{location}: git dependency {name} must come from the Cordis framework or the Agent contracts repository "
                f"via GitCode SSH ({CORDIS_REPOSITORY} or {CONTRACTS_REPOSITORY})"
            ]
    elif "path" in dependency:
        target = (base / dependency["path"]).resolve()
        if not target.is_relative_to(root):
            return problems + [f"{location}: local production dependency {name} leaves the workspace"]
        destination = target.relative_to(root)
        target_layer = layer_of(destination)
    else:
        return problems
    if layer == "plugin" and target_layer in {"plugin", "runtime", "app", "client"}:
        # Permission and approval keep their protocols inside their own plugin crates, so the approval
        # plugin is allowed to depend on the permission plugin for the types they share.
        allowed_plugin_dependency = (location.name == "permission-approval" and name == "codeagent-plugin-permission"
                                     and location.parent.name == "agent-permissions-and-security"
                                     and destination == Path("crates/core/plugins/agent-permissions-and-security/permission"))
        # Tool suites install their own rewriters and before policies inside their Cordis
        # generation, which requires the owned installer that only tool-runtime provides.
        tool_suite_dependency = (
            location.is_relative_to(Path("crates/core/plugins/tools-and-extensions"))
            and name == "codeagent-plugin-tool-runtime"
            and destination == TOOL_RUNTIME
        )
        # task.notification 由根级 task_jobs 插件发布，Agent Runtime 订阅同一个 Cordis 事件；
        # Cordis 按类型身份路由，发布方与订阅方必须共用同一个 Rust 类型，而契约仓目前还没有
        # 该事件的 Event 实现，因此只允许这一处跨插件引用事件定义。
        task_notification_dependency = (
            location == Path("crates/core/plugins/execution-and-scheduling/agent-runtime")
            and name == "codeagent-plugin-task-jobs"
            and destination == Path("crates/core/plugins/task-jobs")
        )
        # Workspace management keeps its protocol inside its own plugin crate, so any plugin may
        # depend on it to call the Workspace service.
        workspace_management_dependency = (name == "codeagent-plugin-workspace-management"
                                           and destination == WORKSPACE_MANAGEMENT)
        # ecosystem-compatibility consumes the platform-owned SSE event-bus service.
        # The port currently lives in the sdk-integration plugin crate; until it moves
        # to a shared contract crate, this edge is the one allowed consumer.
        sdk_integration_dependency = (
            location == Path("crates/core/plugins/tools-and-extensions/ecosystem-compatibility")
            and name == "codeagent-plugin-sdk-integration"
            and destination == SDK_INTEGRATION
        )
        allowed_plugin_dependency = (
            allowed_plugin_dependency
            or tool_suite_dependency
            or task_notification_dependency
            or workspace_management_dependency
            or sdk_integration_dependency
        )
        if not (target_layer == "plugin" and allowed_plugin_dependency):
            problems.append(f"{location}: production dependency {name} must use shared contracts instead of {destination}")
    # 开发视图 §7: plugins must not depend on non-contract crates under
    # crates/compatibility. Isolation-unit capabilities are reached through the
    # extension_management contract sub-crate. external-wire is a contract and
    # stays allowed; the one existing implementation edge is registered below
    # until ecosystem_compatibility consumes the port instead.
    if (layer == "plugin" and target_layer == "adapter"
            and destination.is_relative_to(COMPATIBILITY_ROOT)
            and not destination.is_relative_to(EXTERNAL_WIRE)):
        ecosystem_compatibility_dependency = (
            location == Path("crates/core/plugins/tools-and-extensions/ecosystem-compatibility")
            and destination == COMPATIBILITY_ROOT / "plugin-host-manager"
        )
        # 开发视图 §7：extension_management 可直接使用其实现组件（内核扩展子系统
        # 是它的组成元素）；这是设计许可，区别于 ecosystem-compatibility 的迁移期例外。
        extension_management_dependency = (
            location == Path("crates/core/plugins/tools-and-extensions/extension-management")
        )
        if not (ecosystem_compatibility_dependency or extension_management_dependency):
            problems.append(
                f"{location}: plugins must not depend on the kernel extension subsystem "
                f"({destination}); use the extension_management contract sub-crate"
            )
    # 开发视图 §7: crates/compatibility implementation crates depend only on
    # contracts, external-wire and ecosystem-registry, never on plugin code.
    if layer == "adapter" and location.is_relative_to(COMPATIBILITY_ROOT):
        allowed = (target_layer in EXTENSION_SUBSYSTEM_ALLOWED_TARGETS
                   or destination.name in EXTENSION_SUBSYSTEM_ALLOWED_CRATES
                   or destination == EXTERNAL_WIRE)
        if not allowed:
            problems.append(
                f"{location}: kernel extension subsystem may depend only on contracts, "
                f"external-wire and ecosystem-registry (found {destination})"
            )
    shared = {"contract", "wire", "common", "external-contract"}
    if layer in shared and target_layer in {"plugin", "runtime", "app", "client", "adapter"}:
        problems.append(f"{location}: shared code must not depend on {destination}")
    if layer == "client" and (target_layer in {"plugin", "runtime", "app", "cordis", "adapter"}
                              or destination.is_relative_to(PRIVATE_SERVICES)):
        problems.append(f"{location}: clients must use public contracts instead of runtime implementations or Service slots")
    if layer == "app" and target_layer == "plugin":
        problems.append(f"{location}: app entry points must select implementations through core-bootstrap")
    return problems



def crate_reexport_edges(member, sources, namespaces):
    """Collect public re-exports across source files and inline modules."""
    edges = []
    def normalize(path, module):
        path = path.lstrip(":")
        if path.startswith("self::"):
            return module + path[6:]
        while path.startswith("super::"):
            module = module.rstrip(":").rsplit("::", 1)[0] + "::"
            path = path[7:]
        return module + path if not path.startswith("crate::") and path.split("::")[0] not in namespaces else path
    def visit(code, module):
        # Remove named module bodies before reading this module's exports.
        while match := re.search(r"\bmod\s+(\w+)\s*\{", code):
            end, depth = match.end(), 1
            while end < len(code) and depth:
                depth += (code[end] == "{") - (code[end] == "}")
                end += 1
            visit(code[match.end():end-1], module + match[1] + "::")
            code = code[:match.start()] + " " + code[end:]
        own, _ = split_scopes(code)
        for tree in re.findall(r"\bpub(?:\s*\([^)]*\))?\s+use\s+([^;]+);", own):
            for item in use_paths(tree):
                path, _, alias = item.partition(" as ")
                target = module + (alias.strip() or path.rsplit("::", 1)[-1])
                edges.append((target, normalize(path, module)))
    for source in sources:
        relative = source.relative_to(member)
        parts = list(relative.with_suffix("").parts)
        if parts and parts[0] == "src": parts.pop(0)
        if parts and parts[-1] in {"lib", "main", "mod"}: parts.pop()
        visit(rust_code(source.read_text(encoding="utf-8-sig")), "crate::" + "".join(part + "::" for part in parts))
    return edges


def crate_trait_exports(member, sources, namespaces):
    """Resolve public re-export chains across source files and inline modules."""
    edges = crate_reexport_edges(member, sources, namespaces)
    known = {namespace + "::Plugin" for namespace in namespaces}
    for _ in range(len(edges) + 1):
        previous = set(known)
        for target, origin in edges:
            if origin in known: known.add(target)
            if origin.endswith("::*"):
                for path in tuple(known):
                    if path.rsplit("::", 1)[0] == origin[:-3]:
                        known.add(target[:-1] + path.rsplit("::", 1)[-1])
        if previous == known: break
    return known

def is_adapter_root(relative):
    """适配代码位于 src/plugin.rs、src/plugin/，或版本化遗留模块的 src/<版本>/plugin/。"""
    parts = relative.parts
    return (relative == Path("src/plugin.rs") or parts[:2] == ("src", "plugin")
            or len(parts) > 2 and parts[0] == "src" and parts[2] == "plugin")


def production_sources(member, targets, *, excluded_target_kinds=NON_PRODUCTION_TARGET_KINDS,
                       excluded_source_directories=NON_PRODUCTION_SOURCE_DIRECTORIES):
    """Collect Rust sources reachable from Cargo production target roots."""
    sources = set()
    excluded_entries = {
        Path(target["src_path"]).resolve()
        for target in targets
        if set(target["kind"]) & excluded_target_kinds
    }

    def add_tree(root):
        if not root.is_dir():
            return
        for source in root.rglob("*.rs"):
            relative = source.relative_to(member)
            if (source.resolve() not in excluded_entries
                    and not set(relative.parts) & excluded_source_directories):
                sources.add(source)

    add_tree(member / "src")
    for target in targets:
        if set(target["kind"]) & excluded_target_kinds:
            continue
        entry = Path(target["src_path"]).resolve()
        if not entry.is_relative_to(member):
            continue
        sources.add(entry)
        add_tree(entry.parent)
    return sources


def expanded_imports(code):
    return [item for tree in re.findall(r"\buse\s+([^;]+);", code)
            for item in use_paths(tree)]


def extern_crate_aliases(code):
    for source, alias in re.findall(
        r"\bextern\s+crate\s+([A-Za-z_]\w*)(?:\s+as\s+([A-Za-z_]\w*))?\s*;",
        code,
    ):
        if alias != "_":
            yield source, alias or source


def crate_root_aliases(code, roots):
    """Resolve whole-crate aliases, including chains and grouped `self as` imports."""
    aliases = set(roots)
    edges = []
    for item in expanded_imports(code):
        path, separator, alias = item.partition(" as ")
        if not separator:
            continue
        parts = path.strip().lstrip(":").split("::")
        if len(parts) == 1 or (len(parts) == 2 and parts[1] == "self"):
            edges.append((parts[0], alias.strip()))
    edges.extend(extern_crate_aliases(code))
    for _ in range(len(edges) + 1):
        before = set(aliases)
        aliases.update(alias for source, alias in edges if source in aliases and alias != "_")
        if aliases == before:
            break
    return aliases


def canonicalize_root(path, canonical_root, aliases):
    parts = path.strip().lstrip(":").split("::")
    if parts and parts[0] in aliases:
        parts[0] = canonical_root
    return "::".join(parts)


def rust_path_pattern(path):
    return r"\b" + r"\s*::\s*".join(map(re.escape, path.split("::"))) + r"\b"


def references_namespace(code, namespace, allowed_paths=(), root_names=()):
    """Detect a canonical namespace through direct paths, imports and crate aliases."""
    canonical_root = namespace.split("::", 1)[0]
    aliases = crate_root_aliases(code, set(root_names) | {canonical_root})
    imports = expanded_imports(code)
    direct_code = re.sub(r"\buse\s+[^;]+;", " ", code)
    direct_code = re.sub(r"\bextern\s+crate\s+[^;]+;", " ", direct_code)

    for allowed in allowed_paths:
        suffix = allowed.removeprefix(canonical_root)
        for alias in aliases:
            direct_code = re.sub(rust_path_pattern(alias + suffix), " ", direct_code)
    suffix = namespace.removeprefix(canonical_root)
    if any(re.search(rust_path_pattern(alias + suffix), direct_code) for alias in aliases):
        return True

    for item in imports:
        path = item.partition(" as ")[0].strip().lstrip(":")
        canonical = canonicalize_root(path, canonical_root, aliases)
        if canonical == canonical_root + "::*":
            return True
        if any(canonical == allowed or canonical.startswith(allowed + "::")
               for allowed in allowed_paths):
            continue
        if canonical == namespace or canonical.startswith(namespace + "::"):
            return True
    return False


# 宿主删除 agent-runtime v1 后用于顶替其 Cordis 适配器的临时 mock 目录；
# V2 宿主接入后随 mock 一起删除。
MOCK_ADAPTER_ROOT = Path("crates/core/bootstrap-runtime/src/mock_runtime")


def adapter_problems(member, location, namespaces, sources):
    layer = layer_of(location)
    problems = []
    owns_adapter = layer == "plugin" or location in {
        Path("crates/common/cmdline-host"),
        Path("crates/common/cli-framework"),
    }
    if owns_adapter and not (member / "src/plugin.rs").is_file():
        problems.append(f"{location}: Cordis adapters require src/plugin.rs")
    if layer == "tutorial":
        return problems
    exports = crate_trait_exports(member, sources, namespaces)
    for source in sorted(sources):
        if not implements_plugin(source.read_text(encoding="utf-8-sig"), namespaces, exports):
            continue
        relative = source.relative_to(member)
        # 宿主删除 agent-runtime v1 后，用 mock 适配器顶替它发布的 Cordis 服务。
        # 这些适配器随 V2 宿主接入一起删除；范围限定在 mock 模块内。
        if (location / relative).is_relative_to(MOCK_ADAPTER_ROOT):
            continue
        if not owns_adapter or not is_adapter_root(relative):
            problems.append(f"{location / relative}: Cordis lifecycle belongs in src/plugin.rs or src/plugin/ of an approved L0 or L2 plugin crate")
    return problems


REMOVED_SERVICE_METHOD = r"(lookup_service|try_service|peek_service)\s*(?=::\s*<|\()"
CONTEXT_CHAIN = r"(?:\s*\.\s*(?:context|root|clone)\s*\(\s*\))*"
SERVICE_RECEIVER = re.compile(rf"(?<![\w:.])({RUST_PATH})({CONTEXT_CHAIN})\s*\.\s*{REMOVED_SERVICE_METHOD}")
SERVICE_TYPE = re.compile(
    rf"(?<![\w:])(?:<\s*({RUST_PATH})\s*>|({RUST_PATH}))\s*::\s*{REMOVED_SERVICE_METHOD}"
)
RUST_REFERENCE = r"(?:&\s*(?:'\w+\s+)?(?:mut\s+)?)?"
LET_PATTERN = r"\blet\s+((?:[^;{}=]|\{\})+?)\s*=(?!=|>)"
CONDITION_LET = re.compile(LET_PATTERN)
BLOCK_CONDITION = re.compile(rf"\b(?:if|while)\s+((?:{LET_PATTERN}|(?!\blet\b)[^;{{}}])+)(?=\{{)")


def pattern_binding_names(pattern):
    # Qualified paths, constructors and explicit field labels do not bind names.
    pattern = re.sub(rf"(?<![\w:]){RUST_PATH}\s*(?=:(?!:)|[({{])", "", pattern)
    pattern = re.sub(r"\b\w+(?:::\w+)+\b", "", pattern)
    return set(re.findall(r"\b[A-Za-z_]\w*\b", pattern)) - {"ref", "mut", "_"}


def match_arm_ranges(code):
    """Locate arm patterns, guards and expressions in a flattened match body."""
    stack = []
    start = 0
    arm = None
    block_end = None
    for token in re.finditer(r"::\s*<|=>|\{\}|[()\[\]<>,]", code):
        value = token[0]
        if value in {"(", "["} or value.startswith("::") or (value == "<" and stack and stack[-1] == ">"):
            stack.append({"(": ")", "[": "]"}.get(value, ">"))
        elif stack:
            if value == stack[-1]:
                stack.pop()
        elif value == ",":
            if arm:
                yield *arm, token.start()
            start, arm, block_end = token.end(), None, None
        elif value == "=>" and arm is None:
            arm = (start, token.start())
        elif value == "{}" and arm:
            if block_end is None or re.match(r"\s*else\b", code[block_end:token.start()]):
                block_end = token.end()
        elif value == "=>" and block_end is not None:
            # A block expression can end its arm without a comma.
            yield *arm, block_end
            arm, block_end = (block_end, token.start()), None
    if arm:
        yield *arm, len(code)


def block_receiver_bindings(prefix, bindings, condition_patterns):
    """Retain visible receivers, removing names introduced by block patterns."""
    bindings = dict(bindings)
    patterns = list(condition_patterns)
    loop = re.search(r"\bfor\s+(.+?)\s+in\b[^;{}]*$", prefix)
    if loop:
        patterns.append(loop[1])
    closure = re.search(r"\|([^|]*)\|\s*(?:->[^;{}]*)?$", prefix)
    if closure:
        patterns.append(closure[1])
    for pattern in patterns:
        for name in re.findall(r"\b[A-Za-z_]\w*\b", pattern):
            bindings.pop(name, None)
    return bindings


def function_type_parameters(signature):
    """Extract type parameter names and the remaining signature."""
    if not signature.startswith("<"):
        return set(), signature
    names = set()
    delimiters = {"<": ">", "(": ")", "[": "]"}
    stack = [">"]
    start = 1
    for token in re.finditer(r"->|[<>()\[\],]", signature[1:]):
        value = token[0]
        if len(stack) == 1 and value in {",", ">"}:
            parameter = signature[start:1 + token.start()].strip()
            name = re.match(r"(?:#\s*\[[^\]]*\]\s*)*(?!const\b)([A-Za-z_]\w*)", parameter)
            if name:
                names.add(name[1])
            start = 1 + token.end()
            if value == ">":
                return names, signature[start:]
        elif value == stack[-1]:
            stack.pop()
        elif value in delimiters:
            stack.append(delimiters[value])
    return names, ""


def service_type_of(path, symbols):
    return symbols.get(re.sub(r"\s+", "", path))


def cordis_service_calls(code, roots, inherited, bindings, *, crate_root=True):
    """Track Cordis receivers using local type and constructor evidence."""
    code, children = split_scopes(code)
    local_modules = set(re.findall(r"\bmod\s+(\w+)\s*(?=\{|;)", code))
    aliases = crate_root_aliases(code, roots - local_modules)
    framework_types = ("Context", "Runtime", "PluginRunContext")
    symbols = dict(inherited)
    for path in inherited:
        if path.split("::", 1)[0] in local_modules:
            del symbols[path]
    symbols.update({f"{alias}::{name}": name for alias in aliases for name in framework_types})
    absolute_roots = roots
    if crate_root:
        # Only crate-root extern declarations add aliases to the extern prelude.
        absolute_roots = roots | {alias for source, alias in extern_crate_aliases(code) if source in roots}
    symbols.update({f"::{root}::{name}": name for root in absolute_roots for name in framework_types})
    for item in expanded_imports(code):
        path, _, alias = item.partition(" as ")
        if path.endswith("::*"):
            for name in framework_types:
                if kind := symbols.get(path[:-1] + name):
                    symbols[name] = kind
        else:
            symbols[alias.strip() or path.rsplit("::", 1)[-1]] = symbols.get(path)
    for name in re.findall(r"\b(?:struct|enum|trait)\s+(\w+)", code):
        symbols.pop(name, None)

    for name, path in re.findall(rf"\btype\s+(\w+)\s*=\s*({RUST_PATH})\s*;", code):
        symbols[name] = service_type_of(path, symbols)

    def receiver_kind(kind, chain):
        for method in re.findall(r"\.\s*(\w+)", chain):
            if method == "context" and kind in {"Runtime", "PluginRunContext"}:
                kind = "Context"
            elif method != "clone" and not (method == "root" and kind == "Context"):
                return None
        return kind

    service_contexts = {"Context", "PluginRunContext"}
    violations = {match[3] for match in SERVICE_TYPE.finditer(code)
                  if service_type_of(match[1] or match[2], symbols) in service_contexts}
    bindings = dict(bindings)
    child_by_offset = {offset: child for child, _, offset in children}

    def restore_pattern(start, end):
        return re.sub(
            r"\{\}",
            lambda braces: "{" + child_by_offset.get(start + braces.start(), "") + "}",
            code[start:end],
        )

    arm_bindings = []
    for start, arrow, end in match_arm_ranges(code):
        pattern = re.split(r"\bif\b", restore_pattern(start, arrow), maxsplit=1)[0]
        arm_bindings.append((start, end, pattern_binding_names(pattern)))

    condition_patterns = {}
    declaration_code = list(code)
    for condition in BLOCK_CONDITION.finditer(code):
        offset = condition.end()
        patterns = []
        for match in CONDITION_LET.finditer(code, *condition.span(1)):
            start, end = match.span(1)
            pattern = restore_pattern(start, end)
            # A named field or constructor in a pattern does not introduce a binding.
            pattern = re.sub(rf"(?<![\w:]){RUST_PATH}\s*(?=:(?!:)|[({{])", "", pattern)
            patterns.append(pattern)
            # Condition bindings must not become declarations in the enclosing scope.
            declaration_code[match.start():match.start() + 3] = "   "
        condition_patterns[offset] = patterns
    declarations = re.finditer(
        r"\blet\s+([^=;]+?)(?:=\s*([^;]*))?;",
        "".join(declaration_code),
    )
    events = [(match.end(), "let", match) for match in declarations]
    events.extend((match.start(), "call", match) for match in SERVICE_RECEIVER.finditer(code))
    events.extend((offset, "block", (child, module)) for child, module, offset in children)
    for offset, event, value in sorted(events, key=lambda item: item[0]):
        if event == "let":
            pattern, expression = value.groups()
            declaration = re.fullmatch(r"\s*(?:mut\s+)?(\w+)\s*(?::\s*(.+))?\s*", pattern)
            if declaration is None:
                start, end = value.span(1)
                annotation = re.search(r"(?<!:):(?!:)", code[start:end])
                if annotation:
                    end = start + annotation.start()
                for name in pattern_binding_names(restore_pattern(start, end)):
                    bindings.pop(name, None)
                continue
            name, annotation = declaration.groups()
            expression = expression or ""
            annotated_type = re.fullmatch(rf"{RUST_REFERENCE}({RUST_PATH})\s*", annotation or "")
            kind = service_type_of(annotated_type[1], symbols) if annotated_type else None
            if not annotation:
                constructor = re.match(rf"({RUST_PATH})\s*::\s*new\s*\(", expression)
                copy = re.fullmatch(rf"{RUST_REFERENCE}(\w+)({CONTEXT_CHAIN})\s*", expression)
                if constructor and service_type_of(constructor[1], symbols) == "Runtime":
                    kind = "Runtime"
                elif copy:
                    kind = receiver_kind(bindings.get(copy[1]), copy[2])
            bindings[name] = kind
        elif event == "call":
            receiver, chain, method = value.groups()
            prefix = code[:offset].rstrip()
            # Expression closures have no child block to isolate their bindings.
            parameters = re.findall(r"\|([^|]*)\|", prefix.rsplit(";", 1)[-1])
            shadowed = any(re.search(rf"\b{re.escape(receiver)}\b", item) for item in parameters)
            shadowed |= any(start <= offset < end and receiver in names
                            for start, end, names in arm_bindings)
            if (not shadowed and not prefix.endswith((".", "::"))
                    and receiver_kind(bindings.get(receiver), chain) in service_contexts):
                violations.add(method)
        else:
            child, module = value
            prefix = code[:offset]
            header = re.search(r"\bfn\s+\w+\b\s*([^;{}]*)$", prefix)
            child_bindings = {}
            child_symbols = symbols
            if header:
                type_parameters, signature = function_type_parameters(header[1])
                child_symbols = {path: kind for path, kind in symbols.items()
                                 if path.split("::", 1)[0] not in type_parameters}
                child_bindings = {
                    name: service_type_of(path, child_symbols)
                    for name, path in re.findall(
                        rf"(?:\(|,)\s*(?:mut\s+)?(\w+)\s*:\s*{RUST_REFERENCE}({RUST_PATH})\s*(?=[,)])",
                        signature,
                    )
                }
            else:
                child_bindings = block_receiver_bindings(
                    prefix, bindings, condition_patterns.get(offset, ()),
                )
                for start, end, names in arm_bindings:
                    if start <= offset < end:
                        for name in names:
                            child_bindings.pop(name, None)
            if module:
                child_symbols = {path: kind for path, kind in symbols.items()
                                 if path.startswith("::")}
            violations.update(cordis_service_calls(
                child, roots if module else roots - local_modules,
                child_symbols, {} if module else child_bindings,
                crate_root=False,
            ))
    return violations


def removed_cordis_service_calls(root, member, namespaces):
    problems = []
    for source in sorted(member.rglob("*.rs")):
        relative = source.relative_to(member)
        if set(relative.parts) & {"target", "tmp", ".git"}:
            continue
        code = rust_code(source.read_text(encoding="utf-8-sig"))
        if not re.search(REMOVED_SERVICE_METHOD, code):
            continue
        for name in sorted(cordis_service_calls(code, namespaces, {}, {})):
            problems.append(
                f"{source.relative_to(root)}: unsupported Cordis v0.3 service API {name}; "
                "use get with call/call_async, or explicit directory reflection"
            )
    return problems


def resolve_import_symbols(symbols, imports, *, include_modules=False):
    """Follow imports of guarded symbols, including module aliases and globs."""
    symbols = dict(symbols)
    for _ in imports:
        additions = {}
        for target, origin in imports:
            origin = origin.removesuffix("::self")
            if origin.endswith("::*"):
                prefix = origin[:-1]
                additions.update(
                    (target.removesuffix("*") + path[len(prefix):], symbol)
                    for path, symbol in symbols.items()
                    if path.startswith(prefix) and (include_modules or "::" not in path[len(prefix):])
                )
            else:
                additions.update(
                    (target + path[len(origin):], symbol)
                    for path, symbol in symbols.items()
                    if path == origin or path.startswith(origin + "::")
                )
        if additions.items() <= symbols.items():
            break
        symbols.update(additions)
    return symbols


ENVIRONMENT_PLUGIN = Path("crates/core/plugins/infrastructure/environment-management")
ENVIRONMENT_IMPLEMENTATION = "codeagent-plugin-environment-management"
ENVIRONMENT_FUNCTIONS = {"var", "var_os", "vars", "vars_os", "set_var", "remove_var"}
ENVIRONMENT_SYMBOLS = {f"std::env::{name}": f"std::env::{name}" for name in ENVIRONMENT_FUNCTIONS}
NATIVE_ENVIRONMENT = re.compile(
    r"\b(?:(?:__secure_|secure_|_w?|w)?(?:getenv|putenv|dupenv)(?:_s)?|setenv|unsetenv|clearenv"
    r"|_?w?environ|__p__w?environ|_NSGetEnviron|(?:Get|Set)Environment(?:Variable|Strings)[AW]?"
    r"|ExpandEnvironmentStrings[AW]?|Rtl(?:Query|Set)EnvironmentVariable(?:_U)?)\b"
)
ENVIRONMENT_IDENTIFIER = re.compile(r"\b(?:" + "|".join(sorted(ENVIRONMENT_FUNCTIONS)) + r"|env)\b")
ENVIRONMENT_USE = re.compile(r"(\bpub(?:\s*\([^)]*\))?\s+)?\buse\s+([^;]+);")
TEST_ITEM = re.compile(r"#\s*\[\s*(?:cfg\s*\(\s*test\s*\)|test)\s*\]")


def without_test_items(code):
    """Skip explicitly test-only Rust items. Keep cfg(any(test, windows)) etc. in scope."""
    parts, position = [], 0
    while match := TEST_ITEM.search(code, position):
        parts.append(code[position:match.start()])
        position = match.end()
        end = re.search(r"[;{}]", code[position:])
        if not end:
            break
        position += end.end()
        depth = int(end[0] == "{")
        while position < len(code) and depth:
            depth += (code[position] == "{") - (code[position] == "}")
            position += 1
    parts.append(code[position:])
    return " ".join(parts)


def environment_imports(code, inherited):
    imports, exports = [], set()
    for public, tree in ENVIRONMENT_USE.findall(code):
        for item in use_paths(tree):
            path, *alias = re.split(r"\s+as\s+", item)
            path = path.removesuffix("::self")
            imports.append((alias[0] if alias else path.rsplit("::", 1)[-1], path))
            if public:
                exports.add(path.removesuffix("::*"))
    imports.extend((alias, path) for path, alias in extern_crate_aliases(code))
    visible = resolve_import_symbols(inherited, imports, include_modules=True)
    violations = {visible[path] for _, path in imports if path in visible}
    if any(f"{path}::var" in visible for path in exports):
        violations.add("std::env")
    return visible, violations


def child_environment_scope(visible):
    return ENVIRONMENT_SYMBOLS | {"super::" + key: value for key, value in visible.items()}


def environment_references(code, inherited=ENVIRONMENT_SYMBOLS):
    """Recognize host functions even when imported, re-exported or used as function values."""
    if not ENVIRONMENT_IDENTIFIER.search(code):
        return set()
    code, children = split_scopes(code)
    visible, violations = environment_imports(code, inherited)
    direct = ENVIRONMENT_USE.sub(" ", code)
    for match in re.finditer(rf"(?<![\w:.]){RUST_PATH}", direct):
        path = re.sub(r"\s+", "", match[0]).lstrip(":")
        # A child file can inherit a private 'use std::env' via its parent.
        if re.fullmatch(r"(?:super::)+env::\w+", path):
            path = "std::env::" + path.rsplit("::", 1)[-1]
        if path in visible:
            violations.add(visible[path])
    for child, module, _ in children:
        scope = child_environment_scope(visible) if module else visible
        violations.update(environment_references(child, scope))
    return violations


def uses_implementation(code, names):
    """Match crate imports and paths without reserving local variables named after Cargo aliases."""
    return (any(crate in names for crate, _ in extern_crate_aliases(code))
            or any(re.split(r"::|\s", item, maxsplit=1)[0] in names for item in expanded_imports(code))
            or any(re.search(rf"(?<![\w.]){re.escape(name)}\s*::", code) for name in names))


def legacy_environment_reads(root):
    """One entry per historical read. Entries must be removed when their call sites go away."""
    path = root / "scripts/legacy_plugin_environment.json"
    if not path.exists():
        return {}
    entries = json.loads(path.read_text(encoding="utf-8-sig"))
    return {Path(*PLUGIN_ROOT) / key: reads for key, reads in entries.items()}


def exempt_existing_reads(code, reads):
    def consume(match):
        if match[0] in reads:
            reads.remove(match[0])
            return " "
        return match[0]

    return LEGACY_READ.sub(consume, code)


def environment_problems(root, sources, environment_roots, legacy):
    problems = []
    scopes = {}
    # Process parent modules first so private aliases inherited via super:: also
    # resolve across ordinary mod foo; / foo.rs / foo/mod.rs boundaries.
    module_roots = {"lib.rs", "main.rs", "mod.rs"}
    for source in sorted(sources, key=lambda s: (len(s.parts), s.name not in module_roots, s)):
        relative = source.relative_to(root)
        text = source.read_text(encoding="utf-8-sig")
        mentions_implementation = any(name in text for name in environment_roots)
        if not (source in scopes or ENVIRONMENT_IDENTIFIER.search(text)
                or NATIVE_ENVIRONMENT.search(text) or mentions_implementation):
            continue
        code = without_test_items(rust_code(text, keep_environment=True))
        if mentions_implementation and uses_implementation(code, environment_roots):
            problems.append(f"{relative}: direct access to {ENVIRONMENT_IMPLEMENTATION} is forbidden; "
                            "use environment-management-contracts")
        if relative in legacy:
            code = exempt_existing_reads(code, legacy[relative])
        inherited = scopes.get(source, ENVIRONMENT_SYMBOLS)
        if re.search(r"\bmod\s+\w+\s*;", code):
            top, _ = split_scopes(code)
            visible, _ = environment_imports(top, inherited)
            folder = source.parent if source.name in module_roots else source.with_suffix("")
            for name in re.findall(r"\bmod\s+(\w+)\s*;", top):
                for child in (folder / f"{name}.rs", folder / name / "mod.rs"):
                    if child in sources:
                        scopes[child] = child_environment_scope(visible)
        violations = environment_references(code, inherited)
        violations.update(NATIVE_ENVIRONMENT.findall(code))
        for name in sorted(violations):
            problems.append(f"{relative}: direct host environment access via {name} is forbidden; "
                            "use the environment service")
    return problems


def model_runtime_violations(code, qualified, inherited):
    code, children = split_scopes(code)
    imports = []
    for item in expanded_imports(code):
        path, _, alias = item.partition(" as ")
        imports.append((alias.strip() or path.rsplit("::", 1)[-1], path))
    imports.extend((alias or path, path) for path, alias in re.findall(
        r"\bextern\s+crate\s+(\w+)(?:\s+as\s+(\w+))?\s*;", code
    ))
    imports.extend((name, re.sub(r"\s+", "", path).lstrip(":")) for name, path in re.findall(
        rf"\btype\s+(\w+)\s*=\s*({RUST_PATH})\s*;", code
    ))
    visible = resolve_import_symbols(inherited, imports)
    def symbol(path):
        return visible.get(re.sub(r"\s+", "", path).lstrip(":"))

    violations = set()
    implementations = re.findall(rf"\bimpl\b[^;{{}}]*?(?<![\w:])({RUST_PATH})\s+for\b", code)
    if any(symbol(path) == "LlmRuntimeApi" for path in implementations):
        violations.add("implement LlmRuntimeApi")
    constructors = re.findall(rf"(?<![\w:])(?:({RUST_PATH})|<\s*({RUST_PATH})\s*>)\s*::\s*new\b", code)
    if any(symbol(path or qualified_path) == "PreparedCall" for path, qualified_path in constructors):
        violations.add("construct PreparedCall")
    for child, module, _ in children:
        violations.update(model_runtime_violations(child, qualified, qualified if module else visible))
    return violations


def model_runtime_problems(member, location, namespaces, sources):
    symbols = {f"{namespace}::inference::{symbol}": symbol
               for namespace in namespaces for symbol in ("LlmRuntimeApi", "PreparedCall")}
    imports = crate_reexport_edges(member, sources, namespaces)
    qualified = resolve_import_symbols(symbols, imports)
    return [
        f"{location / source.relative_to(member)}: bootstrap must not {violation}; "
        "cac-llm owns model runtime implementation"
        for source in sorted(sources)
        for violation in model_runtime_violations(
            rust_code(source.read_text(encoding="utf-8-sig")), qualified, qualified
        )
    ]


def without_attributes(code):
    """Remove attribute spans so commas inside them do not split struct fields."""
    parts, position = [], 0
    while position < len(code):
        if code[position] == "#" and re.match(r"#!?\s*\[", code[position:]):
            end = code.find("[", position)
            depth = 0
            while end < len(code):
                character = code[end]
                if character == "[":
                    depth += 1
                elif character == "]":
                    depth -= 1
                    if depth == 0:
                        end += 1
                        break
                end += 1
            parts.append(" ")
            position = end
        else:
            parts.append(code[position])
            position += 1
    return "".join(parts)


def split_struct_fields(body):
    """Split a struct body on top-level commas, ignoring generic and list nesting."""
    depth, start, previous = 0, 0, ""
    for index, character in enumerate(body + ","):
        if character in "<([{":
            depth += 1
        elif character == ">":
            if previous not in {"-", "="}:
                depth -= 1
        elif character in ")]}":
            depth -= 1
        elif character == "," and depth == 0:
            yield body[start:index]
            start = index + 1
        previous = character


def struct_field_count(path, struct_name):
    """Count named fields in a struct, ignoring comments, attributes and blank lines."""
    code = rust_code(path.read_text(encoding="utf-8-sig"))
    match = re.search(rf"\bpub\s+struct\s+{re.escape(struct_name)}\b", code)
    if not match:
        return None
    start = code.find("{", match.end())
    if start < 0:
        return None
    depth, end = 1, start + 1
    while end < len(code) and depth:
        depth += (code[end] == "{") - (code[end] == "}")
        end += 1
    if depth:
        return None
    body = without_attributes(code[start + 1:end - 1])
    field = re.compile(r"\s*(?:pub(?:\s*\([^)]*\))?\s+)?[A-Za-z_]\w*\s*:")
    return sum(1 for item in split_struct_fields(body) if field.match(item))


def assembly_context_problems(path):
    """Keep mutable business state out of the trusted host assembly API."""
    code = rust_code(path.read_text(encoding="utf-8-sig"))
    mutable_state_return = re.compile(
        r"\bpub\s+fn\s+\w+\s*\([^)]*\)\s*->\s*"
        r"&\s*(?:'\w+\s+)?mut\s+(?:[\w:]+::)?ServerState\b"
    )
    return [
        f"{path}:{code.count(chr(10), 0, match.start()) + 1}: "
        "host assembly must expose typed services instead of mutable ServerState"
        for match in mutable_state_return.finditer(code)
    ]


def bootstrap_public_surface_problems(root):
    """Keep the composition crate's root surface explicit and allowlisted."""
    source = root / BOOTSTRAP_SOURCE / "lib.rs"
    if not source.is_file():
        return []
    problems = []
    for path in sorted((root / BOOTSTRAP_SOURCE).rglob("*.rs")):
        code = rust_code(path.read_text(encoding="utf-8-sig"))
        for match in re.finditer(r"\bpub\s+use\s+[^;]*::\s*\*", code):
            problems.append(
                f"{path.relative_to(root)}:{code.count(chr(10), 0, match.start()) + 1}: "
                "glob re-export is forbidden in the composition crate; list every name explicitly"
            )

    code = rust_code(source.read_text(encoding="utf-8-sig"))
    names = set()
    depth = 0
    position = 0
    while position < len(code):
        character = code[position]
        if character in "{([":
            depth += 1
            position += 1
            continue
        if character in ")}]":
            depth -= 1
            position += 1
            continue
        if depth or not re.match(r"pub\b", code[position:]):
            position += 1
            continue
        if position and (code[position - 1].isalnum() or code[position - 1] == "_"):
            position += 1
            continue
        if re.match(r"pub\s*\(", code[position:]):
            position += 3
            continue
        use = re.match(r"pub\s+use\s+([^;]+);", code[position:])
        if use:
            for item in use_paths(use.group(1)):
                path, _, alias = item.partition(" as ")
                name = alias.strip() or path.rsplit("::", 1)[-1]
                if name != "*":
                    names.add(name)
            position += use.end()
            continue
        item = re.match(
            r"pub\s+(?:async\s+)?(?:unsafe\s+)?"
            r"(?:mod|fn|struct|enum|trait|type|const|static|union)\s+(r#)?([A-Za-z_]\w*)",
            code[position:],
        )
        if item:
            names.add(item.group(2))
            position += item.end()
            continue
        position += 3

    problems.extend(
        f"{BOOTSTRAP_SOURCE / 'lib.rs'}: root public name {name} "
        "is not part of the bootstrap public surface"
        for name in sorted(names - BOOTSTRAP_PUBLIC_NAMES)
    )
    problems.extend(
        f"{BOOTSTRAP_SOURCE / 'lib.rs'}: bootstrap public surface name {name} is missing"
        for name in sorted(BOOTSTRAP_PUBLIC_NAMES - names)
    )
    return problems


def bootstrap_scope_problems(root):
    """Ratchet the composition root's route surface, state size and dependencies."""
    root = root.resolve()
    if not (root / BOOTSTRAP_MANIFEST).is_file():
        return []
    problems = []
    problems.extend(bootstrap_public_surface_problems(root))

    composition_source = root / BOOTSTRAP_SOURCE
    composition_api = sum(
        sum(1 for literal in rust_string_literals(source.read_text(encoding="utf-8-sig"))
            if literal.startswith("/api/"))
        for source in sorted(composition_source.rglob("*.rs"))
    )
    if composition_api:
        problems.append(
            f"{BOOTSTRAP}: thin composition crate must not contain \"/api/\" literals "
            f"(found {composition_api})"
        )
    composition_routes = len(re.findall(
        r"\.route\s*\(",
        rust_code((composition_source / "lib.rs").read_text(encoding="utf-8-sig")),
    ))
    if composition_routes:
        problems.append(
            f"{BOOTSTRAP_SOURCE / 'lib.rs'}: thin composition crate must not register routes "
            f"(found {composition_routes} .route( calls)"
        )
    composition_manifest = tomllib.loads(
        (root / BOOTSTRAP_MANIFEST).read_text(encoding="utf-8-sig")
    )
    allowed_composition_dependencies = {
        "core-bootstrap-cli", "core-bootstrap-runtime", "core-runtime-services",
        "tokio", "tracing", "thiserror",
    }
    for table, production in dependency_tables(composition_manifest):
        if not production:
            continue
        for name in table:
            if name not in allowed_composition_dependencies:
                problems.append(
                    f"{BOOTSTRAP}: thin composition crate production dependency {name} "
                    "is not allowed"
                )

    source_root = root / BOOTSTRAP_RUNTIME_SOURCE
    host_assembly = source_root / "service" / "host_assembly.rs"
    if host_assembly.is_file():
        problems.extend(assembly_context_problems(host_assembly))
    api_literals = sum(
        sum(1 for literal in rust_string_literals(source.read_text(encoding="utf-8-sig"))
            if literal.startswith("/api/"))
        for source in sorted(source_root.rglob("*.rs"))
    )
    if api_literals > BOOTSTRAP_API_LITERAL_BASELINE:
        problems.append(
            f"{BOOTSTRAP_RUNTIME}: \"/api/\" string literals increased to {api_literals} "
            f"(baseline {BOOTSTRAP_API_LITERAL_BASELINE}); HTTP routes belong in their plugins"
        )
    route_calls = len(re.findall(
        r"\.route\s*\(",
        rust_code((source_root / "lib.rs").read_text(encoding="utf-8-sig")),
    ))
    if route_calls > BOOTSTRAP_ROUTE_CALL_BASELINE:
        problems.append(
            f"{BOOTSTRAP_RUNTIME_SOURCE / 'lib.rs'}: .route( calls increased to {route_calls} "
            f"(baseline {BOOTSTRAP_ROUTE_CALL_BASELINE}); HTTP routes belong in their plugins"
        )
    for struct_name, (relative, baseline) in BOOTSTRAP_STATE_FIELD_BASELINES.items():
        fields = struct_field_count(root / relative, struct_name)
        if fields is None:
            problems.append(f"{relative}: missing pub struct {struct_name}")
        elif fields > baseline:
            problems.append(
                f"{relative}: {struct_name} grew to {fields} fields "
                f"(baseline {baseline}); business state belongs in its plugin"
            )

    manifest = tomllib.loads(
        (root / BOOTSTRAP_RUNTIME_MANIFEST).read_text(encoding="utf-8-sig")
    )
    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8-sig"))
    inherited = workspace.get("workspace", {}).get("dependencies", {})
    for table, production in dependency_tables(manifest):
        if not production:
            continue
        for name, dependency in table.items():
            base = root / BOOTSTRAP_RUNTIME
            if isinstance(dependency, dict) and dependency.get("workspace"):
                dependency, base = inherited[name], root
            if not isinstance(dependency, dict):
                continue
            if "path" in dependency:
                target = (base / dependency["path"]).resolve()
                if not target.is_relative_to(root):
                    problems.append(
                        f"{BOOTSTRAP_RUNTIME}: production path dependency {name} leaves the workspace"
                    )
                    continue
                relative = target.relative_to(root)
                if relative.parts[:1] == ("clients",):
                    problems.append(
                        f"{BOOTSTRAP_RUNTIME}: production path dependency {name} must not use clients/ "
                        f"({relative.as_posix()})"
                    )
                elif not any(relative.is_relative_to(prefix) for prefix in BOOTSTRAP_PATH_DEPENDENCY_PREFIXES):
                    allowed = ", ".join(
                        prefix.as_posix() + "/" for prefix in BOOTSTRAP_PATH_DEPENDENCY_PREFIXES
                    )
                    problems.append(
                        f"{BOOTSTRAP_RUNTIME}: production path dependency {name} must stay within {allowed} "
                        f"(found {relative.as_posix()})"
                    )
            elif "git" in dependency:
                problems.extend(
                    dependency_problems(root, BOOTSTRAP_RUNTIME, name, dependency, base)
                )

    sources = sorted(source_root.rglob("*.rs"))
    total_lines = sum(len(source.read_text(encoding="utf-8-sig").splitlines()) for source in sources)
    print(
        f"bootstrap-runtime source: {len(sources)} files, {total_lines} lines "
        "(informational only; migration refactors move code, structural metrics are the contract)"
    )
    return problems


def check_boundaries(root):
    root = root.resolve()
    workspace_manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8-sig"))
    inherited = workspace_manifest["workspace"].get("dependencies", {})
    problems = [
        f"Cargo.toml: Core workspace must not declare FlagHubSDK ({name})"
        for name, dependency in inherited.items()
        if is_flaghub_sdk(*dependency_identity(name, dependency))
    ]
    lockfile = root / "Cargo.lock"
    if lockfile.exists():
        for package in tomllib.loads(lockfile.read_text(encoding="utf-8")).get("package", []):
            if is_flaghub_sdk(package["name"], package.get("source", "")):
                problems.append(f"Cargo.lock: Core workspace must not resolve FlagHubSDK ({package['name']})")
    # A serde declaration must not hide a workspace-local replacement source.
    patches = workspace_manifest.get("patch", {})
    if any(is_flaghub_sdk("", source) for source in patches):
        problems.append("Cargo.toml: Core workspace must not patch the FlagHubSDK Git source")
    replacements = list(patches.values())
    replacements.append(workspace_manifest.get("replace", {}))
    for table in replacements:
        for name, replacement in table.items():
            package, source = dependency_identity(name.split(":")[0], replacement)
            if package in WIRE_DEPENDENCIES:
                problems.append(f"crates/core/wire/core-wire: wire DTOs cannot use a patched source for {package}")
            if is_flaghub_sdk(package, source):
                problems.append(f"Cargo.toml: Core workspace must not patch or replace FlagHubSDK ({name})")
    legacy = legacy_environment_reads(root)
    members = workspace_members(root)
    for member, targets in members:
        location = member.relative_to(root)
        manifest = tomllib.loads((member / "Cargo.toml").read_text(encoding="utf-8-sig"))
        if is_flaghub_sdk(manifest.get("package", {}).get("name")):
            problems.append(f"{location}: Core workspace must not contain the FlagHubSDK package")
        problems.extend(ownership_problems(location, manifest))
        namespaces = {"cordis_rs", "cordis_plugin_sdk", "cordis_kernel"}
        service_namespaces = set()

        model_namespaces = {"model_access_contracts"}
        provider_roots = {"std": {"std"}, "tokio": {"tokio"}}
        plugin = layer_of(location) == "plugin" and location != ENVIRONMENT_PLUGIN
        environment_roots = {ENVIRONMENT_IMPLEMENTATION.replace("-", "_")}
        for table, production in dependency_tables(manifest):
            for name, dependency in table.items():
                base = member
                if isinstance(dependency, dict) and dependency.get("workspace"):
                    dependency, base = inherited[name], root
                package, source = dependency_identity(name, dependency)
                if is_flaghub_sdk(package, source):
                    if base == member:
                        problems.append(f"{location}: Core workspace must not depend on FlagHubSDK ({name})")
                    continue
                if package in {"cordis-rs", "cordis-plugin-sdk", "cordis-kernel"}:
                    service_namespaces.add(name.replace("-", "_"))
                if not production:
                    continue
                if plugin and package == ENVIRONMENT_IMPLEMENTATION:
                    environment_roots.add(name.replace("-", "_"))
                    problems.append(f"{location}: production dependency {name} on {package} is forbidden; "
                                    "use environment-management-contracts")
                if package in {"cordis-rs", "cordis-plugin-sdk", "cordis-kernel"}:
                    namespaces.add(name.replace("-", "_"))
                if package == "model-access-contracts":
                    model_namespaces.add(name.replace("-", "_"))
                if package == "tokio":
                    provider_roots["tokio"].add(name.replace("-", "_"))
                problems.extend(dependency_problems(root, location, name, dependency, base))
        if service_namespaces:
            problems.extend(removed_cordis_service_calls(root, member, service_namespaces))
        sources = production_sources(member, targets)
        if location in {BOOTSTRAP, BOOTSTRAP_RUNTIME}:
            problems.extend(model_runtime_problems(member, location, model_namespaces, sources))
        lifecycle_sources = production_sources(
            member,
            targets,
            excluded_target_kinds=LIFECYCLE_EXCLUDED_TARGET_KINDS,
            excluded_source_directories=LIFECYCLE_EXCLUDED_SOURCE_DIRECTORIES,
        )
        problems.extend(adapter_problems(member, location, namespaces, lifecycle_sources))
        if plugin:
            # Cargo packages may also ship standalone executables. Only the plugin
            # library is subject to the user-facing environment configuration policy.
            runtime_sources = production_sources(
                member, targets,
                excluded_target_kinds=LIFECYCLE_EXCLUDED_TARGET_KINDS | {"custom-build", "bin"},
                excluded_source_directories=LIFECYCLE_EXCLUDED_SOURCE_DIRECTORIES | {"bin"},
            )
            problems.extend(environment_problems(root, runtime_sources, environment_roots, legacy))
        if location.is_relative_to(Path("crates/core/contracts")) or location.is_relative_to(
            Path("crates/core/plugins/tools-and-extensions")
        ):
            tool_plugin = location.is_relative_to(
                Path("crates/core/plugins/tools-and-extensions")
            )
            public_contract = (
                layer_of(location) == "contract"
                and not location.is_relative_to(PRIVATE_SERVICES)
            )
            for source in sorted(sources):
                code = rust_code(source.read_text(encoding="utf-8-sig"))
                for name, rule in FORBIDDEN_TOOL_ABSTRACTIONS.items():
                    if re.search(rf"\b{re.escape(name)}\b", code):
                        problems.append(
                            f"{source.relative_to(root)}: forbidden {name}; {rule}"
                        )
                if tool_plugin or public_contract:
                    for namespace, example in FORBIDDEN_TOOL_PROCESS_NAMESPACES.items():
                        canonical_root = namespace.split("::", 1)[0]
                        if references_namespace(
                            code,
                            namespace,
                            ALLOWED_TOOL_PROCESS_PATHS[namespace],
                            provider_roots[canonical_root],
                        ):
                            problems.append(
                                f"{source.relative_to(root)}: forbidden {namespace} namespace "
                                f"(including {example}); "
                                "tools and public contracts must use SubprocessExecutor"
                            )
                if location == TOOL_RUNTIME or public_contract:
                    for namespace, example in FORBIDDEN_TOOL_FILE_NAMESPACES.items():
                        canonical_root = namespace.split("::", 1)[0]
                        if references_namespace(
                            code, namespace, root_names=provider_roots[canonical_root]
                        ):
                            problems.append(
                                f"{source.relative_to(root)}: forbidden {namespace} namespace "
                                f"(including {example}); file tools and public contracts "
                                "must use FileStore"
                            )
    problems.extend(bootstrap_scope_problems(root))
    for path, reads in legacy.items():
        for read in reads:
            problems.append(f"{path}: remove stale read {read} from scripts/legacy_plugin_environment.json")
    return sorted({problem.replace("\\", "/") for problem in problems})


if __name__ == "__main__":
    violations = check_boundaries(ROOT)
    for violation in violations:
        print(violation)
    if violations:
        raise SystemExit(1)
    print("Plugin dependency boundaries are valid.")
