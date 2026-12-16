//! Data-directory creation and the single-instance lock shared by hosts and
//! offline recovery commands.
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::Path,
};

pub fn create_data_dir(data_dir: &Path) -> io::Result<()> {
    let mut directory = fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(data_dir)
}

pub fn lock_data_dir(data_dir: &Path) -> io::Result<File> {
    create_data_dir(data_dir)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data_dir.join("service.lock"))?;
    // 进程退出时操作系统释放实例锁，锁文件可以留作下一次启动使用。
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}
