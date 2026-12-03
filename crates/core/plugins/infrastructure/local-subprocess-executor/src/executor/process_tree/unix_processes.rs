//! Read native exit states; a successful kill request is not an exit receipt.
use std::io;

#[cfg(target_os = "linux")]
pub(super) fn group_has_live_process(group: u32) -> io::Result<bool> {
    complete_proc_view()?;
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        let bytes = match std::fs::read(entry.path().join("stat")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let (candidate, state) = group_and_state(&bytes)?;
        if candidate == group {
            if !exited(state) {
                return Ok(true);
            }
            let expected_threads = thread_count(&bytes)?;
            if expected_threads == 1 {
                continue;
            }
            // A thread-group leader may be a zombie while another thread
            // continues executing. Linux can make /proc/pid/task unavailable
            // after the leader exits; that is not proof its workers exited.
            let tasks = match std::fs::read_dir(entry.path().join("task")) {
                Ok(tasks) => tasks,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
                Err(error) => return Err(error),
            };
            let mut observed_threads = 0usize;
            for task in tasks {
                let stat = match std::fs::read(task?.path().join("stat")) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error),
                };
                observed_threads += 1;
                let (candidate, state) = group_and_state(&stat)?;
                if candidate == group && !exited(state) {
                    return Ok(true);
                }
            }
            if observed_threads < expected_threads {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(target_os = "linux")]
fn complete_proc_view() -> io::Result<()> {
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: NUL-terminated path and correctly aligned writable statfs buffer.
    if unsafe { libc::statfs(c"/proc".as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if i128::from(unsafe { stat.assume_init() }.f_type) != i128::from(libc::PROC_SUPER_MAGIC) {
        return Err(io::Error::other("process view is not procfs"));
    }
    if std::fs::read_link("/proc/self")?.as_os_str() != std::process::id().to_string().as_str() {
        return Err(io::Error::other(
            "procfs does not describe the current PID namespace",
        ));
    }
    validate_pid_namespace(
        &std::fs::read_to_string("/proc/self/status")?,
        std::process::id(),
    )?;
    validate_mountinfo(&std::fs::read_to_string("/proc/self/mountinfo")?)
}

#[cfg(target_os = "linux")]
fn validate_pid_namespace(status: &str, current_pid: u32) -> io::Result<()> {
    let Some(namespace_pids) = status.lines().find_map(|line| line.strip_prefix("NSpid:")) else {
        // Kernels without this metadata can still prove an absent group via
        // killpg(0)/ESRCH. A zombie-only proc scan cannot establish namespace
        // completeness, so it returns an explicit unsupported confirmation.
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "NSpid metadata unavailable; cannot confirm procfs PID namespace",
        ));
    };
    let ids: Vec<u32> = namespace_pids
        .split_whitespace()
        .map(|value| {
            value
                .parse()
                .map_err(|_| io::Error::other("invalid NSpid metadata"))
        })
        .collect::<io::Result<_>>()?;
    if ids.as_slice() == [current_pid] {
        Ok(())
    } else {
        Err(io::Error::other(
            "procfs describes a parent or incompatible PID namespace",
        ))
    }
}

#[cfg(target_os = "linux")]
fn validate_mountinfo(mountinfo: &str) -> io::Result<()> {
    let mut proc_mount = false;
    for line in mountinfo.lines() {
        let (left, right) = line
            .split_once(" - ")
            .ok_or_else(|| io::Error::other("invalid process mount view"))?;
        let target = left
            .split_whitespace()
            .nth(4)
            .ok_or_else(|| io::Error::other("invalid process mount target"))?;
        if target
            .strip_prefix("/proc/")
            .and_then(|path| path.split('/').next())
            .is_some_and(|component| component.parse::<u32>().is_ok())
        {
            return Err(io::Error::other(
                "numeric process path is hidden by a subordinate mount",
            ));
        }
        if target != "/proc" {
            continue;
        }
        let mut fields = right.split_whitespace();
        let filesystem = fields.next();
        let _source = fields.next();
        let options = fields
            .next()
            .ok_or_else(|| io::Error::other("invalid process mount options"))?;
        if filesystem != Some("proc")
            || options.split(',').any(|option| {
                option
                    .strip_prefix("hidepid=")
                    .is_some_and(|mode| mode != "0" && mode != "off")
            })
        {
            return Err(io::Error::other("procfs process visibility is restricted"));
        }
        proc_mount = true;
    }
    if proc_mount {
        Ok(())
    } else {
        Err(io::Error::other("complete procfs mount was not observed"))
    }
}

#[cfg(target_os = "linux")]
fn exited(state: u8) -> bool {
    matches!(state, b'Z' | b'X' | b'x')
}

#[cfg(target_os = "linux")]
fn group_and_state(stat: &[u8]) -> io::Result<(u32, u8)> {
    // comm is parenthesized and can itself contain spaces or ')'. All fields
    // after its final ')' have the fixed proc_pid_stat(5) layout.
    let end = stat
        .iter()
        .rposition(|byte| *byte == b')')
        .ok_or_else(invalid_stat)?;
    let mut fields = stat[end + 1..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty());
    let state = fields
        .next()
        .filter(|field| field.len() == 1)
        .ok_or_else(invalid_stat)?[0];
    let _parent = fields.next().ok_or_else(invalid_stat)?;
    let group = fields.next().ok_or_else(invalid_stat)?;
    let group = std::str::from_utf8(group)
        .ok()
        .and_then(|field| field.parse().ok())
        .ok_or_else(invalid_stat)?;
    Ok((group, state))
}

#[cfg(target_os = "linux")]
fn thread_count(stat: &[u8]) -> io::Result<usize> {
    let end = stat
        .iter()
        .rposition(|byte| *byte == b')')
        .ok_or_else(invalid_stat)?;
    let threads = stat[end + 1..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty())
        .nth(17)
        .ok_or_else(invalid_stat)?;
    std::str::from_utf8(threads)
        .ok()
        .and_then(|field| field.parse::<usize>().ok())
        .filter(|threads| *threads > 0)
        .ok_or_else(invalid_stat)
}

#[cfg(target_os = "linux")]
fn invalid_stat() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid native process stat")
}

#[cfg(target_os = "macos")]
pub(super) fn group_has_live_process(group: u32) -> io::Result<bool> {
    let group =
        libc::pid_t::try_from(group).map_err(|_| io::Error::other("group is out of range"))?;
    let mut capacity = 32usize;
    loop {
        let mut pids = vec![0 as libc::pid_t; capacity];
        let bytes = i32::try_from(pids.len() * size_of::<libc::pid_t>())
            .map_err(|_| io::Error::other("group snapshot is too large"))?;
        // libproc can encode failure as an empty list. Clear/read this thread's
        // errno so a denied snapshot never becomes a false empty-group proof.
        unsafe { *libc::__error() = 0 };
        // SAFETY: the writable buffer is aligned and its exact byte size is
        // passed. libproc returns a count of pids, not a byte count.
        let count = unsafe { libc::proc_listpgrppids(group, pids.as_mut_ptr().cast(), bytes) };
        if count < 0 || count == 0 && unsafe { *libc::__error() } != 0 {
            return Err(io::Error::last_os_error());
        }
        if count as usize >= pids.len() {
            capacity = capacity
                .checked_mul(2)
                .ok_or_else(|| io::Error::other("group snapshot is too large"))?;
            continue;
        }
        for &pid in &pids[..count as usize] {
            let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
            unsafe { *libc::__error() = 0 };
            // SAFETY: buffer and flavor match proc_bsdinfo; only read after the
            // API reports that the complete structure was written.
            let read = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    info.as_mut_ptr().cast(),
                    size_of::<libc::proc_bsdinfo>() as i32,
                )
            };
            if read == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ESRCH) {
                    continue;
                }
                return Err(error);
            }
            if read != size_of::<libc::proc_bsdinfo>() as i32 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "short native process information",
                ));
            }
            let info = unsafe { info.assume_init() };
            if info.pbi_pgid == group as u32 && info.pbi_status != libc::SZOMB {
                return Ok(true);
            }
        }
        return Ok(false);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../../tests/unit/executor/process_tree/unix_processes.rs"]
mod tests;
