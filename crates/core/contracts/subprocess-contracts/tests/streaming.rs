//! Long-lived streaming process port checks.

use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
    sync::Arc,
};
use subprocess_contracts::*;

fn absolute(path: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(format!(
            "C:\\{}",
            path.trim_start_matches('/').replace('/', "\\")
        ))
    } else {
        PathBuf::from(path)
    }
}

fn spec() -> StreamingProcessSpec {
    StreamingProcessSpec {
        program: absolute("/server"),
        args: vec![OsString::from("--flag")],
        cwd: absolute("/work"),
        env: SubprocessEnvironment::new(),
    }
}

#[test]
fn streaming_spec_requires_absolute_program_and_cwd() {
    let mut request = spec();
    assert!(request.validate().is_ok());

    request.program = PathBuf::from("server");
    assert!(matches!(
        request.validate(),
        Err(StreamingProcessError::InvalidSpec { .. })
    ));

    request.program = absolute("/server");
    request.cwd = PathBuf::from("work");
    assert!(matches!(
        request.validate(),
        Err(StreamingProcessError::InvalidSpec { .. })
    ));
}

#[test]
fn streaming_ports_are_object_safe() {
    fn assert_launcher<T: ?Sized + Send + Sync + 'static>() {}
    assert_launcher::<dyn StreamingProcessLauncher>();
    fn assert_process<T: ?Sized + Send + 'static>() {}
    assert_process::<dyn StreamingProcess>();
}

struct FakeExecutor;

impl SubprocessExecutor for FakeExecutor {
    fn resolve_executable<'a>(
        &'a self,
        _: &'a OsStr,
        _: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        Box::pin(async move {
            Err(SubprocessError::ExecutableNotFound {
                command: String::new(),
            })
        })
    }

    fn spawn(&self, _: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        Err(SubprocessError::Unavailable)
    }
}

struct FakeLauncher;

impl StreamingProcessLauncher for FakeLauncher {
    fn start(&self, _: StreamingProcessSpec) -> StreamingFuture<'_, Box<dyn StreamingProcess>> {
        Box::pin(async move {
            Err(StreamingProcessError::InvalidSpec {
                detail: "fake provider".to_owned(),
            })
        })
    }
}

#[tokio::test]
async fn service_exposes_streaming_only_when_attached() {
    let plain = SubprocessExecutorService::new(FakeExecutor);
    assert!(matches!(
        plain.start(spec()).await,
        Err(StreamingProcessError::Unavailable)
    ));

    let attached =
        SubprocessExecutorService::new(FakeExecutor).with_streaming(Arc::new(FakeLauncher));
    assert!(matches!(
        attached.start(spec()).await,
        Err(StreamingProcessError::InvalidSpec { .. })
    ));
}
