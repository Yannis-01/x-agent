use std::{env, fs::File, io::{self, Write}};

fn main() -> io::Result<()> {
    let path = env::var_os("CODEAGENT_TEST_TUI_ARGV").expect("test argv output path");
    let mut out = File::create(path)?;
    for arg in env::args_os().skip(1) {
        out.write_all(arg.as_encoded_bytes())?;
        out.write_all(&[0])?;
    }
    Ok(())
}
