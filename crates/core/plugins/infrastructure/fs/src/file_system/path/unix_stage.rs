//! Publication from a staging directory restricted to the Core process identity.

mod removal;

use super::{DIRECTORY_FLAGS, ParentDir, unix_cstring};
use rustix::{
    fs::{self, AtFlags, Mode, OFlags},
    process::geteuid,
};
use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io,
};

const PAYLOAD: &CStr = c"file";

pub(crate) struct StagedFile<'a> {
    directory: StagingDirectory<'a>,
    file: File,
    committed: bool,
}

impl ParentDir {
    pub(crate) fn stage(&self, name: &OsStr) -> io::Result<StagedFile<'_>> {
        let directory = StagingDirectory::create(self, name)?;
        let file = fs::openat(
            &directory.handle,
            PAYLOAD,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?;
        Ok(StagedFile {
            directory,
            file: file.into(),
            committed: false,
        })
    }
}

impl StagedFile<'_> {
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn publish(&mut self, replace: bool) -> io::Result<()> {
        let source = &self.directory.handle;
        let parent = self.directory.parent;
        let destination = unix_cstring(&parent.name)?;
        // The leaf is in a private directory, so other principals with write
        // access to the destination's parent cannot replace it after this check.
        verify_entry(source, PAYLOAD, &self.file)?;
        if replace {
            fs::renameat(source, PAYLOAD, &parent.dir, &destination)?;
        } else {
            fs::linkat(source, PAYLOAD, &parent.dir, &destination, AtFlags::empty())?;
        }
        self.committed = true;
        if !replace {
            // Removing the staging link changes ctime. Do this before the caller
            // captures the committed version.
            warn_on_cleanup(self.remove_payload());
        }
        Ok(())
    }

    fn remove_payload(&self) -> io::Result<()> {
        verify_entry(&self.directory.handle, PAYLOAD, &self.file)?;
        fs::unlinkat(&self.directory.handle, PAYLOAD, AtFlags::empty())?;
        Ok(())
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if !self.committed {
            warn_on_cleanup(self.remove_payload());
        }
    }
}

struct StagingDirectory<'a> {
    parent: &'a ParentDir,
    name: CString,
    handle: File,
}

impl<'a> StagingDirectory<'a> {
    fn create(parent: &'a ParentDir, name: &OsStr) -> io::Result<Self> {
        let name = unix_cstring(name)?;
        fs::mkdirat(&parent.dir, &name, Mode::RWXU)?;
        let handle = fs::openat(&parent.dir, &name, DIRECTORY_FLAGS, Mode::empty())?;
        let info = fs::fstat(&handle)?;
        if info.st_uid != geteuid().as_raw() || info.st_mode & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "filesystem staging directory is not private",
            ));
        }
        let directory = Self {
            parent,
            name,
            handle: handle.into(),
        };
        #[cfg(target_os = "macos")]
        clear_inherited_acl(&directory.handle)?;
        Ok(directory)
    }

    fn remove(&self) -> io::Result<()> {
        verify_entry(&self.parent.dir, &self.name, &self.handle)?;
        fs::unlinkat(&self.parent.dir, &self.name, AtFlags::REMOVEDIR)?;
        Ok(())
    }
}

impl Drop for StagingDirectory<'_> {
    fn drop(&mut self) {
        warn_on_cleanup(self.remove());
    }
}

fn verify_entry(dir: &File, name: &CStr, file: &File) -> io::Result<()> {
    let entry = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let opened = fs::fstat(file)?;
    if (entry.st_dev, entry.st_ino) != (opened.st_dev, opened.st_ino) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "filesystem staging entry changed identity",
        ));
    }
    Ok(())
}

fn warn_on_cleanup(result: io::Result<()>) {
    if let Err(error) = result
        && error.kind() != io::ErrorKind::NotFound
    {
        agent_telemetry::event!(Warn, "could not clean filesystem staging entry");
        tracing::warn!(
            target: "codeagent_observability",
            kind = ?error.kind(),
            "could not clean filesystem staging entry"
        );
    }
}

#[cfg(target_os = "macos")]
fn clear_inherited_acl(directory: &File) -> io::Result<()> {
    use std::{
        ffi::{c_int, c_void},
        os::fd::AsRawFd,
    };

    unsafe extern "C" {
        fn acl_init(count: c_int) -> *mut c_void;
        fn acl_set_fd(fd: c_int, acl: *mut c_void) -> c_int;
        fn acl_free(acl: *mut c_void) -> c_int;
    }

    // Darwin ACLs can grant access independently of mode bits. Replace any
    // inherited ACL before putting the payload in this directory.
    // SAFETY: acl_init(0) creates an empty, owned ACL.
    let acl = unsafe { acl_init(0) };
    if acl.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the directory descriptor and ACL are both live for this call.
    let result = if unsafe { acl_set_fd(directory.as_raw_fd(), acl) } == 0_i32 {
        Ok(())
    } else {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Unsupported {
            Ok(())
        } else {
            Err(error)
        }
    };
    // SAFETY: acl is non-null, still owned here, and freed once.
    unsafe { acl_free(acl) };
    result
}
