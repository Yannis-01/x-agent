//! Runnable stub binary used as fallback when full AgentCore / AgentTUI binaries are absent.

use std::env;
use std::fs;
use std::io::{self, Read};

fn main() {
    let args: Vec<String> = env::args().collect();
    let version = env!("CARGO_PKG_VERSION");

    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("codeagent {version} (installer-stub)");
        return;
    }

    if args.iter().any(|a| a == "--health-check") {
        println!("ok");
        return;
    }

    println!("============================================");
    println!("  CodeAgent v{version} (Desktop Runtime Stub)");
    println!("============================================");
    if let Ok(exe) = env::current_exe() {
        println!("Executable : {}", exe.display());
        if let Some(root) = exe.parent().and_then(|p| p.parent()) {
            let receipt = root.join("install-receipt.json");
            if let Ok(raw) = fs::read_to_string(&receipt) {
                println!("Install Root: {}", root.display());
                println!("Receipt     :\n{raw}");
            }
        }
    }
    println!();
    println!("Tip: Replace payload binaries with built AgentCore & AgentTUI executables via prepare-payload.ps1.");

    if !args.iter().any(|a| a == "--no-pause") {
        println!("Press Enter to exit...");
        let mut buf = [0u8; 1];
        let _ = io::stdin().read(&mut buf);
    }
}
