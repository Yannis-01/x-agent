//! 附件定时清理从本机服务的正常运行入口触发。

use super::*;
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, path::Path, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn serving_a_writable_database_processes_due_attachment_gc() {
    let (_temporary, data, database, target) = fixture(false);
    let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let observer = rusqlite::Connection::open(&database).unwrap();
    assert!(
        observe_cleanup(service, &observer).await,
        "后台任务未完成到期附件清理"
    );
    assert_eq!(completed_audits(&observer), 1);
    assert!(!target.exists());
}

#[tokio::test]
async fn first_batch_retries_recovery_after_a_transient_startup_failure() {
    let (_temporary, data, database, target) = fixture(false);
    let store = SqliteStore::open(&database).unwrap();
    let now = store.current_utc_timestamp().unwrap();
    assert!(store.claim_attachment_gc(&now).unwrap().is_some());
    drop(store);
    let observer = rusqlite::Connection::open(&database).unwrap();
    observer
        .execute_batch(
            "CREATE TRIGGER block_attachment_recovery BEFORE UPDATE OF state ON attachment_gc_jobs
         WHEN OLD.state = 'Claimed' AND NEW.state = 'Pending'
         BEGIN SELECT RAISE(ABORT, 'transient attachment recovery error'); END;",
        )
        .unwrap();
    let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let claim_state: String = observer
        .query_row("SELECT state FROM attachment_gc_jobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(claim_state, "Claimed");
    assert!(target.exists());

    observer
        .execute_batch("DROP TRIGGER block_attachment_recovery;")
        .unwrap();
    assert!(
        observe_cleanup(service, &observer).await,
        "定时清理没有重试启动阶段失败的认领恢复"
    );
    assert_eq!(completed_audits(&observer), 1);
    assert!(!target.exists());
}

async fn observe_cleanup(service: LocalService, observer: &rusqlite::Connection) -> bool {
    assert!(
        service.device_credentials().is_some(),
        "测试服务应处于可写状态"
    );
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let observed = tokio::time::timeout(Duration::from_secs(4), wait_for_removal(observer)).await;
    let _ = stop.send(());
    running.await.unwrap().unwrap();
    observed.is_ok()
}

#[tokio::test]
async fn diagnostic_maintenance_does_not_process_attachment_gc() {
    let (_temporary, data, database, target) = fixture(true);
    let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    assert!(service.device_credentials().is_none(), "无效快照应触发维护");
    service
        .serve_until(tokio::time::sleep(Duration::from_millis(250)))
        .await
        .unwrap();

    assert!(target.is_file());
    let observer = rusqlite::Connection::open(database).unwrap();
    assert_eq!(completed_audits(&observer), 0);
}

#[tokio::test]
async fn due_attachment_waits_for_operator_maintenance_exit() {
    use codeagent_plugin_session_management::storage::{
        OperatorMaintenanceAction, OperatorMaintenanceCommand,
    };

    let (_temporary, data, database, target) = fixture(false);
    let store = SqliteStore::open(&database).unwrap();
    let digest = "1".repeat(64);
    let now = store.current_utc_timestamp().unwrap();
    assert!(store.claim_attachment_gc(&now).unwrap().is_some());
    // 在后台首个检查前持久化人工维护，让启动直接处于停写阶段。
    let entering = store
        .begin_operator_maintenance(OperatorMaintenanceCommand {
            request_id: "enter-for-gc",
            idempotency_key: "enter-for-gc",
            expected_revision: 0,
            action: OperatorMaintenanceAction::Enter,
            token_digest: &digest,
        })
        .unwrap();
    store
        .complete_operator_maintenance(entering.revision)
        .unwrap();
    drop(store);
    let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let observer = rusqlite::Connection::open(database).unwrap();
    let claim_state: String = observer
        .query_row("SELECT state FROM attachment_gc_jobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(claim_state, "Claimed", "维护重启不能提前重排中断的认领");
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    assert!(
        tokio::time::timeout(Duration::from_millis(500), wait_for_removal(&observer))
            .await
            .is_err()
    );
    assert!(target.is_file());

    let mut exit = serde_json::json!({"request_id":"exit-for-gc", "idempotency_key":"exit-for-gc", "expected_revision":1});
    let preview = post_exit(address, &exit).await;
    assert!(preview.starts_with("HTTP/1.1 202"), "{preview}");
    let preview: serde_json::Value =
        serde_json::from_str(preview.split_once("\r\n\r\n").unwrap().1).unwrap();
    exit["confirmation_token"] = preview["confirmation_token"].clone();
    let exited = post_exit(address, &exit).await;
    assert!(exited.starts_with("HTTP/1.1 200"), "{exited}");
    // 空转 60 秒前必须处理退出时已经到期的批次。
    tokio::time::timeout(Duration::from_secs(4), wait_for_removal(&observer))
        .await
        .unwrap();
    assert_eq!(completed_audits(&observer), 1);
    assert!(!target.exists());
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

async fn wait_for_removal(observer: &rusqlite::Connection) {
    while completed_audits(observer) == 0 {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn post_exit(address: SocketAddr, command: &serde_json::Value) -> String {
    let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
    let body = command.to_string();
    let request = format!(
        "POST /api/v1/admin/maintenance/exit HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer launcher\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    connection.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        connection.read_to_string(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    response
}

fn fixture(
    maintenance: bool,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    const CREATED: &str = "2000-01-01T00:00:00Z";
    let temporary = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let root = temporary.path().canonicalize().unwrap();
    #[cfg(windows)]
    let root = temporary.path();
    let data = root.join("data");
    private_directory(&data);
    private_directory(&data.join("attachments"));
    #[cfg(windows)]
    if let Err(error) =
        codeagent_plugin_session_management::storage::WindowsAttachmentFiles::open(&data)
    {
        panic!("测试目录必须由当前用户私有: {error}");
    }
    fs::create_dir(data.join("db")).unwrap();
    let database = data.join("db/codeagent.sqlite");
    let contents = b"scheduled attachment fixture";
    let digest = format!("{:x}", Sha256::digest(contents));
    let reference = format!("attachments/{digest}");
    let target = data.join(&reference);
    write_fixture_attachment(&target, contents);
    #[cfg(windows)]
    codeagent_plugin_session_management::storage::WindowsAttachmentFiles::open(&data)
        .unwrap()
        .read_verified(&digest, contents.len())
        .expect("测试附件从创建起就必须具有当前用户所有权和私有 ACL");
    {
        let store = SqliteStore::open(&database).unwrap();
        store
            .create_workspace(
                "w",
                "owner",
                "../../crates/core/runtime/bootstrap",
                "p",
                CREATED,
            )
            .unwrap();
        store
            .create_session("s", "w", "p", CREATED, CREATED)
            .unwrap();
        store
            .create_attachment(
                "a",
                "owner",
                &reference,
                &digest,
                contents.len() as i64,
                "text/plain",
                CREATED,
            )
            .unwrap();
        store
            .add_attachment_reference("a", "s", None, None, "message", CREATED)
            .unwrap();
        store
            .remove_attachment_reference("a", "s", "message", CREATED)
            .unwrap();
        if maintenance {
            store
                .save_snapshot(
                    "invalid",
                    "s",
                    0,
                    "{}",
                    "digest",
                    "unsupported-version",
                    CREATED,
                )
                .unwrap();
        }
    }

    (temporary, data, database, target)
}

fn completed_audits(observer: &rusqlite::Connection) -> u32 {
    observer.query_row(
        "SELECT COUNT(*) FROM audit_records WHERE action = 'attachment.gc' AND decision = 'removed'",
        [],
        |row| row.get(0),
    ).unwrap()
}

#[cfg(unix)]
fn private_directory(path: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

#[cfg(windows)]
fn private_directory(path: &Path) {
    private_entry(path, None);
}

#[cfg(unix)]
fn write_fixture_attachment(path: &Path, contents: &[u8]) {
    fs::write(path, contents).unwrap();
}

#[cfg(windows)]
fn write_fixture_attachment(path: &Path, contents: &[u8]) {
    private_entry(path, Some(contents));
}

#[cfg(windows)]
fn private_entry(path: &Path, contents: Option<&[u8]>) {
    use std::{
        io::{self, Write},
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    // 同一进程令牌的 User SID 同时用于所有者和私有 ACL。
    let mut token_handle = ptr::null_mut();
    assert_ne!(
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_handle) },
        0
    );
    let token = unsafe { OwnedHandle::from_raw_handle(token_handle) };
    let mut needed = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    assert!((needed as usize) >= size_of::<TOKEN_USER>());
    let mut buffer = vec![0_usize; (needed as usize).div_ceil(size_of::<usize>())];
    assert_ne!(
        unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        },
        0
    );
    let user = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut sid = ptr::null_mut();
    assert_ne!(unsafe { ConvertSidToStringSidW(user, &mut sid) }, 0);
    let sid_text = unsafe {
        let length = (0..128)
            .position(|i| *sid.add(i) == 0)
            .expect("Windows SID 最大长度");
        String::from_utf16_lossy(std::slice::from_raw_parts(sid, length))
    };
    unsafe { LocalFree(sid.cast()) };
    let inheritance = if contents.is_none() { "OICI" } else { "" };
    let sddl: Vec<u16> = format!("O:{sid_text}D:P(A;{inheritance};FA;;;{sid_text})")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut descriptor = ptr::null_mut();
    // 提权令牌的默认文件所有者可能是 Administrators，创建时显式绑定当前用户。
    assert_ne!(
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        },
        0
    );
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let absolute = std::path::absolute(path).unwrap();
    let units: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let extended_prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    let unc_prefix: Vec<u16> = r"\\".encode_utf16().collect();
    let mut path = if units.starts_with(&extended_prefix) {
        units
    } else if units.starts_with(&unc_prefix) {
        r"\\?\UNC\"
            .encode_utf16()
            .chain(units.into_iter().skip(2))
            .collect()
    } else {
        extended_prefix.into_iter().chain(units).collect()
    };
    path.push(0);
    if let Some(contents) = contents {
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        let error = io::Error::last_os_error();
        unsafe { LocalFree(descriptor) };
        assert_ne!(handle, INVALID_HANDLE_VALUE, "{error}");
        let mut file = unsafe { fs::File::from_raw_handle(handle) };
        file.write_all(contents).unwrap();
    } else {
        let result = unsafe { CreateDirectoryW(path.as_ptr(), &attributes) };
        let error = io::Error::last_os_error();
        unsafe { LocalFree(descriptor) };
        assert_ne!(result, 0, "{error}");
    }
}
