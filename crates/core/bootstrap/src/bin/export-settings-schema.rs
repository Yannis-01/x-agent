//! Emit the installed built-in plugins' JSON Schema to stdout without starting Core.
use codeagent_plugin_configuration_and_feature_flags::settings::catalog::{
    FieldCatalog, SchemaKind,
};
use std::{
    env,
    error::Error,
    io::{self, Write},
};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let kind = match (args.next().as_deref().and_then(|s| s.to_str()), args.next()) {
        (Some("layer"), None) => SchemaKind::Layer,
        (Some("effective"), None) => SchemaKind::Effective,
        _ => return Err("usage: export-settings-schema <layer|effective>".into()),
    };
    let mut catalog = FieldCatalog::default();
    for declaration in core_bootstrap::builtin_settings_registrations() {
        catalog.register(declaration)?;
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    serde_json::to_writer_pretty(&mut out, &catalog.schema(kind))?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}
