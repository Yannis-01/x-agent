//! Environment passed only to a managed CodeAgent child. Public API views have separate redaction.
use super::{Disk, Input, SettingsEngine, catalog::merge_layer};
use core_contracts::settings::{ConfigSource, Document, SettingsError, WorkspaceHandle};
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

impl SettingsEngine {
    /// Use accepted settings and the same migration/validation rules as the public snapshot.
    /// Private environment values are never inserted into the public view or its hash.
    pub async fn runtime_env(
        &self,
        handle: &WorkspaceHandle,
    ) -> Result<BTreeMap<String, String>, SettingsError> {
        let entry = self.entry(handle, self.workspace(handle)?).await?;
        let mut settings = Document::new();
        for (source, input) in &entry.workspace.layers {
            let raw = match input {
                Input::Defaults => Some(entry.catalog.defaults()),
                Input::Flag => entry.workspace.binding.flag_document.clone(),
                Input::File(f) => match &entry.records[f.target.path()].disk {
                    Disk::Present(d, _) => Some(d.as_ref().clone()),
                    _ => None,
                },
                _ => None,
            };
            let Some(raw) = raw else { continue };
            let doc = match entry.catalog.migrate(*source, &raw) {
                Ok(doc) => doc,
                Err(_) if *source == ConfigSource::Flag => continue,
                Err(_) => raw,
            };
            let projection = entry.catalog.project(*source, &doc);
            if projection.invalid
                || projection
                    .diagnostics
                    .iter()
                    .any(|d| d.path.is_empty() || d.path == "env" || d.path.starts_with("env."))
            {
                continue;
            }
            if let Some(env) = doc.get("env") {
                let layer = Document::from_iter([("env".to_owned(), env.clone())]);
                merge_layer(&mut settings, &layer);
            }
        }
        Ok(session_env(&settings))
    }
}
