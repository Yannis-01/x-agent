//! File loading and execution-time content revalidation. Pinning is evidence, not authorization.
use hook_management_contracts::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};
#[derive(Clone)]
struct FilePin {
    requested: PathBuf,
    canonical: PathBuf,
    hash: [u8; 32],
}
impl FilePin {
    fn read(path: &Path) -> Result<Self, HookError> {
        Self::capture(path).map(|(pin, _)| pin)
    }
    fn capture(path: &Path) -> Result<(Self, Vec<u8>), HookError> {
        let requested = if path.is_absolute() {
            path.to_owned()
        } else {
            std::env::current_dir().map_err(error)?.join(path)
        };
        let canonical = requested.canonicalize().map_err(error)?;
        let bytes = read_bounded(&canonical)?;
        let hash = Sha256::digest(&bytes).into();
        Ok((
            Self {
                requested,
                canonical,
                hash,
            },
            bytes,
        ))
    }
    fn verify(&self) -> Result<(), HookError> {
        if self.requested.canonicalize().map_err(error)? != self.canonical
            || <[u8; 32]>::from(Sha256::digest(read_bounded(&self.canonical)?)) != self.hash
        {
            return Err(HookError::Denied("content.changed".into()));
        }
        Ok(())
    }
}
#[derive(Clone)]
pub struct HookSourcePin {
    origin: HookOrigin,
    files: Vec<FilePin>,
}
/// Load one settings source and pin its explicitly referenced scripts. The trusted loader supplies
/// the source's real level/scope and all directly referenced scripts, including plugin scripts.
pub fn load_settings_file(
    path: &Path,
    mut origin: HookOrigin,
    scripts: &[PathBuf],
) -> Result<(HookRegistration, HookSourcePin), HookError> {
    let (settings_pin, settings_bytes) = FilePin::capture(path)?;
    let mut files = vec![settings_pin];
    for script in scripts {
        files.push(FilePin::read(script)?);
    }
    let settings: Value =
        serde_json::from_slice(&settings_bytes).map_err(|e| HookError::Invalid(e.to_string()))?;
    let mut digest = Sha256::new();
    for pin in &files {
        digest.update(pin.canonical.to_string_lossy().as_bytes());
        digest.update([0]);
        digest.update(pin.hash);
    }
    origin.content_hash = hex::encode(digest.finalize());
    let pin = HookSourcePin {
        origin: origin.clone(),
        files,
    };
    pin.verify(&origin)?;
    Ok((HookRegistration { origin, settings }, pin))
}
impl HookSourcePin {
    fn verify(&self, origin: &HookOrigin) -> Result<(), HookError> {
        if self.origin.dialect != origin.dialect
            || self.origin.id != origin.id
            || self.origin.content_hash != origin.content_hash
            || self.origin.level != origin.level
            || self.origin.kind != origin.kind
            || self.origin.cwd != origin.cwd
            || self
                .origin
                .session_id
                .as_ref()
                .is_some_and(|id| Some(id) != origin.session_id.as_ref())
            || self.origin.security != origin.security
        {
            return Err(HookError::Denied("source evidence mismatch".into()));
        }
        for file in &self.files {
            file.verify()?;
        }
        Ok(())
    }
}
fn read_bounded(path: &Path) -> Result<Vec<u8>, HookError> {
    use std::io::Read;
    const SOURCE_LIMIT: u64 = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(error)?
        .take(SOURCE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(error)?;
    if bytes.len() as u64 > SOURCE_LIMIT {
        return Err(HookError::Invalid("hook source exceeds limit".into()));
    }
    Ok(bytes)
}
fn error(_: std::io::Error) -> HookError {
    HookError::Denied("hook source unreadable or changed".into())
}
/// Decorator for ITF-K03: revalidates file evidence then asks the real trust/permission service.
pub struct PinnedHookHost {
    delegate: Arc<dyn HookHost>,
    sources: HashMap<String, HookSourcePin>,
}
impl PinnedHookHost {
    pub fn new(
        delegate: Arc<dyn HookHost>,
        sources: Vec<HookSourcePin>,
    ) -> Result<Self, HookError> {
        let mut indexed = HashMap::new();
        for source in sources {
            if indexed.insert(source.origin.id.clone(), source).is_some() {
                return Err(HookError::Invalid("duplicate pinned source id".into()));
            }
        }
        Ok(Self {
            delegate,
            sources: indexed,
        })
    }
}
impl HookHost for PinnedHookHost {
    fn workspace_trusted<'a>(
        &'a self,
        request: &'a ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, bool> {
        self.delegate.workspace_trusted(request)
    }

    fn callback<'a>(
        &'a self,
        call: &'a HookInvocation,
        reference: &'a CallbackRef,
    ) -> HookFuture<'a, CallbackOutput> {
        self.delegate.callback(call, reference)
    }

    fn authorize<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        Box::pin(async move {
            let source = self
                .sources
                .get(&call.origin.id)
                .ok_or_else(|| HookError::Denied("source is not pinned".into()))?
                .clone();
            let origin = call.origin.clone();
            tokio::task::spawn_blocking(move || source.verify(&origin))
                .await
                .map_err(|_| HookError::Execution("source verifier failed".into()))??;
            self.delegate.authorize(call).await
        })
    }
    fn environment<'a>(
        &'a self,
        call: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        self.delegate.environment(call)
    }
    fn authorize_http<'a>(
        &'a self,
        call: &'a HookInvocation,
        url: &'a str,
        ips: &'a [std::net::IpAddr],
    ) -> HookFuture<'a, ()> {
        self.delegate.authorize_http(call, url, ips)
    }
    fn http_environment<'a>(
        &'a self,
        call: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        self.delegate.http_environment(call)
    }
    fn matches<'a>(&'a self, pattern: &'a str, value: &'a str) -> HookFuture<'a, bool> {
        self.delegate.matches(pattern, value)
    }
    fn condition<'a>(&'a self, rule: &'a str, input: &'a Value) -> HookFuture<'a, bool> {
        self.delegate.condition(rule, input)
    }
    fn deliver<'a>(
        &'a self,
        req: &'a ExecuteCodeAgentHookRequest,
        result: HookResult,
    ) -> HookFuture<'a, ()> {
        self.delegate.deliver(req, result)
    }
    fn attach_mcp_executor(&self, executor: mcp_contracts::hooks::McpToolHookExecutorService) {
        self.delegate.attach_mcp_executor(executor);
    }
    fn attach_readonly_agent(&self, runner: hook_management_contracts::ReadonlyAgentRunner) {
        self.delegate.attach_readonly_agent(runner);
    }
    fn attach_prompt_runner(&self, runner: hook_management_contracts::PromptRunner) {
        self.delegate.attach_prompt_runner(runner);
    }
    fn execute<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        self.delegate.execute(call)
    }
}
