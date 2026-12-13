//! The only process reads before Tokio. No generic getter is exposed to bootstrap.
use codeagent_environment::{Environment, Field, Registration};
use std::io;
use std::sync::LazyLock;

#[derive(Default)]
pub struct StartupEnvironment {
    pub workers: Option<String>,
    pub tokio_workers: Option<String>,
    pub blocking_threads: Option<String>,
}

impl StartupEnvironment {
    pub fn read() -> io::Result<Self> {
        const OWNER: &str = "bootstrap.runtime";
        const WORKERS: &str = "CODEAGENT_TOKIO_WORKER_THREADS";
        const TOKIO: &str = "TOKIO_WORKER_THREADS";
        const BLOCKING: &str = "CODEAGENT_TOKIO_MAX_BLOCKING_THREADS";
        let environment = Environment::process();
        // The three startup declarations remain discoverable after Cordis is online.
        static THREADS: LazyLock<io::Result<Registration>> = LazyLock::new(|| {
            Environment::process().register(
                OWNER,
                &[Field::new(WORKERS), Field::new(TOKIO), Field::new(BLOCKING)],
            )
        });
        THREADS
            .as_ref()
            .map_err(|err| io::Error::from(err.kind()))?;
        let reader = environment.reader(OWNER);
        let read = |key| reader.get_os(key).and_then(|v| v.into_string().ok());
        Ok(Self {
            workers: read(WORKERS),
            tokio_workers: read(TOKIO),
            blocking_threads: read(BLOCKING),
        })
    }
}
