//! Generated compiler adapter. This is host tooling, never a plugin interface.
use std::{
    collections::HashMap,
    ffi::OsString,
    process::{Command, ExitCode},
};
fn run() -> Result<i32, Box<dyn std::error::Error>> {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        return Err("rustc executable missing".into());
    }
    let rustc = args.remove(0);
    let text = std::fs::read_to_string(
        std::env::var_os("CORDIS_NATIVE_BINDINGS").ok_or("bindings missing")?,
    )?;
    let mut bindings = HashMap::new();
    let mut directories = Vec::new();
    for line in text.lines() {
        let (name, path) = line.split_once('\t').ok_or("malformed native bindings")?;
        if name == "@dir" {
            directories.push(path.to_owned());
        } else {
            bindings.insert(name.to_owned(), path.to_owned());
        }
    }
    let mut index = 0;
    while index < args.len() {
        let separate = args[index] == "--extern";
        let inline = args[index]
            .to_str()
            .and_then(|arg| arg.strip_prefix("--extern="))
            .map(str::to_owned);
        let at = if separate { index + 1 } else { index };
        let value = if separate {
            args.get(at).and_then(|arg| arg.to_str()).map(str::to_owned)
        } else {
            inline
        };
        if let Some(value) = value
            && let Some((name, _)) = value.split_once('=')
        {
            let alias = name.rsplit(':').next().unwrap();
            if let Some(path) = bindings.get(alias) {
                let replacement = format!("{name}={path}");
                args[at] = if separate {
                    replacement.into()
                } else {
                    format!("--extern={replacement}").into()
                };
            }
        }
        index += if separate { 2 } else { 1 };
    }
    // Cargo rebuilds changed sources. Give those unbound implementation units
    // new Rust type identities without invalidating every unchanged dependency.
    // Host/previously accepted contract artifacts keep their original metadata.
    let name = args
        .windows(2)
        .find(|pair| pair[0] == "--crate-name")
        .and_then(|pair| pair[1].to_str());
    if name.is_some_and(|name| !bindings.contains_key(name)) {
        let generation = std::env::var("CORDIS_NATIVE_GENERATION")?;
        for argument in &mut args {
            if let Some(value) = argument
                .to_str()
                .and_then(|value| value.strip_prefix("metadata="))
            {
                *argument = format!("metadata={value}-{generation}").into();
            } else if let Some(value) = argument
                .to_str()
                .and_then(|value| value.strip_prefix("-Cmetadata="))
            {
                *argument = format!("-Cmetadata={value}-{generation}").into();
            }
        }
    }
    for directory in directories {
        args.push("-L".into());
        args.push(format!("dependency={directory}").into());
    }
    let mut command = if let Some(wrapper) = std::env::var_os("CORDIS_ORIGINAL_RUSTC_WRAPPER") {
        let mut command = Command::new(wrapper);
        command.arg(&rustc);
        command
    } else {
        Command::new(&rustc)
    };
    Ok(command.args(args).status()?.code().unwrap_or(1))
}
fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            eprintln!("Cordis compiler adapter: {error}");
            ExitCode::FAILURE
        }
    }
}
