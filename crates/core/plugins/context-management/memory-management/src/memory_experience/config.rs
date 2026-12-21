//! Runtime configuration for experience memory.

/// Experience plugin configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryExperienceConfig {
    /// Auto memory master switch.
    pub auto_memory_enabled: bool,
    /// Experience feature switch.
    pub experience_enabled: bool,
    /// Optional forced V2 switch (tests); `None` reads `MEMORY_RECALL_V2`.
    pub force_v2: Option<bool>,
    /// V1 retrieval timeout override.
    pub timeout_v1_ms: u64,
    /// V2 retrieval timeout override.
    pub timeout_v2_ms: u64,
    /// Optional artificial retrieval delay for timeout/cancellation tests.
    pub retrieval_delay_ms: Option<u64>,
}

impl Default for MemoryExperienceConfig {
    fn default() -> Self {
        Self {
            auto_memory_enabled: true,
            experience_enabled: true,
            force_v2: None,
            timeout_v1_ms: crate::memory_experience::constants::RETRIEVAL_TIMEOUT_MS,
            timeout_v2_ms: crate::memory_experience::constants::RETRIEVAL_V2_TIMEOUT_MS,
            retrieval_delay_ms: None,
        }
    }
}
