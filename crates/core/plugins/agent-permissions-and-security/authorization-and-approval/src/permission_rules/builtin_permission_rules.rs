//! 内置安全规则：按设计稿的类别和范围展开成具体规则，避免手工抄录遗漏。
use permission_approval_contracts::{permission::DecisionVote, permission_rules::*};
use serde_json::json;

const BASH: &str = "Bash";
const POWERSHELL: &str = "PowerShell";
const RECURSE_FORCE: [&str; 2] = ["-Recurse -Force", "-Force -Recurse"];
const LINUX_SYSTEM_DIRS: [&str; 14] = [
    "/bin", "/sbin", "/etc", "/home", "/root", "/usr", "/var", "/tmp", "/dev", "/proc", "/sys",
    "/boot", "/lib", "/lib64",
];
const POWERSHELL_DELETE_ALIASES: [&str; 5] = ["del", "erase", "ri", "rd", "rmdir"];

/// 内置规则使用的匹配器 ID：按工具的 command 字段做内容匹配。
pub const COMMAND_MATCHER_ID: &str = "command_content";

struct Builder {
    rules: Vec<RuleSpec>,
    serial: usize,
}
impl Builder {
    fn push(&mut self, tool: &str, pattern: String, behavior: DecisionVote) {
        // 序号只在构造常量时递增，数量由常量列表决定。
        self.serial = self.serial.saturating_add(1);
        self.rules.push(RuleSpec {
            id: format!("builtin/{tool}/{}", self.serial),
            matcher_id: COMMAND_MATCHER_ID.into(),
            behavior,
            parameters: json!({ "tool": tool, "pattern": pattern }),
            source: PermissionRuleSource::Builtin,
        });
    }
    fn extend(
        &mut self,
        tool: &str,
        behavior: DecisionVote,
        patterns: impl IntoIterator<Item = String>,
    ) {
        for pattern in patterns {
            self.push(tool, pattern, behavior);
        }
    }
}

/// 识别命令位置 cmd 调用的匹配器 ID。
pub const CMD_MATCHER_ID: &str = "command_invokes_cmd";

/// 生成全部内置拒绝规则和内置询问规则。
/// 其中包括命令位置的 `cmd` 调用（含多层嵌套），通过语法分析识别。
pub fn builtin_permission_rules() -> Vec<RuleSpec> {
    let mut builder = Builder {
        rules: Vec::new(),
        serial: 0,
    };
    // 命令位置的 cmd 调用：Bash 和 PowerShell 都按内置拒绝处理。
    for tool in [BASH, POWERSHELL] {
        builder.serial = builder.serial.saturating_add(1);
        builder.rules.push(RuleSpec {
            id: format!("builtin/{tool}/{}", builder.serial),
            matcher_id: CMD_MATCHER_ID.into(),
            behavior: DecisionVote::Deny,
            parameters: json!({ "tool": tool }),
            source: PermissionRuleSource::Builtin,
        });
    }
    let deny = DecisionVote::Deny;
    let ask = DecisionVote::Ask;

    // Bash：递归删除根目录、家目录、Linux 系统目录、Windows 盘符根目录。
    builder.extend(
        BASH,
        deny,
        ["rm -rf /", "rm -rf ~", "rm -rf ~/*", "rm -rf ~/"]
            .into_iter()
            .map(str::to_owned),
    );
    builder.extend(
        BASH,
        deny,
        LINUX_SYSTEM_DIRS
            .into_iter()
            .map(|dir| format!("rm -rf {dir}")),
    );
    let drives = (b'c'..=b'z').map(|letter| format!("rm -rf /{}/", char::from(letter)));
    builder.extend(BASH, deny, drives);
    builder.push(BASH, "rm -rf *:/".into(), deny);

    // PowerShell：递归删除根目录、家目录、Linux 系统目录、Windows 盘符根目录（两种参数顺序）。
    for order in RECURSE_FORCE {
        builder.extend(
            POWERSHELL,
            deny,
            ["/", "/*", "~", "~/*"]
                .into_iter()
                .map(|target| format!("Remove-Item {order} {target}")),
        );
        builder.extend(
            POWERSHELL,
            deny,
            LINUX_SYSTEM_DIRS
                .into_iter()
                .map(|dir| format!("Remove-Item {order} {dir}")),
        );
        builder.push(POWERSHELL, format!("Remove-Item {order} *:\\"), deny);
    }

    // Bash：风险命令，可被用户的内容级允许规则覆盖。
    builder.extend(
        BASH,
        ask,
        [
            "rm -rf *",
            "rm -fr *",
            "rm -r *",
            "rm --recursive *",
            "fdisk *",
            "parted *",
            "sfdisk *",
            "gdisk *",
            "pvcreate *",
            "vgcreate *",
            "lvcreate *",
            "lvremove *",
            "vgremove *",
            "pvremove *",
            "mount *",
            "swapoff *",
            "mkswap *",
            "umount *",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    // PowerShell：风险命令。
    builder.extend(
        POWERSHELL,
        ask,
        [
            "rmdir /s *",
            "rmdir /S *",
            "rd /s *",
            "rd /S *",
            "diskpart *",
            "format *",
            "Format-Volume *",
            "Clear-Disk *",
            "Initialize-Disk *",
            "Remove-Item -Recurse *",
            "Remove-Item -Force -Recurse *",
            "Remove-Item -Recurse -Force *",
            "Remove-Item -r *",
            "Remove-Item -rf *",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    for alias in POWERSHELL_DELETE_ALIASES {
        builder.extend(
            POWERSHELL,
            ask,
            [
                format!("{alias} -Recurse *"),
                format!("{alias} -r *"),
                format!("{alias} -rf *"),
            ],
        );
    }
    builder.rules
}
