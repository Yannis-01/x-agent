//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT_SIDECAR_EXTENSIONS"),
    Field::new("CODEAGENT_SIDECAR_EXTENSIONS_DIR"),
    // npm 安装需要透传的进程环境：子进程执行器只保留 allowlist 里的变量，
    // 代理、私有 registry 与证书设置必须显式声明后再传给 npm。
    Field::new("npm_config_registry"),
    Field::new("npm_config_cache"),
    Field::new("npm_config_prefix"),
    Field::new("HTTP_PROXY").sensitive(),
    Field::new("HTTPS_PROXY").sensitive(),
    Field::new("NO_PROXY"),
    Field::new("http_proxy").sensitive(),
    Field::new("https_proxy").sensitive(),
    Field::new("no_proxy"),
    Field::new("NODE_EXTRA_CA_CERTS"),
    Field::new("NODE_TLS_REJECT_UNAUTHORIZED"),
    Field::new("NPM_TOKEN").sensitive(),
    Field::new("NODE_AUTH_TOKEN").sensitive(),
);
