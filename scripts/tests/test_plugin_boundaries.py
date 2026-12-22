import importlib.util
import json
import os
import re
from pathlib import Path
import tempfile
import tomllib
import unittest

SPEC = importlib.util.spec_from_file_location("plugin_boundaries", Path(__file__).parents[1] / "check_plugin_boundaries.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)


class PluginBoundaries(unittest.TestCase):
    def test_host_assembly_rejects_mutable_server_state(self):
        with tempfile.TemporaryDirectory() as root:
            source = Path(root) / "host_assembly.rs"
            source.write_text(
                "impl AssemblyContext<'_> {\n"
                "    pub fn data_dir(&self) -> &Path { self.data_dir }\n"
                "    pub fn state(&mut self) -> &mut crate::models::ServerState { self.state }\n"
                "}\n",
                encoding="utf-8",
            )
            problems = CHECKER.assembly_context_problems(source)
            self.assertEqual(len(problems), 1)
            self.assertIn("host_assembly.rs:3:", problems[0])
            self.assertIn("mutable ServerState", problems[0])

    def test_bootstrap_rejects_added_business_routes(self):
        root = self.fixture('', owner="crates/core/bootstrap")
        source = root / CHECKER.BOOTSTRAP_RUNTIME_SOURCE / "lib.rs"
        source.write_text(
            'fn router() { router.route("/api/fixture", handler); }\n'
            * (CHECKER.BOOTSTRAP_API_LITERAL_BASELINE + 1), encoding="utf-8",
        )
        problems = CHECKER.bootstrap_scope_problems(root)
        self.assertTrue(any("/api/" in problem and "HTTP routes" in problem for problem in problems))
        self.assertTrue(any("lib.rs" in problem and ".route(" in problem for problem in problems))

    def test_composition_crate_rejects_any_route_or_api_literal(self):
        root = self.fixture('', owner="crates/core/bootstrap")
        source = root / CHECKER.BOOTSTRAP_SOURCE / "lib.rs"
        source.write_text(
            'fn router() { router.route("/api/fixture", handler); }\n', encoding="utf-8",
        )
        problems = CHECKER.bootstrap_scope_problems(root)
        self.assertTrue(any("must not contain" in problem and "/api/" in problem for problem in problems))
        self.assertTrue(any("must not register routes" in problem for problem in problems))

    def test_bootstrap_rejects_production_client_dependency(self):
        root = self.fixture('', owner="crates/core/bootstrap")
        manifest = root / CHECKER.BOOTSTRAP_RUNTIME / "Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write('\n[dependencies]\nclient = { path = "../../../clients/fixture" }\n')
        problems = CHECKER.bootstrap_scope_problems(root)
        self.assertTrue(any("client must not use clients/" in problem for problem in problems))

    def test_bootstrap_rejects_glob_reexports(self):
        root = self.fixture('', owner="crates/core/bootstrap")
        source = root / CHECKER.BOOTSTRAP_SOURCE / "lib.rs"
        source.write_text("pub use core_bootstrap_runtime::*;\n", encoding="utf-8")
        problems = CHECKER.bootstrap_public_surface_problems(root)
        self.assertTrue(any("glob re-export is forbidden" in problem for problem in problems), problems)

    def test_bootstrap_public_surface_must_match_the_allowlist(self):
        root = self.fixture('', owner="crates/core/bootstrap")
        source = root / CHECKER.BOOTSTRAP_SOURCE / "lib.rs"
        source.write_text(
            "pub use core_bootstrap_runtime::{router, system_time};\n"
            "pub struct Unexpected;\n",
            encoding="utf-8",
        )
        problems = CHECKER.bootstrap_public_surface_problems(root)
        self.assertTrue(any("root public name Unexpected" in problem for problem in problems), problems)
        self.assertTrue(any("name AssembleError is missing" in problem for problem in problems), problems)

    def test_bootstrap_accepts_the_allowlisted_public_surface(self):
        root = self.fixture('', owner="crates/core/bootstrap")
        source = root / CHECKER.BOOTSTRAP_SOURCE / "lib.rs"
        source.write_text(
            "pub use core_bootstrap_runtime::{"
            + ", ".join(sorted(CHECKER.BOOTSTRAP_PUBLIC_NAMES)) + "};\n",
            encoding="utf-8",
        )
        self.assertEqual(CHECKER.bootstrap_public_surface_problems(root), [])

    def test_removed_cordis_service_calls_are_rejected_in_every_rust_target(self):
        root = self.fixture(
            'cordis-plugin-sdk = { git="ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git", tag="v0.3.0" }'
        )
        member = root / "crates/core/plugins/context-management/consumer"
        for relative, call in {
            "src/lib.rs": "ctx.lookup_service::<Tools>()",
            "tests/plugin.rs": "ctx.r#try_service::<Tools>()",
            "examples/run.rs": "Context::peek_service::<Tools>(&ctx, visibility)",
            "build.rs": "ctx .\n lookup_service::<Tools>()",
        }.items():
            path = member / relative
            path.parent.mkdir(exist_ok=True)
            path.write_text(
                f"use cordis_plugin_sdk::Context; fn example(ctx: &Context) {{ {call}; }}",
                encoding="utf-8",
            )
        problems = CHECKER.check_boundaries(root)
        self.assertEqual(sum("unsupported Cordis v0.3 service API" in item for item in problems), 4)
        self.assertTrue(all(any(relative in item for item in problems) for relative in (
            "src/lib.rs", "tests/plugin.rs", "examples/run.rs", "build.rs"
        )))

    def test_removed_cordis_calls_are_checked_with_only_a_dev_dependency(self):
        root = self.fixture(
            'framework = { package="cordis-rs", git="ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git", tag="v0.3.0" }',
            "dev-dependencies", owner="apps/host",
        )
        tests = root / "apps/host/tests"
        tests.mkdir()
        (tests / "plugin.rs").write_text("""
use framework as cordis;
use cordis::Runtime as Host;
fn test(handle: Handle) {
    let host = Host::new(handle);
    let ctx = host.context();
    ctx.try_service::<Tools>();
}
""", encoding="utf-8")
        (root / "apps/host/src/lib.rs").write_text("""
mod framework {
    pub struct Context;
    impl Context {
        pub fn peek_service(&self) {}
    }
}
struct Context;
impl Context {
    fn try_service(&self) {}
    fn lookup_service(&self) {}
    fn peek_service(&self) {}
}
fn example(ctx: Context) {
    ctx.try_service();
    ctx.lookup_service();
    Context::peek_service(&ctx);
    framework::Context::peek_service(&framework::Context);
}
""", encoding="utf-8")
        self.assertEqual(
            CHECKER.check_boundaries(root),
            [
                "apps/host/tests/plugin.rs: unsupported Cordis v0.3 service API try_service; "
                "use get with call/call_async, or explicit directory reflection"
            ],
        )

    def test_cordis_import_does_not_attribute_other_receivers_to_cordis(self):
        code = """
use cordis_rs::Context as CordisContext;
use business::Context;
fn example(ctx: &CordisContext, other: &Context) {
    other.lookup_service();
    Context::try_service(other);
    {
        let ctx = other;
        ctx.peek_service();
    }
    ctx.lookup_service();
    let ctx = other;
    ctx.try_service();
}
fn other_function(ctx: &Context) { ctx.peek_service(); }
"""
        self.assertEqual(
            CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}), {"lookup_service"},
        )

    def test_known_cordis_receiver_types_and_aliases_remain_rejected(self):
        cases = [
            "use cordis_rs::Context; fn f(ctx: &Context) { ctx.lookup_service::<Tools>(); }",
            "fn f(ctx: &cordis_rs::Context) { ctx.try_service::<Tools>(); }",
            "use cordis_rs::{Context as Ctx}; type Alias = Ctx; "
            "fn f(ctx: &Alias) { <Alias>::peek_service::<Tools>(ctx); }",
            "use cordis_rs::*; fn f(ctx: &Context) { Context::lookup_service::<Tools>(ctx); }",
            "extern crate framework as cordis; use cordis::Runtime as Host; "
            "fn f() { let host = Host::new(handle); "
            "let ctx = host.context(); let copy = ctx.clone(); copy.try_service::<Tools>(); }",
            "use cordis_plugin_sdk::PluginRunContext; "
            "fn f(ctx: PluginRunContext) { ctx.peek_service::<Tools>(); }",
            "use cordis_plugin_sdk::PluginRunContext as Run; "
            "fn f(ctx: Run) { ctx.context().root().clone().lookup_service::<Tools>(); }",
            "use cordis_rs::Context; "
            "fn f(ctx: &Context) { let callback = || ctx.lookup_service::<Tools>(); }",
        ]
        roots = {"cordis_rs", "cordis_plugin_sdk", "framework"}
        for code in cases:
            with self.subTest(code=code):
                self.assertTrue(CHECKER.cordis_service_calls(code, roots, {}, {}))

    def test_crate_root_extern_alias_resolves_absolute_paths_in_child_modules(self):
        code = """
extern crate cordis_rs as framework;
use cordis_rs as scoped;
fn root(other: &::scoped::Context) { other.try_service(); }
mod child {
    extern crate cordis_rs as nested;
    fn example<framework: Business>(
        ctx: &::framework::Context, business: &framework::Context,
        unrelated: &::nested::Context,
    ) {
        ctx.lookup_service();
        business.try_service();
        unrelated.try_service();
        <::framework::Context>::peek_service(ctx);
    }
}
"""
        self.assertEqual(
            CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}),
            {"lookup_service", "peek_service"},
        )

    def test_unknown_and_non_cordis_receivers_are_not_guessed(self):
        cases = [
            "fn f() { ctx.lookup_service::<Tools>(); }",
            "use business::Context; fn f(ctx: &Context) { ctx.try_service(); }",
            "use cordis_rs::Context as Ctx; "
            "fn f(ctx: &Business) { ctx.peek_service(); Business::lookup_service(ctx); }",
            "mod cordis_rs { pub struct Context; } "
            "fn f(ctx: cordis_rs::Context) { ctx.lookup_service(); }",
            "use cordis_rs::Context; fn f() { struct Context; "
            "impl Context { fn peek_service(&self) {} } Context::peek_service(&Context); }",
            "use cordis_rs::Context; fn f<Context>(ctx: Context) { ctx.lookup_service(); }",
        ]
        for code in cases:
            with self.subTest(code=code):
                self.assertEqual(CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}), set())

    def test_generic_functions_scan_with_visible_cordis_types(self):
        code = """
use cordis_rs::{Context, PluginRunContext as Run, Runtime};
fn example<'a, F: Fn() -> Result<(u8, Run), E>, Context: Business, const N: usize>(
    business: &Context, ctx: &'a cordis_rs::Context, run: &Run,
) where F: Send {
    business.try_service();
    Context::try_service(business);
    let copy: &Context = business;
    copy.try_service();
    if ready {
        ctx.lookup_service();
        run.peek_service();
        let host = Runtime::new(handle);
        host.context().lookup_service();
    }
}
"""
        self.assertEqual(
            CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}),
            {"lookup_service", "peek_service"},
        )

    def test_generic_shadowing_does_not_escape_the_function(self):
        code = """
use cordis_rs::Context as Ctx;
fn generic<T, Ctx: Business>(ctx: &Ctx) {
    {
        type Alias = Ctx;
        <Alias>::try_service(ctx);
    }
}
fn unrelated<T>(ctx: &Ctx) { ctx.peek_service(); }
"""
        self.assertEqual(
            CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}), {"peek_service"},
        )

    def test_generic_parameter_shadows_relative_crate_paths(self):
        code = """
use cordis_rs as Framework;
trait Business {
    type Context: Registry;
}
fn relative<Framework: Business>(ctx: &Framework::Context) {
    ctx.try_service();
    {
        let copy: &Framework::Context = ctx;
        copy.try_service();
        <Framework::Context>::try_service(copy);
    }
}
fn absolute<cordis_rs: Business>(ctx: &::cordis_rs::Context) {
    ctx.lookup_service();
    <::cordis_rs::Context>::peek_service(ctx);
}
"""
        self.assertEqual(
            CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}),
            {"lookup_service", "peek_service"},
        )

    def test_nested_patterns_do_not_reuse_outer_cordis_binding(self):
        bodies = [
            "let callback = |ctx: &Business| { ctx.try_service(); };",
            "let callback = |ctx| { ctx.try_service(); };",
            "let callback = |ctx: &Business| ctx.try_service();",
            "let callback = move |ctx| ctx.try_service();",
            "for ctx in items { ctx.try_service(); }",
            "if let Some(ctx) = item { ctx.try_service(); }",
            "if ready && let Some(ctx) = item { ctx.try_service(); }",
            "while let Some(ctx) = items.next() { ctx.try_service(); }",
            "match item { Some(ctx) => { ctx.try_service(); }, None => {} }",
        ]
        for body in bodies:
            code = "use cordis_rs::Context; fn f(ctx: &Context) { " + body + " ctx.lookup_service(); }"
            with self.subTest(body=body):
                self.assertEqual(
                    CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}), {"lookup_service"},
                )

    def test_lexical_blocks_inherit_visible_cordis_receivers(self):
        bodies = [
            "if condition { ctx.lookup_service(); }",
            "if condition {} else { ctx.lookup_service(); }",
            "let ctx = if condition { ctx.lookup_service() } else { other.lookup_service() };",
            "while condition { ctx.lookup_service(); }",
            "loop { ctx.lookup_service(); break; }",
            "unsafe { ctx.lookup_service(); }",
            "for item in items { ctx.lookup_service(); }",
            "if let Some(item) = value { ctx.lookup_service(); }",
            "let callback = |item| { ctx.lookup_service(); };",
            "match value { Some(item) => { ctx.lookup_service(); }, None => {} }",
            """
if condition {
    {
        let ctx = other;
        ctx.try_service();
        if nested { ctx.peek_service(); }
    }
    if nested { ctx.lookup_service(); }
}
""",
        ]
        for body in bodies:
            code = "use cordis_rs::Context; fn f(ctx: &Context, other: &Business) {" + body + "}"
            with self.subTest(body=body):
                self.assertEqual(
                    CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}), {"lookup_service"},
                )

    def test_struct_condition_patterns_shadow_only_their_bindings(self):
        patterns = [
            "Record { ctx, .. }",
            "Record { outer: Some(ctx), .. }",
            "Record { field: Inner { ctx }, .. }",
            "Some(Record { ctx, .. })",
        ]
        for pattern in patterns:
            code = f"""
use cordis_rs::Context;
fn f(ctx: &Context, outer: &Context, item: Item) {{
    if let {pattern} = item {{
        ctx.try_service();
        outer.lookup_service();
    }} else {{
        ctx.peek_service();
    }}
}}
"""
            with self.subTest(pattern=pattern):
                self.assertEqual(
                    CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}),
                    {"lookup_service", "peek_service"},
                )

        code = """
use cordis_rs::Context;
fn f(ctx: &Context) {
    while let Record { ctx, .. } = next() {
        ctx.try_service();
    }
    finish();
    ctx.peek_service();
}
"""
        self.assertEqual(CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}), {"peek_service"})

    def test_match_arm_patterns_scope_guards_and_expressions(self):
        code = """
use cordis_rs::Context;
fn f(ctx: &Context, other: &Context, item: Item) {
    match item {
        Some(Record { field: ctx }) if ctx.try_service() => combine(ctx.try_service(), other.lookup_service()),
        Some(Record { field: ctx }) if other.lookup_service() => { ctx.try_service(); }
        None => ctx.peek_service(),
    };
}
"""
        self.assertEqual(
            CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}),
            {"lookup_service", "peek_service"},
        )

    def test_destructuring_let_preserves_unrelated_receivers(self):
        for pattern in ("(first, second)", "Record { unrelated, .. }",
                        "Record { other: (ref ctx, unrelated), .. }: Record"):
            code = f"""
use cordis_rs::Context;
fn f(ctx: &Context, other: &Context) {{
    let {pattern} = make_value(ctx.lookup_service());
    other.peek_service();
    ctx.try_service();
}}
"""
            with self.subTest(pattern=pattern):
                expected = {"lookup_service", "peek_service"}
                if "ref ctx" not in pattern:
                    expected.add("try_service")
                self.assertEqual(CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}), expected)

    def test_nested_local_cordis_evidence_is_still_checked(self):
        code = """
use cordis_rs::Context;
fn f() {
    if condition {
        let ctx: Context = make_context();
        ctx.peek_service::<Tools>();
    }
}
"""
        self.assertEqual(CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}), {"peek_service"})

    def test_destructuring_and_deferred_initialization_discard_receiver_assumptions(self):
        bodies = [
            "let (ctx, _) = business_pair; ctx.try_service();",
            "let Business { ctx } = business; ctx.peek_service();",
            "let Some(ctx) = item else { return; }; ctx.lookup_service();",
            "let ctx; ctx = business; ctx.lookup_service();",
        ]
        for body in bodies:
            code = "use cordis_rs::Context; fn f(ctx: &Context) { " + body + " }"
            with self.subTest(body=body):
                self.assertEqual(CHECKER.cordis_service_calls(code, {"cordis_rs"}, {}, {}), set())

    def test_business_service_calls_are_allowed_with_a_normal_cordis_dependency(self):
        root = self.fixture(
            'cordis-plugin-sdk = { git="ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git", tag="v0.3.0" }'
        )
        source = root / "crates/core/plugins/context-management/consumer/src/lib.rs"
        source.write_text("""
use cordis_plugin_sdk::Context as CordisContext;
use business::Context;
fn example(business: &Context) {
    business.lookup_service();
    business.try_service();
    Context::peek_service(business);
}
""", encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_service_migration_examples_in_comments_and_literals_are_allowed(self):
        root = self.fixture(
            'cordis-plugin-sdk = { git="ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git", tag="v0.3.0" }'
        )
        source = root / "crates/core/plugins/context-management/consumer/src/lib.rs"
        source.write_text('''
use cordis_plugin_sdk::Context;
// ctx.lookup_service::<Tools>()
/* ctx.try_service::<Tools>() /* nested */ */
const OLD: &str = "ctx.peek_service::<Tools>()";
const RAW: &str = r#"Context::lookup_service::<Tools>(&ctx)"#;
fn example(ctx: &Context) { ctx.get::<Tools>(); ctx.reflect().get::<Tools>(visibility); }
''', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_unrelated_service_method_names_are_allowed_without_cordis(self):
        root = self.fixture('')
        (root / "crates/core/plugins/context-management/consumer/src/lib.rs").write_text(
            "fn example() { business.try_service(); }", encoding="utf-8"
        )
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_storage_has_one_platform_owned_l2(self):
        root = Path(__file__).resolve().parents[2]
        catalog = json.loads((root / "contracts/core-plugins.json").read_text(encoding="utf-8"))
        storage_entries = [entry for entry in catalog["plugins"] if entry["plugin_id"] == "storage"]
        directory = "crates/core/plugins/infrastructure/storage"
        self.assertEqual(storage_entries, [{
            "plugin_id": "storage",
            "domain": "infrastructure",
            "directory": directory,
            "package": "codeagent-plugin-storage",
            "delivery": "mvp",
            "implementation_owner": "platform",
        }])
        manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(manifest["workspace"]["members"].count(directory), 1)

    def fixture(self, dependency, section="dependencies", owner="crates/core/plugins/context-management/consumer"):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        # The workspace sits beside the Cordis sibling the way the real checkouts do.
        root = Path(temp.name) / "CodeAgent"
        root.mkdir()
        members = [owner, "crates/core/plugins/model-management/provider", "crates/core/contracts/service"]
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ' + repr(members).replace("'", '"'), encoding="utf-8")
        for name in members:
            crate = root / name
            (crate / "src").mkdir(parents=True)
            (crate / "src/plugin.rs").write_text("", encoding="utf-8")
            (crate / "src/lib.rs").write_text("", encoding="utf-8")
            if name == "crates/core/bootstrap":
                for struct_name, (relative, _) in CHECKER.BOOTSTRAP_STATE_FIELD_BASELINES.items():
                    (root / relative).parent.mkdir(parents=True, exist_ok=True)
                    (root / relative).write_text(f"pub struct {struct_name} {{}}\n", encoding="utf-8")
            (crate / "Cargo.toml").write_text('[package]\nname="' + ("codeagent-plugin-" + crate.name if name.startswith("crates/core/plugins/") else crate.name) + '"\nversion="0.1.0"\n', encoding="utf-8")
            if name.startswith("crates/core/plugins/"):
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    domain = Path(name).parts[3]
                    output.write(f'\n[package.metadata.codeagent]\ndomain="{domain}"\nplugin_id="{crate.name.replace(chr(45),chr(95))}"\nlogical_plugins=["{crate.name.replace(chr(45),chr(95))}"]\n')
        bootstrap = root / "crates/core/bootstrap/src"
        bootstrap.mkdir(parents=True, exist_ok=True)
        (bootstrap.parent / "Cargo.toml").touch()
        # The composition gate compares the root surface against the reviewed
        # allowlist, so the fixture re-exports every allowlisted name the way the
        # real composition crate does.
        (bootstrap / "lib.rs").write_text(
            "pub use core_bootstrap_runtime::{"
            + ", ".join(sorted(CHECKER.BOOTSTRAP_PUBLIC_NAMES)) + "};\n",
            encoding="utf-8",
        )
        # bootstrap_scope_problems reads the runtime crate whenever the composition
        # manifest exists, and the state baselines point at the runtime crate, so
        # the fixture mirrors both crates of the real split.
        bootstrap_runtime = root / "crates/core/bootstrap-runtime/src"
        bootstrap_runtime.mkdir(parents=True, exist_ok=True)
        (bootstrap_runtime.parent / "Cargo.toml").write_text(
            '[package]\nname="core-bootstrap-runtime"\nversion="0.1.0"\n', encoding="utf-8",
        )
        workspace_text = (root / "Cargo.toml").read_text(encoding="utf-8")
        (root / "Cargo.toml").write_text(
            workspace_text.replace(
                'members = [', 'members = ["crates/core/bootstrap-runtime", ', 1,
            ), encoding="utf-8",
        )
        (bootstrap_runtime / "lib.rs").touch()
        (bootstrap_runtime / "models.rs").write_text("pub struct ServerState {}", encoding="utf-8")
        (bootstrap_runtime / "service.rs").write_text("pub struct LocalService {}", encoding="utf-8")

        def canonical_dependency(match):
            path=match[1]
            if path.endswith("model-management/provider"):
                target=root/"crates/core/plugins/model-management/provider"
            elif path.endswith("/service") or path == "service":
                target=root/"crates/core/contracts/service"
            else:
                return match[0]
            return 'path="'+os.path.relpath(target,root/owner).replace("\\","/")+'"'
        dependency=re.sub(r'path\s*=\s*"([^"]+)"',canonical_dependency,dependency)
        if 'model-management/provider' in dependency and 'package=' not in dependency:
            dependency=dependency.replace('{', '{ package="codeagent-plugin-provider",',1)
        manifest = root / owner / "Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write(f"\n[{section}]\n{dependency}\n")
        return root

    def sibling(self, root, name="CodeAgent-Cordis"):
        crate = root.parent / name / "crates/cordis/cordis-rs"
        (crate / "src").mkdir(parents=True)
        (crate / "src/lib.rs").write_text("", encoding="utf-8")
        (crate / "Cargo.toml").write_text('[package]\nname="cordis-rs"\nversion="0.2.0"\nedition="2024"\n', encoding="utf-8")

    def test_rejects_target_specific_implementation_dependency(self):
        root = self.fixture('provider = { path="../../model-management/provider" }', 'target.\'cfg(windows)\'.dependencies')
        self.assertTrue(any("consumer" in item and "production dependency provider" in item
                            and "model-management/provider" in item for item in CHECKER.check_boundaries(root)))

    def test_accepts_contract_and_dev_fixture_dependencies(self):
        root = self.fixture('service = { path="../../../crates/core/contracts/service" }')
        manifest = root / "crates/core/plugins/context-management/consumer/Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write('\n[dev-dependencies]\nprovider = { package="codeagent-plugin-provider", path="../../model-management/provider" }\n')
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_environment_gate_only_covers_plugin_libraries(self):
        for owner in ("apps/server", "crates/core/bootstrap", "crates/common/consumer", "clients/sdk",
                      "crates/core/contracts/messages", "crates/compatibility/consumer"):
            with self.subTest(owner=owner):
                root = self.fixture("", owner=owner)
                with (root / owner / "src/lib.rs").open("a", encoding="utf-8") as output:
                    output.write('fn read() { std::env::vars(); }')
                self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_environment_gate_excludes_standalone_tools_in_plugin_packages(self):
        root = self.fixture("")
        member = root / "crates/core/plugins/context-management/consumer"
        with (member / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\n[[bin]]\nname="worker"\npath="worker/main.rs"\n'
                         '[[bin]]\nname="runner"\npath="src/main.rs"\n')
        for path in ("worker/main.rs", "src/bin/launcher.rs", "src/bin/updater/main.rs",
                     "src/bin/updater/install.rs", "src/main.rs"):
            source = member / path
            source.parent.mkdir(parents=True, exist_ok=True)
            source.write_text('fn main() { ::std::env::var_os("PATH"); }', encoding="utf-8")
        (member / "src/lib.rs").write_text("use std::env; fn read() { env::vars_os(); }", encoding="utf-8")
        problems = CHECKER.check_boundaries(root)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("consumer/src/lib.rs: direct host environment access via std::env::vars_os", problems[0])

    def test_legacy_reads_match_only_the_listed_file_expression_and_count(self):
        root = self.fixture("")
        key = "context-management/consumer/src/lib.rs"
        source = root / "crates/core/plugins" / key
        legacy = 'std::env::var_os("PATH")'
        (root / "scripts").mkdir()
        (root / "scripts/legacy_plugin_environment.json").write_text(
            json.dumps({key: [legacy]}), encoding="utf-8")
        source.write_text(f"fn f() {{ {legacy}; }}", encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])
        other = source.with_name("other.rs")
        other.write_text(f"fn g() {{ {legacy}; }}", encoding="utf-8")
        source.write_text(f"fn f() {{ {legacy}; {legacy}; }}", encoding="utf-8")
        problems = CHECKER.check_boundaries(root)
        self.assertEqual({item.split(":")[0] for item in problems}, {
            "crates/core/plugins/context-management/consumer/src/lib.rs",
            "crates/core/plugins/context-management/consumer/src/other.rs",
        })
        other.unlink()
        source.write_text(f"""// {legacy}
const EXAMPLE: &str = r#"{legacy}"#;
#[cfg(test)] fn helper() {{ {legacy}; }}
fn f() {{ std::env::var_os("NEW"); }}
""", encoding="utf-8")
        problems = CHECKER.check_boundaries(root)
        self.assertEqual(len(problems), 2, problems)
        self.assertTrue(any("remove stale read" in p for p in problems))
        self.assertTrue(any("direct host environment access" in p for p in problems))

    def test_legacy_list_cannot_exempt_writes_or_enumeration(self):
        for access in ('std::env::set_var("X", "Y")', 'std::env::remove_var("X")', "std::env::vars()"):
            with self.subTest(access=access):
                self.assertEqual(CHECKER.exempt_existing_reads(access, [access]), access)

    def test_host_environment_gate_traces_imports_and_references(self):
        cases = [
            ('use std::{env as os}; fn f() { os::var("K"); }', "var"),
            ('use std::{env::{self as host, args_os}}; fn f() { host::var_os("K"); }', "var_os"),
            ('extern crate std as rt; use rt::env as io; fn f() { io::vars(); }', "vars"),
            ('use std as rt; use rt::env::{vars_os as all}; fn f() { all(); }', "vars_os"),
            ('use std::env::*; fn f() { unsafe { set_var("K", "V") } }', "set_var"),
            ('use std::*; fn f() { env::var_os("K"); }', "var_os"),
            ('use std::env as os; use os as host; fn f() { let read = host::r#var::<&str>; }', "var"),
            ('fn f() { unsafe { ::std :: env :: remove_var("K") } }', "remove_var"),
            ('pub(crate) use {std::{env::var as read}};', "var"),
            ('fn f() { super::env::var_os("HOME"); }', "var_os"),
            ('use std::env as host; mod nested { use super::*; fn f() { host::vars(); } }', "vars"),
            ('#[cfg(any(test, windows))] fn f() { std::env::vars(); }', "vars"),
            ('#[cfg(test)] fn helper() { std::env::vars(); } fn f() { std::env::var("K"); }', "var"),
        ]
        for source, api in cases:
            with self.subTest(source=source):
                code = CHECKER.without_test_items(CHECKER.rust_code(source))
                self.assertEqual(CHECKER.environment_references(code), {"std::env::" + api})

    def test_host_environment_module_cannot_be_reexported_under_an_alias(self):
        for export in ("pub use std::env as host;", "pub(crate) use std::{env::*};",
                       "use std::env as host; pub(super) use host as os;"):
            with self.subTest(export=export):
                self.assertEqual(CHECKER.environment_references(export), {"std::env"})

    def test_private_environment_alias_reaches_only_the_importing_child(self):
        root = self.fixture("")
        src = root / "crates/core/plugins/context-management/consumer/src"
        (src / "lib.rs").write_text("use std::env as os; mod cli; mod model;", encoding="utf-8")
        (src / "model.rs").write_text("use other::os; fn run() { os::vars(); }", encoding="utf-8")
        (src / "cli.rs").write_text("use super::os as host; mod flags;", encoding="utf-8")
        (src / "cli/flags").mkdir(parents=True)
        (src / "cli/flags/mod.rs").write_text(
            'use super::*; fn read() { host::var("K"); }', encoding="utf-8")
        problems = CHECKER.check_boundaries(root)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("consumer/src/cli/flags/mod.rs: direct host environment access via std::env::var", problems[0])

    def test_native_environment_imports_and_ffi_declarations_are_rejected(self):
        root = self.fixture("")
        (root / "crates/core/plugins/context-management/consumer/src/lib.rs").write_text("""
use libc::{getenv as read, setenv as write, unsetenv};
use windows_sys::Win32::System::Environment::{GetEnvironmentVariableW as get, SetEnvironmentVariableA};
unsafe extern "C" {
    fn _wputenv(value: *const u16);
    #[link_name = "putenv"] fn change(value: *mut i8);
    static mut environ: *mut *mut i8;
}
fn enumerate() { unsafe { libc::clearenv(); GetEnvironmentStringsW(); } }
""", encoding="utf-8")
        problems = CHECKER.check_boundaries(root)
        self.assertEqual(
            {item.split(" via ")[1].split()[0] for item in problems},
            {"getenv", "setenv", "unsetenv", "GetEnvironmentVariableW", "SetEnvironmentVariableA",
             "_wputenv", "putenv", "environ", "clearenv", "GetEnvironmentStringsW"},
        )

    def test_host_environment_gate_allows_unrelated_apis_and_nonruntime_code(self):
        root = self.fixture("", owner="clients/agent-client-sdk/rust")
        access = 'fn main() { std::env::var("K"); }'
        (root / "clients/agent-client-sdk/rust/src/lib.rs").write_text(access, encoding="utf-8")
        member = root / "crates/core/plugins/model-management/provider"
        for name in ("build.rs", "build/generate.rs", "tests/install.rs", "examples/try.rs", "benches/bench.rs"):
            (member / name).parent.mkdir(exist_ok=True)
            (member / name).write_text(access, encoding="utf-8")
        (member / "src/lib.rs").write_text(r'''
use std::{env, process::Command};
use std::env::{args_os, temp_dir, home_dir};
// std::env::var("K")
/* std::env::set_var("K", "V"); /* libc::getenv */ */
const SAMPLE: &str = r#"use std::env::vars; GetEnvironmentVariableW"#;
const ATTRIBUTE: &str = r#"#[link_name = "getenv"] fn sample();"#;
fn run() {
    let _ = (env!("CARGO_PKG_NAME"), option_env!("FLAG"), env::current_exe(), env::args());
    let _ = (args_os(), temp_dir(), home_dir(), env::split_paths(&p));
    Command::new("tool").env_clear().env("K", "V").envs(other).env_remove("OLD");
    let _ = environment_management_contracts::var("K");
    service.var_os("K");
}
#[cfg(test)] mod fixtures { fn read() { std::env::vars(); } }
#[cfg(test)] use std::env::set_var;
#[test] fn reads_host() { unsafe { std::env::remove_var("K"); } }
''', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_plugin_cannot_alias_the_environment_implementation_via_workspace(self):
        root = self.fixture('direct = { workspace = true }', section="target.'cfg(windows)'.dependencies")
        with (root / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\n[workspace.dependencies]\n'
                         'direct = { package = "codeagent-plugin-environment-management", version = "1" }\n')
        (root / "crates/core/plugins/context-management/consumer/src/lib.rs").write_text(
            "use direct::{EnvironmentManagementPlugin as Raw};", encoding="utf-8")
        problems = CHECKER.check_boundaries(root)
        self.assertTrue(any("production dependency direct on codeagent-plugin-environment-management" in x
                            for x in problems))
        self.assertTrue(any("direct access to codeagent-plugin-environment-management" in x for x in problems))

    def test_environment_implementation_paths_cannot_bypass_contracts(self):
        owner = "crates/core/plugins/context-management/consumer"
        root = self.fixture("", owner=owner)
        src = root / owner / "src"
        for filename, code in {
            "qualified": "fn f() { ::codeagent_plugin_environment_management::ensure_test_environment(); }",
            "alias": "use codeagent_plugin_environment_management as env; use env::EnvironmentProvider;",
            "plugin": "use codeagent_plugin_environment_management::{EnvironmentManagementPlugin as Entry};",
            "renamed": "extern crate codeagent_plugin_environment_management as env_plugin; "
                       "use env_plugin::EnvironmentRegistry;",
        }.items():
            (src / f"{filename}.rs").write_text(code, encoding="utf-8")
        problems = CHECKER.check_boundaries(root)
        self.assertEqual(len(problems), 4, problems)
        self.assertTrue(all("use environment-management-contracts" in x for x in problems))

    def test_plugin_rejects_renamed_environment_implementation_dependency(self):
        root = self.fixture(
            'impl_alias = { package = "codeagent-plugin-environment-management", version = "1" }')
        problems = CHECKER.check_boundaries(root)
        self.assertTrue(any("production dependency impl_alias on codeagent-plugin-environment-management" in x
                            for x in problems))

    def test_environment_owners_and_contract_based_consumers_are_allowed(self):
        contracts = 'environment-management-contracts = { git = "ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git" }'
        for owner, dependency, code in (
            ("crates/core/plugins/infrastructure/environment-management", contracts,
             'use environment_management_contracts::Field; fn read(key: &str) { std::env::var_os(key); }'),
            ("crates/core/bootstrap-runtime", 'codeagent-plugin-environment-management = "1"',
             "use codeagent_plugin_environment_management::EnvironmentManagementPlugin;"),
            ("crates/core/plugins/context-management/consumer", contracts,
             "use environment_management_contracts::Field;"),
        ):
            with self.subTest(owner=owner):
                root = self.fixture(dependency, owner=owner)
                (root / owner / "src/lib.rs").write_text(code, encoding="utf-8")
                self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_environment_contracts_workspace_alias_requires_an_official_repository(self):
        root = self.fixture("options = { workspace = true }")
        manifest = root / "Cargo.toml"
        workspace = manifest.read_text(encoding="utf-8") + "\n[workspace.dependencies]\n"
        for repository, allowed in (
            ("https://gitcode.com/rit-cac/CodeAgentContracts.git", False),
            ("ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git", True),
            ("ssh://git@gitcode.com/other/CodeAgentContracts.git", False),
        ):
            with self.subTest(repository=repository):
                manifest.write_text(
                    workspace + f'options = {{ package = "environment-management-contracts", git = "{repository}" }}\n',
                    encoding="utf-8",
                )
                problems = CHECKER.check_boundaries(root)
                if allowed:
                    self.assertEqual(problems, [])
                else:
                    self.assertTrue(any("git dependency options must come from" in p for p in problems), problems)

    def test_environment_implementation_test_fixtures_are_excluded(self):
        owner = "crates/core/plugins/context-management/consumer"
        root = self.fixture('codeagent-plugin-environment-management = { version = "1", features = ["test-support"] }',
                            "dev-dependencies", owner=owner)
        member = root / owner
        (member / "tests").mkdir()
        (member / "tests/fake.rs").write_text(
            "use codeagent_plugin_environment_management::ensure_test_environment;", encoding="utf-8")
        (member / "src/lib.rs").write_text("""
// use codeagent_plugin_environment_management::EnvironmentProvider;
const EXAMPLE: &str = "codeagent_plugin_environment_management::EnvironmentManagementPlugin";
#[cfg(test)] mod fixtures { use codeagent_plugin_environment_management::EnvironmentManagementPlugin; }
#[cfg(test)] use codeagent_plugin_environment_management::ensure_test_environment;
""", encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_contract_cannot_hide_an_implementation_dependency(self):
        root = self.fixture('provider = { path="../../../crates/core/plugins/model-management/provider" }', owner="crates/core/contracts/consumer")
        self.assertTrue(any("crates/core/contracts/consumer" in item and "shared code must not depend" in item
                            and "model-management/provider" in item for item in CHECKER.check_boundaries(root)))

    def add_workspace_management(self, root):
        crate = root / "crates/core/plugins/infrastructure/workspace-management"
        (crate / "src").mkdir(parents=True)
        (crate / "src/plugin.rs").write_text("", encoding="utf-8")
        (crate / "src/lib.rs").write_text("", encoding="utf-8")
        (crate / "Cargo.toml").write_text(
            '[package]\nname="codeagent-plugin-workspace-management"\nversion="0.1.0"\n\n'
            '[package.metadata.codeagent]\ndomain="infrastructure"\nplugin_id="workspace_management"\n'
            'logical_plugins=["workspace_management"]\n', encoding="utf-8")
        workspace = root / "Cargo.toml"
        members = workspace.read_text(encoding="utf-8").rstrip()
        assert members.endswith("]")
        workspace.write_text(
            members[:-1] + ',"crates/core/plugins/infrastructure/workspace-management"]\n',
            encoding="utf-8",
        )

    def test_any_plugin_may_depend_on_workspace_management_for_its_service(self):
        root = self.fixture('service = { path="../../../crates/core/contracts/service" }')
        self.add_workspace_management(root)
        with (root / "crates/core/plugins/context-management/consumer/Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\ncodeagent-plugin-workspace-management = { path="../../infrastructure/workspace-management" }\n')
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_workspace_management_exception_is_limited_to_its_own_crate(self):
        root = self.fixture('service = { path="../../../crates/core/contracts/service" }')
        self.add_workspace_management(root)
        with (root / "crates/core/plugins/context-management/consumer/Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\ncodeagent-plugin-workspace-management = { path="../../model-management/provider" }\n')
        self.assertTrue(any("consumer" in item and "production dependency codeagent-plugin-workspace-management must use shared contracts"
                            and "model-management/provider" in item for item in CHECKER.check_boundaries(root)))

    def test_workspace_management_still_cannot_depend_on_other_plugins(self):
        root = self.fixture('provider = { path="../../model-management/provider" }',
                            owner="crates/core/plugins/infrastructure/workspace-management")
        self.assertTrue(any("production dependency provider must use shared contracts"
                            for item in CHECKER.check_boundaries(root)))

    def test_ecosystem_compatibility_may_depend_on_sdk_integration_service(self):
        root = self.fixture('', owner="crates/core/plugins/tools-and-extensions/ecosystem-compatibility")
        sdk = root / "crates/core/plugins/interfaces-and-services/sdk-integration"
        (sdk / "src").mkdir(parents=True)
        (sdk / "src/plugin.rs").write_text("", encoding="utf-8")
        (sdk / "src/lib.rs").write_text("", encoding="utf-8")
        (sdk / "Cargo.toml").write_text(
            '[package]\nname="codeagent-plugin-sdk-integration"\nversion="0.1.0"\n\n'
            '[package.metadata.codeagent]\ndomain="interfaces-and-services"\nplugin_id="sdk_integration"\n'
            'logical_plugins=["sdk_integration"]\n', encoding="utf-8")
        workspace = root / "Cargo.toml"
        members = workspace.read_text(encoding="utf-8").rstrip()
        assert members.endswith("]")
        workspace.write_text(
            members[:-1] + ',"crates/core/plugins/interfaces-and-services/sdk-integration"]\n',
            encoding="utf-8")
        with (root / "crates/core/plugins/tools-and-extensions/ecosystem-compatibility/Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\ncodeagent-plugin-sdk-integration = { path="../../interfaces-and-services/sdk-integration" }\n')
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_search_backend_abstraction_is_forbidden_in_tool_contracts(self):
        root = self.fixture('', owner="crates/core/contracts/consumer")
        (root / "crates/core/contracts/consumer/src/lib.rs").write_text(
            "pub trait SearchBackend {}", encoding="utf-8")
        self.assertTrue(any(
            "forbidden SearchBackend" in item and "SubprocessExecutor" in item
            for item in CHECKER.check_boundaries(root)
        ))

    def test_search_backend_abstraction_is_forbidden_in_custom_contract_target(self):
        root = self.fixture('', owner="crates/core/contracts/consumer")
        manifest = root / "crates/core/contracts/consumer/Cargo.toml"
        with manifest.open("a", encoding="utf-8") as output:
            output.write('\n[lib]\npath="contract.rs"\n')
        (root / "crates/core/contracts/consumer/contract.rs").write_text(
            "pub trait SearchBackend {}", encoding="utf-8")
        self.assertTrue(any(
            "forbidden SearchBackend" in item and "contract.rs" in item
            for item in CHECKER.check_boundaries(root)
        ))

    def test_tool_plugin_cannot_spawn_processes_without_subprocess_executor(self):
        root = self.fixture('', owner="crates/core/plugins/tools-and-extensions/consumer")
        (root / "crates/core/plugins/tools-and-extensions/consumer/src/lib.rs").write_text(
            'fn run() { let _ = std::process::Command::new("tool"); }', encoding="utf-8")
        self.assertTrue(any(
            "std::process::Command" in item and "SubprocessExecutor" in item
            for item in CHECKER.check_boundaries(root)
        ))

    def test_tool_process_gate_rejects_imports_and_aliases(self):
        cases = (
            ("std::process::Command", 'use std::process::Command; fn run() { Command::new("tool"); }'),
            ("std::process::Command", 'use std::process::Command as Spawn; fn run() { Spawn::new("tool"); }'),
            ("std::process::Command", 'use std::process as child; fn run() { child::Command::new("tool"); }'),
            ("std::process::Command", 'use std::{process::Command as Spawn}; fn run() { Spawn::new("tool"); }'),
            ("std::process::Command", 'use std::process::{self, ExitCode}; fn run() { process::Command::new("tool"); }'),
            ("std::process::Command", 'use std::process::{ExitCode, Command}; fn run() { Command::new("tool"); }'),
            ("tokio::process::Command", 'use tokio::process::Command; async fn run() { Command::new("tool"); }'),
            ("tokio::process::Command", 'use tokio::{process as child}; async fn run() { child::Command::new("tool"); }'),
        )
        for api, source in cases:
            with self.subTest(source=source):
                root = self.fixture('', owner="crates/core/plugins/tools-and-extensions/consumer")
                (root / "crates/core/plugins/tools-and-extensions/consumer/src/lib.rs").write_text(
                    source, encoding="utf-8")
                self.assertTrue(any(
                    api in item and "SubprocessExecutor" in item
                    for item in CHECKER.check_boundaries(root)
                ))

    def test_tool_process_gate_rejects_parent_crate_aliases(self):
        cases = (
            (
                "std::process::Command",
                'use std as system; fn run() { system::process::Command::new("tool"); }',
            ),
            (
                "std::process::Command",
                'use std::{self as system, process::ExitCode}; '
                'fn run() { let _ = ExitCode::SUCCESS; system::process::Command::new("tool"); }',
            ),
            (
                "std::process::Command",
                'extern crate std as system; fn run() { system::process::Command::new("tool"); }',
            ),
            (
                "tokio::process::Command",
                'use tokio as runtime; async fn run() { runtime::process::Command::new("tool"); }',
            ),
            (
                "std::process::Command",
                'use std::*; fn run() { process::Command::new("tool"); }',
            ),
            (
                "tokio::process::Command",
                'use tokio::*; async fn run() { process::Command::new("tool"); }',
            ),
            (
                "std::process::Command",
                'use std as system; use system as platform; '
                'fn run() { platform::process::Command::new("tool"); }',
            ),
            (
                "tokio::process::Command",
                'extern crate tokio as runtime; '
                'async fn run() { runtime::process::Command::new("tool"); }',
            ),
        )
        for api, source in cases:
            with self.subTest(source=source):
                root = self.fixture('', owner="crates/core/plugins/tools-and-extensions/consumer")
                (root / "crates/core/plugins/tools-and-extensions/consumer/src/lib.rs").write_text(
                    source, encoding="utf-8")
                self.assertTrue(any(
                    api in item and "SubprocessExecutor" in item
                    for item in CHECKER.check_boundaries(root)
                ))

    def test_tool_process_gate_allows_only_std_exit_code_leaf(self):
        sources = (
            'fn main() -> std::process::ExitCode { std::process::ExitCode::SUCCESS }',
            'use std::process::ExitCode; fn main() -> ExitCode { ExitCode::SUCCESS }',
            'use std::process::ExitCode as Status; fn main() -> Status { Status::SUCCESS }',
            'use std::process::{ExitCode as Status}; fn main() -> Status { Status::SUCCESS }',
            'use std as system; fn main() -> system::process::ExitCode { '
            'system::process::ExitCode::SUCCESS }',
            'extern crate std as system; use system::process::ExitCode as Status; '
            'fn main() -> Status { Status::SUCCESS }',
        )
        for source in sources:
            with self.subTest(source=source):
                root = self.fixture('', owner="crates/core/plugins/tools-and-extensions/consumer")
                (root / "crates/core/plugins/tools-and-extensions/consumer/src/lib.rs").write_text(
                    source, encoding="utf-8")
                self.assertFalse(any(
                    "SubprocessExecutor" in item for item in CHECKER.check_boundaries(root)
                ))

    def test_tool_runtime_file_tools_cannot_bypass_file_store(self):
        cases = (
            ("std::fs", 'use std::fs as filesystem; fn run() { filesystem::read("file"); }'),
            ("tokio::fs", 'use tokio::{fs as filesystem}; async fn run() { filesystem::read("file").await; }'),
        )
        for namespace, source in cases:
            with self.subTest(namespace=namespace):
                root = self.fixture('', owner="crates/core/plugins/tools-and-extensions/tool-runtime")
                (root / "crates/core/plugins/tools-and-extensions/tool-runtime/src/lib.rs").write_text(
                    source, encoding="utf-8")
                self.assertTrue(any(
                    namespace in item and "FileStore" in item
                    for item in CHECKER.check_boundaries(root)
                ))

    def test_tool_runtime_file_gate_rejects_parent_crate_aliases(self):
        cases = (
            (
                "std::fs",
                'use std as system; fn run() { system::fs::read("file"); }',
            ),
            (
                "tokio::fs",
                'use tokio::{self as runtime}; '
                'async fn run() { runtime::fs::read("file").await; }',
            ),
            (
                "std::fs",
                'use std::*; fn run() { fs::read("file"); }',
            ),
            (
                "tokio::fs",
                'use tokio::*; async fn run() { fs::read("file").await; }',
            ),
            (
                "std::fs",
                'use std as system; use system as platform; '
                'fn run() { platform::fs::read("file"); }',
            ),
            (
                "tokio::fs",
                'extern crate tokio as runtime; '
                'async fn run() { runtime::fs::read("file").await; }',
            ),
        )
        for namespace, source in cases:
            with self.subTest(source=source):
                root = self.fixture(
                    '', owner="crates/core/plugins/tools-and-extensions/tool-runtime")
                (root / "crates/core/plugins/tools-and-extensions/tool-runtime/src/lib.rs").write_text(
                    source, encoding="utf-8")
                self.assertTrue(any(
                    namespace in item and "FileStore" in item
                    for item in CHECKER.check_boundaries(root)
                ))

    def test_tool_gates_follow_renamed_tokio_dependency(self):
        cases = (
            (
                "crates/core/plugins/tools-and-extensions/consumer",
                'async fn run() { runtime::process::Command::new("tool"); }',
                "tokio::process::Command",
                "SubprocessExecutor",
            ),
            (
                "crates/core/plugins/tools-and-extensions/tool-runtime",
                'async fn run() { runtime::fs::read("file").await; }',
                "tokio::fs",
                "FileStore",
            ),
        )
        dependency = (
            'runtime = { package="tokio", version="1", features=["process", "fs"] }')
        for owner, source, api, contract in cases:
            with self.subTest(owner=owner):
                root = self.fixture(dependency, owner=owner)
                (root / owner / "src/lib.rs").write_text(source, encoding="utf-8")
                self.assertTrue(any(
                    api in item and contract in item
                    for item in CHECKER.check_boundaries(root)
                ))

    def test_tool_gates_reject_contract_reexports_of_provider_apis(self):
        owner = "crates/core/plugins/tools-and-extensions/tool-runtime"
        root = self.fixture(
            'service = { path="../../../contracts/service" }', owner=owner)
        (root / "crates/core/contracts/service/src/lib.rs").write_text(
            'pub use std::process::Command as Spawn; '
            'pub use std::fs::read as read_file;', encoding="utf-8")
        (root / owner / "src/lib.rs").write_text(
            'use service::{read_file, Spawn}; '
            'fn run() { Spawn::new("tool"); read_file("file"); }', encoding="utf-8")
        problems = CHECKER.check_boundaries(root)
        self.assertTrue(any(
            "std::process::Command" in item and "SubprocessExecutor" in item
            for item in problems
        ))
        self.assertTrue(any(
            "std::fs" in item and "FileStore" in item
            for item in problems
        ))

    def test_non_tool_file_management_may_use_filesystem_apis(self):
        root = self.fixture('', owner="crates/core/plugins/tools-and-extensions/extension-management")
        (root / "crates/core/plugins/tools-and-extensions/extension-management/src/lib.rs").write_text(
            'use std::fs; fn install() { fs::read("package"); }', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_private_services_and_client_may_use_file_types(self):
        for owner in ("crates/core/contracts/core-runtime-services", "clients/agent-client-sdk/rust"):
            with self.subTest(owner=owner):
                root = self.fixture('', owner=owner)
                (root / owner / "src/lib.rs").write_text(
                    'pub fn accept_file(file: std::fs::File) { drop(file); }', encoding="utf-8")
                self.assertFalse(any(
                    "FileStore" in item for item in CHECKER.check_boundaries(root)
                ))

    def test_tool_process_gate_scans_custom_production_targets(self):
        targets = (
            ("[lib]", "custom_lib.rs"),
            ('[[bin]]\nname="custom-bin"', "custom_bin.rs"),
            ('[[example]]\nname="custom-example"', "custom_example.rs"),
        )
        for target, source_name in targets:
            for process_api in ("std::process::Command", "tokio::process::Command"):
                with self.subTest(target=target, process_api=process_api):
                    root = self.fixture('', owner="crates/core/plugins/tools-and-extensions/consumer")
                    crate = root / "crates/core/plugins/tools-and-extensions/consumer"
                    with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                        output.write(f'\n{target}\npath="{source_name}"\n')
                    (crate / source_name).write_text(
                        f'fn run() {{ let _ = {process_api}::new("tool"); }}', encoding="utf-8")
                    self.assertTrue(any(
                        process_api in item and source_name in item and "SubprocessExecutor" in item
                        for item in CHECKER.check_boundaries(root)
                    ))

    def test_tool_gates_exclude_cargo_test_and_bench_targets(self):
        root = self.fixture('', owner="crates/core/plugins/tools-and-extensions/consumer")
        crate = root / "crates/core/plugins/tools-and-extensions/consumer"
        with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write(
                '\n[lib]\npath="custom_lib.rs"\n'
                '\n[[test]]\nname="process-test"\npath="process_test.rs"\n'
                '\n[[bench]]\nname="process-bench"\npath="process_bench.rs"\n'
            )
        (crate / "custom_lib.rs").write_text('', encoding="utf-8")
        (crate / "process_test.rs").write_text(
            'trait SearchBackend {} fn run() { let _ = std::process::Command::new("tool"); }',
            encoding="utf-8")
        (crate / "process_bench.rs").write_text(
            'trait SearchBackend {} fn run() { let _ = tokio::process::Command::new("tool"); }',
            encoding="utf-8")
        self.assertFalse(any(
            "process::Command" in item or "forbidden SearchBackend" in item
            for item in CHECKER.check_boundaries(root)
        ))

    def test_host_cannot_own_plugin_lifecycle(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text("use cordis_kernel::Plugin; impl Plugin for Business {}", encoding="utf-8")
        self.assertTrue(any("apps/host/src/lib.rs" in item and "Cordis lifecycle" in item
                            for item in CHECKER.check_boundaries(root)))

    def test_cli_foundation_adapters_are_limited_to_plugin_modules(self):
        implementation = "impl cordis_plugin_sdk::Plugin for Adapter {}"
        for name in ("cmdline-host", "cli-framework"):
            with self.subTest(name=name):
                owner = f"crates/common/{name}"
                root = self.fixture("", owner=owner)
                source = root / owner / "src"
                (source / "plugin.rs").write_text(implementation, encoding="utf-8")
                self.assertEqual(CHECKER.check_boundaries(root), [])
                (source / "plugin.rs").unlink()
                (source / "lib.rs").write_text(implementation, encoding="utf-8")
                issues = CHECKER.check_boundaries(root)
                self.assertTrue(any("require src/plugin.rs" in issue for issue in issues))
                self.assertTrue(any("src/lib.rs" in issue and "Cordis lifecycle" in issue for issue in issues))
        owner = "crates/core/contracts/cmdline-contracts"
        root = self.fixture("", owner=owner)
        (root / owner / "src/plugin.rs").write_text(implementation, encoding="utf-8")
        self.assertTrue(any("Cordis lifecycle" in issue for issue in CHECKER.check_boundaries(root)))

    def test_published_tutorial_can_demonstrate_plugin_lifecycle(self):
        root = self.fixture('', owner="examples/plugins/example")
        (root / "examples/plugins/example/src/lib.rs").write_text("impl Plugin for Example {}", encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_rejects_flat_plugin_directory(self):
        root = self.fixture('', owner="crates/core/plugins/consumer")
        self.assertTrue(any("business-domain" in problem for problem in CHECKER.check_boundaries(root)))

    def test_declared_root_level_plugin_sits_directly_under_plugins(self):
        root = self.fixture('', owner="crates/core/plugins/session-controller")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_root_level_plugin_domain_must_be_its_own_directory(self):
        root = self.fixture('', owner="crates/core/plugins/session-controller")
        manifest = root / "crates/core/plugins/session-controller/Cargo.toml"
        manifest.write_text(manifest.read_text(encoding="utf-8").replace('domain="session-controller"', 'domain="execution-and-scheduling"'), encoding="utf-8")
        self.assertTrue(any("must match" in problem for problem in CHECKER.check_boundaries(root)))

    def test_domain_metadata_must_follow_the_directory(self):
        root = self.fixture('')
        manifest = root / "crates/core/plugins/context-management/consumer/Cargo.toml"
        manifest.write_text(manifest.read_text(encoding="utf-8").replace('domain="context-management"', 'domain="infrastructure"'), encoding="utf-8")
        self.assertTrue(any("must match" in problem for problem in CHECKER.check_boundaries(root)))

    def test_wire_accepts_schema_derivation(self):
        root = self.fixture('schemars = "1"', owner="crates/core/wire/core-wire")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_wire_cannot_depend_on_domain_or_runtime_ports(self):
        root = self.fixture('service = { path="../service" }', owner="crates/core/wire/core-wire")
        self.assertTrue(any("wire DTOs" in problem for problem in CHECKER.check_boundaries(root)))

    def test_cordis_git_dependency_uses_the_framework_repository(self):
        root = self.fixture('cordis-rs = { workspace=true }', owner="crates/core/contracts/consumer")
        self.sibling(root)
        git = '{ git="ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git", tag="v0.3.0" }'
        with (root / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\n[workspace.dependencies]\ncordis-rs = ' + git + '\n')
        self.assertEqual(CHECKER.check_boundaries(root), [])
        original = (root / "Cargo.toml").read_text(encoding="utf-8")
        for replaced, expected in (
            ('{ path="../CodeAgent-Cordis/crates/cordis/cordis-rs" }', "leaves the workspace"),
            ('{ git="ssh://git@atomgit.com/rit-cac/CodeAgent-Cordis.git" }', "must come from"),
            ('{ git="https://example.com/other/cordis.git" }', "must come from the Cordis framework or the Agent contracts repository"),
        ):
            (root / "Cargo.toml").write_text(original.replace(git, replaced), encoding="utf-8")
            self.assertTrue(any("crates/core/contracts/consumer" in item and expected in item
                                for item in CHECKER.check_boundaries(root)), replaced)

    def test_client_cannot_depend_on_the_cordis_repository(self):
        root = self.fixture('cordis-rs = { workspace=true }', owner="clients/example")
        with (root / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\n[workspace.dependencies]\ncordis-rs = { git="ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git", tag="v0.3.0" }\n')
        self.assertTrue(any("clients must use" in problem for problem in CHECKER.check_boundaries(root)))

    def test_flaghub_sdk_is_forbidden_in_all_member_dependency_kinds(self):
        for section, dependency in (
            ("dependencies", 'codeagent-flaghub-sdk = "0.1.4"'),
            ("build-dependencies", 'flags = { package="codeagent-flaghub-sdk", version="0.1.4" }'),
            ("dev-dependencies", 'flags = { package="codeagent-flaghub-sdk", version="0.1.4" }'),
            ("target.'cfg(windows)'.dev-dependencies",
             'flags = { git="https://gitcode.com/rit-cac/CodeAgent-Flaghub-SDK.git", tag="v0.1.4" }'),
        ):
            with self.subTest(section=section):
                problems = CHECKER.check_boundaries(self.fixture(dependency, section))
                self.assertTrue(any("must not depend on FlagHubSDK" in problem for problem in problems), problems)

    def test_flaghub_sdk_is_forbidden_in_shared_declarations_and_patches(self):
        for declaration, expected in (
            ('[workspace.dependencies]\nflags = { package="codeagent-flaghub-sdk", version="0.1.4" }',
             "must not declare FlagHubSDK"),
            ('[patch.crates-io]\nflags = { package="codeagent-flaghub-sdk", git="https://example.com/flags" }',
             "must not patch or replace FlagHubSDK"),
        ):
            with self.subTest(declaration=declaration):
                root = self.fixture("")
                with (root / "Cargo.toml").open("a", encoding="utf-8") as manifest:
                    manifest.write(f"\n{declaration}\n")
                problems = CHECKER.check_boundaries(root)
                self.assertTrue(any(expected in problem for problem in problems), problems)

    def test_flaghub_sdk_is_forbidden_in_resolved_dependencies(self):
        for name, source in (
            ("codeagent-flaghub-sdk", "registry+https://example.com/index"),
            ("flags", "git+ssh://git@gitcode.com/rit-cac/CodeAgent-Flaghub-SDK.git?tag=v0.1.4#abcdef"),
        ):
            with self.subTest(name=name, source=source):
                root = self.fixture("")
                (root / "Cargo.lock").write_text(
                    f'version = 4\n[[package]]\nname = "{name}"\nversion = "0.1.4"\nsource = "{source}"\n',
                    encoding="utf-8",
                )
                problems = CHECKER.check_boundaries(root)
                self.assertTrue(any("Cargo.lock: Core workspace must not resolve FlagHubSDK" in problem
                                    for problem in problems), problems)

    def test_boundary_wire_requires_official_contracts_repository(self):
        root = self.fixture("boundary-wire = { workspace = true }", owner="crates/compatibility/external-wire")
        manifest = root / "Cargo.toml"
        workspace = manifest.read_text(encoding="utf-8") + "\n[workspace.dependencies]\n"
        for owner in ("rit-cac", "other"):
            with self.subTest(owner=owner):
                manifest.write_text(
                    workspace + f'boundary-wire = {{ git = "ssh://git@gitcode.com/{owner}/CodeAgentContracts.git" }}\n',
                    encoding="utf-8",
                )
                problems = CHECKER.check_boundaries(root)
                if owner == "rit-cac":
                    self.assertEqual(problems, [])
                else:
                    self.assertTrue(any("git dependency boundary-wire must come from" in p for p in problems), problems)

    def test_contracts_require_gitcode_ssh_for_all_selectors(self):
        root = self.fixture('core-contracts = { workspace=true }', owner="clients/example")
        manifest = root / "Cargo.toml"
        dependencies = manifest.read_text(encoding="utf-8") + "\n[workspace.dependencies]\n"
        ssh = "ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git"
        for repository, selector, expected in (
            (ssh, ', tag="v0.1.1"', None),
            (ssh, ', tag="v0.1.1-community-model.1"', None),
            (ssh, "", None),
            ("https://gitcode.com/rit-cac/CodeAgentContracts.git", "", "must come from"),
            ("ssh://git@atomgit.com/rit-cac/CodeAgentContracts.git", "", "must come from"),
            (ssh, ', branch="master"', None),
            (ssh, ', tag="v0.1.1", package="unrelated"', "must come from"),
            ("ssh://git@gitcode.com/other/CodeAgentContracts.git", ', tag="v0.1.1"', "must come from"),
            ("ssh://git@gitcode.com.example/rit-cac/CodeAgentContracts.git", ', tag="v0.1.1"', "must come from"),
        ):
            with self.subTest(repository=repository, selector=selector):
                manifest.write_text(
                    dependencies + f'core-contracts = {{ git="{repository}"{selector} }}\n',
                    encoding="utf-8",
                )
                problems = CHECKER.check_boundaries(root)
                if expected is None:
                    self.assertEqual(problems, [])
                else:
                    self.assertTrue(any(expected in problem for problem in problems), problems)

    def test_boundary_wire_uses_the_contracts_repository(self):
        location = Path("crates/compatibility/external-wire")
        for source in (CHECKER.CONTRACTS_REPOSITORY, CHECKER.CORDIS_REPOSITORY):
            with self.subTest(source=source):
                problems = CHECKER.dependency_problems(
                    CHECKER.ROOT, location, "boundary-wire", {"git": source}, CHECKER.ROOT
                )
                if source == CHECKER.CONTRACTS_REPOSITORY:
                    self.assertEqual(problems, [])
                else:
                    self.assertTrue(any("git dependency boundary-wire must come from" in problem for problem in problems))

    def test_wire_cannot_inherit_a_local_dependency_disguised_as_serde(self):
        root = self.fixture('serde = { workspace=true }', owner="crates/core/wire/core-wire")
        with (root / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write('\n[workspace.dependencies]\nserde = { package="service", path="crates/core/contracts/service" }\n')
        self.assertTrue(any("wire DTOs" in problem for problem in CHECKER.check_boundaries(root)))

    def test_client_cannot_depend_on_a_business_plugin(self):
        root = self.fixture('provider = { path="../../crates/core/plugins/model-management/provider" }', owner="clients/example")
        self.assertTrue(any("clients must use" in problem for problem in CHECKER.check_boundaries(root)))

    def test_implicit_cargo_member_is_checked(self):
        root = self.fixture('provider = { path="../../crates/core/plugins/model-management/provider" }', owner="apps/host")
        (root / "Cargo.toml").write_text('[workspace]\nmembers=["apps/host"]\n', encoding="utf-8")
        (root / "crates/core/plugins/model-management/provider/src/lib.rs").write_text(
            'use cordis_kernel::Plugin as Adapter; impl Adapter for Business {}', encoding="utf-8")
        self.assertTrue(any("model-management/provider/src/lib.rs" in item and "Cordis lifecycle" in item
                            for item in CHECKER.check_boundaries(root)))

    def test_excluded_member_is_not_scanned(self):
        root = self.fixture('', owner="apps/host")
        (root / "Cargo.toml").write_text('[workspace]\nmembers=["apps/host"]\nexclude=["crates/core/plugins/model-management/provider"]\n', encoding="utf-8")
        (root / "crates/core/plugins/model-management/provider/src/lib.rs").write_text('impl Plugin for Business {}', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_wire_uses_the_actual_package_name_after_renaming(self):
        root = self.fixture('serde = { package="reqwest", version="0.12" }', owner="crates/core/wire/core-wire")
        self.assertTrue(any("wire DTOs" in item and "reqwest" in item for item in CHECKER.check_boundaries(root)))

    def test_imported_plugin_alias_cannot_hide_in_a_business_module(self):
        root = self.fixture('')
        (root / "crates/core/plugins/context-management/consumer/src/lib.rs").write_text(
            'use cordis_kernel::{Plugin as Adapter, Service}; impl Adapter for Business {}', encoding="utf-8")
        self.assertTrue(any("consumer/src/lib.rs" in item and "Cordis lifecycle" in item for item in CHECKER.check_boundaries(root)))

    def test_examples_in_comments_and_raw_strings_are_not_implementations(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text(
            '// impl Plugin for Example {}\n/* outer /* impl Plugin for Example {} */ end */\n'
            'const EXAMPLE: &str = r###"impl Plugin for Example {}"###;\n', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_jenkins_contract_tasks_follow_the_canonical_contract_directories(self):
        config = tomllib.loads((CHECKER.ROOT / "bot-gate.toml").read_text(encoding="utf-8"))
        tasks = {task["name"]: task for task in config["tasks"]}
        for name, directory in (("schema-contracts", "schemas"), ("proto-contracts", "proto")):
            expected = f"contracts/{directory}/tests"
            self.assertIn(name, config["custom"]["tasks"])
            self.assertEqual(tasks[name]["args"][-2:], ["-s", expected])
            self.assertTrue((CHECKER.ROOT / expected).is_dir())
        self.assertIn("plugin-boundaries", config["custom"]["tasks"])

    def test_custom_cargo_library_and_binary_entry_are_scanned(self):
        for kind in ("lib", "[bin]"):
            with self.subTest(kind=kind):
                root = self.fixture('', owner="apps/host")
                crate = root / "apps/host"
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    output.write(f'\n[{kind}]\nname="host"\npath="server.rs"\n')
                (crate / "server.rs").write_text('impl cordis_kernel::Plugin for Business {}', encoding="utf-8")
                self.assertTrue(any("apps/host/server.rs" in item and "Cordis lifecycle" in item
                                    for item in CHECKER.check_boundaries(root)))

    def test_unrelated_plugin_traits_are_allowed(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text(
            'use other_crate::Plugin; impl Plugin for Business {} impl other_crate::Plugin for Other {}', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_legacy_build_dependency_tables_are_checked(self):
        for section in ("build_dependencies", "target.'cfg(windows)'.build_dependencies"):
            with self.subTest(section=section):
                root = self.fixture('provider = { path="../../model-management/provider" }', section)
                self.assertTrue(any("production dependency provider" in item and "model-management/provider" in item
                                    for item in CHECKER.check_boundaries(root)))

    def test_absolute_cordis_trait_path_is_checked(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text('impl ::cordis_kernel::Plugin for Business {}', encoding="utf-8")
        self.assertTrue(any("apps/host/src/lib.rs" in item and "Cordis lifecycle" in item for item in CHECKER.check_boundaries(root)))

    def test_sibling_modules_do_not_share_trait_imports(self):
        root = self.fixture('', owner="apps/host")
        (root / "apps/host/src/lib.rs").write_text(
            'mod framework { use cordis_kernel::Plugin; fn bound<T: Plugin>() {} } '
            'mod business { trait Plugin {} struct Business; impl Plugin for Business {} }', encoding="utf-8")
        self.assertEqual(CHECKER.check_boundaries(root), [])
        (root / "apps/host/src/lib.rs").write_text(
            'mod framework { use ::cordis_kernel::Plugin as Adapter; impl Adapter for Business {} }', encoding="utf-8")
        self.assertTrue(any("apps/host/src/lib.rs" in item and "Cordis lifecycle" in item for item in CHECKER.check_boundaries(root)))

    def test_function_and_block_imports_do_not_escape_their_scope(self):
        for source in (
            "fn local() { use cordis_kernel::Plugin; } trait Plugin {} impl Plugin for Business {}",
            "fn outer() { { use cordis_kernel::Plugin; } impl Plugin for Business {} }",
        ):
            self.assertFalse(CHECKER.implements_plugin(source, {"cordis_kernel"}))
        self.assertTrue(CHECKER.implements_plugin(
            "fn local() { use cordis_kernel::Plugin as Adapter; impl Adapter for Business {} }",
            {"cordis_kernel"}))
        self.assertTrue(CHECKER.implements_plugin(
            "use cordis_kernel::Plugin; fn local() { impl Plugin for Business {} }",
            {"cordis_kernel"}))

    def test_top_level_grouped_import_trees_are_expanded(self):
        for source in (
            "use {cordis_kernel::Plugin as Adapter}; impl Adapter for Business {}",
            "use {other::Thing, cordis_kernel::{Plugin as Adapter, Service}}; impl Adapter for Business {}",
            "use {::cordis_kernel::{self as framework}}; impl framework::Plugin for Business {}",
        ):
            self.assertTrue(CHECKER.implements_plugin(source, {"cordis_kernel"}), source)

    def test_custom_dynamic_and_static_library_entries_are_scanned(self):
        for kind in ("cdylib", "staticlib", "dylib"):
            with self.subTest(kind=kind):
                root = self.fixture('', owner="apps/host")
                crate = root / "apps/host"
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    output.write(f'\n[lib]\npath="server.rs"\ncrate-type=["{kind}"]\n')
                (crate / "server.rs").write_text('impl cordis_kernel::Plugin for Business {}', encoding="utf-8")
                self.assertTrue(any("apps/host/server.rs" in problem for problem in CHECKER.check_boundaries(root)))

    def test_trait_reexports_cannot_move_lifecycle_into_business_modules(self):
        root = self.fixture('')
        source = root / "crates/core/plugins/context-management/consumer/src"
        (source / "lib.rs").write_text('mod prelude; mod facade; mod business;', encoding="utf-8")
        (source / "prelude.rs").write_text('pub use cordis_plugin_sdk::Plugin as Adapter;', encoding="utf-8")
        (source / "facade.rs").write_text('pub use crate::prelude::Adapter as Lifecycle;', encoding="utf-8")
        (source / "business.rs").write_text('use crate::facade::Lifecycle; impl Lifecycle for Business {}', encoding="utf-8")
        self.assertTrue(any("business.rs" in item for item in CHECKER.check_boundaries(root)))

    def test_bootstrap_cannot_own_model_runtime_implementation(self):
        owner = "crates/core/bootstrap"
        root = self.fixture('', owner=owner)
        sources = root / CHECKER.BOOTSTRAP_RUNTIME / "src"
        (sources / "model.rs").write_text(
            'use model_access_contracts::inference::{LlmRuntimeApi, PreparedCall}; '
            'impl LlmRuntimeApi for Runtime {} fn prepare() { let _ = PreparedCall::new; }',
            encoding="utf-8",
        )
        runtime = CHECKER.BOOTSTRAP_RUNTIME.as_posix()
        self.assertEqual(CHECKER.check_boundaries(root), [
            f"{runtime}/src/model.rs: bootstrap must not construct PreparedCall; cac-llm owns model runtime implementation",
            f"{runtime}/src/model.rs: bootstrap must not implement LlmRuntimeApi; cac-llm owns model runtime implementation",
        ])

    def test_bootstrap_model_runtime_gate_resolves_renamed_imports(self):
        owner = "crates/core/bootstrap"
        root = self.fixture('', owner=owner)
        runtime_manifest = root / CHECKER.BOOTSTRAP_RUNTIME / "Cargo.toml"
        with runtime_manifest.open("a", encoding="utf-8") as output:
            output.write(
                '\n[dependencies]\nmodels = { package="model-access-contracts", '
                'git="ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git", tag="v1" }\n'
            )
        sources = root / CHECKER.BOOTSTRAP_RUNTIME / "src"
        (sources / "prelude.rs").write_text(
            'pub(crate) use models::inference as inference_api;', encoding="utf-8"
        )
        (sources / "other.rs").write_text(
            'use crate::prelude::inference_api::{LlmRuntimeApi as Api, PreparedCall as Call}; '
            "type Bound = Call; impl<'a> Api for Runtime<'a> {} fn prepare() { let _ = <Bound>::new; }",
            encoding="utf-8",
        )
        runtime = CHECKER.BOOTSTRAP_RUNTIME.as_posix()
        self.assertEqual(CHECKER.check_boundaries(root), [
            f"{runtime}/src/other.rs: bootstrap must not construct PreparedCall; cac-llm owns model runtime implementation",
            f"{runtime}/src/other.rs: bootstrap must not implement LlmRuntimeApi; cac-llm owns model runtime implementation",
        ])

    def test_bootstrap_can_consume_model_runtime_and_use_test_mocks(self):
        owner = "crates/core/bootstrap"
        root = self.fixture('', owner=owner)
        bootstrap = root / CHECKER.BOOTSTRAP_RUNTIME
        runtime_manifest = bootstrap / "Cargo.toml"
        with runtime_manifest.open("a", encoding="utf-8") as output:
            output.write(
                '\n[dependencies]\nmodel-access-contracts = '
                '{ git="ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git", tag="v1" }\n'
            )
        (bootstrap / "src/lib.rs").write_text(
            'mod consumer { use model_access_contracts::inference::{LlmRuntimeApi, PreparedCall}; '
            'fn run(runtime: &dyn LlmRuntimeApi) { let _ = runtime.prepare_call(None, None); } '
            'fn consume(prepared: PreparedCall) { let _ = prepared; let _ = other :: PreparedCall :: new; } } '
            'mod unrelated { trait LlmRuntimeApi {} impl LlmRuntimeApi for Other {} '
            'fn constructor() { let _ = other::PreparedCall::new; } } '
            '// model_access_contracts::inference::PreparedCall::new\n',
            encoding="utf-8",
        )
        tests = bootstrap / "tests"
        tests.mkdir()
        (tests / "mock.rs").write_text(
            'impl model_access_contracts::inference::LlmRuntimeApi for Mock {} '
            'fn prepare() { let _ = model_access_contracts::inference::PreparedCall::new; }',
            encoding="utf-8",
        )
        self.assertEqual(CHECKER.check_boundaries(root), [])

    def test_wire_rejects_a_local_serde_patch(self):
        root = self.fixture('serde="1"', owner="crates/core/wire/core-wire")
        replacement = root / "replacement"
        (replacement / "src").mkdir(parents=True)
        (replacement / "src/lib.rs").write_text('', encoding="utf-8")
        (replacement / "Cargo.toml").write_text('[package]\nname="serde"\nversion="1.0.0"\n', encoding="utf-8")
        with (root / "Cargo.toml").open("a", encoding="utf-8") as target:
            target.write('\n[patch.crates-io]\nserde={path="replacement"}\n')
        self.assertTrue(any("patched source" in item for item in CHECKER.check_boundaries(root)))

    def test_root_package_and_submembers_are_checked(self):
        root = self.fixture('')
        with (root / "Cargo.toml").open("a", encoding="utf-8") as target:
            target.write('\n[package]\nname="root-package"\nversion="0.1.0"\n')
        (root / "src").mkdir()
        (root / "src/lib.rs").write_text('impl cordis_rs::Plugin for Business {}', encoding="utf-8")
        self.assertTrue(any("src/lib.rs" in item for item in CHECKER.check_boundaries(root)))


class CompatibilityBoundaryTests(unittest.TestCase):
    """开发视图 §7: kernel extension subsystem dependency rules."""

    EXTENSION = "crates/compatibility/plugin-host-manager"
    PLUGIN = "crates/core/plugins/tools-and-extensions/consumer"
    WIRE = "crates/compatibility/external-wire"

    def workspace(self, members):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name) / "CodeAgent"
        root.mkdir()
        (root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ' + repr(members).replace("'", '"'), encoding="utf-8")
        for name in members:
            crate = root / name
            (crate / "src").mkdir(parents=True)
            (crate / "src/lib.rs").write_text("", encoding="utf-8")
            package = "codeagent-plugin-" + crate.name if name.startswith("crates/core/plugins/") else crate.name
            (crate / "Cargo.toml").write_text(
                f'[package]\nname="{package}"\nversion="0.1.0"\n', encoding="utf-8")
            if name.startswith("crates/core/plugins/"):
                domain = Path(name).parts[3]
                plugin_id = crate.name.replace("-", "_")
                with (crate / "Cargo.toml").open("a", encoding="utf-8") as output:
                    output.write(
                        f'\n[package.metadata.codeagent]\ndomain="{domain}"\nplugin_id="{plugin_id}"\n'
                        f'logical_plugins=["{plugin_id}"]\n')
        return root

    def add_dependency(self, root, member, name, target):
        relative = os.path.relpath(root / target, root / member).replace("\\", "/")
        with (root / member / "Cargo.toml").open("a", encoding="utf-8") as output:
            output.write(f'\n[dependencies]\n{name} = {{ path="{relative}" }}\n')

    def problems(self, root, member, fragment):
        return [item for item in CHECKER.check_boundaries(root)
                if member in item and fragment in item]

    def test_plugin_cannot_depend_on_extension_subsystem_implementation(self):
        root = self.workspace([self.PLUGIN, self.EXTENSION])
        self.add_dependency(root, self.PLUGIN, "host", self.EXTENSION)
        problems = self.problems(root, self.PLUGIN, "kernel extension subsystem")
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("extension_management contract sub-crate", problems[0])

    def test_plugin_may_depend_on_external_wire_contract(self):
        root = self.workspace([self.PLUGIN, self.WIRE])
        self.add_dependency(root, self.PLUGIN, "wire", self.WIRE)
        self.assertEqual(self.problems(root, self.PLUGIN, "kernel extension subsystem"), [])

    def test_registered_ecosystem_compatibility_edge_is_accepted(self):
        member = "crates/core/plugins/tools-and-extensions/ecosystem-compatibility"
        root = self.workspace([member, self.EXTENSION])
        self.add_dependency(root, member, "host", self.EXTENSION)
        self.assertEqual(self.problems(root, member, "kernel extension subsystem"), [])

    def test_extension_management_may_depend_on_its_implementation_components(self):
        # 开发视图 §7：extension_management 可直接使用其实现组件（设计许可）。
        member = "crates/core/plugins/tools-and-extensions/extension-management"
        root = self.workspace([member, self.EXTENSION])
        self.add_dependency(root, member, "host", self.EXTENSION)
        self.assertEqual(self.problems(root, member, "kernel extension subsystem"), [])

    def test_extension_subsystem_cannot_depend_on_plugin_implementation(self):
        root = self.workspace([self.EXTENSION, self.PLUGIN])
        self.add_dependency(root, self.EXTENSION, "plugin", self.PLUGIN)
        problems = self.problems(root, self.EXTENSION, "may depend only on contracts")
        self.assertEqual(len(problems), 1, problems)

    def test_extension_subsystem_may_depend_on_external_wire(self):
        root = self.workspace([self.EXTENSION, self.WIRE])
        self.add_dependency(root, self.EXTENSION, "wire", self.WIRE)
        self.assertEqual(self.problems(root, self.EXTENSION, "may depend only on contracts"), [])
