//! Linux-only exit observations for a private process group.
//!
//! PTRACE_EVENT_EXIT pauses one owned fixture descendant before actual death.
//! It does not change provider code, suppress SIGKILL, or install a subreaper.
#![cfg(target_os = "linux")]

#[path = "support/host.rs"]
mod host_support;
use core_contracts::CancellationToken;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessExecutor, SubprocessOutputMode, SubprocessSpec,
    SubprocessStdin,
};

#[derive(Clone, Debug)]
struct Member {
    pid: i32,
    ppid: i32,
    pgid: i32,
    starttime: u64,
    state: char,
}

fn member(pid: i32) -> io::Result<Member> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let (_, fields) = stat
        .rsplit_once(')')
        .ok_or_else(|| io::Error::other("/proc stat has no comm terminator"))?;
    let fields: Vec<_> = fields.split_whitespace().collect();
    let parse = |index: usize| -> io::Result<i32> {
        fields
            .get(index)
            .ok_or_else(|| io::Error::other("/proc stat is incomplete"))?
            .parse()
            .map_err(io::Error::other)
    };
    Ok(Member {
        pid,
        state: fields
            .first()
            .and_then(|value| value.chars().next())
            .ok_or_else(|| io::Error::other("/proc stat has no state"))?,
        ppid: parse(1)?,
        pgid: parse(2)?,
        starttime: fields
            .get(19)
            .ok_or_else(|| io::Error::other("/proc stat has no starttime"))?
            .parse()
            .map_err(io::Error::other)?,
    })
}

fn group_members(pgid: i32) -> io::Result<Vec<Member>> {
    let mut members = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        match member(pid) {
            Ok(value) if value.pgid == pgid => members.push(value),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    members.sort_by_key(|value| value.pid);
    Ok(members)
}

fn snapshot(phase: &str, pgid: i32) -> Vec<Member> {
    let members = group_members(pgid).expect("inspect every accessible process in this guest");
    println!(
        "UNIX_RECEIPT_GROUP phase={phase} pgid={pgid} count={}",
        members.len()
    );
    for value in &members {
        println!(
            "UNIX_RECEIPT_MEMBER phase={phase} pid={} ppid={} pgid={} starttime={} state={}",
            value.pid, value.ppid, value.pgid, value.starttime, value.state
        );
    }
    members
}

#[test]
fn exit_receipt_root_fixture() {
    let Some(ready) = std::env::var_os("CODEAGENT_EXIT_RECEIPT_READY") else {
        return;
    };
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "exit_receipt_descendant_fixture", "--nocapture"])
        .env("CODEAGENT_EXIT_RECEIPT_DESCENDANT", ready)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    drop(child);
    thread::sleep(Duration::from_secs(30));
}

#[test]
fn exit_receipt_descendant_fixture() {
    let Some(ready) = std::env::var_os("CODEAGENT_EXIT_RECEIPT_DESCENDANT") else {
        return;
    };
    // SAFETY: change only this isolated fixture process, so the provider must
    // exercise its actual SIGKILL path after the grace period.
    unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    let value = member(std::process::id().try_into().unwrap()).unwrap();
    let ready = PathBuf::from(ready);
    let staging = ready.with_extension("pending");
    fs::write(
        &staging,
        format!("{} {} {}", value.pid, value.pgid, value.starttime),
    )
    .unwrap();
    fs::rename(staging, ready).unwrap();
    thread::sleep(Duration::from_secs(30));
}

struct FixtureRange(Member);

impl Drop for FixtureRange {
    fn drop(&mut self) {
        if let Ok(current) = member(self.0.pid)
            && current.starttime == self.0.starttime
            && current.pgid == self.0.pgid
        {
            // SAFETY: only kill the still-identical member's private fixture
            // group. Never infer identity from a recycled numeric root PID.
            unsafe { libc::kill(-current.pgid, libc::SIGKILL) };
        }
    }
}

fn ptrace(request: libc::c_int, pid: i32, data: usize) -> io::Result<()> {
    // SAFETY: the tracer operates only on the handshake-identified descendant.
    // The caller runs every ptrace request on the same dedicated OS thread.
    let result = unsafe {
        libc::ptrace(
            request,
            pid,
            std::ptr::null_mut::<libc::c_void>(),
            data as *mut libc::c_void,
        )
    };
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn trace_exit(
    expected: Member,
    attached: mpsc::Sender<Result<(), String>>,
    release: mpsc::Receiver<()>,
) -> Result<(), String> {
    let attach = ptrace(
        libc::PTRACE_SEIZE,
        expected.pid,
        libc::PTRACE_O_TRACEEXIT as usize,
    );
    attached
        .send(attach.as_ref().map(|_| ()).map_err(ToString::to_string))
        .unwrap();
    attach.map_err(|error| error.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut observed_exit_stop = false;
    loop {
        let mut status = 0;
        // SAFETY: wait only for this dedicated thread's traced fixture PID.
        let waited =
            unsafe { libc::waitpid(expected.pid, &mut status, libc::WNOHANG | libc::__WALL) };
        if waited == -1 {
            return Err(format!("waitpid: {}", io::Error::last_os_error()));
        }
        if waited == expected.pid {
            if libc::WIFEXITED(status) || libc::WIFSIGNALED(status) {
                println!(
                    "UNIX_RECEIPT_TRACEE_FINAL pid={} wait_status={status} exit_stop={observed_exit_stop}",
                    expected.pid
                );
                return if observed_exit_stop {
                    Ok(())
                } else {
                    Err("kernel produced no TRACEEXIT stop".into())
                };
            }
            if libc::WIFSTOPPED(status) {
                let event = status >> 16;
                if event == libc::PTRACE_EVENT_EXIT {
                    observed_exit_stop = true;
                    let held = member(expected.pid).map_err(|error| error.to_string())?;
                    if held.starttime != expected.starttime || held.pgid != expected.pgid {
                        return Err("fixture identity changed before exit stop".into());
                    }
                    println!(
                        "UNIX_RECEIPT_EXIT_STOP pid={} starttime={} pgid={} state={} wait_status={status}",
                        held.pid, held.starttime, held.pgid, held.state
                    );
                    // A bounded watchdog also releases the tracee if the test
                    // panics or a corrected provider waits for actual exit.
                    let released = release.recv_timeout(Duration::from_millis(800)).is_ok();
                    println!(
                        "UNIX_RECEIPT_TRACE_CONT pid={} explicit_release={released}",
                        expected.pid
                    );
                    ptrace(libc::PTRACE_CONT, expected.pid, 0)
                        .map_err(|error| error.to_string())?;
                } else {
                    // Preserve signal delivery, including ignored SIGTERM;
                    // this observer must not manufacture a suppressed kill.
                    let signal = if event == 0 {
                        libc::WSTOPSIG(status) as usize
                    } else {
                        0
                    };
                    ptrace(libc::PTRACE_CONT, expected.pid, signal)
                        .map_err(|error| error.to_string())?;
                }
            }
        }
        if Instant::now() >= deadline {
            return Err("tracer did not observe final exit within five seconds".into());
        }
        thread::sleep(Duration::from_millis(1));
    }
}

async fn ready_member(path: &Path) -> Member {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(value) = fs::read_to_string(path) {
                let fields: Vec<_> = value.split_whitespace().collect();
                if fields.len() == 3 {
                    let value = member(fields[0].parse().unwrap()).unwrap();
                    assert_eq!(value.pgid, fields[1].parse::<i32>().unwrap());
                    assert_eq!(value.starttime, fields[2].parse::<u64>().unwrap());
                    return value;
                }
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("private descendant must complete its identity handshake")
}

async fn observe_receipt(terminate: bool) {
    let host = host_support::host(1);
    let directory = tempfile::tempdir().unwrap();
    let ready = directory.path().join("descendant");
    let cancellation = CancellationToken::new();
    let request = SubprocessSpec {
        program: std::env::current_exe().unwrap(),
        args: ["--exact", "exit_receipt_root_fixture", "--nocapture"]
            .map(Into::into)
            .to_vec(),
        cwd: directory.path().to_path_buf(),
        env: SubprocessEnvironment::from([(
            "CODEAGENT_EXIT_RECEIPT_READY".into(),
            Some(ready.as_os_str().to_os_string()),
        )]),
        stdin: SubprocessStdin::Ignore,
        stdout: SubprocessOutputMode::Inherit,
        stderr: SubprocessOutputMode::Inherit,
        merge_output: false,
        termination_grace: Duration::from_millis(20),
        cancellation: cancellation.clone(),
        on_output: None,
    };
    let handle = host.executor().spawn(request).unwrap();
    let descendant = ready_member(&ready).await;
    let _range = FixtureRange(descendant.clone());
    assert_eq!(
        descendant.ppid, descendant.pgid,
        "root owns a new private PG"
    );
    let before = snapshot("before", descendant.pgid);
    assert!(before.iter().any(|value| value.pid == descendant.pid));
    let (attached_tx, attached_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let identity = descendant.clone();
    let tracer = thread::spawn(move || trace_exit(identity, attached_tx, release_rx));
    attached_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .expect("attach only this descendant");
    let operation = if terminate {
        "terminate"
    } else {
        "wait-after-cancel"
    };
    let receipt = tokio::time::timeout(Duration::from_secs(3), async {
        if terminate {
            handle.terminate().await.map(|_| ())
        } else {
            cancellation.cancel();
            handle.wait().await.map(|_| ())
        }
    })
    .await;
    let returned = Instant::now();
    let at_receipt = snapshot(operation, descendant.pgid);
    println!(
        "UNIX_RECEIPT_RETURN operation={operation} receipt={receipt:?} observation_us={}",
        returned.elapsed().as_micros()
    );
    let _ = release_tx.send(());
    tracer
        .join()
        .expect("tracer thread")
        .expect("tracee was continued and final exit observed");
    let live: Vec<_> = at_receipt
        .iter()
        .filter(|value| !matches!(value.state, 'Z' | 'X' | 'x'))
        .collect();
    assert!(receipt.expect("receipt must be bounded").is_ok());
    assert!(
        live.is_empty(),
        "successful {operation} returned before private group exited: {live:?}; initial descendant={descendant:?}"
    );
}

#[tokio::test]
async fn terminate_receipt_waits_for_every_private_group_member_to_exit() {
    observe_receipt(true).await;
}

#[tokio::test]
async fn cancelled_wait_receipt_waits_for_every_private_group_member_to_exit() {
    observe_receipt(false).await;
}
