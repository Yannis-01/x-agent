//! Each admitted NEW notification needs an actual signaled/gone object receipt.
//! Notification coverage is checked against the job's lifetime association count.
use super::windows;
use std::{
    collections::BTreeMap,
    io,
    os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    sync::Mutex,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
    System::{
        IO::{CreateIoCompletionPort, GetQueuedCompletionStatus},
        JobObjects::{
            JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JobObjectAssociateCompletionPortInformation, JobObjectBasicAccountingInformation,
            QueryInformationJobObject, SetInformationJobObject,
        },
        Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            WaitForSingleObject,
        },
    },
};

const NEW_PROCESS: u32 = 6; // JOB_OBJECT_MSG_NEW_PROCESS, winnt.h
const EVENT_BATCH: usize = 16;

pub(super) struct ReceiptOwner {
    port: OwnedHandle,
    ledger: Mutex<Ledger>,
}
#[derive(Default)]
struct Ledger {
    received: u64,
    proved: u64,
    last_total: Option<u64>,
    coverage_error: Option<&'static str>,
    pending: BTreeMap<u32, Member>,
    last_observation_error: Option<String>,
}
#[derive(Default)]
struct Member {
    notifications: u64,
    identity: Option<OwnedHandle>,
}
impl ReceiptOwner {
    pub(super) fn new(job: &OwnedHandle) -> io::Result<Self> {
        // SAFETY: INVALID_HANDLE_VALUE creates a fresh private completion port.
        let raw =
            unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let port = unsafe { OwnedHandle::from_raw_handle(raw) };
        let association = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: port.as_raw_handle(),
            CompletionPort: port.as_raw_handle(),
        };
        // SAFETY: matching structure/class, and both private handles remain live.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectAssociateCompletionPortInformation,
                (&association as *const JOBOBJECT_ASSOCIATE_COMPLETION_PORT).cast(),
                size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            port,
            ledger: Mutex::new(Ledger::default()),
        })
    }

    pub(super) fn retain_root(&self, child: &tokio::process::Child, pid: u32) -> io::Result<()> {
        let raw = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("root identity unavailable"))?;
        // SAFETY: borrowed only while Child owns this exact live native handle.
        let identity = unsafe { BorrowedHandle::borrow_raw(raw) }.try_clone_to_owned()?;
        self.ledger
            .lock()
            .expect("receipt owner poisoned")
            .pending
            .entry(pid)
            .or_default()
            .identity = Some(identity);
        Ok(())
    }

    pub(super) fn observe(&self, job: &OwnedHandle) -> io::Result<()> {
        let mut ledger = self.ledger.lock().expect("receipt owner poisoned");
        if let Some(detail) = ledger.coverage_error {
            return Err(io::Error::other(detail));
        }
        for _ in 0..EVENT_BATCH {
            let mut message = 0;
            let mut key = 0;
            let mut encoded_pid = std::ptr::null_mut();
            // SAFETY: these are writable outputs. The port contains only Job
            // notifications; encoded_pid is data and is never dereferenced.
            if unsafe {
                GetQueuedCompletionStatus(
                    self.port.as_raw_handle(),
                    &mut message,
                    &mut key,
                    &mut encoded_pid,
                    0,
                )
            } == 0
            {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(WAIT_TIMEOUT as i32) {
                    break;
                }
                return Err(error);
            }
            if key != self.port.as_raw_handle() as usize || message != NEW_PROCESS {
                continue;
            }
            let pid = u32::try_from(encoded_pid as usize)
                .ok()
                .filter(|pid| *pid != 0)
                .ok_or_else(|| io::Error::other("invalid Job NEW process identity"))?;
            let Some(received) = ledger.received.checked_add(1) else {
                ledger.coverage_error = Some("Job notification count overflow");
                return Err(io::Error::other("Job notification count overflow"));
            };
            ledger.received = received;
            let member = ledger.pending.entry(pid).or_default();
            let Some(notifications) = member.notifications.checked_add(1) else {
                ledger.coverage_error = Some("process incarnation count overflow");
                return Err(io::Error::other("process incarnation count overflow"));
            };
            member.notifications = notifications;
        }
        let mut proved = Vec::new();
        let mut last_error = None;
        for (&pid, member) in &mut ledger.pending {
            if member.identity.is_none() {
                // SAFETY: nonzero PID from this private Job's NEW notification.
                // It is only an observation key until actual membership is checked.
                let raw = unsafe {
                    OpenProcess(
                        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                        0,
                        pid,
                    )
                };
                if raw.is_null() {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                        // PID identity cannot be reused until the old kernel
                        // process object has been destroyed. No current object
                        // for this nonzero PID is a stronger receipt than exit.
                        proved.push(pid);
                    } else {
                        last_error = Some(format!("process {pid} identity unconfirmed: {error}"));
                    }
                    continue;
                }
                let identity = unsafe { OwnedHandle::from_raw_handle(raw) };
                if windows::member_belongs(job, identity.as_raw_handle())? {
                    member.identity = Some(identity);
                } else {
                    // The current object might be the original (now detached)
                    // or a later foreign incarnation. If already signaled,
                    // either case proves the original Job instance has exited.
                    // Never wait for, retain or terminate a live foreign object.
                    if unsafe { WaitForSingleObject(identity.as_raw_handle(), 0) } == 0 {
                        proved.push(pid);
                        continue;
                    }
                    // The old exiting object can already be detached from the
                    // Job. Non-membership alone never proves PID reincarnation.
                    last_error = Some(format!("process {pid} Job identity unconfirmed"));
                    continue;
                }
            }
            if let Some(identity) = &member.identity {
                // SAFETY: this owner retains the exact SYNCHRONIZE identity.
                match unsafe { WaitForSingleObject(identity.as_raw_handle(), 0) } {
                    0 if member.notifications != 0 => proved.push(pid),
                    0 => {} // keep root identity until its NEW coverage arrives
                    WAIT_TIMEOUT => {}
                    _ => return Err(io::Error::last_os_error()),
                }
            }
        }
        for pid in proved {
            let member = ledger
                .pending
                .remove(&pid)
                .expect("observed receipt exists");
            // Repeated NEW messages for one PID represent distinct assignments.
            // At most one incarnation can still exist with that PID; retaining
            // its object prevents another reuse. Earlier incarnations must have
            // been destroyed. Signaling the retained incarnation proves all N.
            ledger.proved = ledger
                .proved
                .checked_add(member.notifications)
                .ok_or_else(|| io::Error::other("Job proof count overflow"))?;
        }
        ledger.last_observation_error = last_error;
        Ok(())
    }

    pub(super) fn confirmed(&self, job: &OwnedHandle) -> io::Result<bool> {
        self.observe(job)?;
        let accounting = accounting(job)?;
        let mut ledger = self.ledger.lock().expect("receipt owner poisoned");
        let total = u64::from(accounting.TotalProcesses);
        if total == u64::from(u32::MAX)
            || ledger.last_total.is_some_and(|previous| total < previous)
        {
            ledger.coverage_error = Some("Job lifetime association counter exhausted or regressed");
        }
        ledger.last_total = Some(total);
        if let Some(detail) = ledger.coverage_error {
            return Err(io::Error::other(detail));
        }
        if total == 0 && accounting.ActiveProcesses == 0 {
            // Assignment can fail before user code runs. The root's separately
            // retained creation identity still needs an actual exit receipt,
            // but an empty Job cannot produce a NEW notification for it.
            ledger.pending.retain(|_, member| {
                member.notifications != 0
                    || member.identity.as_ref().is_none_or(|identity| {
                        // SAFETY: this is the retained root SYNCHRONIZE identity.
                        (unsafe { WaitForSingleObject(identity.as_raw_handle(), 0) }) != 0
                    })
            });
        }
        if ledger.received > total || ledger.proved > ledger.received {
            ledger.coverage_error =
                Some("Job notification/proof count disagrees with lifetime associations");
            return Err(io::Error::other(
                "Job notification/proof count disagrees with lifetime associations",
            ));
        }
        Ok(accounting.ActiveProcesses == 0
            && ledger.received == total
            && ledger.proved == total
            && ledger.pending.is_empty())
    }

    pub(super) fn pending_detail(&self) -> String {
        let ledger = self.ledger.lock().expect("receipt owner poisoned");
        format!(
            "Job exit confirmation incomplete: {:?} lifetime associations, {} NEW observations, {} object receipts, {} pending identities{}{}",
            ledger.last_total,
            ledger.received,
            ledger.proved,
            ledger.pending.len(),
            ledger
                .last_observation_error
                .as_ref()
                .map(|detail| format!("; {detail}"))
                .unwrap_or_default(),
            ledger
                .coverage_error
                .map(|detail| format!("; {detail}"))
                .unwrap_or_default()
        )
    }
}

fn accounting(job: &OwnedHandle) -> io::Result<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
    let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // SAFETY: initialized writable buffer of the matching information class.
    if unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicAccountingInformation,
            (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(accounting)
}

#[cfg(test)]
#[path = "../../../tests/unit/executor/process_tree/windows_receipts.rs"]
mod tests;
