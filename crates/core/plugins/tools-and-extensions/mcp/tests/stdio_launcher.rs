//! The MCP launcher adapts the streaming process port without using process APIs.

use codeagent_plugin_mcp::StreamingStdioLauncher;
use mcp_contracts::{McpStdioCommand, McpStdioLauncher};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use subprocess_contracts::{
    StreamingExit, StreamingFuture, StreamingPipes, StreamingProcess, StreamingProcessError,
    StreamingProcessLauncher, StreamingProcessSpec, SubprocessEnvironment, SubprocessError,
    SubprocessExecutor, SubprocessExecutorService, SubprocessFuture, SubprocessHandle,
    SubprocessSpec,
};

struct FakeExecutor {
    program: PathBuf,
    error: Option<SubprocessError>,
}

impl SubprocessExecutor for FakeExecutor {
    fn resolve_executable<'a>(
        &'a self,
        _: &'a OsStr,
        _: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        let result = match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(self.program.clone()),
        };
        Box::pin(async move { result })
    }

    fn spawn(&self, _: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        Err(SubprocessError::Unavailable)
    }
}

struct FakeProcess {
    taken: bool,
}

impl StreamingProcess for FakeProcess {
    fn take_pipes(&mut self) -> Option<StreamingPipes> {
        if self.taken {
            return None;
        }
        self.taken = true;
        let (stdin, _stdin_reader) = tokio::io::duplex(16);
        let (_stdout_writer, stdout) = tokio::io::duplex(16);
        let (_stderr_writer, stderr) = tokio::io::duplex(16);
        Some(StreamingPipes {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Some(Box::pin(stderr)),
        })
    }

    fn wait(&self) -> StreamingFuture<'_, StreamingExit> {
        let exit = StreamingExit {
            exit_code: Some(0),
            signal: None,
        };
        Box::pin(async move { Ok(exit) })
    }

    fn terminate(&self) -> StreamingFuture<'_, StreamingExit> {
        self.wait()
    }
}

struct FakeLauncher {
    specs: Arc<Mutex<Vec<StreamingProcessSpec>>>,
    error: Option<StreamingProcessError>,
}

impl StreamingProcessLauncher for FakeLauncher {
    fn start(&self, spec: StreamingProcessSpec) -> StreamingFuture<'_, Box<dyn StreamingProcess>> {
        self.specs.lock().unwrap().push(spec);
        let result = match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(Box::new(FakeProcess { taken: false }) as Box<dyn StreamingProcess>),
        };
        Box::pin(async move { result })
    }
}

fn command() -> McpStdioCommand {
    McpStdioCommand {
        command: "server".to_owned(),
        args: vec!["--flag".to_owned()],
        env: BTreeMap::from([("TOKEN".to_owned(), "secret".to_owned())]),
        directory: PathBuf::from(if cfg!(windows) { r"C:\work" } else { "/work" }),
    }
}

fn resolved_program() -> PathBuf {
    PathBuf::from(if cfg!(windows) {
        r"C:\tools\server.cmd"
    } else {
        "/tools/server"
    })
}

#[tokio::test]
async fn resolves_then_starts_with_the_command_values() {
    let specs = Arc::new(Mutex::new(Vec::new()));
    let service = SubprocessExecutorService::new(FakeExecutor {
        program: resolved_program(),
        error: None,
    })
    .with_streaming(Arc::new(FakeLauncher {
        specs: Arc::clone(&specs),
        error: None,
    }));
    let launcher = StreamingStdioLauncher::new(Arc::new(service));

    let mut process = launcher.launch(&command()).await.unwrap();

    let specs = specs.lock().unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].program, resolved_program());
    assert_eq!(specs[0].args, vec![OsString::from("--flag")]);
    assert_eq!(
        specs[0].cwd,
        PathBuf::from(if cfg!(windows) { r"C:\work" } else { "/work" })
    );
    assert_eq!(
        specs[0].env.get(&OsString::from("TOKEN")),
        Some(&Some(OsString::from("secret")))
    );
    drop(specs);

    let pipes = process.take_pipes().expect("pipes are forwarded");
    assert!(pipes.stderr.is_some());
    assert!(process.take_pipes().is_none());
}

#[tokio::test]
async fn keeps_the_launcher_error_categories() {
    let not_found = StreamingStdioLauncher::new(Arc::new(
        SubprocessExecutorService::new(FakeExecutor {
            program: PathBuf::new(),
            error: Some(SubprocessError::ExecutableNotFound {
                command: "server".to_owned(),
            }),
        })
        .with_streaming(Arc::new(FakeLauncher {
            specs: Arc::new(Mutex::new(Vec::new())),
            error: None,
        })),
    ));
    assert_eq!(
        not_found
            .launch(&command())
            .await
            .err()
            .expect("the launch must fail")
            .message,
        "the server command was not found"
    );

    let bad_format = StreamingStdioLauncher::new(Arc::new(
        SubprocessExecutorService::new(FakeExecutor {
            program: resolved_program(),
            error: None,
        })
        .with_streaming(Arc::new(FakeLauncher {
            specs: Arc::new(Mutex::new(Vec::new())),
            error: Some(StreamingProcessError::Spawn {
                kind: io::ErrorKind::Other,
                raw_os_error: Some(193),
            }),
        })),
    ));
    assert_eq!(
        bad_format
            .launch(&command())
            .await
            .err()
            .expect("the launch must fail")
            .message,
        "the server command is not a program Windows can start"
    );

    let unsupported =
        StreamingStdioLauncher::new(Arc::new(SubprocessExecutorService::new(FakeExecutor {
            program: resolved_program(),
            error: None,
        })));
    assert_eq!(
        unsupported
            .launch(&command())
            .await
            .err()
            .expect("the launch must fail")
            .message,
        "the server process cannot be started (the subprocess runtime does not support streaming processes)"
    );
}
