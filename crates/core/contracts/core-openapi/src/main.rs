use core_openapi::{Version, export_internal_openapi, export_openapi};
use std::{error::Error, io};

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let document = match arguments.as_slice() {
        [arg] if arg == "v1" => export_openapi(Version::V1)?,
        [arg] if arg == "v2" => export_openapi(Version::V2)?,
        [arg] if arg == "internal-types" => export_internal_openapi(env!("CARGO_PKG_VERSION"))?,
        _ => return Err("usage: core-openapi <v1|v2|internal-types>".into()),
    };

    let stdout = io::stdout().lock();
    serde_json::to_writer_pretty(stdout, &document)?;
    println!();
    Ok(())
}
