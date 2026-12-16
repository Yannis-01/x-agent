//! The suite plugin registers Glob and Grep from one Cordis generation and
//! owns the rewriter each definition requires.
use std::sync::Arc;

use crate::{grep_support, runtime_support};
use codeagent_plugin_tool_fs_search::{
    GLOB_TOOL_NAME, GREP_TOOL_NAME, GlobOptions, ToolFsSearchConfig, ToolFsSearchPlugin,
};
use std::{num::NonZeroUsize, time::Duration};
use tool_execution_contracts::*;

#[tokio::test]
async fn suite_registers_glob_and_grep_and_withdraws_them_together() {
    let backend = grep_support::Fixture::new().await;
    let authority = Arc::new(ToolAuthority::new());
    let host = std::sync::Arc::new(
        codeagent_plugin_tool_runtime::ToolRuntimeHost::new(
            Arc::clone(&authority),
            runtime_support::limits(),
            tokio::runtime::Handle::current(),
            runtime_support::test_recorder(),
        )
        .unwrap(),
    );
    let context = backend.runtime.context();
    let _runtime_fiber = context
        .plugin(
            codeagent_plugin_tool_runtime::ToolRuntimeProviderPlugin,
            host.clone(),
        )
        .await
        .unwrap();
    let runtime = runtime_support::lookup::<ToolRuntimeService>(&context).unwrap();
    let owner = context
        .plugin(
            ToolFsSearchPlugin,
            ToolFsSearchConfig {
                scope: authority.root_scope(),
                glob: runtime_support::options(),
                grep: runtime_support::options(),
                glob_options: glob_options(&backend),
                grep_options: backend.options.clone(),
                grep_required_before: Vec::new(),
                grep_guards: Vec::new(),
                kia: backend.kia.clone(),
            },
        )
        .await
        .unwrap();
    let access = ToolAccessPolicy::new(
        authority
            .caller("caller".into(), "session".into(), vec![])
            .unwrap(),
        authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap();
    for name in [GLOB_TOOL_NAME, GREP_TOOL_NAME] {
        let found = runtime
            .lookup(&ToolName::new(name).unwrap(), &access)
            .unwrap_or_else(|error| panic!("lookup {name}: {error}"));
        assert!(found.is_some(), "{name} was not registered");
    }

    owner.dispose().await.unwrap();
    for name in [GLOB_TOOL_NAME, GREP_TOOL_NAME] {
        let found = runtime
            .lookup(&ToolName::new(name).unwrap(), &access)
            .unwrap_or_else(|error| panic!("lookup {name}: {error}"));
        assert!(found.is_none(), "{name} outlived its suite");
    }
}

fn glob_options(backend: &grep_support::Fixture) -> GlobOptions {
    GlobOptions {
        program: backend.options.program.clone(),
        cwd: backend.options.main_cwd.clone(),
        env: Default::default(),
        hidden: true,
        no_ignore: true,
        follow: !cfg!(windows),
        heavy_directory_globs: ["node_modules", "dist", "build", ".next", ".turbo", "target"]
            .into_iter()
            .map(|name| format!("**/{name}/**"))
            .collect(),
        deny_globs: Vec::new(),
        timeout: Duration::from_secs(20),
        termination_grace: Duration::from_millis(50),
        max_output_bytes: NonZeroUsize::new(65536).unwrap(),
    }
}
