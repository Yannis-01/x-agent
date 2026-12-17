//! 逐行 diff（公共前后缀裁剪 + Myers）与备份根目录解析的单元测试。
//!
//! 不变式：编辑脚本必须能分别还原出 `old` 与 `new`——退化路径也不例外，只是 hunk 更粗。

use super::*;
use crate::codeagent::file_backup::FileBackupConfig;

/// 由编辑脚本还原一侧的行：`keep_inserted` 为真是新文件一侧，否则旧文件一侧。
fn reconstruct<'a>(ops: &[Op<'a>], keep_inserted: bool) -> Vec<&'a str> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Equal(line) => Some(*line),
            Op::Insert(line) => keep_inserted.then_some(*line),
            Op::Delete(line) => (!keep_inserted).then_some(*line),
        })
        .collect()
}

/// 断言脚本能双向还原，且统计与 hunk 一致。
fn assert_script(old: &str, new: &str) {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let ops = line_ops(&old_lines, &new_lines);
    assert_eq!(reconstruct(&ops, false), old_lines, "脚本可还原旧文件");
    assert_eq!(reconstruct(&ops, true), new_lines, "脚本可还原新文件");
    let changes = build_hunks(&ops);
    let inserted = ops.iter().filter(|op| matches!(op, Op::Insert(_))).count();
    let deleted = ops.iter().filter(|op| matches!(op, Op::Delete(_))).count();
    assert_eq!(changes.insertions as usize, inserted, "新增行数与脚本一致");
    assert_eq!(changes.deletions as usize, deleted, "删除行数与脚本一致");
}

/// 生成 `count` 行互不相同的文本。
fn numbered(prefix: &str, range: std::ops::Range<usize>) -> String {
    range
        .map(|index| format!("{prefix}-{index}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 无变化时输出空 hunks（调用方不需要区分「没写」与「空」）。
#[test]
fn identical_content_has_no_changes() {
    let text = "alpha\nbeta\ngamma";
    let changes = changes_for(text, text);
    assert_eq!(changes, Changes::default());
}

/// 小文件单行改动：一个 hunk，前后各 3 行上下文。
#[test]
fn single_line_change_keeps_default_context() {
    let old = "a\nb\nc\nd\ne\nf\ng\nh";
    let new = "a\nb\nc\nX\ne\nf\ng\nh";
    let changes = changes_for(old, new);
    assert_eq!((changes.insertions, changes.deletions), (1_u32, 1_u32));
    assert_eq!(changes.hunks.len(), 1_usize);
    let hunk = &changes.hunks[0];
    assert_eq!(hunk.old_start, 1_u32, "第 4 行改动 → 上下文从第 1 行开始");
    assert_eq!(hunk.old_lines, 7_u32);
    assert_eq!(hunk.lines.first().map(String::as_str), Some(" a"));
    assert_eq!(hunk.lines.last().map(String::as_str), Some(" g"));
    assert_script(old, new);
}

/// 大文件小改动：旧实现按 `n×m` 单元格退化，这里必须给出精确 hunk。
#[test]
fn large_file_small_edit_stays_exact() {
    let old = numbered("line", 0..3_000);
    let new = numbered("line", 0..1_500) + "\nCHANGED\n" + &numbered("line", 1_501..3_000);
    let changes = changes_for(&old, &new);
    assert_eq!(
        (changes.insertions, changes.deletions),
        (1_u32, 1_u32),
        "3000 行文件改一行只算 1 增 1 删"
    );
    assert_eq!(changes.hunks.len(), 1_usize);
    assert_eq!(changes.hunks[0].old_start, 1_498_u32);
    assert!(changes.hunks[0].lines.len() <= 8, "hunk 只含改动行与上下文");
    assert_script(&old, &new);
}

/// 超出编辑距离上限的重写：整体替换该区间，但前后未改动的行仍按上下文保留。
#[test]
fn oversized_rewrite_degrades_to_replaced_region() {
    let old = numbered("line", 0..3_000);
    let mut new_lines: Vec<String> = (0..1_000).map(|index| format!("line-{index}")).collect();
    new_lines.extend((0..1_000).map(|index| format!("rewritten-{index}")));
    new_lines.extend((2_000..3_000).map(|index| format!("line-{index}")));
    let new = new_lines.join("\n");
    let changes = changes_for(&old, &new);
    assert_eq!(
        (changes.insertions, changes.deletions),
        (1_000_u32, 1_000_u32),
        "退化区间仍给出正确的增删行数"
    );
    assert_eq!(changes.hunks.len(), 1_usize, "退化成一个覆盖区间的 hunk");
    assert_eq!(changes.hunks[0].old_start, 998_u32, "前 997 行是上下文");
    assert_script(&old, &new);
}

/// 整文件重写（没有公共前后缀）同样退化为「旧行全删 + 新行全增」。
#[test]
fn full_rewrite_without_common_lines_degrades() {
    let old = numbered("old", 0..2_000);
    let new = numbered("new", 0..2_000);
    let changes = changes_for(&old, &new);
    assert_eq!(
        (changes.insertions, changes.deletions),
        (2_000_u32, 2_000_u32)
    );
    assert_eq!(changes.hunks.len(), 1_usize);
    assert_script(&old, &new);
}

/// 一侧为空：新建文件全是新增，删除文件全是删除。
#[test]
fn one_sided_content_is_all_insert_or_delete() {
    let new_file = numbered("line", 0..5);
    let created = changes_for("", &new_file);
    assert_eq!((created.insertions, created.deletions), (5_u32, 0_u32));
    let removed = changes_for(&new_file, "");
    assert_eq!((removed.insertions, removed.deletions), (0_u32, 5_u32));
    assert_script("", &new_file);
    assert_script(&new_file, "");
}

/// 退化路径在一侧为空且超限时也成立（退化后仍是全增或全删）。
#[test]
fn oversized_one_sided_content_degrades_to_single_hunk() {
    let text = numbered("line", 0..2_000);
    let created = changes_for("", &text);
    assert_eq!((created.insertions, created.deletions), (2_000_u32, 0_u32));
    assert_eq!(created.hunks.len(), 1_usize);
    assert_script("", &text);
}

/// 跨平台行尾：`lines()` 会去掉 `\r`，CRLF 与 LF 的同一内容行数一致。
#[test]
fn crlf_and_lf_have_the_same_line_counts() {
    let lf = "alpha\nbeta\ngamma";
    let crlf = "alpha\r\nbeta\r\ngamma";
    let changes = changes_for(lf, crlf);
    assert_eq!(changes, Changes::default(), "行尾差异不算改动");
    let replaced = "alpha\r\nBETA\r\ngamma";
    let changes = changes_for(crlf, replaced);
    assert_eq!((changes.insertions, changes.deletions), (1_u32, 1_u32));
}

/// 备份根目录：显式配置 > 环境变量 > `<数据目录>/file-history`。
#[test]
fn backup_root_resolution_order() {
    let _environment = crate::support::env_lock::env_lock();
    let _guard = BackupDirEnvGuard;
    // SAFETY: 用例持有 env_lock，环境变量只在本用例生命周期内被改写。
    unsafe { std::env::remove_var(FILE_HISTORY_DIR_ENV) };
    let db_path = PathBuf::from("data-dir").join("file_history.db");
    assert_eq!(
        resolve_backup_root(None, &db_path),
        PathBuf::from("data-dir").join("file-history"),
        "没有配置与环境变量时落在数据库同目录的 file-history"
    );
    assert_eq!(
        default_backup_root(&db_path),
        PathBuf::from("data-dir").join("file-history")
    );
    // SAFETY: 同上。
    unsafe { std::env::set_var(FILE_HISTORY_DIR_ENV, "  from-env  ") };
    assert_eq!(
        env_backup_root(),
        Some(PathBuf::from("from-env")),
        "环境变量首尾空白被裁掉"
    );
    assert_eq!(
        resolve_backup_root(None, &db_path),
        PathBuf::from("from-env")
    );
    assert_eq!(
        resolve_backup_root(Some(Path::new("explicit-root")), &db_path),
        PathBuf::from("explicit-root"),
        "显式配置压过环境变量"
    );
    let config = FileBackupConfig {
        db_path: Some(db_path.clone()),
        backup_root: Some(PathBuf::from("config-root")),
    };
    assert_eq!(config.resolve_backup_root(), PathBuf::from("config-root"));
    let default_config = FileBackupConfig {
        db_path: Some(db_path.clone()),
        backup_root: None,
    };
    assert_eq!(
        default_config.resolve_backup_root(),
        PathBuf::from("from-env"),
        "插件输入缺席时回落到环境变量"
    );
    // SAFETY: 同上。
    unsafe { std::env::remove_var(FILE_HISTORY_DIR_ENV) };
    assert_eq!(
        default_config.resolve_backup_root(),
        PathBuf::from("data-dir").join("file-history"),
        "环境变量也缺席时落在数据目录"
    );
}

/// 相对路径原样保留，会话目录仍是它的子路径（不解析工作目录、不改写分隔符）。
#[test]
fn relative_backup_root_keeps_session_as_child_path() {
    let session = SessionId::from("session-1");
    let directory = session_backup_dir(Path::new("relative-root"), &session);
    assert!(directory.starts_with("relative-root"), "保留相对根目录前缀");
    assert_eq!(
        directory.file_name(),
        Some(std::ffi::OsStr::new("session-1"))
    );
    assert_eq!(directory, Path::new("relative-root").join("session-1"));
}

/// Windows 反斜杠路径与目录穿越输入：根目录结构不变，会话 ID 只作为一个路径段。
#[test]
fn windows_style_root_and_traversal_session_id_stay_inside_root() {
    let root = Path::new(r"C:\Users\dev\.cac\file-history");
    let session = SessionId::from("..\\..\\evil:name");
    let directory = session_backup_dir(root, &session);
    assert_eq!(directory.parent(), Some(root), "会话目录直接挂在根目录下");
    let segment = directory
        .file_name()
        .and_then(|name| name.to_str())
        .expect("session directory keeps a utf-8 name");
    assert!(!segment.contains('/'), "会话目录名不含路径分隔符");
    assert!(!segment.contains('\\'), "会话目录名不含反斜杠");
    assert!(!segment.contains(':'), "会话目录名不含盘符分隔符");
    assert!(!segment.contains(".."), "会话目录名不含上跳片段");
}

/// 空会话 ID 落到固定目录名，避免把备份写进根目录本身。
#[test]
fn empty_session_id_uses_fixed_directory() {
    let session = SessionId::from(String::new());
    let directory = session_backup_dir(Path::new("root"), &session);
    assert_eq!(directory, Path::new("root").join("unknown-session"));
}

/// 备份名与内容 hash 的往返解析。
#[test]
fn backup_name_round_trips() {
    let hash = content_hash(b"alpha\nbeta\n");
    assert_eq!(hash.len(), 16_usize);
    let name = backup_file_name(&hash, 3_u32);
    assert_eq!(name, format!("{hash}@v3"));
    assert_eq!(backup_hash(&name), Some(hash.as_str()));
    assert_eq!(backup_version(&name), Some(3_u32));
}

/// 备份根目录环境变量的用例守卫：用例结束恢复原值，避免影响同一进制的其他用例。
struct BackupDirEnvGuard;

impl Drop for BackupDirEnvGuard {
    fn drop(&mut self) {
        // SAFETY: 用例持有 env_lock，守卫在用例结束时清除本用例设置的变量。
        unsafe { std::env::remove_var(FILE_HISTORY_DIR_ENV) };
    }
}
