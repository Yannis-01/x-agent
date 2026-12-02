//! 每次运行独立的随机身份；随机源失败时拒绝启动。

use std::io;

pub(crate) struct EpochManager(String);

impl EpochManager {
    pub(crate) fn new() -> io::Result<Self> {
        Self::from_random(|bytes| getrandom::fill(bytes).map_err(io::Error::other))
    }

    fn from_random(fill: impl FnOnce(&mut [u8]) -> io::Result<()>) -> io::Result<Self> {
        let mut bytes = [0u8; 16];
        fill(&mut bytes)?;
        Ok(Self(
            bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
        ))
    }

    pub(crate) fn current(&self) -> &str {
        &self.0
    }
}
