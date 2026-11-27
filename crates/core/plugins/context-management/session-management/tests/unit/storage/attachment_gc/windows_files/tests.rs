//! Windows 附件文件适配器的句柄边界。

use super::*;
use std::{
    fs,
    os::windows::{ffi::OsStrExt, fs::symlink_file},
};
use windows_sys::Win32::{
    Foundation::ERROR_PRIVILEGE_NOT_HELD,
    Security::{
        ACL, ACL_REVISION, AddAccessAllowedAceEx, AddAccessDeniedAceEx, CONTAINER_INHERIT_ACE,
        CreateWellKnownSid, INHERIT_ONLY_ACE, InitializeAcl, InitializeSecurityDescriptor,
        OBJECT_INHERIT_ACE, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
        SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
        TOKEN_USER, WinWorldSid,
    },
    Storage::FileSystem::{CreateDirectoryW, FILE_ALL_ACCESS, FILE_WRITE_DATA},
    System::{
        IO::DeviceIoControl,
        Ioctl::FSCTL_SET_REPARSE_POINT,
        SystemServices::{IO_REPARSE_TAG_MOUNT_POINT, SECURITY_DESCRIPTOR_REVISION},
    },
};

fn create_directory(path: &Path, permit_everyone: bool) {
    create_directory_with_child_restrictions(path, permit_everyone, false);
}

fn create_directory_with_child_restrictions(
    path: &Path,
    permit_everyone: bool,
    deny_child_writes: bool,
) {
    let token = acl::current_user().unwrap();
    let user = unsafe { (*token.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut buffer = [0_usize; 128];
    let dacl = buffer.as_mut_ptr().cast::<ACL>();
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let descriptor_ptr = (&raw mut descriptor).cast();
    // 在创建临时目录时设置 ACL。描述符引用的令牌和 ACL 缓冲区保持到创建调用返回。
    assert_ne!(
        unsafe { InitializeAcl(dacl, size_of_val(&buffer) as u32, ACL_REVISION) },
        0
    );
    if deny_child_writes {
        assert_ne!(
            unsafe {
                AddAccessDeniedAceEx(
                    dacl,
                    ACL_REVISION,
                    OBJECT_INHERIT_ACE | INHERIT_ONLY_ACE,
                    FILE_WRITE_DATA,
                    user,
                )
            },
            0
        );
    }
    let mut everyone_buffer = [0_usize; 16];
    if permit_everyone {
        let everyone = everyone_buffer.as_mut_ptr().cast();
        let mut length = size_of_val(&everyone_buffer) as u32;
        assert_ne!(
            unsafe { CreateWellKnownSid(WinWorldSid, ptr::null_mut(), everyone, &mut length) },
            0
        );
        assert_ne!(
            unsafe {
                AddAccessAllowedAceEx(
                    dacl,
                    ACL_REVISION,
                    CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
                    FILE_ALL_ACCESS,
                    everyone,
                )
            },
            0
        );
    }
    assert_ne!(
        unsafe {
            AddAccessAllowedAceEx(
                dacl,
                ACL_REVISION,
                CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
                FILE_ALL_ACCESS,
                user,
            )
        },
        0
    );
    assert_ne!(
        unsafe { InitializeSecurityDescriptor(descriptor_ptr, SECURITY_DESCRIPTOR_REVISION) },
        0
    );
    assert_ne!(
        unsafe { SetSecurityDescriptorOwner(descriptor_ptr, user, 0) },
        0
    );
    assert_ne!(
        unsafe { SetSecurityDescriptorDacl(descriptor_ptr, 1, dacl, 0) },
        0
    );
    assert_ne!(
        unsafe {
            SetSecurityDescriptorControl(descriptor_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
        },
        0
    );
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor_ptr,
        bInheritHandle: 0,
    };
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    assert_ne!(
        unsafe { CreateDirectoryW(path.as_ptr(), &attributes) },
        0,
        "{}",
        io::Error::last_os_error()
    );
}

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    create_directory(&data, false);
    create_directory(&data.join("attachments"), false);
    (dir, data)
}

fn write_private(path: &Path, bytes: &[u8]) {
    use std::io::Write;
    let mut file = acl::create_private_file(path, 0).unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
    acl::require_private_owner(&file).unwrap();
}

#[test]
fn a_new_private_file_has_an_explicit_user_owner_and_never_replaces_an_existing_file() {
    use std::io::Write;
    let (_temporary, data) = fixture();
    let path = data.join("owned.txt");
    let mut file = acl::create_private_file(&path, 0).unwrap();
    acl::require_private_owner(&file).unwrap();
    file.write_all(b"original").unwrap();
    file.sync_all().unwrap();
    assert_eq!(
        acl::create_private_file(&path, 0).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&path).unwrap(), b"original");
    acl::require_private_owner(&file).unwrap();
}

#[test]
fn blocked_artifact_staging_cleanup_is_uncertain() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let (_temp, data) = fixture();
    let artifacts = ArtifactDirectory::open(&data).unwrap();
    let artifact_id = "a".repeat(64);
    let mut blocker = None;
    let result = artifacts.save(&artifact_id, b"staged text", || {
        let staging = fs::read_dir(data.join("artifacts"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        // 模拟读写检查工具持有独立句柄，并阻止本次暂存文件删除。
        blocker = Some(
            fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(staging)
                .unwrap(),
        );
        Err(io::Error::other("cancel before publish"))
    });
    assert!(matches!(
        result,
        Err(crate::storage::ArtifactPublicationError::Uncertain(_))
    ));
    drop(blocker);
    assert!(
        !data
            .join("artifacts")
            .join(format!("{artifact_id}.txt"))
            .exists()
    );
    assert_eq!(fs::read_dir(data.join("artifacts")).unwrap().count(), 1);
}

#[test]
fn artifact_staging_uses_regular_file_and_publish_does_not_replace() {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TEMPORARY;

    let (_temp, data) = fixture();
    let artifacts = ArtifactDirectory::open(&data).unwrap();
    let id = "e".repeat(64);
    let directory = data.join("artifacts");
    let live = directory.join(format!("{id}.txt"));
    artifacts
        .save(&id, b"complete", || {
            let entry = fs::read_dir(&directory)?.next().unwrap()?;
            assert_eq!(
                entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_TEMPORARY,
                0
            );
            assert!(!live.exists());
            Ok(())
        })
        .unwrap();
    assert_eq!(fs::read(&live).unwrap(), b"complete");
    let duplicate = artifacts.save(&id, b"replacement", || Ok(()));
    assert!(matches!(
        duplicate,
        Err(crate::storage::ArtifactPublicationError::Uncertain(_))
    ));
    assert_eq!(fs::read(&live).unwrap(), b"complete");
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
}

#[test]
fn artifact_never_publishes_a_replaced_staging_path() {
    let (_temp, data) = fixture();
    let artifacts = ArtifactDirectory::open(&data).unwrap();
    let id = "f".repeat(64);
    let directory = data.join("artifacts");
    let moved = directory.join("inspected.txt");
    let result = artifacts.save(&id, b"approved", || {
        let entry = fs::read_dir(&directory)?.next().unwrap()?;
        fs::rename(entry.path(), &moved)?;
        fs::write(entry.path(), b"another file")
    });
    assert!(matches!(
        result,
        Err(crate::storage::ArtifactPublicationError::Uncertain(_))
    ));
    assert!(!directory.join(format!("{id}.txt")).exists());
    assert_eq!(fs::read(&moved).unwrap(), b"approved");
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
}

#[test]
fn path_identity_does_not_fold_case_sensitive_directory_components() {
    assert!(same_disk_path(
        Path::new(r"c:\managed\Store"),
        Path::new(r"\\?\C:\managed\Store"),
    ));
    assert!(!same_disk_path(
        Path::new(r"C:\managed\store"),
        Path::new(r"\\?\C:\managed\Store"),
    ));
}

#[test]
fn staged_file_is_recovered_and_a_conflicting_live_file_is_preserved() {
    let (_dir, data) = fixture();
    let bytes = b"attachment interrupted during staging";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let attachments = data.join("attachments");
    let live = attachments.join(&digest);
    let staged = attachments.join(format!(".gc-{digest}"));
    write_private(&staged, bytes);
    write_private(&live, bytes);
    let files = WindowsAttachmentFiles::open(&data).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert!(live.exists());
    assert!(staged.exists());

    fs::remove_file(live).unwrap();
    files.remove_verified(&digest).unwrap();
    assert!(!staged.exists());
    files.remove_verified(&digest).unwrap();
}

#[test]
fn cancellation_after_staging_leaves_the_file_for_the_next_batch() {
    let (_dir, data) = fixture();
    let bytes = b"attachment cancelled during staging";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let attachments = data.join("attachments");
    let source = attachments.join(&digest);
    let staged = attachments.join(format!(".gc-{digest}"));
    write_private(&source, bytes);
    let files = WindowsAttachmentFiles::open(&data).unwrap();
    let error = files
        .remove_verified_until(&digest, || staged.exists())
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(!source.exists());
    assert_eq!(fs::read(&staged).unwrap(), bytes);
    files.remove_verified(&digest).unwrap();
    assert!(!staged.exists());
}

#[test]
fn artifact_preview_is_read_only_and_cleanup_rechecks_staged_content() {
    let (_dir, data) = fixture();
    assert!(ArtifactDirectory::open_existing(&data).is_err());
    assert!(!data.join("artifacts").exists());
    let artifacts = ArtifactDirectory::open(&data).unwrap();
    let id = "b".repeat(64);
    let body = b"approved proof";
    let digest = format!("{:x}", Sha256::digest(body));
    artifacts.save(&id, body, || Ok(())).unwrap();
    let live = data.join("artifacts").join(format!("{id}.txt"));
    let isolated = data.join("artifacts").join(format!(".gc-{id}.txt"));
    assert!(
        artifacts
            .remove_verified(&id, &"a".repeat(64), 64, || false)
            .is_err()
    );
    assert!(live.exists());
    let cancelled = artifacts
        .remove_verified(&id, &digest, 64, || isolated.exists())
        .unwrap_err();
    assert_eq!(cancelled.kind(), io::ErrorKind::Interrupted);
    assert!(!live.exists());
    assert_eq!(fs::read(&isolated).unwrap(), body);
    drop(artifacts);
    let resumed = ArtifactDirectory::open_existing(&data).unwrap();
    resumed.remove_verified(&id, &digest, 64, || false).unwrap();
    resumed.remove_verified(&id, &digest, 64, || false).unwrap();
    assert!(!isolated.exists());
}

#[test]
fn recovery_completes_the_database_job_when_the_file_was_already_removed() {
    const CREATED: &str = "2026-11-22T00:00:00Z";
    const ELIGIBLE: &str = "2026-11-23T00:00:00Z";
    let (_dir, data) = fixture();
    let bytes = b"attachment fixture bytes";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let target = data.join("attachments").join(&digest);
    write_private(&target, bytes);
    let database = data.join("gc-test.sqlite");
    let store = crate::storage::SqliteStore::open(&database).unwrap();
    store
        .create_workspace("w", "user", ".", "p", CREATED)
        .unwrap();
    store
        .create_session("s", "w", "p", CREATED, CREATED)
        .unwrap();
    store
        .create_attachment(
            "a",
            "user",
            &format!("attachments/{digest}"),
            &digest,
            bytes.len() as i64,
            "text/plain",
            CREATED,
        )
        .unwrap();
    store
        .add_attachment_reference("a", "s", None, None, "message", CREATED)
        .unwrap();
    store
        .remove_attachment_reference("a", "s", "message", ELIGIBLE)
        .unwrap();
    let claimed = store.claim_attachment_gc(ELIGIBLE).unwrap().unwrap();
    let files = WindowsAttachmentFiles::open(&data).unwrap();
    files.remove_verified(claimed.file_name()).unwrap();
    assert!(!target.exists());
    drop(files);
    // 模拟文件操作成功后进程退出，数据库尚未来得及提交。
    drop(store);
    let reopened = crate::storage::SqliteStore::open(&database).unwrap();
    assert_eq!(reopened.recover_attachment_gc_claims().unwrap().requeued, 1);
    let claimed_again = reopened.claim_attachment_gc(ELIGIBLE).unwrap().unwrap();
    WindowsAttachmentFiles::open(&data)
        .unwrap()
        .remove_verified(claimed_again.file_name())
        .unwrap();
    reopened
        .finish_attachment_gc(&claimed_again, ELIGIBLE)
        .unwrap();
    assert!(reopened.claim_attachment_gc(ELIGIBLE).unwrap().is_none());
    let inspection = rusqlite::Connection::open(database).unwrap();
    let (attachments, audits): (u32, u32) = inspection.query_row(
        "SELECT (SELECT COUNT(*) FROM attachments),
                (SELECT COUNT(*) FROM audit_records WHERE action = 'attachment.gc' AND decision = 'removed')",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!((attachments, audits), (0, 1));
}

#[test]
fn a_pinned_directory_and_an_open_file_cannot_be_replaced_during_a_batch() {
    let (_dir, data) = fixture();
    let bytes = b"attachment fixture bytes";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let attachments = data.join("attachments");
    let target = attachments.join(&digest);
    write_private(&target, bytes);
    let files = WindowsAttachmentFiles::open(&data).unwrap();
    assert!(fs::rename(&attachments, data.join("replaced")).is_err());

    let existing = File::open(&target).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert!(target.exists());
    drop(existing);
    files.remove_verified(&digest).unwrap();
    assert!(!target.exists());
}

#[test]
fn wrong_content_hardlinks_and_noncanonical_names_stay_in_place() {
    let (_dir, data) = fixture();
    let bytes = b"attachment fixture bytes";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let target = data.join("attachments").join(&digest);
    // Use the fixture's private parent ACL. The sibling remains outside the
    // attachment directory, and ../outside now names an existing escape target.
    let sibling = data.join("outside");
    write_private(&sibling, bytes);
    write_private(&target, b"different contents");
    let files = WindowsAttachmentFiles::open(data).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"different contents");
    fs::remove_file(&target).unwrap();
    fs::hard_link(&sibling, &target).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert!(files.remove_verified("../outside").is_err());
    assert!(files.remove_verified(&digest.to_uppercase()).is_err());
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert_eq!(fs::read(&sibling).unwrap(), bytes);
}

#[test]
fn directories_granting_access_to_everyone_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    create_directory(&data, true);
    create_directory(&data.join("attachments"), false);
    assert!(
        matches!(WindowsAttachmentFiles::open(&data), Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
    );

    let data = dir.path().join("private-root");
    create_directory(&data, false);
    create_directory(&data.join("attachments"), true);
    assert!(
        matches!(WindowsAttachmentFiles::open(&data), Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
    );
}

#[test]
fn a_matching_file_with_extended_access_is_preserved() {
    let (dir, data) = fixture();
    let public = dir.path().join("public");
    create_directory(&public, true);
    let bytes = b"attachment with an extended ACL";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let source = public.join("source");
    let target = data.join("attachments").join(&digest);
    fs::write(&source, bytes).unwrap();
    // 同一卷的文件移动保留原权限，不能借安全父目录获得信任。
    fs::rename(&source, &target).unwrap();
    let files = WindowsAttachmentFiles::open(data).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert_eq!(fs::read(target).unwrap(), bytes);
}

#[test]
fn artifact_rejects_broad_root_and_file_acl_even_with_matching_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let public = dir.path().join("public");
    create_directory(&public, true);
    assert!(
        matches!(ArtifactDirectory::open(&public), Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
    );

    let data = dir.path().join("private");
    create_private_managed_directory(&data).unwrap();
    let files = ArtifactDirectory::open(&data).unwrap();
    let bytes = b"matching artifact data";
    let id = "a".repeat(64);
    let digest = format!("{:x}", Sha256::digest(bytes));
    let source = public.join("source");
    let target = data.join("artifacts").join(format!("{id}.txt"));
    fs::write(&source, bytes).unwrap();
    fs::rename(&source, &target).unwrap();
    assert!(
        matches!(files.matches(&id, &digest, 16 * 1024), Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
    );
    assert_eq!(fs::read(target).unwrap(), bytes);
}

#[test]
fn attachment_symlink_does_not_delete_a_matching_file_outside_the_directory() {
    let (_dir, data) = fixture();
    let bytes = b"attachment fixture bytes";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let target = data.join("attachments").join(&digest);
    let outside = data.join("outside");
    write_private(&outside, bytes);
    if let Err(error) = symlink_file(&outside, &target) {
        // Windows 未授予创建符号链接的权限时，其余目录和句柄防护仍由独立用例验证。
        assert_eq!(error.raw_os_error(), Some(ERROR_PRIVILEGE_NOT_HELD as i32));
        eprintln!("当前 Windows 帐户无法创建文件符号链接，本次未验证该路径");
        return;
    }
    let files = WindowsAttachmentFiles::open(data).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert!(fs::symlink_metadata(target).unwrap().is_symlink());
    assert_eq!(fs::read(outside).unwrap(), bytes);
}

#[test]
fn attachment_junction_is_rejected_before_opening_external_files() {
    let (_dir, data) = fixture();
    let outside = data.join("outside");
    let attachments = data.join("attachments");
    create_directory(&outside, false);
    let marker = outside.join("marker");
    fs::write(&marker, b"outside").unwrap();
    let handle = OpenOptions::new()
        .access_mode(FILE_WRITE_DATA)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&attachments)
        .unwrap();
    let mut substitute: Vec<u16> = r"\??\".encode_utf16().collect();
    substitute.extend(outside.as_os_str().encode_wide());
    let substitute_bytes = u16::try_from(substitute.len() * 2).unwrap();
    // Mount-point 数据依次保存 tag、数据长度、路径偏移和长度，以及两条零结尾路径。
    // 目录联接无需符号链接创建权限，可在受限账户下验证重解析点拒绝路径。
    let mut reparse = Vec::new();
    reparse.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    for field in [
        8 + substitute_bytes + 4,
        0,
        0,
        substitute_bytes,
        substitute_bytes + 2,
        0,
    ] {
        reparse.extend(field.to_le_bytes());
    }
    for word in substitute.into_iter().chain([0, 0]) {
        reparse.extend(word.to_le_bytes());
    }
    let mut written = 0;
    assert_ne!(
        unsafe {
            DeviceIoControl(
                handle.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                reparse.as_ptr().cast(),
                reparse.len() as u32,
                ptr::null_mut(),
                0,
                &mut written,
                ptr::null_mut(),
            )
        },
        0,
        "{}",
        io::Error::last_os_error()
    );
    drop(handle);
    assert!(attachments.join("marker").exists());
    assert!(WindowsAttachmentFiles::open(&data).is_err());
    assert_eq!(fs::read(marker).unwrap(), b"outside");
    fs::remove_dir(attachments).unwrap();
}

#[test]
fn publishing_a_new_file_preserves_inherited_child_write_denials() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("restricted");
    create_directory_with_child_restrictions(&directory, false, true);
    let path = directory.join("artifact");
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::{ERROR_SUCCESS, LocalFree},
        Security::{
            ACCESS_DENIED_ACE, ACE_HEADER,
            Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
            DACL_SECURITY_INFORMATION, GetAce, INHERITED_ACE,
        },
    };
    let file = acl::create_private_file(&path, 0)
        .expect("file creation must reach the inherited ACL assertion");
    acl::require_private_owner(&file).unwrap();
    let mut dacl = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    assert_eq!(
        unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            )
        },
        ERROR_SUCCESS
    );
    assert!(!dacl.is_null());
    let mut inherited_deny = false;
    for index in 0..unsafe { (*dacl).AceCount } {
        let mut ace = ptr::null_mut();
        assert_ne!(unsafe { GetAce(dacl, u32::from(index), &mut ace) }, 0);
        let header = unsafe { &*ace.cast::<ACE_HEADER>() };
        if header.AceType == 1 && u32::from(header.AceFlags) & INHERITED_ACE != 0 {
            let deny = unsafe { &*ace.cast::<ACCESS_DENIED_ACE>() };
            inherited_deny |= deny.Mask & FILE_WRITE_DATA != 0;
        }
    }
    unsafe {
        LocalFree(descriptor);
    }
    assert!(
        inherited_deny,
        "the newly created file must retain the inherited write-deny ACE"
    );
    drop(file);
    assert_eq!(
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
}
