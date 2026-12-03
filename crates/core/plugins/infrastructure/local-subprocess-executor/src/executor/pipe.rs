//! Parent endpoints are nonblocking; inherited child endpoints retain normal IO.
use std::{
    fs::File,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) struct Reader {
    closed: AtomicBool,
    changed: tokio::sync::Notify,
    #[cfg(windows)]
    file: Mutex<Option<File>>,
    #[cfg(unix)]
    pipe: Mutex<Option<tokio::io::unix::AsyncFd<os_pipe::PipeReader>>>,
}
pub(super) struct Writer {
    closed: AtomicBool,
    changed: tokio::sync::Notify,
    #[cfg(windows)]
    file: Mutex<Option<File>>,
    #[cfg(unix)]
    pipe: Mutex<Option<tokio::io::unix::AsyncFd<os_pipe::PipeWriter>>>,
}

impl Reader {
    async fn when_closed(&self) {
        loop {
            let changed = self.changed.notified();
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            changed.await;
        }
    }
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.changed.notify_waiters();
        #[cfg(windows)]
        {
            drop(self.file.lock().expect("pipe owner poisoned").take());
        }
        #[cfg(unix)]
        {
            drop(self.pipe.lock().expect("pipe owner poisoned").take());
        }
    }
    pub(super) async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        #[cfg(windows)]
        loop {
            let result = {
                let file = self.file.lock().expect("pipe owner poisoned");
                windows::read(file.as_ref().ok_or(io::ErrorKind::BrokenPipe)?, buffer)
            };
            match result {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    tokio::select! { biased; _=self.when_closed()=>return Err(io::ErrorKind::BrokenPipe.into()), _=tokio::time::sleep(std::time::Duration::from_millis(10))=>{} }
                }
                result => return result,
            }
        }
        #[cfg(unix)]
        {
            use std::io::Read;
            // Every poll drops the readiness guard and owner lock. A pending
            // future holds no AsyncFd reference or native descriptor owner.
            let read = std::future::poll_fn(|cx| {
                let owner = self.pipe.lock().expect("pipe owner poisoned");
                let Some(pipe) = owner.as_ref() else {
                    return std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
                };
                loop {
                    let mut ready = std::task::ready!(pipe.poll_read_ready(cx))?;
                    if let Ok(result) = ready.try_io(|inner| {
                        let mut pipe = inner.get_ref();
                        pipe.read(buffer)
                    }) {
                        return std::task::Poll::Ready(result);
                    }
                }
            });
            tokio::select! { biased; _=self.when_closed()=>Err(io::ErrorKind::BrokenPipe.into()), result=read=>result }
        }
    }
}
impl Writer {
    async fn when_closed(&self) {
        loop {
            let changed = self.changed.notified();
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            changed.await;
        }
    }
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.changed.notify_waiters();
        #[cfg(windows)]
        {
            drop(self.file.lock().expect("pipe owner poisoned").take());
        }
        #[cfg(unix)]
        {
            drop(self.pipe.lock().expect("pipe owner poisoned").take());
        }
    }
    pub(super) async fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            #[cfg(windows)]
            let result = {
                let file = self.file.lock().expect("pipe owner poisoned");
                windows::write(file.as_ref().ok_or(io::ErrorKind::BrokenPipe)?, bytes)
            };
            #[cfg(windows)]
            let written = match result {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    tokio::select! { biased; _=self.when_closed()=>return Err(io::ErrorKind::BrokenPipe.into()), _=tokio::time::sleep(std::time::Duration::from_millis(10))=>{} }
                    continue;
                }
                result => result?,
            };
            #[cfg(unix)]
            let written = {
                use std::io::Write;
                let write = std::future::poll_fn(|cx| {
                    let owner = self.pipe.lock().expect("pipe owner poisoned");
                    let Some(pipe) = owner.as_ref() else {
                        return std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
                    };
                    loop {
                        let mut ready = std::task::ready!(pipe.poll_write_ready(cx))?;
                        if let Ok(result) = ready.try_io(|inner| {
                            let mut pipe = inner.get_ref();
                            pipe.write(bytes)
                        }) {
                            return std::task::Poll::Ready(result);
                        }
                    }
                });
                tokio::select! { biased; _=self.when_closed()=>return Err(io::ErrorKind::BrokenPipe.into()), result=write=>result? }
            };
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[written..];
        }
        Ok(())
    }
}

pub(super) fn output() -> io::Result<(Arc<Reader>, File)> {
    #[cfg(windows)]
    {
        let (parent, child) = windows::pair(true)?;
        Ok((
            Arc::new(Reader {
                closed: AtomicBool::new(false),
                changed: tokio::sync::Notify::new(),
                file: Mutex::new(Some(parent)),
            }),
            child,
        ))
    }
    #[cfg(unix)]
    {
        use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
        let (reader, writer) = os_pipe::pipe()?;
        nonblocking(reader.as_raw_fd())?;
        // SAFETY: AsyncFd owns the PipeReader, whose fd identity is stable. Its
        // backing descriptor is neither exposed for mutation nor independently
        // closed. The mutex retains its unique registration/descriptor owner;
        // a readiness guard borrows it only during a nonblocking poll.
        let registered = unsafe { tokio::io::unix::AsyncFd::register(reader) }?;
        // SAFETY: ownership moves from PipeWriter into exactly one File.
        let child = unsafe { File::from_raw_fd(writer.into_raw_fd()) };
        Ok((
            Arc::new(Reader {
                closed: AtomicBool::new(false),
                changed: tokio::sync::Notify::new(),
                pipe: Mutex::new(Some(registered)),
            }),
            child,
        ))
    }
}
pub(super) fn input() -> io::Result<(File, Arc<Writer>)> {
    #[cfg(windows)]
    {
        let (parent, child) = windows::pair(false)?;
        Ok((
            child,
            Arc::new(Writer {
                closed: AtomicBool::new(false),
                changed: tokio::sync::Notify::new(),
                file: Mutex::new(Some(parent)),
            }),
        ))
    }
    #[cfg(unix)]
    {
        use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
        let (reader, writer) = os_pipe::pipe()?;
        nonblocking(writer.as_raw_fd())?;
        // SAFETY: this owned PipeWriter keeps one unchanged live fd throughout
        // registration. Each poll's short mutex borrow ends before Pending;
        // close drops the registration and owned descriptor together.
        let registered = unsafe { tokio::io::unix::AsyncFd::register(writer) }?;
        // SAFETY: ownership moves from PipeReader into exactly one File.
        let child = unsafe { File::from_raw_fd(reader.into_raw_fd()) };
        Ok((
            child,
            Arc::new(Writer {
                closed: AtomicBool::new(false),
                changed: tokio::sync::Notify::new(),
                pipe: Mutex::new(Some(registered)),
            }),
        ))
    }
}

#[cfg(unix)]
fn nonblocking(fd: std::os::fd::RawFd) -> io::Result<()> {
    // SAFETY: fd is a live owned pipe descriptor; this only changes its flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle},
        sync::atomic::{AtomicU64, Ordering},
    };
    use windows_sys::Win32::{
        Foundation::{
            ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
            GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING,
            PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND, ReadFile, WriteFile,
        },
        System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS,
        },
    };
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    pub(super) fn pair(reading: bool) -> io::Result<(File, File)> {
        let name: Vec<u16> = format!(
            r"\\.\pipe\codeagent-subprocess-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        )
        .encode_utf16()
        .chain(Some(0))
        .collect();
        let direction = if reading {
            PIPE_ACCESS_INBOUND
        } else {
            PIPE_ACCESS_OUTBOUND
        };
        // SAFETY: a single private local byte-pipe instance; parent NOWAIT does
        // not alter the separate synchronous child/client endpoint's wait mode.
        let raw = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                direction | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                65536,
                65536,
                0,
                std::ptr::null(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful creation transfers exactly one parent handle.
        let parent = unsafe { File::from_raw_handle(raw) };
        let access = if reading { GENERIC_WRITE } else { GENERIC_READ };
        // SAFETY: open the already-created instance without overlapped/NOWAIT
        // flags; inherited child stdin/stdout keep ordinary blocking semantics.
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                access,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful creation transfers exactly one client handle.
        let child = unsafe { File::from_raw_handle(raw) };
        // SAFETY: parent is explicitly NOWAIT and the client has connected.
        if unsafe { ConnectNamedPipe(parent.as_raw_handle(), std::ptr::null_mut()) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                return Err(error);
            }
        }
        Ok((parent, child))
    }
    pub(super) fn read(file: &File, buffer: &mut [u8]) -> io::Result<usize> {
        let mut read = 0;
        // SAFETY: NOWAIT byte reader, valid writable buffer, no overlapped IO.
        if unsafe {
            ReadFile(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len().min(u32::MAX as usize) as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        } != 0
        {
            return if read == 0 {
                Err(io::ErrorKind::WouldBlock.into())
            } else {
                Ok(read as usize)
            };
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_NO_DATA) => Err(io::ErrorKind::WouldBlock.into()),
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
            _ => Err(error),
        }
    }
    pub(super) fn write(file: &File, bytes: &[u8]) -> io::Result<usize> {
        let mut written = 0;
        // SAFETY: NOWAIT parent writer; the input remains live for this call.
        if unsafe {
            WriteFile(
                file.as_raw_handle(),
                bytes.as_ptr(),
                bytes.len().min(u32::MAX as usize) as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if written == 0 {
            Err(io::ErrorKind::WouldBlock.into())
        } else {
            Ok(written as usize)
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/executor/pipe.rs"]
mod tests;
