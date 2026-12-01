use std::{env, path::PathBuf};

const PROTOS: [&str; 4] = [
    "codeagent/v1/client/commands.proto",
    "codeagent/v1/common/events.proto",
    "codeagent/v1/plugin/descriptor.proto",
    "codeagent/v1/worker/worker.proto",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../contracts/proto");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    for proto in PROTOS {
        println!(
            "cargo:rerun-if-changed={}",
            proto_root.join(proto).display()
        );
    }

    // 运行系统无关的 vendored 编译器。省略注释等源码位置信息，固定 descriptor 内容。
    let mut config = prost_build::Config::new();
    config.protoc_executable(protoc_path()?).skip_source_info();
    let protos = PROTOS.map(|proto| proto_root.join(proto));
    tonic_prost_build::configure()
        .file_descriptor_set_path(output.join("codeagent.v1.bin"))
        .compile_with_config(config, &protos, &[proto_root])?;
    Ok(())
}

fn protoc_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    // Windows 使用同版本的独立平台包，避免为本机生成代码下载其他架构的编译器。
    #[cfg(windows)]
    let path = protoc_bin_vendored_win32::protoc_bin_path();
    #[cfg(not(windows))]
    let path = protoc_bin_vendored::protoc_bin_path()?;
    if !path.is_file() {
        return Err(std::io::Error::other("vendored protoc executable was not found").into());
    }
    Ok(path)
}
