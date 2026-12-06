fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // The service entry polls startup on the main thread.
        println!("cargo::rustc-link-arg-bins=/STACK:4194304");
    }
}
