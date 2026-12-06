use std::{env, fs, io, path::PathBuf};

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().collect();
    let at = args
        .iter()
        .position(|arg| arg == "--data-dir")
        .expect("data directory");
    let dir = PathBuf::from(&args[at + 1]);
    let file = if args[1] == "resident-connect" {
        "initial.json"
    } else {
        "refresh.json"
    };
    print!("{}", fs::read_to_string(dir.join(file))?);
    Ok(())
}
