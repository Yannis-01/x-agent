use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub struct ResidentCleanup(PathBuf);

impl ResidentCleanup {
    pub fn new(directory: &Path) -> Self {
        Self(directory.to_owned())
    }

    pub fn stop(&self) {
        let output = Command::new(env!("CARGO_BIN_EXE_codeagent"))
            .args(["resident-stop", "--data-dir"])
            .arg(&self.0)
            .output()
            .expect("stop test resident");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

impl Drop for ResidentCleanup {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.stop();
        } else {
            let _ = Command::new(env!("CARGO_BIN_EXE_codeagent"))
                .args(["resident-stop", "--data-dir"])
                .arg(&self.0)
                .output();
        }
    }
}
