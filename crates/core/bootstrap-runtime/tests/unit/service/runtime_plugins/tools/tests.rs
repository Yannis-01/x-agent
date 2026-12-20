use super::*;
use context_management_contracts::context::context_token_meter::{
    AttachmentEstimator, CategoryOpts, ContextTokenMeterApi, ContextWindowLimits, CountTokensError,
    MeterError, NormalizedTokenUsage, TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::session::{AttachmentMessage, Message};
use cordis_rs::{FiberHandle, InjectSpec, PluginRunContext, ResourceError};
use model_access_contracts::inference::ToolSchema;

/// 只回答窗口查询的假计量服务；其余入口不会被本模块的读取器调用。
struct FakeMeter(u64);

impl ContextTokenMeterApi for FakeMeter {
    fn get_token(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        Err(unused_meter())
    }

    fn estimate_text(&self, _text: &str, _model: &ModelRef) -> Result<u64, MeterError> {
        Err(unused_meter())
    }

    fn estimate_messages(
        &self,
        _messages: &[Message],
        _model: &ModelRef,
    ) -> Result<u64, MeterError> {
        Err(unused_meter())
    }

    fn estimate_tools(&self, _tools: &[ToolSchema], _model: &ModelRef) -> Result<u64, MeterError> {
        Err(unused_meter())
    }

    fn estimate_attachment(
        &self,
        _attachment: &AttachmentMessage,
        _model: &ModelRef,
    ) -> Result<TokenEstimate, MeterError> {
        Err(unused_meter())
    }

    fn get_last_api_usage(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
    ) -> Result<Option<NormalizedTokenUsage>, MeterError> {
        Ok(None)
    }

    fn get_effective_context_window_size(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<ContextWindowLimits, MeterError> {
        Ok(ContextWindowLimits {
            context_window: self.0,
            max_input: self.0,
            max_output: 0,
        })
    }

    fn register_attachment_estimate(
        &self,
        _attachment_type: &str,
        _estimator: Box<dyn AttachmentEstimator>,
    ) -> Result<(), MeterError> {
        Err(MeterError::AlreadyRegistered)
    }

    fn get_token_category(
        &self,
        _session_id: &SessionId,
        _category: TokenCategory,
        _opts: &CategoryOpts,
    ) -> Result<u64, MeterError> {
        Err(unused_meter())
    }

    fn get_token_details(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<TokenDetails, MeterError> {
        Err(unused_meter())
    }

    fn count_tokens_via_api(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _tools: Option<&[ToolSchema]>,
    ) -> Result<u64, CountTokensError> {
        Err(CountTokensError::ApiUnavailable)
    }
}

fn unused_meter() -> MeterError {
    MeterError::EstimateFailed("not used by the window reader".into())
}

/// 发布假计量服务的空插件；退役后目录里不再有这个服务。
struct MeterPlugin;

impl Plugin for MeterPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ContextTokenMeterService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(ContextTokenMeterService {
            api: Box::new(FakeMeter(200_000)),
        }))?;
        Ok(())
    }
}

async fn mount_meter(root: &cordis_rs::Context) -> FiberHandle {
    root.plugin(MeterPlugin, ())
        .await
        .expect("the meter plugin must mount")
}

async fn wait_retired(handle: &FiberHandle) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while handle.state().state != cordis_rs::FiberState::Disposed {
        assert!(
            std::time::Instant::now() < deadline,
            "the meter plugin did not retire"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn sdv_catalog_survives_meter_retirement() {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let reader = MeterContextWindowReader { run: root.clone() };
    let session = SessionId::from("s");
    let model = ModelRef {
        provider_id: Some("test".to_owned()),
        model_id: "test-model".into(),
    };
    let window = || reader.effective_context_window(&session, &model);

    assert_eq!(window(), None, "no meter has been published yet");
    let meter = mount_meter(&root).await;
    assert_eq!(
        window(),
        Some(200_000),
        "the reader must resolve the published meter"
    );
    meter.dispose().await.expect("the meter plugin must retire");
    wait_retired(&meter).await;
    assert_eq!(window(), None, "the reader must not hold the retired meter");
}

/// A directory holding an executable named like ripgrep.
fn rg_dir() -> std::path::PathBuf {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join(RG_PROGRAM), b"not a real executable").unwrap();
    directory.into_path()
}

#[test]
fn the_ripgrep_bundled_next_to_the_executable_wins_over_path() {
    let exe_dir = rg_dir();
    let path_dir = rg_dir();
    let chosen = select_rg(Some(&exe_dir), [path_dir.clone()]).expect("a ripgrep is present");
    assert_eq!(chosen, exe_dir.join(RG_PROGRAM).into_os_string());
    let _ = std::fs::remove_dir_all(exe_dir);
    let _ = std::fs::remove_dir_all(path_dir);
}

#[test]
fn ripgrep_is_taken_from_path_when_nothing_is_bundled() {
    let path_dir = rg_dir();
    let chosen = select_rg(Some(std::path::Path::new("")), [path_dir.clone()])
        .expect("a ripgrep is on PATH");
    assert_eq!(chosen, path_dir.join(RG_PROGRAM).into_os_string());
    let _ = std::fs::remove_dir_all(path_dir);
}

#[test]
fn ripgrep_is_absent_when_it_is_neither_bundled_nor_on_path() {
    assert_eq!(select_rg(None, Vec::new()), None);
}

#[test]
fn a_relative_path_entry_is_ignored() {
    // A relative entry would resolve against the current directory, where a
    // file named like ripgrep could be planted.
    let chosen = select_rg(None, [std::path::PathBuf::from(".")]);
    assert_eq!(chosen, None);
}

#[path = "language_service.rs"]
mod language_service;
