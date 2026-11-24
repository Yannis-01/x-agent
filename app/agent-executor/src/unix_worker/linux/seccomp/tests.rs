//! 校验 bwrap 所接收的经典 BPF 字节和分支。

use super::*;

fn evaluate(arch: u32, number: libc::c_long, argument: u32) -> u32 {
    let program = filter().unwrap();
    let (instructions, trailing) = program.as_chunks::<8>();
    assert!(trailing.is_empty());
    let mut accumulator = 0;
    let mut pc = 0;
    loop {
        let instruction = instructions[pc];
        let operation = u16::from_ne_bytes(instruction[..2].try_into().unwrap());
        let value = u32::from_ne_bytes(instruction[4..].try_into().unwrap());
        let branch = |condition| usize::from(instruction[if condition { 2 } else { 3 }]);
        pc += 1;
        match operation {
            LOAD_WORD => {
                accumulator = match value {
                    ARCH => arch,
                    NR => number as u32,
                    ARG0_LOW => argument,
                    _ => panic!("unexpected seccomp field"),
                };
            }
            EQUAL => pc += branch(accumulator == value),
            BIT_SET => pc += branch(accumulator & value != 0),
            RETURN => return value,
            _ => panic!("unexpected BPF operation"),
        }
    }
}

#[test]
fn filter_allows_only_unix_sockets_and_thread_clone() {
    let arch = NATIVE_ARCH.unwrap();
    assert_eq!(
        evaluate(arch, libc::SYS_socket, libc::AF_UNIX as u32),
        ALLOW
    );
    assert_eq!(
        evaluate(arch, libc::SYS_socket, libc::AF_INET as u32),
        DENIED
    );
    assert_eq!(
        evaluate(arch, libc::SYS_socketpair, libc::AF_INET6 as u32),
        DENIED
    );
    assert_eq!(
        evaluate(arch, libc::SYS_clone, libc::CLONE_THREAD as u32),
        ALLOW
    );
    assert_eq!(
        evaluate(arch, libc::SYS_clone, libc::SIGCHLD as u32),
        DENIED
    );
    assert_eq!(evaluate(arch, libc::SYS_clone3, 0), NOT_IMPLEMENTED);
    assert_eq!(evaluate(arch, libc::SYS_read, 0), ALLOW);
    assert_eq!(evaluate(arch, libc::SYS_setns, 0), DENIED);
    assert_eq!(evaluate(arch, libc::SYS_io_uring_setup, 0), DENIED);
    assert_eq!(evaluate(0, libc::SYS_read, 0), KILL_PROCESS);
    assert_eq!(evaluate(arch, X32_SYSCALL_BIT.into(), 0), DENIED);
}
