use codeagent_plugin_git::{Factory, GitPlugin, GitPluginConfig};
use cordis_plugin_sdk::Runtime;
use git_contracts::{GitError, GitProvider, GitService};

#[tokio::test]
async fn git_plugin_publishes_service_and_retires_cleanly() {
    codeagent_environment_host::ensure_test_host();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, GitPlugin, GitPluginConfig::default())
        .await
        .expect("mount git plugin");
    let service_ref = ctx.get::<GitService>().expect("resolve GitService");
    let git = service_ref
        .call(|svc, _| svc.clone())
        .expect("read GitService");

    assert_eq!(git.parse_pr_reference("#42").unwrap(), Some(42));
    assert_eq!(
        git.parse_pr_reference("https://gitcode.com/org/repo/merge_requests/108")
            .unwrap(),
        Some(108)
    );

    let temp = tempfile::tempdir().unwrap();
    assert!(git.resolve_repo(temp.path()).await.unwrap().is_none());

    activation.deactivate().await.expect("retire git plugin");
    assert!(ctx.get::<GitService>().is_err());
    assert_eq!(git.parse_pr_reference("#1").unwrap_err(), GitError::Retired);
}
