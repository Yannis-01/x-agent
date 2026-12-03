//! 进程内 SQLite VFS 测试包装层，继续使用真实的原生文件和锁；
//! 只在公开的 SQLite VFS 接口边界让下一次同步请求失败。
//! 仅允许在独立子进程中安装，释放前必须排空所有数据库连接。
use rusqlite::ffi;
use std::{
    ffi::{c_char, c_int, c_void},
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering},
};

static ORIGINAL: AtomicPtr<ffi::sqlite3_vfs> = AtomicPtr::new(ptr::null_mut());
static FAIL_SYNC: AtomicBool = AtomicBool::new(false);
static FAILURES: AtomicUsize = AtomicUsize::new(0);

pub struct SyncFaultVfs(Box<ffi::sqlite3_vfs>);

impl SyncFaultVfs {
    pub fn install() -> Self {
        // SAFETY: SQLite 在返回原生 VFS 指针之前，会完成该静态对象的初始化。
        // 此夹具在独立子进程中单独运行，安装时没有已打开的数据库连接。
        unsafe {
            assert_eq!(ffi::sqlite3_initialize(), ffi::SQLITE_OK);
            let original = ffi::sqlite3_vfs_find(ptr::null());
            assert!(!original.is_null());
            assert!(
                ORIGINAL
                    .compare_exchange(
                        ptr::null_mut(),
                        original,
                        Ordering::SeqCst,
                        Ordering::SeqCst
                    )
                    .is_ok()
            );
            let mut vfs = Box::new(*original);
            vfs.pNext = ptr::null_mut();
            vfs.zName = c"codeagent-test-sync-fault".as_ptr();
            vfs.szOsFile = c_int::try_from(std::mem::size_of::<FaultFile>()).unwrap();
            vfs.xOpen = Some(open);
            assert_eq!(ffi::sqlite3_vfs_register(&mut *vfs, 1), ffi::SQLITE_OK);
            Self(vfs)
        }
    }

    pub fn arm(&self) {
        assert!(!FAIL_SYNC.swap(true, Ordering::SeqCst));
    }

    pub fn failures(&self) -> usize {
        FAILURES.load(Ordering::SeqCst)
    }
}

impl Drop for SyncFaultVfs {
    fn drop(&mut self) {
        // SAFETY: 所属子进程会先排空后端，再释放此测试夹具。
        // 此时 SQLite 已不再持有指向该 Box 的文件指针或 VFS 指针。
        unsafe {
            let original = ORIGINAL.swap(ptr::null_mut(), Ordering::SeqCst);
            assert_eq!(ffi::sqlite3_vfs_register(original, 1), ffi::SQLITE_OK);
            assert_eq!(ffi::sqlite3_vfs_unregister(&mut *self.0), ffi::SQLITE_OK);
        }
        FAIL_SYNC.store(false, Ordering::SeqCst);
    }
}

#[repr(C)]
struct FaultFile {
    base: ffi::sqlite3_file,
    native: *mut ffi::sqlite3_file,
    methods: ffi::sqlite3_io_methods,
}

unsafe extern "C" fn open(
    _: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    file: *mut ffi::sqlite3_file,
    flags: c_int,
    output: *mut c_int,
) -> c_int {
    // SAFETY: SQLite 为 xOpen 提供 szOsFile 字节的空间，并满足文件对象的对齐要求。
    // 原生文件对象由 SQLite 按要求的大小和对齐方式单独分配，
    // 内存地址保持稳定，只有原生 xClose 返回后才释放这块空间。
    unsafe {
        (*file).pMethods = ptr::null();
        let original = ORIGINAL.load(Ordering::SeqCst);
        let Ok(bytes) = u64::try_from((*original).szOsFile) else {
            return ffi::SQLITE_CANTOPEN;
        };
        let native = ffi::sqlite3_malloc64(bytes).cast::<ffi::sqlite3_file>();
        if native.is_null() {
            return ffi::SQLITE_NOMEM;
        }
        ptr::write_bytes(native.cast::<u8>(), 0, usize::try_from(bytes).unwrap());
        let result = ((*original).xOpen.unwrap())(original, name, native, flags, output);
        if result != ffi::SQLITE_OK {
            if !(*native).pMethods.is_null()
                && let Some(close) = (*(*native).pMethods).xClose
            {
                close(native);
            }
            ffi::sqlite3_free(native.cast());
            return result;
        }
        let mut methods = *(*native).pMethods;
        methods.xClose = Some(close);
        methods.xRead = Some(read);
        methods.xWrite = Some(write);
        methods.xTruncate = Some(truncate);
        methods.xSync = Some(sync);
        methods.xFileSize = Some(file_size);
        methods.xLock = Some(lock);
        methods.xUnlock = Some(unlock);
        methods.xCheckReservedLock = Some(check_reserved);
        methods.xFileControl = Some(file_control);
        methods.xSectorSize = Some(sector_size);
        methods.xDeviceCharacteristics = Some(device_characteristics);
        methods.xShmMap = methods.xShmMap.map(|_| shm_map as _);
        methods.xShmLock = methods.xShmLock.map(|_| shm_lock as _);
        methods.xShmBarrier = methods.xShmBarrier.map(|_| shm_barrier as _);
        methods.xShmUnmap = methods.xShmUnmap.map(|_| shm_unmap as _);
        methods.xFetch = methods.xFetch.map(|_| fetch as _);
        methods.xUnfetch = methods.xUnfetch.map(|_| unfetch as _);
        let bound = file.cast::<FaultFile>();
        ptr::write(
            bound,
            FaultFile {
                base: ffi::sqlite3_file {
                    pMethods: ptr::null(),
                },
                native,
                methods,
            },
        );
        (*bound).base.pMethods = &(*bound).methods;
        ffi::SQLITE_OK
    }
}

macro_rules! forward {
    ($name:ident, $method:ident, $($arg:ident: $ty:ty),*) => {
        unsafe extern "C" fn $name(file: *mut ffi::sqlite3_file, $($arg: $ty),*) -> c_int {
            // SAFETY: xOpen 仅在对应原生方法存在时才安装此转发函数。
            // SQLite 保证各次回调的整个执行期间，输入输出缓冲区均有效。
            // 所有回调都传入原生文件指针，保留其原始内存布局。
            unsafe {
                let native = (*file.cast::<FaultFile>()).native;
                ((*(*native).pMethods).$method.unwrap())(native, $($arg),*)
            }
        }
    };
}

forward!(read, xRead, buffer: *mut c_void, length: c_int, offset: i64);
forward!(write, xWrite, buffer: *const c_void, length: c_int, offset: i64);
forward!(truncate, xTruncate, length: i64);
forward!(file_size, xFileSize, length: *mut i64);
forward!(lock, xLock, flags: c_int);
forward!(unlock, xUnlock, flags: c_int);
forward!(check_reserved, xCheckReservedLock, output: *mut c_int);
forward!(file_control, xFileControl, op: c_int, arg: *mut c_void);
forward!(sector_size, xSectorSize,);
forward!(device_characteristics, xDeviceCharacteristics,);
forward!(shm_map, xShmMap, page: c_int, size: c_int, extend: c_int, output: *mut *mut c_void);
forward!(shm_lock, xShmLock, offset: c_int, length: c_int, flags: c_int);
forward!(shm_unmap, xShmUnmap, delete: c_int);
forward!(fetch, xFetch, offset: i64, length: c_int, output: *mut *mut c_void);
forward!(unfetch, xUnfetch, offset: i64, buffer: *mut c_void);

unsafe extern "C" fn shm_barrier(file: *mut ffi::sqlite3_file) {
    // SAFETY: 遵循上方回调相同的转发约束，原生文件及其方法表始终有效。
    unsafe {
        let native = (*file.cast::<FaultFile>()).native;
        ((*(*native).pMethods).xShmBarrier.unwrap())(native);
    }
}

unsafe extern "C" fn sync(file: *mut ffi::sqlite3_file, flags: c_int) -> c_int {
    if FAIL_SYNC.swap(false, Ordering::SeqCst) {
        FAILURES.fetch_add(1, Ordering::SeqCst);
        return ffi::SQLITE_IOERR_FSYNC;
    }
    // SAFETY: 被包装的原生文件及其原始方法表在调用期间保持有效。
    unsafe {
        let native = (*file.cast::<FaultFile>()).native;
        ((*(*native).pMethods).xSync.unwrap())(native, flags)
    }
}

unsafe extern "C" fn close(file: *mut ffi::sqlite3_file) -> c_int {
    // SAFETY: SQLite 对每个成功打开的包装对象恰好调用一次关闭回调。
    // 包装对象内嵌的方法表在此回调返回之前始终有效。
    unsafe {
        let native = (*file.cast::<FaultFile>()).native;
        let result = ((*(*native).pMethods).xClose.unwrap())(native);
        ffi::sqlite3_free(native.cast());
        (*file).pMethods = ptr::null();
        result
    }
}
