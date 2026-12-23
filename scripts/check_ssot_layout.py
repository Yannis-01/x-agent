"""Validate the scoped Core layout against the reviewed CodeAgent Design SSOT."""
import json
from pathlib import Path
import tomllib
from check_plugin_boundaries import PLUGIN_DOMAINS, ROOT_LEVEL_PLUGINS, workspace_members
ROOT=Path(__file__).resolve().parents[1]
# The reviewed Core baseline has 29 identities (the agent coordination split
# replaced the baseline agent_coordination entry with the two additions below).
MODEL_DESIGN_ADDITIONS={"cac_llm","model_custom","model_selection"}
# The storage infrastructure design adds its own L2 crate.
STORAGE_DESIGN_ADDITIONS={"storage"}
# The tool L2 split adds four new crates beside tool_execution.
TOOL_DESIGN_ADDITIONS={"tool_fs","tool_fs_search","tool_shell","tool_ask_user","tool_task","tool_notebook","tool_lsp"}
# Each CLI command group adds its own L2 crate.
CLI_DESIGN_ADDITIONS={"cli_serve_commands","cli_plugin_commands","cli_headless_commands","cli_tui_commands","cli_system_commands","cli_mcp_commands","cli_agent_commands","cli_skill_commands","cli_command_commands","cli_session_commands","cli_model_commands","cli_update_commands"}
# The permission and approval plugin design adds these two L2 crates.
PERMISSION_DESIGN_ADDITIONS={"permission","permission_approval"}
# Session orchestration and its coordination service are distinct root plugins.
SESSION_CONTROLLER_DESIGN_ADDITIONS={"session_controller","session_state"}
# The agent-extension design adds the skill, command and slash-command L2 crates.
# The Skill tool the model loads assets with belongs to the skill-management crate,
# and so does the command catalogue: the command-management plugin was merged into it.
# The subagent definition design adds its own L2 crate beside them.
EXTENSION_DESIGN_ADDITIONS={"skill_management","slash_command","extension_context","local_subprocess_executor","subagent_management"}
# The MCP resource design adds one L2 crate for the three resource tools.
MCP_RESOURCES_DESIGN_ADDITIONS={"tool_mcp_resources"}
# The Hooks sub-module design adds one independent L2 crate in tools-and-extensions.
HOOKS_DESIGN_ADDITIONS={"hook_management"}
# The plugin management design adds one L2 crate for directory-based Agent plugins.
PLUGIN_DESIGN_ADDITIONS={"plugin_management"}
# The background task design adds one root-level L2 crate beside session-controller.
TASK_JOBS_DESIGN_ADDITIONS={"task_jobs"}
# The task list tool design adds one L2 crate in tools-and-extensions.
TASK_LIST_DESIGN_ADDITIONS={"tool_task_list"}
# The deferred tool plugin adds one L2 crate in tools-and-extensions.
DEFERRED_DISCOVERY_DESIGN_ADDITIONS={"tool_deferred_discovery"}
# The MCP sub-module design adds one L2 crate in tools-and-extensions.
MCP_DESIGN_ADDITIONS={"mcp"}
# The workspace management design adds one infrastructure L2 crate beside storage.
WORKSPACE_DESIGN_ADDITIONS={"workspace_management"}
# Every design addition in one place; the expected count below derives from it.
# The tool sandbox isolation design adds one infrastructure L2 crate beside local-subprocess-executor.
SANDBOX_DESIGN_ADDITIONS={"hypershell","sandbox_orchestration"}
# The web access design adds a provider-neutral seam and swappable provider plugins.
WEB_DESIGN_ADDITIONS={"tool_web", "web_fetch_http", "web_search_tencent_cloud"}
# The worktree 3-layer design adds git infrastructure and tool_worktree plugins.
WORKTREE_DESIGN_ADDITIONS={"git", "tool_worktree"}
# The AgentKernel extraction phase adds the kernel L2 beside agent_runtime;
# agent_runtime retirement is a later M5 decision.
AGENT_KERNEL_DESIGN_ADDITIONS={"agent_kernel"}
ENVIRONMENT_DESIGN_ADDITIONS={"environment_management"}
# The language service host design adds one crate in tools-and-extensions beside tool_lsp.
LANGUAGE_SERVICE_DESIGN_ADDITIONS={"language_service"}
# The agent coordination split design replaces the baseline agent_coordination
# identity with two L2 crates: subagent dispatch and agent team.
AGENT_COORDINATION_SPLIT_DESIGN_ADDITIONS={"subagent","agent_team"}
# Agent traces are exported by a separate optional observability plugin.
OBSERVABILITY_DESIGN_ADDITIONS={"otel_telemetry"}
# The lightweight memory monitor design adds one observability L2 crate beside observability-service.
OBSERVABILITY_MEMORY_MONITOR_DESIGN_ADDITIONS={"lightweight_memory_monitor"}
PERF_MONITOR_DESIGN_ADDITIONS={"perf_monitor"}
ALL_DESIGN_ADDITIONS=MODEL_DESIGN_ADDITIONS|STORAGE_DESIGN_ADDITIONS|PERMISSION_DESIGN_ADDITIONS|CLI_DESIGN_ADDITIONS|TOOL_DESIGN_ADDITIONS|EXTENSION_DESIGN_ADDITIONS|SESSION_CONTROLLER_DESIGN_ADDITIONS|HOOKS_DESIGN_ADDITIONS|PLUGIN_DESIGN_ADDITIONS|TASK_JOBS_DESIGN_ADDITIONS|MCP_DESIGN_ADDITIONS|WORKSPACE_DESIGN_ADDITIONS|SANDBOX_DESIGN_ADDITIONS|WEB_DESIGN_ADDITIONS|TASK_LIST_DESIGN_ADDITIONS|DEFERRED_DISCOVERY_DESIGN_ADDITIONS|MCP_RESOURCES_DESIGN_ADDITIONS|WORKTREE_DESIGN_ADDITIONS|AGENT_KERNEL_DESIGN_ADDITIONS|ENVIRONMENT_DESIGN_ADDITIONS|LANGUAGE_SERVICE_DESIGN_ADDITIONS|AGENT_COORDINATION_SPLIT_DESIGN_ADDITIONS|OBSERVABILITY_DESIGN_ADDITIONS|OBSERVABILITY_MEMORY_MONITOR_DESIGN_ADDITIONS|PERF_MONITOR_DESIGN_ADDITIONS
def check_layout(root, members=None):
    root=root.resolve();data=json.loads((root/"contracts/core-plugins.json").read_text(encoding="utf-8"));problems=[]
    entries=data["plugins"];ids=[entry["plugin_id"] for entry in entries]
    baseline_count=29
    if ids.count("http_server") != 1:
        problems.append("Core requires one additional http_server plugin")
    if ids.count("local_subprocess_executor") != 1:
        problems.append("Core requires one additional local_subprocess_executor plugin")
    expected_count=baseline_count+1+len(ALL_DESIGN_ADDITIONS)
    if ids.count("storage") != 1:
        problems.append("Core requires one additional storage plugin")
    if ids.count("session_controller") != 1:
        problems.append("Core requires one additional session_controller plugin")
    if len(set(ids))!=len(ids):problems.append("Core requires unique logical plugin identities")
    if len(entries)!=expected_count or not ALL_DESIGN_ADDITIONS.issubset(ids):
        additions=", ".join(sorted(ALL_DESIGN_ADDITIONS))
        problems.append(f"Core requires {baseline_count} baseline logical identities plus http_server, storage and {additions}")
    if {entry["domain"] for entry in entries}!=set(PLUGIN_DOMAINS)|ROOT_LEVEL_PLUGINS:problems.append("SSOT requires eight L1 domains plus the declared root-level plugins")
    expected={root/entry["directory"]:entry for entry in entries if entry["delivery"]!="reserved"}
    reserved=[entry for entry in entries if entry["delivery"]=="reserved"]
    # agent_coordination, ecosystem_compatibility execution_plans and acp_integration moved from
    # reserved to delivered, so the reviewed baseline drops from 7 to 3.
    if len(reserved)!=3:problems.append("Update the reviewed undelivered-capability baseline before changing the reserved set")
    for directory in data["required_directories"]:
        if not (root/directory).is_dir():problems.append(directory+": missing SSOT directory")
    for domain in {entry["domain"] for entry in entries}:
        if not (root/"crates/core/plugins"/domain).is_dir():problems.append(domain+": missing L1 directory")
    actual={member.resolve():targets for member,targets in (workspace_members(root) if members is None else members)
            if member.resolve().is_relative_to(root/"crates/core/plugins")}
    for directory,entry in expected.items():
        if directory not in actual:problems.append(entry["directory"]+": delivered L2 is not a Cargo workspace member");continue
        manifest=tomllib.loads((directory/"Cargo.toml").read_text(encoding="utf-8"))
        if manifest["package"]["name"]!=entry["package"]:problems.append(entry["directory"]+": package disagrees with the SSOT inventory")
        metadata=manifest["package"].get("metadata",{}).get("codeagent",{})
        if metadata.get("plugin_id")!=entry["plugin_id"] or metadata.get("logical_plugins")!=[entry["plugin_id"]]:problems.append(entry["directory"]+": one logical ID must own this L2 crate")
        for file in ["src/plugin.rs","src/descriptor.rs","tests/plugin.rs","tests/contract.rs"]:
            if not (directory/file).is_file():problems.append(entry["directory"]+"/"+file+": missing L2 entry")
        factories=[directory/"src/plugin/factory.rs",*sorted((directory/"src").glob("*/plugin/factory.rs"))]
        if not any(path.is_file() for path in factories):
            problems.append(entry["directory"]+"/src/plugin/factory.rs: missing L2 entry")
        for nested in directory.rglob("Cargo.toml"):
            if nested.parent!=directory:problems.append(nested.relative_to(root).as_posix()+": nested implementation crate violates one L2 / one crate")
    for directory in actual:
        if directory not in expected:problems.append(directory.relative_to(root).as_posix()+": undeclared or reserved implementation member")
    for entry in reserved:
        if (root/entry["directory"]/"Cargo.toml").exists():problems.append(entry["directory"]+": reserved capability must not be represented by an empty implementation")
    for legacy in ["plugins","commons","kernel","app","apps/codeagent-core","crates/core/runtime","codeagent-plugin-tutorial"]:
        if (root/legacy).exists():problems.append(legacy+": obsolete Core implementation root")
    return sorted(set(problems))
if __name__=="__main__":
    violations=check_layout(ROOT)
    for violation in violations:print(violation)
    if violations:raise SystemExit(1)
    _entries=json.loads((ROOT/"contracts/core-plugins.json").read_text(encoding="utf-8"))["plugins"]
    print(f"Core SSOT layout is valid: {len(_entries)} logical IDs, {sum(1 for e in _entries if e['delivery']=='mvp')} MVP crates, {sum(1 for e in _entries if e['delivery']=='reserved')} explicitly reserved capabilities; cross-repository extraction remains separate.")
