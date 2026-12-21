//! 进程内、可观察的技能与命令目录演示。
//!
//! 在仓库根目录运行：
//!   cargo run --offline -p codeagent-plugin-skill-management --example crud_demo
//!
//! 它在 `tmp/demo-cac` 下构建真实的 `.cac` 目录布局，以服务端的方式
//! 把两个插件挂载进 Cordis 运行时，并在每一步操作前后
//! 打印目录内容，使行为清晰可见。

use codeagent_plugin_command_management::{CommandConfig, CommandPlugin};
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, Service, ServiceVisibility};

use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use std::{fs, path::Path, sync::Arc};

fn hr(title: &str) {
    println!("\n{}", "─".repeat(72));
    println!("{title}");
    println!("{}", "─".repeat(72));
}

fn skill(root: &Path, name: &str, description: &str, when: &str, body: &str) {
    let dir = root.join("skills").join(name);
    fs::create_dir_all(&dir).unwrap();
    let mut fm = format!("---\nname: {name}\ndescription: {description}\n");
    if !when.is_empty() {
        fm.push_str(&format!("when_to_use: {when}\n"));
    }
    fm.push_str("version: 1\n---\n");
    fs::write(dir.join("SKILL.md"), fm + body).unwrap();
}

fn command(root: &Path, relative: &str, description: &str, body: &str) {
    let path = root.join("commands").join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        format!("---\ndescription: {description}\n---\n{body}"),
    )
    .unwrap();
}

fn tree(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for sub in ["skills", "commands"] {
        let base = root.join(sub);
        if !base.exists() {
            continue;
        }
        for entry in walk(&base) {
            out.push(
                entry
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    out.sort();
    out
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

fn print_skills(catalog: &SkillCatalogService) {
    match catalog.list() {
        Ok(skills) if skills.is_empty() => println!("  (no skills)"),
        Ok(skills) => {
            for s in skills {
                println!(
                    "  {:<14} enabled={:<5} scope={:<7} when_to_use={}",
                    s.name,
                    s.enabled(),
                    s.scope,
                    s.when_to_use.as_deref().unwrap_or("-")
                );
            }
        }
        Err(e) => println!("  ERROR: {e}"),
    }
}

fn print_commands(catalog: &CommandCatalogService) {
    match catalog.list() {
        Ok(commands) if commands.is_empty() => println!("  (no commands)"),
        Ok(commands) => {
            for c in commands {
                println!("  {:<12} scope={:<7} {}", c.name, c.scope, c.description);
            }
        }
        Err(e) => println!("  ERROR: {e}"),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let root = std::env::current_dir()
        .unwrap()
        .join("tmp")
        .join("crud-demo-out");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("skills")).unwrap();
    fs::create_dir_all(root.join("commands")).unwrap();
    let data_dir = root.join("data");

    println!("CodeAgent skill/command demo");
    println!("root: {}", root.display());

    // ---------------------------------------------------------------------
    hr("1. Create skill and command files on disk");
    skill(
        &root,
        "safe-edit",
        "Edit files safely with exact-match replacement",
        "before editing any file",
        "Always read the file before editing.\nReplace exact text, never regex.\nRead back after the edit to verify.",
    );
    skill(
        &root,
        "code-review",
        "Review a code change for defects",
        "when the user asks for a review",
        "Check error handling first.\nThen look at boundary conditions.",
    );
    skill(
        &root,
        "write-commit",
        "Write a conventional commit message",
        "",
        "Summarise the change in one line.",
    );
    command(
        &root,
        "review.md",
        "Review the current diff",
        "Review the staged changes and list risky lines.",
    );
    command(
        &root,
        "team/fix.md",
        "Fix the given issue number",
        "Find the root cause, fix it, add a regression test.",
    );
    println!("files now on disk:");
    for f in tree(&root) {
        println!("  {f}");
    }

    // ---------------------------------------------------------------------
    hr("2. Mount the plugins into a Cordis runtime (as the server does)");
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let _skills_fiber = ctx
        .spawn(
            PreparedPlugin::prepare(
                SkillPlugin,
                SkillConfig {
                    user_root: root.join("skills"),
                    project_root: root.join("project-skills"),
                    additional_root: None,
                    state_path: Some(data_dir.join("extensions/skills.json")),
                    max_file_bytes: 64 * 1024,
                    tool: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let _commands_fiber = ctx
        .spawn(
            PreparedPlugin::prepare(
                CommandPlugin,
                CommandConfig::new(root.join("commands"), root.join("project-commands")),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let skills = Arc::new(
        ctx.reflect()
            .get::<SkillCatalogService>(ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );
    let commands = Arc::new(
        ctx.reflect()
            .get::<CommandCatalogService>(ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );
    println!(
        "  SkillCatalogService   published as {}",
        SkillCatalogService::NAME
    );
    println!(
        "  CommandCatalogService published as {}",
        CommandCatalogService::NAME
    );

    // ---------------------------------------------------------------------
    hr("3. list() — what did the plugins discover?");
    println!("skills:");
    print_skills(&skills);
    println!("commands:");
    print_commands(&commands);

    // ---------------------------------------------------------------------
    hr("4. get() / load() — detail for one skill and one command");
    let d = skills.get("code-review").unwrap();
    println!("  get(\"code-review\")");
    println!("    description : {}", d.summary.description);
    println!(
        "    when_to_use : {}",
        d.summary.when_to_use.as_deref().unwrap_or("-")
    );
    println!(
        "    version     : {}",
        d.summary.version.as_deref().unwrap_or("-")
    );
    println!("    path        : {}", d.summary.path);
    println!("    content     : {:?}", d.content);
    println!(
        "    load()      : {:?}",
        skills.load("code-review").unwrap()
    );
    let c = commands.get("team:fix").unwrap();
    println!("  get(\"team:fix\")  (namespace from team/fix.md)");
    println!("    description : {}", c.summary.description);
    println!("    content     : {:?}", c.content);
    println!(
        "  get(\"missing\")   -> {:?}",
        skills.get("missing").map(|_| "found")
    );

    // ---------------------------------------------------------------------
    hr("5. set_enabled(false) — disable, then list/get/load again");
    let s = skills.set_enabled("safe-edit", false).unwrap();
    println!(
        "  set_enabled(\"safe-edit\", false) -> enabled={}",
        s.enabled()
    );
    println!(
        "  skills.json on disk: {}",
        fs::read_to_string(data_dir.join("extensions/skills.json")).unwrap()
    );
    println!("skills:");
    print_skills(&skills);
    println!(
        "  get(\"safe-edit\").content   -> still readable: {:?}",
        skills.get("safe-edit").unwrap().content.lines().next()
    );
    println!(
        "  load(\"safe-edit\")           -> {:?}",
        skills.load("safe-edit")
    );

    hr("5b. set_enabled(true) — re-enable");
    let s = skills.set_enabled("safe-edit", true).unwrap();
    println!(
        "  set_enabled(\"safe-edit\", true)  -> enabled={}",
        s.enabled()
    );
    println!(
        "  skills.json on disk: {}",
        fs::read_to_string(data_dir.join("extensions/skills.json")).unwrap()
    );
    println!(
        "  load(\"safe-edit\")           -> {:?}",
        skills.load("safe-edit").unwrap().lines().next()
    );

    // ---------------------------------------------------------------------
    hr("6. DELETE skill = remove its file (what the SDK DELETE endpoint does)");
    println!(
        "  before: {:?}",
        skills
            .list()
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect::<Vec<_>>()
    );
    let doomed = skills.get("write-commit").unwrap().summary.path;
    fs::remove_dir_all(Path::new(&doomed).parent().unwrap()).unwrap();
    println!("  removed {}", doomed);
    println!(
        "  after : {:?}",
        skills
            .list()
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect::<Vec<_>>()
    );
    println!(
        "  get(\"write-commit\")  -> {:?}",
        skills.get("write-commit").map(|_| "found")
    );

    // ---------------------------------------------------------------------
    hr("7. DELETE command = remove its file");
    println!(
        "  before: {:?}",
        commands
            .list()
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect::<Vec<_>>()
    );
    let doomed = commands.get("review").unwrap().summary.path;
    fs::remove_file(&doomed).unwrap();
    println!("  removed {doomed}");
    println!(
        "  after : {:?}",
        commands
            .list()
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect::<Vec<_>>()
    );
    println!(
        "  get(\"review\")  -> {:?}",
        commands.get("review").map(|_| "found")
    );

    // ---------------------------------------------------------------------
    hr("8. Hot reload — add files after mount, no restart");
    skill(
        &root,
        "late-skill",
        "Added after mount",
        "",
        "I appeared without a restart.",
    );
    command(&root, "late.md", "Added after mount", "Me too.");
    println!("  created skills/late-skill/SKILL.md and commands/late.md");
    println!("skills:");
    print_skills(&skills);
    println!("commands:");
    print_commands(&commands);

    // ---------------------------------------------------------------------
    hr("9. Robustness — a broken file next to good ones");
    fs::write(root.join("skills/broken.md"), "no frontmatter here").unwrap();
    fs::write(root.join("skills/bad-yaml.md"), "---\nname: [\n---\nbody").unwrap();
    println!("  created skills/broken.md (no frontmatter) and skills/bad-yaml.md (invalid yaml)");
    println!("skills:");
    print_skills(&skills);

    // ---------------------------------------------------------------------
    hr("10. Unmount — services are withdrawn");
    // 对本演示而言，释放运行时就足够了；服务端会调用 unmount。
    drop((skills, commands));
    drop(runtime);
    println!("  runtime dropped");
    println!("  final files on disk:");
    for f in tree(&root) {
        println!("  {f}");
    }
    println!("\ndone.");
}
