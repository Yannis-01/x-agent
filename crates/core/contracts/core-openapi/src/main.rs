use core_openapi::{Version, export_openapi};
use std::{error::Error, io};

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let version = match arguments.as_slice() {
        [arg] if arg == "v1" => Version::V1,
        [arg] if arg == "v2" => Version::V2,
        _ => return Err("usage: core-openapi <v1|v2>".into()),
    };

    let stdout = io::stdout().lock();
    serde_json::to_writer_pretty(stdout, &export_openapi(version)?)?;
    println!();
    Ok(())
}
