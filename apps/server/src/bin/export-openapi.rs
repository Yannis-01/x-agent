//! Export the contracts of plugins linked into the Core host.
use core_bootstrap as _;
use core_openapi::{Version, export_internal_openapi, export_openapi};
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let document = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [v] if v == "v1" => export_openapi(Version::V1)?,
        [v] if v == "v2" => export_openapi(Version::V2)?,
        [v] if v == "internal-types" => export_internal_openapi(env!("CARGO_PKG_VERSION"))?,
        _ => return Err("usage: export-openapi <v1|v2|internal-types>".into()),
    };
    println!("{document:#}");
    Ok(())
}
