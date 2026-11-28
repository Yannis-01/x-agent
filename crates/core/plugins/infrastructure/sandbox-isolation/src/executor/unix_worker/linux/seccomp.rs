//! Worker 原生系统调用约束。bwrap 在进入命名空间后加载这些规则。

use std::io;

const LOAD_WORD: u16 = 0x20;
const EQUAL: u16 = 0x15;
const BIT_SET: u16 = 0x45;
const RETURN: u16 = 0x06;
const NR: u32 = 0;
const ARCH: u32 = 4;
const ARG0_LOW: u32 = 16;
const X32_SYSCALL_BIT: u32 = 0x40000000;
const KILL_PROCESS: u32 = 0x80000000;
const ALLOW: u32 = 0x7fff0000;
const ERRNO: u32 = 0x00050000;
const DENIED: u32 = ERRNO | (libc::EPERM as u32);
const NOT_IMPLEMENTED: u32 = ERRNO | (libc::ENOSYS as u32);

#[cfg(target_arch = "x86_64")]
const NATIVE_ARCH: Option<u32> = Some(0xc000003e);
#[cfg(target_arch = "aarch64")]
const NATIVE_ARCH: Option<u32> = Some(0xc00000b7);
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const NATIVE_ARCH: Option<u32> = None;

pub(super) fn filter() -> io::Result<Vec<u8>> {
    let arch = NATIVE_ARCH.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Worker seccomp architecture is unsupported",
        )
    })?;
    let mut program = Program(Vec::new());
    program.emit(LOAD_WORD, 0, 0, ARCH);
    program.emit(EQUAL, 1, 0, arch);
    program.emit(RETURN, 0, 0, KILL_PROCESS);
    program.emit(LOAD_WORD, 0, 0, NR);
    program.emit(BIT_SET, 0, 1, X32_SYSCALL_BIT);
    program.emit(RETURN, 0, 0, DENIED);
    #[cfg(target_arch = "x86_64")]
    for syscall in [libc::SYS_fork, libc::SYS_vfork] {
        program.reject(syscall, DENIED);
    }
    for syscall in [
        libc::SYS_bpf,
        libc::SYS_io_uring_setup,
        libc::SYS_perf_event_open,
        libc::SYS_pidfd_getfd,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_ptrace,
        libc::SYS_setns,
        libc::SYS_unshare,
        libc::SYS_userfaultfd,
    ] {
        program.reject(syscall, DENIED);
    }
    // clone3 的指针参数无法供经典 BPF 安全访问。ENOSYS 允许 libc 以 clone 创建线程。
    program.reject(libc::SYS_clone3, NOT_IMPLEMENTED);
    program.arg_guard(libc::SYS_clone, BIT_SET, libc::CLONE_THREAD as u32);
    program.arg_guard(libc::SYS_socket, EQUAL, libc::AF_UNIX as u32);
    program.arg_guard(libc::SYS_socketpair, EQUAL, libc::AF_UNIX as u32);
    program.emit(RETURN, 0, 0, ALLOW);
    Ok(program.0)
}

struct Program(Vec<u8>);

impl Program {
    fn emit(&mut self, operation: u16, yes: u8, no: u8, value: u32) {
        self.0.extend(operation.to_ne_bytes());
        self.0.extend([yes, no]);
        self.0.extend(value.to_ne_bytes());
    }

    fn reject(&mut self, syscall: libc::c_long, result: u32) {
        self.emit(EQUAL, 0, 1, syscall as u32);
        self.emit(RETURN, 0, 0, result);
    }

    fn arg_guard(&mut self, syscall: libc::c_long, op: u16, value: u32) {
        self.emit(EQUAL, 0, 3, syscall as u32);
        self.emit(LOAD_WORD, 0, 0, ARG0_LOW);
        self.emit(op, 1, 0, value);
        self.emit(RETURN, 0, 0, DENIED);
        self.emit(LOAD_WORD, 0, 0, NR);
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/executor/unix_worker/linux/seccomp/tests.rs"]
mod tests;
