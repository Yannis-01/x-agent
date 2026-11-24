//! 原子改名，目标在已绑定的私有附件目录中。

use std::{fs::File, io, os::windows::io::AsRawHandle};
use windows_sys::{
    Wdk::Storage::FileSystem::{
        FILE_RENAME_INFORMATION, FileRenameInformation, NtSetInformationFile,
    },
    Win32::{Foundation::RtlNtStatusToDosError, System::IO::IO_STATUS_BLOCK},
};

pub(super) fn without_replace(file: &File, directory: &File, name: &str) -> io::Result<()> {
    let wide: Vec<u16> = name.encode_utf16().collect();
    let offset = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName);
    let name_bytes = std::mem::size_of_val(wide.as_slice());
    let length = offset + name_bytes;
    let allocation = length.max(size_of::<FILE_RENAME_INFORMATION>());
    let mut words = vec![0_usize; allocation.div_ceil(size_of::<usize>())];
    let request = words.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    let mut status_block = IO_STATUS_BLOCK::default();
    // 缓冲区与原生结构对齐，名称从可变长字段开始。零初始化禁止替换已存在的目标。
    let status = unsafe {
        (*request).RootDirectory = directory.as_raw_handle();
        (*request).FileNameLength = name_bytes as u32;
        request
            .cast::<u8>()
            .add(offset)
            .cast::<u16>()
            .copy_from_nonoverlapping(wide.as_ptr(), wide.len());
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut status_block,
            request.cast(),
            length as u32,
            FileRenameInformation,
        )
    };
    if status < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    Ok(())
}
