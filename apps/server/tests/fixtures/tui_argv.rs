use std::{
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    net::TcpStream,
    time::Duration,
};

fn main() -> io::Result<()> {
    if let Some(resident) = env::var_os("CODEAGENT_RESIDENT_DATA_DIR") {
        assert_eq!(env::var_os("CODEAGENT3_CONFIG_DIR"), Some(resident));
    }
    if let Some(report) = env::var_os("CODEAGENT_TEST_TUI_LISTENER") {
        let url = env::var("CODEAGENT_SERVER_URL").expect("product SDK endpoint");
        let token = env::var("CODEAGENT_AUTH_TOKEN").expect("product SDK bearer");
        let address = url.strip_prefix("http://").expect("local SDK endpoint");
        let mut stream = TcpStream::connect(address)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        write!(
            stream,
            "GET /api/v2/global/health HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        )?;
        let mut status = String::new();
        BufReader::new(stream).read_line(&mut status)?;
        assert!(
            status.starts_with("HTTP/1.1 200 "),
            "local SDK server was not ready"
        );
        fs::write(report, address)?;
    }
    if let Some(report) = env::var_os("CODEAGENT_TEST_TUI_WORKSPACE") {
        let workspace = env::var_os("CODEAGENT_SERVER_WORKSPACE").expect("client workspace");
        fs::write(report, workspace.as_encoded_bytes())?;
    }
    if let Some(value) = env::var_os("CODEAGENT_TEST_TUI_WRITE_MARKER") {
        let workspace = env::var_os("CODEAGENT_SERVER_WORKSPACE").expect("client workspace");
        assert_eq!(
            fs::canonicalize(workspace)?,
            env::current_dir()?.canonicalize()?
        );
        assert_eq!(fs::read_to_string("tracked.txt")?, "baseline");
        fs::write("tracked.txt", value.as_encoded_bytes())?;
    }
    let path = env::var_os("CODEAGENT_TEST_TUI_ARGV").expect("test argv output path");
    let mut out = File::create(path)?;
    for arg in env::args_os().skip(1) {
        out.write_all(arg.as_encoded_bytes())?;
        out.write_all(&[0])?;
    }
    if let Ok(code) = env::var("CODEAGENT_TEST_TUI_EXIT_CODE") {
        std::process::exit(code.parse().expect("test exit code"));
    }
    Ok(())
}
