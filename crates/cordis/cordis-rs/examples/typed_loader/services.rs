use cordis_rs::Service;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Greeting(String);
impl Greeting {
    pub fn new(prefix: String) -> Self {
        Self(prefix)
    }
    pub fn greet(&self, name: &str) -> String {
        format!("{}，{name}", self.0)
    }
}
impl Service for Greeting {
    const NAME: &'static str = "example.greeting";
}

pub struct Sequence(AtomicU64);
impl Sequence {
    pub fn new(start: u64) -> Self {
        Self(AtomicU64::new(start))
    }
    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}
impl Service for Sequence {
    const NAME: &'static str = "example.sequence";
}
