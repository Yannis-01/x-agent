//! PowerShell definition for the explicitly background-disabled foreground assembly.
use crate::foreground::ShellForegroundOptions;
use cordis_plugin_sdk::GenerationCancellation;
use serde_json::Value;
use shell_contracts::{ShellExecutorService, ShellKind};
use std::sync::Arc;
use tool_execution_contracts::{
    ToolCapability, ToolDefinition, ToolInputRewriteRegistration, ToolRuntimeError,
};
pub const POWERSHELL_TOOL_NAME: &str = "PowerShell";
pub const POWERSHELL_DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const POWERSHELL_MAX_TIMEOUT_MS: u64 = 600_000;

/// Which interpreter the host selected. The model's training data covers
/// both editions, so without this the prompt cannot give syntax guidance the
/// selected interpreter actually accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerShellEdition {
    /// `pwsh.exe`: PowerShell 7 or newer.
    Core,
    /// `powershell.exe`: Windows PowerShell 5.1.
    Desktop,
    /// The host did not say; guidance stays compatible with 5.1.
    Unknown,
}

impl PowerShellEdition {
    /// Mirrors the CLI detection rule: the binary name decides, nothing is spawned.
    pub fn from_executable(executable: &std::ffi::OsStr) -> Self {
        let base = std::path::Path::new(executable)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.to_ascii_lowercase());
        match base.as_deref() {
            Some("pwsh") => Self::Core,
            Some("powershell") => Self::Desktop,
            _ => Self::Unknown,
        }
    }
}

const INTRO: &str = concat!(
    "Run a PowerShell command and return its output.\n\n",
    "Note: if you use `cd`, the working directory resets to the session root after each command. ",
    "Shell state (variables, functions) is reset each time. ",
    "The shell is started with -NoProfile -NonInteractive.\n\n",
    "This tool should NOT be used for file operations - dedicated Glob/Grep/Read/Edit/Write tools ",
    "are preferred over `Get-ChildItem`, `Select-String`, `Get-Content`, `Set-Content`, or `Out-File`.\n\n",
);

fn minutes(ms: u64) -> u64 {
    ms / 60_000
}

fn edition_section(edition: PowerShellEdition) -> &'static str {
    match edition {
        PowerShellEdition::Core => concat!(
            "## PowerShell edition: PowerShell 7+ (pwsh)\n",
            "- `&&` and `||` ARE available and behave like bash. Use `cmd1 && cmd2` when cmd2 should only run if cmd1 succeeds.\n",
            "- Ternary (`$cond ? a : b`), null-coalescing (`??`), and null-conditional (`?.`) are available.\n",
            "- Default file encoding is UTF-8 without BOM.\n\n",
        ),
        PowerShellEdition::Desktop => concat!(
            "## PowerShell edition: Windows PowerShell 5.1\n",
            "- `&&` and `||` are NOT available - use `A; if ($?) { B }`. For unconditional chaining: `A; B`.\n",
            "- Ternary (`?:`), null-coalescing (`??`), and null-conditional (`?.`) are NOT available. Use `if/else` and `$null -eq` checks.\n",
            "- `2>&1` on native executables should be avoided - it wraps each stderr line in an ErrorRecord and sets `$?` to `$false` even on exit code 0.\n",
            "- Default file encoding is UTF-16 LE (with BOM). Use `-Encoding utf8` for files other tools will read.\n",
            "- `ConvertFrom-Json` returns a PSCustomObject, not a hashtable. `-AsHashtable` is not available.\n\n",
        ),
        PowerShellEdition::Unknown => concat!(
            "## PowerShell edition: unknown - assume 5.1 for compatibility\n",
            "- `&&`, `||`, ternary `?:`, null-coalescing `??`, or null-conditional `?.` must NOT be used - they produce parser errors on 5.1.\n",
            "- Conditional chaining: `A; if ($?) { B }`. Unconditional: `A; B`.\n\n",
        ),
    }
}

const RESTRICTIONS: &str = concat!(
    "## Interactive restrictions\n",
    "This tool runs with `-NonInteractive`. `Read-Host`, `Get-Credential`, `Out-GridView`, ",
    "`$Host.UI.PromptForChoice`, and `pause` must NEVER be used. Destructive cmdlets (`Remove-Item`, ",
    "`Stop-Process`, etc.) may prompt - add `-Confirm:$false` when the action is intended. ",
    "`-Force` for read-only/hidden items.\n\n",
    "## Here-string syntax\n",
    "Pass multiline strings (commit messages, file content) to native executables via single-quoted ",
    "here-string (`@'...'@`) so PowerShell does not expand `$` or backticks. The closing `'@` MUST be at ",
    "column 0 on its own line - indenting it is a parse error. Prefer `@'...'@` (literal) over `@\"...\"@` ",
    "(interpolated) unless variable expansion is needed. Use `--%` stop-parsing token for arguments ",
    "containing `-` or `@`.\n\n",
);

const GIT_INVARIANTS: &str = concat!(
    "## Git invariants\n",
    "- Interactive flags (`-i`, e.g. `git rebase -i`, `git add -i`) are not supported in this environment.\n",
    "- Commit or push only when the user asks.\n",
    "- Prefer new commits over amending. Never skip hooks (`--no-verify`) unless explicitly asked.\n",
    "- Destructive operations (`push --force`, `reset --hard`, `checkout --`) require explicit user request.\n\n",
);

const NESTED_SHELL: &str = concat!(
    "## Nested shell safety\n",
    "- AVOID `cmd.exe` (`cmd /c`, `cmd /k`). The PowerShell and Bash tools cover all of cmd.exe's ",
    "capabilities - there is no scenario that requires cmd. cmd's escaping (^) and variable syntax ",
    "(%VAR%) are incompatible with both PowerShell and bash, and nesting cmd inside them produces ",
    "commands whose actual behavior cannot be statically predicted.\n",
    "- Use native equivalents instead of `cmd /c`:\n",
    "  - Remove-Item -Recurse -Force   instead of  cmd /c rmdir /s /q\n",
    "  - Get-ChildItem                 instead of  cmd /c dir\n",
    "  - Set-Location                  instead of  cmd /c cd\n",
    "  - Test-Path                     instead of  cmd /c if exist\n",
    "- Do NOT nest interpreters (`powershell -Command \"cmd /c ...\"`, `bash -c \"powershell ...\"`, ",
    "`cmd /c \"powershell ...\"`). Each shell has its own escaping rules (PowerShell backtick, cmd ^, ",
    "bash backslash); nesting them mixes these rules so the inner string is parsed by a different shell ",
    "than the one that quoted it, and the actual command may differ from what you intended.\n",
    "- For **irreversible operations** (rm -rf, rmdir /s /q, del /f, Remove-Item -Recurse -Force, format, ",
    "diskpart, > overwrite, database DROP/DELETE/TRUNCATE), NEVER nest interpreters. The escaping mismatch ",
    "on irreversible operations cannot be rolled back.",
);

/// Built from the same constants the parser enforces, so the advertised
/// limits cannot drift from the real ones.
pub(crate) fn description(edition: PowerShellEdition, output_limit_bytes: usize) -> String {
    let mut text = String::from(INTRO);
    text.push_str(&format!(
        "An optional timeout can be specified (up to {}ms / {} minutes). By default, commands time out after {}ms ({} minutes). Output exceeding {} bytes is truncated.\n\n",
        POWERSHELL_MAX_TIMEOUT_MS,
        minutes(POWERSHELL_MAX_TIMEOUT_MS),
        POWERSHELL_DEFAULT_TIMEOUT_MS,
        minutes(POWERSHELL_DEFAULT_TIMEOUT_MS),
        output_limit_bytes,
    ));
    text.push_str(edition_section(edition));
    text.push_str(RESTRICTIONS);
    text.push_str(GIT_INVARIANTS);
    text.push_str(NESTED_SHELL);
    text
}
pub(crate) fn prepare(background_available: bool, value: Value) -> Result<Value, ToolRuntimeError> {
    crate::foreground::prepare(ShellKind::PowerShell, background_available, value)
}
pub(crate) fn definition(
    options: Arc<ShellForegroundOptions>,
    shell: Arc<ShellExecutorService>,
    jobs: Option<Arc<dyn task_jobs_contracts::TaskJobs>>,
    generation: GenerationCancellation,
    capabilities: Vec<ToolCapability>,
    rewrite: ToolInputRewriteRegistration,
) -> Result<ToolDefinition, ToolRuntimeError> {
    crate::foreground::definition(
        (
            ShellKind::PowerShell,
            description(options.powershell_edition, options.output_limit_bytes.get()),
        ),
        options,
        shell,
        jobs,
        generation,
        capabilities,
        rewrite,
    )
}

#[cfg(test)]
#[path = "../tests/unit/powershell.rs"]
mod tests;
