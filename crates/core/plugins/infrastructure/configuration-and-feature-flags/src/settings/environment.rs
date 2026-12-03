//! Environment passed only to a managed CodeAgent child. Public API views have separate redaction.
use super::{SettingsEngine, catalog::merge_layer};
use configuration_and_feature_flags_contracts::settings::{
    ConfigSource, Document, FieldDiagnostic, SettingsError, WorkspaceHandle,
};
use std::collections::BTreeMap;

fn safe_key(key: &str) -> bool {
    if key.is_empty()
        || key
            .bytes()
            .any(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
    {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    let name = upper.as_str();
    if matches!(
        name,
        "PATH"
            | "PATHEXT"
            | "SYSTEMROOT"
            | "WINDIR"
            | "COMSPEC"
            | "HOME"
            | "USERPROFILE"
            | "TMP"
            | "TEMP"
            | "TMPDIR"
            | "SHELL"
            | "ENV"
            | "IFS"
            | "CDPATH"
            | "SHELLOPTS"
            | "PSMODULEPATH"
            | "FPATH"
            | "ZDOTDIR"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "ALL_PROXY"
            | "NO_PROXY"
            | "CURL_CA_BUNDLE"
            | "REQUESTS_CA_BUNDLE"
            | "RUSTC_WRAPPER"
            | "RUSTC_WORKSPACE_WRAPPER"
            | "RUSTFLAGS"
            | "PERL5OPT"
            | "PERL5LIB"
            | "RUBYOPT"
            | "RUBYLIB"
            | "JAVA_TOOL_OPTIONS"
            | "_JAVA_OPTIONS"
            | "JDK_JAVA_OPTIONS"
            | "GCONV_PATH"
            | "LOCPATH"
            | "OPENSSL_CONF"
            | "APIKEYHELPER"
            | "AWSAUTHREFRESH"
            | "AWSCREDENTIALEXPORT"
            | "GCPAUTHREFRESH"
            | "OTELHEADERSHELPER"
            | "STATUSLINE"
    ) || [
        "LD_",
        "DYLD_",
        "NODE_",
        "BASH_",
        "GIT_",
        "PYTHON",
        "CARGO_",
        "SSL_",
        "DOTNET_",
        "COMPLUS_",
        "BUN_",
        "NPM_",
        "CODEAGENT_",
        "INNERCC_",
    ]
    .iter()
    .any(|p| name.starts_with(p))
    {
        return false;
    }
    if [
        "CODEAGENT3_",
        "AWS_",
        "AZURE_",
        "ANTHROPIC_",
        "OPENAI_",
        "GOOGLE_",
        "CLOUD_ML_",
        "VERTEX_",
        "OTEL_",
    ]
    .iter()
    .any(|p| name.starts_with(p))
    {
        return matches!(
            name,
            "CODEAGENT3_MODEL"
                | "CODEAGENT3_DEFAULT_SMALLMODEL"
                | "CODEAGENT3_DEFAULT_DEEPMODEL"
                | "CODEAGENT3_DEFAULT_MAINMODEL"
                | "CODEAGENT3_SMALL_FAST_MODEL"
                | "CODEAGENT3_SUBAGENT_MODEL"
                | "CODEAGENT3_MAX_OUTPUT_TOKENS"
                | "CODEAGENT3_DISABLE_TERMINAL_TITLE"
                | "CODEAGENT3_DISABLE_NONESSENTIAL_TRAFFIC"
                | "AWS_DEFAULT_REGION"
                | "AWS_REGION"
        );
    }
    true
}

pub fn session_env(settings: &Document) -> BTreeMap<String, String> {
    settings
        .get("env")
        .and_then(|value| value.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| {
            let text = v.as_str()?;
            (safe_key(k) && !text.contains('\0')).then(|| (k.clone(), text.to_owned()))
        })
        .collect()
}

pub(super) fn merge_environment(
    target: &mut Document,
    logical: &Document,
    source: ConfigSource,
    diagnostics: &mut Vec<FieldDiagnostic>,
) {
    let Some(env) = logical.get("env") else {
        return;
    };
    if let Some(vars) = env.as_object() {
        for (key, value) in vars {
            if !safe_key(key) || value.as_str().is_some_and(|v| v.contains('\0')) {
                let path = if key.len() <= 128
                    && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                {
                    format!("env.{key}")
                } else {
                    "env".into()
                };
                diagnostics.push(FieldDiagnostic {
                    source: Some(source),
                    path,
                    message: "environment variable excluded from child processes".into(),
                });
            }
        }
    }
    merge_layer(
        target,
        &Document::from_iter([("env".to_owned(), env.clone())]),
    );
}

impl SettingsEngine {
    pub async fn runtime_env(
        &self,
        handle: &WorkspaceHandle,
    ) -> Result<BTreeMap<String, String>, SettingsError> {
        let entry = self.entry(handle, self.workspace(handle)?).await?;
        Ok(entry.built().await?.environment.clone())
    }
}
