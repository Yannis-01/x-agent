//! 团队持久化的目录布局与会话级团队状态。
//!
//! [`TeamPaths`] 只算路径、不读写文件，唯一的例外是三个 `ensure_*` 方法与一个目录删除：
//! 契约里的 `FileSystemService` 没有建目录、删目录能力（只有 `resolve`/`stat`/`read_text`/
//! `write_text`/`list_dir`/`delete_file` 这些针对**文件**的操作），而团队目录必须有人建出
//! 来、孤儿团队目录必须有人整个删掉。因此 `std::fs` 只允许出现在 [`TeamPaths::ensure_root`]、
//! [`TeamPaths::ensure_team_dir`]、[`TeamPaths::ensure_mailbox_dir`] 与
//! [`TeamPaths::remove_team_dir`] 里——这是本 crate 仅有的**四个** `std::fs` 调用点（裁决 53；
//! 第四个是孤儿回收用的目录删除），其他地方（档案层、邮箱层、回收层、协调器）一律走契约。
//!
//! # 名字校验归协调器
//!
//! 团队名、收件人名与发送者名的规整与拒绝属于协调器（建队/派生/投递时）的职责，本类型不做
//! 运行时校验：它假定调用方给出的是**单段合法名字**，只在 `debug_assert!` 里检查。发布构建里
//! 传入非法名字会算出落在根目录之外的路径，调用方必须先校验——把校验放在这里会让"拒绝"的错误
//! 语义散落在路径工具里，而契约的错误表里没有对应的变体。
//!
//! 唯一的例外是整目录删除（[`TeamPaths::remove_team_dir`]）：它在**发布构建里同样拒绝**不是单段
//! 路径名的团队名（返回 [`std::io::ErrorKind::InvalidInput`]，不碰文件系统）。扫描结果里的团队名
//! 来自磁盘上的目录名，可能是别人写下的任何东西，而 `remove_dir_all` 的后果不可恢复——这一处
//! 不能只靠调用方的 `debug_assert!`。
//!
//! 三道名字段（团队名、收件人名、发送者名）都在本模块的路径构造函数里过同一道断言，分片路径
//! 只能由 [`TeamPaths::shard_path`] 拼出，消息箱层不再自己 `join`：这样"逃出邮箱目录"的非法
//! 发送者名在开发构建里就炸在唯一的地方，而不是散落在调用点。

use std::path::{Path, PathBuf};

use fs_contracts::{FsError, FsErrorCode};

/// 团队档案的文件名；与团队的磁盘目录一起构成 `manifest_path`。
const MANIFEST_FILE: &str = "team.json";
/// 邮箱目录名；收件人目录与发送者分片都在它下面。
const MAILBOX_DIR: &str = "mailbox";
/// 成员运行目录名：每个分屏成员的启动规格、控制期刊、租约与轮次结果都在它下面。
const MEMBERS_DIR: &str = "members";
/// 分屏成员的启动规格文件名。
const SPEC_FILE: &str = "spec.json";
/// 分屏成员的控制期刊文件名：leader 追加命令、成员宿主按游标消费。
const CONTROL_FILE: &str = "control.jsonl";
/// 分屏成员的租约文件名：成员宿主单写者、leader 只读。
const LEASE_FILE: &str = "lease.json";
/// 分屏成员的轮次结果目录名：成员宿主每轮写一份 `<round>.json`。
const OUTBOX_DIR: &str = "outbox";
/// 邮箱分片的扩展名；`<sender>.jsonl`。
pub(crate) const SHARD_EXTENSION: &str = "jsonl";

/// 团队目录布局：`{root}/<team>/team.json` 与 `{root}/<team>/mailbox/<recipient>/<sender>.jsonl`。
///
/// `root` 由装配方给出（生产为 `{config_home}/teams`），插件不读环境变量、不猜路径。路径一律
/// 按拼接得出，不做规范化：`root` 的绝对性与存在性由装配方保证（`prepare` 校验）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TeamPaths {
    /// 团队根目录；下面每个子目录是一支团队。
    root: PathBuf,
}

impl TeamPaths {
    /// 用团队根目录构造布局；不建目录、不检查存在性。
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// 返回团队根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 返回一支团队的目录：`{root}/<team>`。名字的合法性由调用方保证（见模块文档）。
    pub fn team_dir(&self, team_name: &str) -> PathBuf {
        debug_assert!(
            is_single_segment(team_name),
            "a team name must be one nonempty path segment without separators or `..`"
        );
        self.root.join(team_name)
    }

    /// 返回一支团队的档案路径：`{root}/<team>/team.json`。
    pub fn manifest_path(&self, team_name: &str) -> PathBuf {
        self.team_dir(team_name).join(MANIFEST_FILE)
    }

    /// 返回一支团队的任务历史路径：`{root}/<team>/task_history.jsonl`。
    pub fn task_history_path(&self, team_name: &str) -> PathBuf {
        self.team_dir(team_name).join("task_history.jsonl")
    }

    /// 返回一个收件人的邮箱目录：`{root}/<team>/mailbox/<recipient>`。
    ///
    /// 目录下每个 `<sender>.jsonl` 是一个发送者到该收件人的分片；分片路径请用
    /// [`TeamPaths::shard_path`] 拼，不要在这里自己 `join`（那样会绕过发送者名的断言）。
    pub fn mailbox_dir(&self, team_name: &str, recipient: &str) -> PathBuf {
        debug_assert!(
            is_single_segment(recipient),
            "a recipient name must be one nonempty path segment without separators or `..`"
        );
        self.team_dir(team_name).join(MAILBOX_DIR).join(recipient)
    }

    /// 返回一个发送者到某个收件人的分片路径：`{root}/<team>/mailbox/<recipient>/<sender>.jsonl`。
    ///
    /// 这是**唯一**允许拼分片路径的地方：团队名、收件人名与发送者名三个名字段都在这里过同一道
    /// `debug_assert`，因此"发送者名里带 `..` 就能逃出邮箱目录"这类问题在开发构建里立刻暴露，
    /// 而不是等某次发布构建才在磁盘上出现一个根目录之外的文件。发布构建仍按调用方给的名字拼，
    /// 校验责任在协调器（见模块文档）。
    pub fn shard_path(&self, team_name: &str, recipient: &str, sender: &str) -> PathBuf {
        debug_assert!(
            is_single_segment(sender),
            "a sender name must be one nonempty path segment without separators or `..`"
        );
        self.mailbox_dir(team_name, recipient)
            .join(format!("{sender}.{SHARD_EXTENSION}"))
    }

    /// 返回一个成员的运行目录：`{root}/<team>/members/<member_id>`。
    ///
    /// 分屏成员的启动规格、控制期刊、租约与轮次结果都落在这里。它与邮箱一样是**单段名字**：
    /// `member_id` 由协调器生成（UUID），不接受外部输入；这里仍过同一道 `debug_assert`，因为
    /// 该目录是跨进程写入的边界，路径错误会让成员宿主写到别人的目录里。
    pub fn member_dir(&self, team_name: &str, member_id: &str) -> PathBuf {
        debug_assert!(
            is_single_segment(member_id),
            "a member id must be one nonempty path segment without separators or `..`"
        );
        self.team_dir(team_name).join(MEMBERS_DIR).join(member_id)
    }

    /// 返回启动规格路径：`{root}/<team>/members/<member_id>/spec.json`。
    pub fn spec_path(&self, team_name: &str, member_id: &str) -> PathBuf {
        self.member_dir(team_name, member_id).join(SPEC_FILE)
    }

    /// 返回控制期刊路径：`{root}/<team>/members/<member_id>/control.jsonl`。
    ///
    /// 期刊由 leader 单写者追加、成员宿主只读消费；写成 `.jsonl` 是为了与邮箱分片共用同一种
    /// "每行一个 JSON" 的读写约定。
    pub fn control_path(&self, team_name: &str, member_id: &str) -> PathBuf {
        self.member_dir(team_name, member_id).join(CONTROL_FILE)
    }

    /// 返回租约路径：`{root}/<team>/members/<member_id>/lease.json`。
    ///
    /// 单写者是成员宿主的心跳任务，leader 只读。读方永远看到整份 JSON（临时文件 + rename
    /// 原子替换由写方负责）。
    pub fn lease_path(&self, team_name: &str, member_id: &str) -> PathBuf {
        self.member_dir(team_name, member_id).join(LEASE_FILE)
    }

    /// 返回轮次结果目录：`{root}/<team>/members/<member_id>/outbox`。
    ///
    /// 成员宿主每轮写一份 `<round>.json`，leader 读后结算并从名册外的这份事实里取摘要。
    pub fn outbox_dir(&self, team_name: &str, member_id: &str) -> PathBuf {
        self.member_dir(team_name, member_id).join(OUTBOX_DIR)
    }

    /// 建团队根目录；`std::fs` 的第一个允许点（见模块文档）。
    ///
    /// 幂等：目录已存在时返回 `Ok(())`。
    ///
    /// # 错误
    ///
    /// 原样返回 [`std::io::Error`]：调用方（装配与协调器）负责把它映射成契约错误，本层不做
    /// 翻译，因为"建不出根目录"的处置（失败装配还是降级）由调用方决定。
    pub fn ensure_root(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)
    }

    /// 建一支团队的目录；`std::fs` 的第三个允许点（前两个是根目录与收件人目录，见模块文档）。
    ///
    /// 档案层在**写入**档案之前调用它：`team.json` 所在的目录必须先存在（真实 provider 在父
    /// 目录里暂存后发布，父目录缺失就是 `NotFound`），而契约没有建目录能力。读取路径不调用它：
    /// 读一份不存在的档案本来就该得到 `TeamNotFound`，建目录会把"没有团队"变成"有一支空团队"。
    ///
    /// 幂等：目录（连同根目录）已存在时返回 `Ok(())`。
    ///
    /// # 错误
    ///
    /// 原样返回 [`std::io::Error`]，处置见 [`TeamPaths::ensure_root`]。
    pub fn ensure_team_dir(&self, team_name: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(self.team_dir(team_name))
    }

    /// 建一个收件人的邮箱目录（连同团队目录与 `mailbox` 目录）；`std::fs` 的第二个允许点。
    ///
    /// 幂等：目录已存在时返回 `Ok(())`。
    ///
    /// # 错误
    ///
    /// 原样返回 [`std::io::Error`]，处置见 [`TeamPaths::ensure_root`]。
    pub fn ensure_mailbox_dir(&self, team_name: &str, recipient: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(self.mailbox_dir(team_name, recipient))
    }

    /// 整目录删除一支团队；`std::fs` 的第四个允许点（见模块文档）。
    ///
    /// 只给孤儿回收与解散团队用：它连 `team.json`、邮箱分片与其它残留一起删掉，且不可恢复。
    /// 目录本来就不存在时返回 `Ok(())`（`NotFound` 视为已达成目标），因此重复回收是幂等的。
    ///
    /// 名字先按 `is_single_segment` 校验（**发布构建同样生效**）：路径层的其它入口只在
    /// `debug_assert!` 里检查名字，而扫描结果里的团队名来自磁盘（别人写的目录名），把它直接拼进
    /// `remove_dir_all` 会让一个带 `..` 或分隔符的名字删掉团队根目录之外的东西。名字不合法时返回
    /// [`std::io::ErrorKind::InvalidInput`]，不碰文件系统。
    ///
    /// # 错误
    ///
    /// 名字不是单段路径名时返回 `InvalidInput`；其余失败原样返回 [`std::io::Error`]。调用方
    /// （回收层）负责记诊断并继续处理其他团队，本层不做翻译，也不重试——删不掉通常意味着权限或
    /// 占用，重试不会变好。
    pub fn remove_team_dir(&self, team_name: &str) -> std::io::Result<()> {
        if !is_single_segment(team_name) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a team name must be one path segment",
            ));
        }
        match std::fs::remove_dir_all(self.team_dir(team_name)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// 判断一个名字能否作为单段路径：非空、不是 `.`、不含 `/`、`\`、`:`、`..`。
///
/// 两个用途：路径构造函数里的 `debug_assert!`，以及扫描磁盘时**跳过**别人写下的怪名字（目录名
/// 可能是任何东西，读路径不能因此 panic）。除 [`TeamPaths::remove_team_dir`] 之外，路径层在发布
/// 构建里没有"拒绝"语义，只有这条跳过规则；需要发布构建拒绝的入口（协调器的八个团队入口）自己
/// 调这里判定。
pub(crate) fn is_single_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains("..")
}

/// 判断一次目录操作失败是不是"目录不存在"：`NotFound` 与 `NotDirectory` 都算。
///
/// 只用于**列目录**的场景（团队根目录）：路径上有一层不是目录时，"没有内容"和"目录不存在"对
/// 调用方是同一件事。消息箱层不用它——那里 `NotDirectory` 是配置错误，必须报 `MailboxRead`
/// （裁决 56）。
pub(crate) fn directory_missing(error: &FsError) -> bool {
    matches!(
        error.code,
        FsErrorCode::NotFound | FsErrorCode::NotDirectory
    )
}

/// 会话级团队状态。
///
/// 本批只定义形状：由装配（`apply`）为每个 leader 会话持有一份，运行位置层与会话层分别读写
/// 两个字段。它是进程内状态，进程重启后由档案重新推导，因此不落盘、不序列化。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TeamSessionState {
    /// 运行位置是否已降级：显式请求分屏但宿主不支持时置位，同一会话后续请求不再重复尝试，
    /// 而是直接按进程内后端执行并给出一次说明。
    pub location_degraded: bool,
    /// 识别色轮转的当前位置；每次派生成员后递增，对固定色板取模。
    pub color_index: u32,
}
