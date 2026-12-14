//! Local implementation of the long-lived streaming process port.

use std::{io, pin::Pin, process::Stdio, sync::Mutex};
use subprocess_contracts::{
    StreamingExit, StreamingFuture, StreamingPipes, StreamingProcess, StreamingProcessError,
    StreamingProcessLauncher, StreamingProcessSpec,
};
use tokio::{
    io::AsyncRead,
    process::{Child, Command},
    sync::Mutex as AsyncMutex,
};

/// Starts local processes whose pipes stay open for the lifetime of a connection.
#[derive(Clone, Copy, Default)]
pub struct LocalStreamingProcessLauncher;

impl StreamingProcessLauncher for LocalStreamingProcessLauncher {
    fn start(&self, spec: StreamingProcessSpec) -> StreamingFuture<'_, Box<dyn StreamingProcess>> {
        Box::pin(async move {
            spec.validate()?;
            let mut command = Command::new(&spec.program);
            command
                .args(&spec.args)
                .current_dir(&spec.cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                // The owner may be dropped without a chance to call terminate.
                .kill_on_drop(true);
            for (key, value) in &spec.env {
                match value {
                    Some(value) => {
                        command.env(key, value);
                    }
                    None => {
                        command.env_remove(key);
                    }
                }
            }
            #[cfg(windows)]
            {
                // Servers run in the background without a console window.
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }
            let mut child = command.spawn().map_err(spawn_error)?;
            let stdin = child.stdin.take().ok_or_else(missing_pipe)?;
            let stdout = child.stdout.take().ok_or_else(missing_pipe)?;
            let stderr = child.stderr.take();
            let pipes = StreamingPipes {
                stdin: Box::pin(stdin),
                stdout: Box::pin(stdout),
                stderr: stderr.map(|stderr| Box::pin(stderr) as Pin<Box<dyn AsyncRead + Send>>),
            };
            Ok(Box::new(LocalStreamingProcess {
                pipes: Mutex::new(Some(pipes)),
                child: AsyncMutex::new(Some(child)),
                exit: Mutex::new(None),
            }) as Box<dyn StreamingProcess>)
        })
    }
}

/// One running local process and its not-yet-taken pipes.
struct LocalStreamingProcess {
    pipes: Mutex<Option<StreamingPipes>>,
    child: AsyncMutex<Option<Child>>,
    exit: Mutex<Option<StreamingExit>>,
}

impl StreamingProcess for LocalStreamingProcess {
    fn take_pipes(&mut self) -> Option<StreamingPipes> {
        self.pipes.lock().ok()?.take()
    }

    fn wait(&self) -> StreamingFuture<'_, StreamingExit> {
        Box::pin(async move {
            let mut child = self.child.lock().await;
            let status = {
                let Some(child) = child.as_mut() else {
                    return self
                        .exit
                        .lock()
                        .expect("streaming exit lock poisoned")
                        .clone()
                        .ok_or(StreamingProcessError::Wait {
                            kind: io::ErrorKind::Other,
                        });
                };
                child.wait().await.map_err(wait_error)?
            };
            let exit = exit_status(&status);
            *child = None;
            *self.exit.lock().expect("streaming exit lock poisoned") = Some(exit.clone());
            Ok(exit)
        })
    }

    fn terminate(&self) -> StreamingFuture<'_, StreamingExit> {
        Box::pin(async move {
            let mut child = self.child.lock().await;
            let status = {
                let Some(child) = child.as_mut() else {
                    return self
                        .exit
                        .lock()
                        .expect("streaming exit lock poisoned")
                        .clone()
                        .ok_or(StreamingProcessError::Terminate {
                            kind: io::ErrorKind::Other,
                        });
                };
                child.kill().await.map_err(terminate_error)?;
                child.wait().await.map_err(wait_error)?
            };
            let exit = exit_status(&status);
            *child = None;
            *self.exit.lock().expect("streaming exit lock poisoned") = Some(exit.clone());
            Ok(exit)
        })
    }
}

fn spawn_error(error: io::Error) -> StreamingProcessError {
    StreamingProcessError::Spawn {
        kind: error.kind(),
        raw_os_error: error.raw_os_error(),
    }
}

fn wait_error(error: io::Error) -> StreamingProcessError {
    StreamingProcessError::Wait { kind: error.kind() }
}

fn terminate_error(error: io::Error) -> StreamingProcessError {
    StreamingProcessError::Terminate { kind: error.kind() }
}

fn missing_pipe() -> StreamingProcessError {
    StreamingProcessError::Spawn {
        kind: io::ErrorKind::Other,
        raw_os_error: None,
    }
}

fn exit_status(status: &std::process::ExitStatus) -> StreamingExit {
    StreamingExit {
        exit_code: status.code(),
        #[cfg(unix)]
        signal: {
            use std::os::unix::process::ExitStatusExt;
            status.signal().map(|signal| signal.to_string())
        },
        #[cfg(not(unix))]
        signal: None,
    }
}
