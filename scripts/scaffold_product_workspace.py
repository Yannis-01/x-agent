"""Generate a CodeAgent product workspace from a validated product definition.

产品定义是产品仓的编译期装配输入。本脚本复用
scripts/check_product_definition.py 的校验逻辑，在目标目录生成产品仓骨架：
Workspace 清单、产品定义副本、product-bootstrap 入口、构建说明和忽略规则。
产品入口参照 crates/core/bootstrap/examples/product_host.rs，用 HostAssembly
打开默认装配的 Core 并运行到退出信号。

用法：
    python -B scripts/scaffold_product_workspace.py <definition.toml> <target> \
        --core-bootstrap <path/to/agentcore/crates/core/bootstrap>
    python -B scripts/scaffold_product_workspace.py --self-test

退出码：
    0  骨架已生成，或 --self-test 的全部预期成立
    1  产品定义无效，或 --self-test 的预期不成立
    2  参数错误、文件无法读取、目标目录非空、--core-bootstrap 缺失或无效，
       或 --self-test 遇到输入错误
"""

import argparse
import contextlib
import io
import json
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

import check_product_definition as checker
import generate_product_features as feature_generator


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_CATALOG = checker.DEFAULT_CATALOG
DEFAULT_DEFINITION = checker.DEFAULT_DEFINITION
INVALID_FIXTURE = checker.INVALID_FIXTURE
CORE_BOOTSTRAP = ROOT / "crates" / "core" / "bootstrap"

SKILL_FIXTURE = ROOT / "contracts/product-definitions/fixtures/f07-skill-replacement.rs"

MAIN_RS = """\
//! 产品入口：用 AgentCore 的 `core-bootstrap` 装配并运行产品宿主。
//!
//! 本文件只提交默认装配计划，产品启用的插件由
//! `crates/product-bootstrap/Cargo.toml` 的 `[features]` 选择。脚手架为每个
//! 启用插件的实现 crate 声明 optional 依赖，并把 `plugin_<plugin_id>` feature
//! 加入 `default`，回环模型示例由 `plugin_model_providers` 显式启用。装配钩子用 `#[cfg(feature = "plugin_<plugin_id>")]`
//! 追加或替换插件。按需启用 feature 即可裁剪制品。

use core_bootstrap::{AssemblyRequest, HostAssembly, ShutdownReason, assemble};
use std::time::Duration;
#[cfg(feature = "plugin_model_providers")]
use std::io;

#[cfg(feature = "plugin_model_providers")]
use core_bootstrap::{AssemblyContext, HostMount};

/// 示例：`plugin_model_providers` 启用时，在默认装配之后追加本机回环模型。
///
/// 只追加默认装配没有挂载的插件；重复挂载同一个服务会在启动时失败。
#[cfg(feature = "plugin_model_providers")]
struct MountLoopbackModel;

#[cfg(feature = "plugin_model_providers")]
impl HostMount for MountLoopbackModel {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let probe_addr = std::env::var("PRODUCT_MODEL_PROBE_ADDR")
                .ok()
                .map(|address| address.parse::<std::net::SocketAddr>())
                .transpose()
                .map_err(io::Error::other)?;
            let provider = codeagent_plugin_model_providers::LoopbackModelProvider::new(
                probe_addr.unwrap_or_else(|| "127.0.0.1:1".parse().unwrap()),
                "product-loopback",
                None,
            )
            .map_err(io::Error::other)?;
            let handle = context
                .mount(
                    codeagent_plugin_model_providers::PLUGIN_ID.into(),
                    codeagent_plugin_model_providers::LoopbackModelPlugin,
                    provider,
                )
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            if probe_addr.is_some() {
                let probe = context
                    .get::<codeagent_plugin_model_providers::LoopbackModelService>()
                    .map_err(io::Error::other)?
                    .call(|provider, _| provider.probe_handle())
                    .map_err(io::Error::other)?;
                probe.probe_health(None).await.map_err(|category| {
                    io::Error::other(format!("product model health probe failed: {category:?}"))
                })?;
                println!("product loopback model probe succeeded");
            }
            Ok(())
        })
    }
}

/// 按 feature 选择要追加的产品插件。
#[cfg(feature = "plugin_model_providers")]
fn product_assembly(assembly: HostAssembly) -> HostAssembly {
    assembly.with_post_assembly(MountLoopbackModel)
}

#[cfg(not(feature = "plugin_model_providers"))]
fn product_assembly(assembly: HostAssembly) -> HostAssembly {
    assembly
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = tempfile::tempdir()?;

    // 产品装配替换点（追加插件）：
    // 为产品插件实现 `HostMount`，再按需要选择钩子时机：
    // - `with_pre_assembly`：在默认运行插件之前挂载。
    // - `with_post_assembly`：在默认运行插件、声明式 Hooks 与设备凭据之后挂载。
    //
    // 产品装配替换点（选择实现）：
    // 产品启用的插件实现由 Cargo feature 决定，`[features]` 与 optional 依赖
    // 由脚手架按产品定义生成。参照 `product_assembly`，在对应的
    // `#[cfg(feature = "plugin_<plugin_id>")]` 分支里追加或替换插件。
    let assembly = product_assembly(HostAssembly::default());

    let request = AssemblyRequest::new(
        data_dir.path().canonicalize()?,
        "127.0.0.1:0".parse()?,
        "product-bootstrap-token",
    )
    .with_assembly(assembly);
    let request = if std::env::var_os("PRODUCT_HOST_SETTINGS_MODELS").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        request.with_settings_models()
    } else {
        request
    };
    if let Some(scenario) = std::env::var_os("PRODUCT_HOST_ACCEPTANCE_FAILURE") {
        use core_bootstrap::{AssembleError, AssemblyPlanError};
        use core_bootstrap::assembly_plan::{Batch, PlanEntry, PlanError};
        struct RejectedMount;
        impl core_bootstrap::HostMount for RejectedMount {
            fn mount<'a>(
                self: Box<Self>,
                _: &'a mut core_bootstrap::AssemblyContext<'_>,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + 'a>> {
                panic!("invalid plan invoked its mount factory")
            }
        }
        let path = data_dir.path().canonicalize()?;
        let mut assembly = product_assembly(HostAssembly::default());
        let listener = match scenario.to_str() {
            Some("startup_failure") => Some(std::net::TcpListener::bind("127.0.0.1:0")?),
            Some("missing_dependency") => {
                assembly = assembly.with_mount(
                    PlanEntry::new("test.f03.consumer", Batch::Domain).requires("test.f03.absent"),
                    RejectedMount,
                );
                None
            }
            _ => return Err("unknown product acceptance failure scenario".into()),
        };
        let address = match &listener {
            Some(listener) => listener.local_addr()?,
            None => "127.0.0.1:0".parse()?,
        };
        let result = assemble(AssemblyRequest::new(&path, address, "product-bootstrap-token")
            .with_assembly(assembly)).await;
        let failure = match (scenario.to_str(), result) {
            (Some("startup_failure"), Err(AssembleError::Open(error)))
                if error.kind() == std::io::ErrorKind::AddrInUse => "Open(AddrInUse)",
            (Some("missing_dependency"), Err(AssembleError::Plan(AssemblyPlanError::Invalid(
                PlanError::MissingProvider { plugin_id, service },
            )))) if plugin_id.as_str() == "test.f03.consumer" && service == "test.f03.absent" =>
                "Plan(MissingProvider)",
            _ => return Err("unexpected typed Core acceptance result".into()),
        };
        eprintln!("product acceptance failure {failure}");
        return Err(failure.into());
    }
    let core = assemble(request).await?;

    println!("product host listening on http://{}", core.local_addr()?);
    tokio::select! {
        () = shutdown_signal() => core.shutdown(ShutdownReason::Requested).await?,
        result = core.wait() => result?,
    }
    println!("product host stopped");
    Ok(())
}

async fn shutdown_signal() {
    if let Some(seconds) = std::env::var("PRODUCT_HOST_EXIT_AFTER_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        return;
    }

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut interrupt =
            signal(SignalKind::interrupt()).expect("failed to install SIGINT handler");
        let mut terminate =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    }

    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_break, ctrl_c};

        let mut interrupt = ctrl_c().expect("failed to install Ctrl+C handler");
        let mut process_group_break = ctrl_break().expect("failed to install Ctrl+Break handler");
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = process_group_break.recv() => {}
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
"""

GITIGNORE = """\
/target
/dist
"""


class TargetError(Exception):
    """目标目录不可用，退出码为 2。"""


class CoreBootstrapError(Exception):
    """--core-bootstrap 缺失或无效，退出码为 2。"""


def toml_string(value):
    return json.dumps(value, ensure_ascii=False)


def valid_product_id(product_id):
    return (
        product_id not in {".", ".."}
        and product_id == product_id.strip()
        and not any(ord(character) < 32 or ord(character) == 127 for character in product_id)
        and "/" not in product_id
        and "\\" not in product_id
        and not any(character in product_id for character in '<>:"|?*')
    )


def prepare_target(target):
    """Create an empty target directory or accept an existing empty one."""
    try:
        if target.exists():
            if not target.is_dir():
                raise TargetError(
                    f"{checker.display_path(target)}: target exists but is not a directory"
                )
            if any(target.iterdir()):
                raise TargetError(
                    f"{checker.display_path(target)}: target directory is not empty"
                )
        else:
            target.mkdir(parents=True)
    except OSError as error:
        raise TargetError(
            f"{checker.display_path(target)}: cannot prepare target: {error.strerror or error}"
        ) from error


def resolve_core_bootstrap(path):
    """Return an absolute core-bootstrap crate path, or None when omitted."""
    if path is None:
        return None

    resolved = Path(path).expanduser().resolve()
    manifest = resolved / "Cargo.toml"
    if not manifest.is_file():
        raise CoreBootstrapError(
            f"{checker.display_path(resolved)}: core-bootstrap manifest not found"
        )

    try:
        document = tomllib.loads(manifest.read_text(encoding="utf-8-sig"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise CoreBootstrapError(
            f"{checker.display_path(manifest)}: cannot read core-bootstrap manifest: {error}"
        ) from error

    package = document.get("package")
    if not isinstance(package, dict) or package.get("name") != "core-bootstrap":
        raise CoreBootstrapError(
            f"{checker.display_path(manifest)}: expected package name 'core-bootstrap'"
        )
    return resolved


def resolve_core_root(core_bootstrap):
    """Return the AgentCore repository root that contains crates/core/bootstrap."""
    root = core_bootstrap.parent.parent.parent
    if not (root / "contracts" / "core-plugins.json").is_file():
        raise CoreBootstrapError(
            f"{checker.display_path(core_bootstrap)}: cannot derive the AgentCore root; "
            "expected <root>/crates/core/bootstrap"
        )
    return root


def render_root_manifest(product):
    lines = [
        "# 产品仓 Workspace 清单。",
        "# 产品包 crates/product-bootstrap 通过路径依赖引入 AgentCore 的 core-bootstrap。",
        "# 产品 feature 位于 crates/product-bootstrap/Cargo.toml 的 [features]。",
        "",
        "[workspace]",
        'resolver = "3"',
        'members = ["crates/product-bootstrap"]',
        "",
        "[workspace.metadata.product]",
        f"id = {toml_string(product['id'])}",
        f"release_zone = {toml_string(product['release_zone'])}",
        f"default_profile = {toml_string(product['default_profile'])}",
    ]
    return "\n".join(lines) + "\n"


def pinned_git_dependency(source, field):
    match = re.fullmatch(r"git\+(ssh|https)://([^\s?#]+)#([0-9a-fA-F]{40})", source)
    if match is None:
        raise CoreBootstrapError(f"sources.{field}: expected git+ssh or git+https with a full commit SHA")
    scheme, location, revision = match.groups()
    return f"git = {toml_string(f'{scheme}://{location}')}, rev = {toml_string(revision)}"


def plugin_dependency_lines(core_root, catalog, features, git_sources=None):
    """Render one optional dependency per enabled plugin with a catalog package."""
    lines = []
    for plugin in features["plugins"]:
        plugin_id = plugin["plugin_id"]
        entry = catalog[plugin_id]
        package = entry.get("package")
        if git_sources is not None:
            implementation = plugin["implementation"]
            source = git_sources["agent_core" if implementation == package else "enterprise_plugins"]
            dependency = feature_generator.crate_dependency_name(implementation)
            lines.append(
                f"{dependency} = {{ package = {toml_string(implementation)}, {source}, optional = true }}"
            )
            continue
        if not isinstance(package, str) or not package:
            lines.append(
                f"# 插件 '{plugin_id}' 是预留槽位，目录清单未提供 package，"
                "跳过可选依赖。"
            )
            continue
        directory = entry.get("directory")
        if not isinstance(directory, str) or not directory:
            raise CoreBootstrapError(
                f"plugin '{plugin_id}': catalog directory must be a non-empty string"
            )
        if plugin["implementation"] != package:
            raise CoreBootstrapError(
                f"plugin '{plugin_id}': implementation '{plugin['implementation']}' "
                f"does not match catalog package '{package}'; the scaffold cannot "
                "derive a path dependency for an enterprise implementation"
            )
        dependency = feature_generator.crate_dependency_name(package)
        lines.append(
            f"{dependency} = {{ package = {toml_string(package)}, "
            f"path = {toml_string((core_root / directory).as_posix())}, optional = true }}"
        )
    return lines


def render_crate_manifest(core_bootstrap, core_root, catalog, features, git_sources=None):
    lines = [
        "[package]",
        'name = "product-bootstrap"',
        'version = "0.1.0"',
        'edition = "2024"',
        "publish = false",
        "",
        "[dependencies]",
    ]
    if git_sources is not None:
        lines.append(f"core-bootstrap = {{ {git_sources['agent_core']}, default-features = false }}")
    elif core_bootstrap is None:
        lines.extend(
            [
                "# 未提供 --core-bootstrap，core-bootstrap 的路径依赖尚未写入。",
                '# core-bootstrap = { path = "path/to/agentcore/crates/core/bootstrap" }',
            ]
        )
    else:
        lines.append(
            f"core-bootstrap = {{ path = {toml_string(core_bootstrap.as_posix())}, default-features = false }}"
        )
    lines.extend(
        [
            'tempfile = "3"',
            'tokio = { version = "1", features = ["macros", "rt-multi-thread", "signal", "time"] }',
        ]
    )
    if core_bootstrap is not None or git_sources is not None:
        lines.extend(
            [
                "",
                "# 产品插件实现：按产品定义的启用集合生成 optional 依赖。",
                "# 每个 plugin_<plugin_id> feature 只启用对应的 dep:<crate>。",
            ]
        )
        lines.extend(plugin_dependency_lines(core_root, catalog, features, git_sources))
    lines.extend(
        [
            "",
            "[features]",
        ]
    )
    if core_bootstrap is None and git_sources is None:
        lines.append(
            "# 提供 --core-bootstrap 后，脚手架会按产品定义生成 default 与 plugin_<plugin_id>。"
        )
    else:
        lines.append("# 以下内容复用 generate_product_features.py 的生成逻辑，请勿手工编辑。")
        rendered = feature_generator.render_features(features)
        plugin_features = rendered.split("[features]\n", 1)[1].rstrip("\n")
        plugin_features = plugin_features.replace('    "plugin_model_providers",' + "\n", "", 1)
        lines.append(plugin_features.replace('default = [', 'default = [\n    "core-tool-lsp",', 1))
        lines.append('core-tool-lsp = ["core-bootstrap/default-tool-lsp"]')
    return "\n".join(lines) + "\n"


def render_readme(product):
    product_id = product["id"]
    return f"""\
# {product_id} 产品仓

本仓库由 `scripts/scaffold_product_workspace.py` 生成，是 `{product_id}` 的编译期组合根。产品定义位于 `products/{product_id}.toml`，产品入口位于 `crates/product-bootstrap`。

## 构建顺序

以下命令在仓库根目录执行；`AGENTCORE` 指向 AgentCore 检出目录。

1. 校验产品定义：

   ```sh
   python -B "$AGENTCORE/scripts/check_product_definition.py" products/{product_id}.toml --catalog "$AGENTCORE/contracts/core-plugins.json"
   ```

2. 产品插件依赖与 feature：

   脚手架在给出 `--core-bootstrap` 或 `--fixed-git` 时，已按产品定义为每个启用插件写入 optional 依赖，并生成完整的 `[features]`：`default` 列出默认启用的 `plugin_<plugin_id>`，回环模型示例 `plugin_model_providers` 需要显式启用，每个 `plugin_<plugin_id>` feature 启用对应的 `dep:<crate>`。`core-tool-lsp` 默认开启并转发给 Core，关闭默认 feature 后可按需启用。修改产品定义后，重新生成脚手架（目标目录需为空），或执行：

   ```sh
   python -B "$AGENTCORE/scripts/generate_product_features.py" products/{product_id}.toml --output build/{product_id}.features.toml
   ```

   把生成的 `[features]` 与 `crates/product-bootstrap/Cargo.toml` 对齐，并同步增删对应的 optional 依赖。

3. 生成产品插件清单：

   ```sh
   mkdir -p crates/product-catalog
   python -B "$AGENTCORE/scripts/generate_product_manifest.py" products/{product_id}.toml --output crates/product-catalog/{product_id}.manifest.json
   ```

   `crates/product-catalog/` 由构建步骤创建，生成物按产品发布流程纳入版本管理或构建制品。

4. 构建产品入口：

   ```sh
   cargo build --release -p product-bootstrap
   ```

## 与默认 `codeagent` 二进制的关系

默认 `codeagent` 二进制由 AgentCore 的 `apps/server`（包名 `codeagent-core`）构建，使用 `core-bootstrap` 的默认装配计划，不追加产品插件。产品仓通过 `crates/product-bootstrap` 引入 `core-bootstrap`，用 `HostAssembly` 在默认计划前后追加产品插件，并编译为自己的二进制。两者共用同一套运行内核、默认插件和契约；产品宿主不得另建 agent loop，也不得绕过组合根创建插件实例。

## 当前限制

- 使用 `HostAssembly::with_replacement` 按默认装配 ID 替换实现，参照 `crates/core/bootstrap/examples/product_host.rs`。生成的示例入口只接线回环模型追加。
- 不能删除默认计划中的必需条目，也不能关闭依赖检查、跳过就绪屏障或在就绪后追加条目。
- `--core-bootstrap` 写入的是开发用路径依赖。发布构建必须恢复为产品定义锁定的提交或内部 Registry 版本。

## 开发依赖

`crates/product-bootstrap/Cargo.toml` 中的 `core-bootstrap` 与产品插件路径由脚手架参数 `--core-bootstrap` 写入，仅用于本机联调。发布构建必须把这些路径依赖替换为产品定义锁定的 git 提交或内部 Registry 版本。生成工程不包含 `Cargo.lock`；首次完整构建需要能访问 git 或 Registry 依赖，或复制 AgentCore 的锁文件来固定版本。修改产品定义后，重新执行上述校验与生成步骤。

产品定义中的 `product.schema_hash` 必须与校验时使用的 AgentCore 检出一致；更新契约后按校验器给出的期望值同步修改。
"""


def write_text(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as stream:
        stream.write(text)


def add_skill_fixture_manifest(crate_manifest, core_root):
    dependencies = checker.load_toml(core_root / "Cargo.toml")["workspace"]["dependencies"]
    declarations = []
    for package in ("cordis-rs", "core-contracts"):
        source = dependencies[package]
        fields = [f"{key} = {toml_string(source[key])}" for key in ("git", "branch", "tag", "rev")
                  if key in source]
        declarations.append(f"{package} = {{ {', '.join(fields)} }}")
    crate_manifest = crate_manifest.replace(
        "[dependencies]\n", "[dependencies]\n" + "\n".join(declarations) + "\n", 1,
    )
    return crate_manifest + '\n[[bin]]\nname = "codeagent-f07-skill-replacement"\npath = "src/main.rs"\n'


def write_scaffold(target, definition_path, product, crate_manifest, main_rs=MAIN_RS):
    write_text(target / "Cargo.toml", render_root_manifest(product))
    write_text(
        target / "crates" / "product-bootstrap" / "Cargo.toml",
        crate_manifest,
    )
    write_text(target / "crates" / "product-bootstrap" / "src" / "main.rs", main_rs)
    write_text(target / "README.md", render_readme(product))
    write_text(target / ".gitignore", GITIGNORE)

    products_dir = target / "products"
    products_dir.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(definition_path, products_dir / f"{product['id']}.toml")


def generate(definition_path, target, core_bootstrap_path, catalog_path=DEFAULT_CATALOG, *, fixed_git=False, skill_fixture=False):
    """Validate the definition and write the product workspace. Return an exit code."""
    if skill_fixture and (core_bootstrap_path is None or fixed_git):
        print("error: --f07-skill-replacement requires --core-bootstrap", file=sys.stderr)
        return 2
    try:
        catalog = checker.load_catalog(catalog_path)
        document = checker.load_toml(definition_path)
    except checker.InputError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2

    problems = checker.validate_definition(document, catalog)
    if problems:
        for problem in problems:
            print(f"{checker.display_path(definition_path)}: {problem}", file=sys.stderr)
        return 1

    product = document["product"]
    if not valid_product_id(product["id"]):
        print(
            f"{checker.display_path(definition_path)}: product.id "
            f"{product['id']!r} cannot be used as a file name",
            file=sys.stderr,
        )
        return 1

    try:
        core_bootstrap = resolve_core_bootstrap(core_bootstrap_path)
    except CoreBootstrapError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2

    try:
        features = feature_generator.build_features(definition_path, catalog_path)
    except feature_generator.DefinitionValidationError as error:
        for problem in error.problems:
            print(f"{checker.display_path(definition_path)}: {problem}", file=sys.stderr)
        return 1
    except checker.InputError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2

    try:
        core_root = resolve_core_root(core_bootstrap) if core_bootstrap is not None else None
        git_sources = (
            {field: pinned_git_dependency(document["sources"][field], field)
             for field in ("agent_core", "enterprise_plugins")}
            if fixed_git else None
        )
        crate_manifest = render_crate_manifest(core_bootstrap, core_root, catalog, features, git_sources)
    except CoreBootstrapError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2

    target = Path(target)
    try:
        prepare_target(target)
    except TargetError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2

    try:
        main_rs = MAIN_RS
        if skill_fixture:
            crate_manifest = add_skill_fixture_manifest(crate_manifest, core_root)
            main_rs = SKILL_FIXTURE.read_text(encoding="utf-8")
        write_scaffold(target, definition_path, product, crate_manifest, main_rs)
    except OSError as error:
        print(
            f"error: {checker.display_path(target)}: cannot write scaffold: "
            f"{error.strerror or error}",
            file=sys.stderr,
        )
        return 2

    if core_bootstrap is None and not fixed_git:
        print(
            "error: --core-bootstrap is required; the generated manifests contain "
            "a placeholder path dependency.",
            file=sys.stderr,
        )
        return 2

    print(f"{checker.display_path(target)}: product workspace scaffold generated.")
    return 0


def run_self_test(catalog_path, core_bootstrap_path):
    failed = False

    def expect(condition, message):
        nonlocal failed
        if not condition:
            failed = True
            print(f"self-test: {message}", file=sys.stderr)

    try:
        catalog = checker.load_catalog(catalog_path)
        document = checker.load_toml(DEFAULT_DEFINITION)
    except checker.InputError as error:
        print(f"self-test: {error}", file=sys.stderr)
        return 2

    problems = checker.validate_definition(document, catalog)
    if problems:
        print(f"self-test: {checker.display_path(DEFAULT_DEFINITION)} should pass but reported:", file=sys.stderr)
        for problem in problems:
            print(f"  {checker.display_path(DEFAULT_DEFINITION)}: {problem}", file=sys.stderr)
        return 1

    product_id = document["product"]["id"]
    try:
        core_bootstrap = resolve_core_bootstrap(core_bootstrap_path)
        core_root = resolve_core_root(core_bootstrap)
    except CoreBootstrapError as error:
        print(f"self-test: {error}", file=sys.stderr)
        return 2

    try:
        features = feature_generator.build_features(DEFAULT_DEFINITION, catalog_path)
    except feature_generator.DefinitionValidationError as error:
        print(f"self-test: {checker.display_path(DEFAULT_DEFINITION)} should pass but reported:", file=sys.stderr)
        for problem in error.problems:
            print(f"  {checker.display_path(DEFAULT_DEFINITION)}: {problem}", file=sys.stderr)
        return 1
    except checker.InputError as error:
        print(f"self-test: {error}", file=sys.stderr)
        return 2

    implementation_count = sum(
        1
        for plugin in features["plugins"]
        if isinstance(catalog[plugin["plugin_id"]].get("package"), str)
        and catalog[plugin["plugin_id"]].get("package")
    )

    with tempfile.TemporaryDirectory(prefix="ca-product-scaffold-") as temp_dir:
        temp = Path(temp_dir)
        target = temp / "workspace"

        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = generate(DEFAULT_DEFINITION, target, core_bootstrap, catalog_path)
        expect(code == 0, f"valid definition should generate a workspace, got exit code {code}")
        if code != 0:
            return 1

        skill = temp / "skill"
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = generate(DEFAULT_DEFINITION, skill, core_bootstrap, catalog_path, skill_fixture=True)
            rejected = generate(DEFAULT_DEFINITION, temp / "invalid-skill", None, catalog_path,
                                fixed_git=True, skill_fixture=True)
        expect(rejected == 2 and not (temp / "invalid-skill").exists(),
               "skill fixture requires a local Core checkout")
        expect(code == 0, f"skill fixture should generate, got exit code {code}")
        if code == 0:
            crate = skill / "crates/product-bootstrap"
            manifest = checker.load_toml(crate / "Cargo.toml")
            expect(manifest["bin"] == [{"name": "codeagent-f07-skill-replacement", "path": "src/main.rs"}],
                   "skill fixture must have a distinct executable name")
            expect((crate / "src/main.rs").read_text(encoding="utf-8") == SKILL_FIXTURE.read_text(encoding="utf-8"),
                   "skill fixture source must be copied verbatim")

        fixed = temp / "fixed"
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = generate(DEFAULT_DEFINITION, fixed, None, catalog_path, fixed_git=True)
        expect(code == 0, f"fixed Git scaffold should generate, got exit code {code}")
        if code == 0:
            manifest = tomllib.loads((fixed / "crates/product-bootstrap/Cargo.toml").read_text(encoding="utf-8"))
            core_url, core_rev = document["sources"]["agent_core"].removeprefix("git+").split("#")
            dependencies = manifest["dependencies"]
            expect(dependencies["core-bootstrap"] == {"git": core_url, "rev": core_rev, "default-features": False},
                   "bootstrap must use the declared Core revision")
            for name, dep in dependencies.items():
                if name.startswith("codeagent_plugin_"):
                    expect(dep.get("git") == core_url and dep.get("rev") == core_rev and "path" not in dep,
                           f"{name} must be pinned to Core without a path dependency")
        try:
            pinned_git_dependency("git+https://example.invalid/core#main", "agent_core")
        except CoreBootstrapError:
            pass
        else:
            expect(False, "fixed Git inputs must reject branch names")

        product_file = target / "products" / f"{product_id}.toml"
        bootstrap_dir = target / "crates" / "product-bootstrap"
        expected_files = [
            target / "Cargo.toml",
            product_file,
            bootstrap_dir / "Cargo.toml",
            bootstrap_dir / "src" / "main.rs",
            target / "README.md",
            target / ".gitignore",
        ]
        for path in expected_files:
            expect(path.is_file(), f"missing generated file: {path.relative_to(temp)}")

        try:
            root_manifest = tomllib.loads(
                (target / "Cargo.toml").read_text(encoding="utf-8")
            )
            crate_manifest = tomllib.loads(
                (bootstrap_dir / "Cargo.toml").read_text(encoding="utf-8")
            )
            copied_definition = tomllib.loads(product_file.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
            expect(False, f"generated TOML could not be parsed: {error}")
            return 1

        expected_schema_hash = checker.catalog_schema_hash(catalog)
        expect(
            copied_definition.get("product", {}).get("schema_hash") == expected_schema_hash,
            "copied product definition should keep the repository Schema hash",
        )
        copied_problems = checker.validate_definition(copied_definition, catalog)
        expect(
            not copied_problems,
            "copied product definition should pass validation",
        )

        metadata = (
            root_manifest.get("workspace", {})
            .get("metadata", {})
            .get("product")
        )
        expect(
            metadata
            == {
                "id": product_id,
                "release_zone": document["product"]["release_zone"],
                "default_profile": document["product"]["default_profile"],
            },
            "workspace metadata should contain the product ID, release zone and default profile",
        )
        expect(
            root_manifest.get("workspace", {}).get("members")
            == ["crates/product-bootstrap"],
            "workspace should contain the product-bootstrap member",
        )

        dependency = crate_manifest.get("dependencies", {}).get("core-bootstrap")
        expect(
            isinstance(dependency, dict) and "path" in dependency,
            "product package should depend on core-bootstrap through a path",
        )
        expect(
            isinstance(dependency, dict)
            and Path(dependency.get("path", "")).name == "bootstrap",
            "core-bootstrap path should point at the bootstrap crate",
        )

        features_table = crate_manifest.get("features", {})
        expect(isinstance(features_table, dict), "features should be a table")
        features_table = features_table if isinstance(features_table, dict) else {}
        default_features = features_table.get("default")
        expected_feature_names = [
            feature_generator.feature_name(plugin["plugin_id"])
            for plugin in features["plugins"]
        ]
        expect(
            default_features == [
                "core-tool-lsp",
                *(name for name in expected_feature_names if name != "plugin_model_providers"),
            ],
            "features.default should list default plugin features in plugin ID order and omit the opt-in loopback provider",
        )

        plugin_features = {
            name: value for name, value in features_table.items() if name not in {"default", "core-tool-lsp"}
        }
        expect(
            len(plugin_features) == implementation_count,
            "feature count should equal the enabled implementation count "
            f"({implementation_count})",
        )

        expect(
            features_table.get("core-tool-lsp") == ["core-bootstrap/default-tool-lsp"],
            "product should control the default LSP implementation",
        )

        optional_dependencies = {
            name: plugin_dependency
            for name, plugin_dependency in crate_manifest.get("dependencies", {}).items()
            if isinstance(plugin_dependency, dict)
            and plugin_dependency.get("optional") is True
        }
        expect(
            len(optional_dependencies) == implementation_count,
            "optional dependency count should equal the enabled implementation count "
            f"({implementation_count})",
        )

        for plugin in features["plugins"]:
            plugin_id = plugin["plugin_id"]
            package = catalog[plugin_id].get("package")
            if not isinstance(package, str) or not package:
                continue
            feature = feature_generator.feature_name(plugin_id)
            dependency_name = feature_generator.crate_dependency_name(
                plugin["implementation"]
            )
            expect(
                plugin_features.get(feature) == [f"dep:{dependency_name}"],
                f"{feature} should enable only its implementation dependency",
            )
            plugin_dependency = optional_dependencies.get(dependency_name)
            expect(
                isinstance(plugin_dependency, dict),
                f"{feature} should have a matching optional dependency",
            )
            if not isinstance(plugin_dependency, dict):
                continue
            expect(
                plugin_dependency.get("package") == package,
                f"{dependency_name} should use package '{package}'",
            )
            expect(
                Path(plugin_dependency.get("path", ""))
                == core_root / catalog[plugin_id]["directory"],
                f"{dependency_name} should point at the plugin directory",
            )

        main_rs = (bootstrap_dir / "src" / "main.rs").read_text(encoding="utf-8")
        expect("HostAssembly" in main_rs, "main.rs should use HostAssembly")
        expect(
            "assemble(request).await?" in main_rs
            and ".with_assembly(assembly)" in main_rs
            and "core.shutdown(ShutdownReason::Requested).await?" in main_rs
            and "core.wait()" in main_rs,
            "main.rs should assemble the configured host and shut it down through RunningCore",
        )
        expect(
            '#[cfg(feature = "plugin_model_providers")]' in main_rs,
            "main.rs should show a feature-gated product plugin mount",
        )

        expect(
            product_file.read_bytes() == DEFAULT_DEFINITION.read_bytes(),
            "product definition should be copied byte for byte",
        )

        for path in (
            target / "Cargo.toml",
            bootstrap_dir / "Cargo.toml",
            bootstrap_dir / "src" / "main.rs",
            target / "README.md",
            target / ".gitignore",
        ):
            data = path.read_bytes()
            relative = path.relative_to(temp)
            expect(b"\r" not in data, f"{relative} should use LF line endings")
            expect(data.endswith(b"\n"), f"{relative} should end with a newline")

        gitignore = (target / ".gitignore").read_text(encoding="utf-8")
        expect("/target" in gitignore, ".gitignore should ignore /target")
        expect("/dist" in gitignore, ".gitignore should ignore /dist")

        if shutil.which("cargo") is None:
            expect(False, "cargo is required for the generated workspace metadata check")
        else:
            cargo_metadata = subprocess.run(
                [
                    "cargo",
                    "metadata",
                    "--locked",
                    "--offline",
                    "--no-deps",
                    "--format-version",
                    "1",
                    "--manifest-path",
                    str(target / "Cargo.toml"),
                ],
                capture_output=True,
                text=True,
            )
            expect(
                cargo_metadata.returncode == 0,
                "cargo metadata --locked --offline --no-deps should parse the generated "
                "workspace: " + cargo_metadata.stderr.strip(),
            )

        nonempty = temp / "nonempty"
        nonempty.mkdir()
        keep = nonempty / "keep.txt"
        keep.write_text("keep\n", encoding="utf-8")
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = generate(DEFAULT_DEFINITION, nonempty, core_bootstrap, catalog_path)
        expect(code == 2, f"non-empty target should be rejected, got exit code {code}")
        expect(keep.read_text(encoding="utf-8") == "keep\n", "non-empty target should stay intact")
        expect(
            sorted(path.name for path in nonempty.iterdir()) == ["keep.txt"],
            "non-empty target should not receive scaffold files",
        )

        invalid_target = temp / "invalid"
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = generate(INVALID_FIXTURE, invalid_target, core_bootstrap, catalog_path)
        expect(code == 1, f"invalid fixture should fail validation, got exit code {code}")
        expect(not invalid_target.exists(), "invalid fixture should not create the target")

        missing_target = temp / "missing-core"
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = generate(DEFAULT_DEFINITION, missing_target, None, catalog_path)
        expect(code == 2, f"missing --core-bootstrap should fail, got exit code {code}")
        missing_manifest = (
            missing_target / "crates" / "product-bootstrap" / "Cargo.toml"
        )
        if code == 2:
            missing_text = missing_manifest.read_text(encoding="utf-8")
            expect(
                "未提供 --core-bootstrap" in missing_text,
                "missing --core-bootstrap should leave a placeholder comment",
            )
            missing_manifest_data = tomllib.loads(missing_text)
            expect(
                not any(
                    isinstance(plugin_dependency, dict)
                    and plugin_dependency.get("optional") is True
                    for plugin_dependency in missing_manifest_data.get("dependencies", {}).values()
                ),
                "missing --core-bootstrap should not generate optional plugin dependencies",
            )

    if failed:
        return 1
    print(f"self-test: generated product workspace for '{product_id}'")
    print("Self-test passed.")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Generate a CodeAgent product workspace from a product definition."
    )
    parser.add_argument("definition", nargs="?", type=Path, help="product definition TOML path")
    parser.add_argument("target", nargs="?", type=Path, help="new or empty target directory")
    parser.add_argument(
        "--catalog",
        type=Path,
        default=DEFAULT_CATALOG,
        help="core plugin catalog JSON (default: contracts/core-plugins.json)",
    )
    source_mode = parser.add_mutually_exclusive_group()
    source_mode.add_argument(
        "--core-bootstrap",
        type=Path,
        help="path to the AgentCore core-bootstrap crate for a development path dependency",
    )
    source_mode.add_argument(
        "--fixed-git", action="store_true",
        help="use the full Git revisions declared in sources.agent_core and sources.enterprise_plugins",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="generate the bundled example in a temporary directory and check the guards",
    )
    parser.add_argument(
        "--f07-skill-replacement", action="store_true",
        help="generate the standalone skill slot probe using a local Core checkout",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        if args.definition is not None or args.target is not None or args.fixed_git or args.f07_skill_replacement:
            parser.error("--self-test does not accept a definition, target or a fixture/source mode")
        return run_self_test(args.catalog, args.core_bootstrap or CORE_BOOTSTRAP)

    if args.definition is None or args.target is None:
        parser.error("a definition path and target directory are required unless --self-test is used")

    return generate(args.definition, args.target, args.core_bootstrap, args.catalog, fixed_git=args.fixed_git,
                    skill_fixture=args.f07_skill_replacement)


if __name__ == "__main__":
    raise SystemExit(main())
