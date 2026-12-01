use crate::{
    __private::{Factory, Header, Prepared},
    Error, Result,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub(crate) fn runtime_library() -> Result<PathBuf> {
    #[cfg(windows)]
    let path = {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleHandleExW(
                flags: u32,
                address: *const u16,
                module: *mut *mut std::ffi::c_void,
            ) -> i32;
            fn GetModuleFileNameW(module: *mut std::ffi::c_void, name: *mut u16, size: u32) -> u32;
        }
        let mut module = std::ptr::null_mut();
        // FROM_ADDRESS and UNCHANGED_REFCOUNT: resolve the actual Core data anchor.
        if unsafe {
            GetModuleHandleExW(
                6,
                cordis_rs::loader::__runtime_identity() as *const u16,
                &mut module,
            )
        } == 0
        {
            return Err(Error::new(std::io::Error::last_os_error()));
        }
        let mut buffer = vec![0u16; 32768];
        let length =
            unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) };
        if length == 0 || length as usize >= buffer.len() {
            return Err(Error::new("cannot resolve the loaded Core library"));
        }
        PathBuf::from(String::from_utf16(&buffer[..length as usize]).map_err(Error::new)?)
    };
    #[cfg(unix)]
    let path = {
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        if unsafe {
            libc::dladdr(
                cordis_rs::loader::__runtime_identity() as *const _,
                &mut info,
            )
        } == 0
            || info.dli_fname.is_null()
        {
            return Err(Error::new("cannot resolve the loaded Core library"));
        }
        PathBuf::from(
            unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }
                .to_string_lossy()
                .into_owned(),
        )
    };
    #[cfg(not(any(unix, windows)))]
    return Err(Error::new("native HMR is unsupported on this platform"));
    #[cfg(any(unix, windows))]
    {
        let path = path.canonicalize().map_err(Error::new)?;
        if path
            == std::env::current_exe()
                .map_err(Error::new)?
                .canonicalize()
                .map_err(Error::new)?
        {
            return Err(Error::new(
                "native HMR requires a managed host built with cargo rustc -- -C prefer-dynamic; this host links Core statically",
            ));
        }
        Ok(path)
    }
}

// Raw Arc snapshots and errors can outlive disposal. Keep code mapped until
// process exit rather than unmapping underneath their Rust drop glue/vtables.
// Bound growth explicitly; resources and callable registrations still retire.
const MAX_IMAGES: usize = 64;
static IMAGES: Mutex<Vec<(PathBuf, Arc<libloading::Library>)>> = Mutex::new(Vec::new());
#[derive(Clone)]
pub(crate) struct NativeImage {
    _library: Arc<libloading::Library>,
    factory: Factory,
}
impl NativeImage {
    pub fn open(path: &Path) -> Result<Self> {
        let existing = IMAGES
            .lock()
            .unwrap()
            .iter()
            .find(|(known, _)| known == path)
            .map(|(_, library)| library.clone());
        let library = if let Some(library) = existing {
            library
        } else {
            if IMAGES.lock().unwrap().len() >= MAX_IMAGES {
                return Err(Error::new(
                    "native code image limit reached; running plugins were preserved",
                ));
            }
            // SAFETY: caller only supplies a trusted, locally built module. Like
            // every native plugin, library initialization executes trusted code.
            Arc::new(
                unsafe { libloading::Library::new(path) }
                    .map_err(|error| Error::new(format!("{error:?}")))?,
            )
        };
        // The versioned symbol returns only a fixed repr(C) header. No Rust
        // object crosses the boundary before build and shared-runtime checks.
        let header =
            unsafe { library.get::<unsafe extern "C" fn() -> Header>(b"cordis_plugin_module_v1") }
                .map_err(Error::new)?;
        let header = unsafe { header() };
        if header.version != 1
            || header.bytes as usize != std::mem::size_of::<Header>()
            || header.factory == 0
        {
            return Err(Error::new("unsupported native module header"));
        }
        if header.build != cordis_rs::loader::__CORE_BUILD_ID
            || header.types != crate::__private::type_tag()
        {
            return Err(Error::new(
                "native module uses a different Rust/Core build; rebuild with the host's toolchain and shared contracts",
            ));
        }
        if header.runtime != cordis_rs::loader::__runtime_identity() {
            return Err(Error::new(
                "native module has a separate Cordis runtime; build the host using -C prefer-dynamic",
            ));
        }
        // Pin before any factory can return a Rust object, error or panic payload.
        let mut images = IMAGES.lock().unwrap();
        if !images.iter().any(|(known, _)| known == path) {
            if images.len() >= MAX_IMAGES {
                return Err(Error::new("native code image limit reached"));
            }
            images.push((path.to_owned(), library.clone()));
        }
        drop(images);
        // SAFETY: trusted generated entry, exact build/type tags, same loaded
        // Core and a pinned image. This is not a stable cross-version Rust ABI.
        let factory = unsafe { std::mem::transmute::<usize, Factory>(header.factory) };
        Ok(Self {
            _library: library,
            factory,
        })
    }
    pub fn prepare(&self, config: &serde_json::Value) -> Result<Prepared> {
        let text = serde_json::to_string(config).map_err(Error::new)?;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.factory)(&text)))
            .map_err(|_| Error::new("plugin preparation panicked"))?
            .map_err(Error::new)
    }
}

#[cfg(test)]
#[path = "../tests/unit/native.rs"]
mod tests;
