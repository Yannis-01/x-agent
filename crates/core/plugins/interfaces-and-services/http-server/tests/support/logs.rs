use std::io;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn capture() -> (tracing::subscriber::DefaultGuard, impl Fn() -> String) {
    let buffer = Buffer::default();
    let output = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || output.clone())
        .finish();
    (tracing::subscriber::set_default(subscriber), move || {
        String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap()
    })
}
