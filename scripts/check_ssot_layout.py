"""Validate the scoped Core layout against the reviewed CodeAgent Design SSOT."""
import json
from pathlib import Path
import tomllib
from check_plugin_boundaries import PLUGIN_DOMAINS, ROOT_LEVEL_PLUGINS, workspace_members
ROOT=Path(__file__).resolve().parents[1]
# The reviewed Core baseline has 30 identities. The model domain design adds these L2 crates.
MODEL_DESIGN_ADDITIONS={"cac_llm","model_custom","model_selection"}
# The storage infrastructure design adds its own L2 crate.
STORAGE_DESIGN_ADDITIONS={"storage"}
# The CLI serve command adds its own L2 crate.
CLI_DESIGN_ADDITIONS={"cli_serve_commands","cli_permission_commands"}
# The permission and approval plugin design adds these two L2 crates.
PERMISSION_DESIGN_ADDITIONS={"permission","permission_approval"}
# The session-controller design adds one host-facing plugin directly under plugins/.
SESSION_CONTROLLER_DESIGN_ADDITIONS={"session_controller"}
def check_layout(root, members=None):
    root=root.resolve();data=json.loads((root/"contracts/core-plugins.json").read_text(encoding="utf-8"));problems=[]
    entries=data["plugins"];ids=[entry["plugin_id"] for entry in entries]
    baseline_count=30
    if ids.count("http_server") != 1:
        problems.append("Core requires one additional http_server plugin")
    if ids.count("local_subprocess_executor") != 1:
        problems.append("Core requires one additional local_subprocess_executor plugin")
    expected_count=(baseline_count+2+len(MODEL_DESIGN_ADDITIONS)+len(STORAGE_DESIGN_ADDITIONS)
                   +len(PERMISSION_DESIGN_ADDITIONS)+len(CLI_DESIGN_ADDITIONS)
                   +len(SESSION_CONTROLLER_DESIGN_ADDITIONS))
    if ids.count("storage") != 1:
        problems.append("Core requires one additional storage plugin")
    if ids.count("session_controller") != 1:
        problems.append("Core requires one additional session_controller plugin")
    if len(set(ids))!=len(ids):problems.append("Core requires unique logical plugin identities")
    if len(entries)!=expected_count or not (MODEL_DESIGN_ADDITIONS|STORAGE_DESIGN_ADDITIONS|PERMISSION_DESIGN_ADDITIONS|CLI_DESIGN_ADDITIONS).issubset(ids):
        additions=", ".join(sorted(MODEL_DESIGN_ADDITIONS))
        problems.append(f"Core requires {baseline_count} baseline logical identities plus http_server, storage, local_subprocess_executor, permission, permission_approval, cli_serve_commands, cli_permission_commands and {additions}")
    if {entry["domain"] for entry in entries}!=set(PLUGIN_DOMAINS)|ROOT_LEVEL_PLUGINS:problems.append("SSOT requires eight L1 domains plus the declared root-level plugins")
    expected={root/entry["directory"]:entry for entry in entries if entry["delivery"]!="reserved"}
    reserved=[entry for entry in entries if entry["delivery"]=="reserved"]
    if len(reserved)!=7:problems.append("Update the reviewed undelivered-capability baseline before changing the reserved set")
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
    print("Core SSOT layout is valid: 41 logical IDs, 34 MVP crates, 7 explicitly reserved capabilities; cross-repository extraction remains separate.")
