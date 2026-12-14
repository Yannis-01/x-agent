//! Bash definition for the explicitly background-disabled foreground assembly.
use crate::foreground::ShellForegroundOptions;
use cordis_plugin_sdk::GenerationCancellation;
use serde_json::Value;
use shell_contracts::{ShellExecutorService, ShellKind};
use std::sync::Arc;
use tool_execution_contracts::{
    ToolCapability, ToolDefinition, ToolInputRewriteRegistration, ToolRuntimeError,
};
pub const BASH_TOOL_NAME: &str = "Bash";
pub const BASH_DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const BASH_MAX_TIMEOUT_MS: u64 = 600_000;

const INTRO: &str = concat!(
    "Run a shell command and return its output.\n\n",
    "Note: if you use `cd`, the working directory resets to the session root after each command. ",
    "Shell state (variables, functions) is reset each time. ",
    "The shell is started with --noprofile --norc, so nothing from the user's profile is loaded.\n\n",
    "This tool should NOT be used to run `find`, `grep`, `cat`, `head`, `tail`, `sed`, `awk`, or `echo` ",
    "- unless explicitly instructed or after confirming no dedicated tool can handle the task. ",
    "Use Read for file reading, Edit for file modification, Write for file creation, ",
    "Glob for file location, and Grep for content search instead.\n\n",
    "Do NOT assume scripting runtimes (Python, Node, Perl, Ruby, etc.) are installed on the user's machine. ",
    "For reading or processing plain-text files (markdown, source code, configs, logs), prefer the Read tool ",
    "as it has no runtime dependency. If you must use Bash for text processing, prefer POSIX shell builtins ",
    "(cat, grep, sed, awk) over invoking a scripting runtime, unless you have already confirmed the runtime ",
    "is available in this session (for example via a prior successful `python --version` call).\n\n",
);

const GUIDANCE: &str = concat!(
    "When multiple commands are needed: chain dependent commands with && in a single call; ",
    "use ; when sequential execution is needed but earlier success doesn't matter. ",
    "Do not separate commands with newlines (newlines are fine inside quoted strings).\n\n",
    "Avoid unnecessary sleep: no sleep between commands that can run immediately; ",
    "diagnose the root cause instead of retrying in a sleep loop; ",
    "if polling an external process is necessary, use a check command rather than sleeping first; ",
    "keep unavoidable sleeps short (1-5 seconds).\n\n",
    "Confirm the parent directory exists before creating new files or directories. ",
    "Wrap paths containing spaces in double quotes. ",
    "Prefer absolute paths over cd to maintain a consistent working directory.\n\n",
);

const BACKGROUND: &str = concat!(
    "## Background execution\n",
    "Commands can be run asynchronously via `run_in_background`. Use it only when the result isn't ",
    "needed immediately and a completion notification is acceptable - no polling or output inspection ",
    "is needed. Omit the trailing `&` when this parameter is set.\n",
    "Processes started with a bare trailing `&` are NOT managed: they are terminated at the end of the ",
    "current agent turn. For a server or watcher that must outlive one command, use `run_in_background` ",
    "(or a tmux session) instead - never a bare `&`.\n\n",
);

const GIT_INVARIANTS: &str = concat!(
    "## Git invariants\n",
    "- Git config must NEVER be modified.\n",
    "- Destructive git commands (push --force, reset --hard, checkout ., restore ., clean -f, branch -D) ",
    "must NEVER be run unless explicitly requested. Force-push to main/master must NEVER be run; ",
    "warn the user if they request it.\n",
    "- Hooks (--no-verify, --no-gpg-sign, etc.) must NEVER be skipped unless explicitly requested. ",
    "If a hook fails, fix the underlying issue and create a NEW commit - do NOT amend, ",
    "since the failed commit did not happen.\n",
    "- Stage specific files by name, not `git add -A` or `git add .`, which risk including sensitive ",
    "files (.env, credentials) or large binaries.\n",
    "- Commits must NEVER be created unless explicitly asked for by the user.\n",
    "- git commands with the `-i` flag (rebase -i, add -i) require interactive input and must never be used. ",
    "The `--no-edit` flag is not valid for git rebase.\n",
    "- Commit messages must be passed via a HEREDOC to ensure good formatting:\n\n",
    "git commit -m \"$(cat <<'EOF'\n",
    "  Commit message here.\n",
    "  EOF\n",
    "  )\"\n\n",
);

const NESTED_SHELL: &str = concat!(
    "## Nested shell safety\n",
    "- AVOID `cmd.exe` (`cmd /c`, `cmd /k`). The PowerShell and Bash tools cover all of cmd.exe's ",
    "capabilities - there is no scenario that requires cmd. cmd's escaping (^) and variable syntax ",
    "(%VAR%) are incompatible with both PowerShell and bash, and nesting cmd inside them produces ",
    "commands whose actual behavior cannot be statically predicted.\n",
    "- Use native equivalents instead of `cmd /c`:\n",
    "  - rm -rf          instead of  cmd /c rmdir /s /q\n",
    "  - ls / cd          instead of  cmd /c dir / cd\n",
    "  - test -d          instead of  cmd /c if exist\n",
    "- Do NOT nest interpreters (`bash -c \"powershell ...\"`, `bash -c \"cmd /c ...\"`, ",
    "`powershell -Command \"cmd /c ...\"`). Each shell has its own escaping rules (bash backslash, ",
    "PowerShell backtick, cmd ^); nesting them mixes these rules so the inner string is parsed by a ",
    "different shell than the one that quoted it, and the actual command may differ from what you intended.\n",
    "- For **irreversible operations** (rm -rf, rmdir /s /q, del /f, Remove-Item -Recurse -Force, format, ",
    "diskpart, > overwrite, database DROP/DELETE/TRUNCATE), NEVER nest interpreters. The escaping mismatch ",
    "on irreversible operations cannot be rolled back.",
);

fn minutes(ms: u64) -> u64 {
    ms / 60_000
}

/// Built from the same constants the parser enforces, so the advertised
/// limits cannot drift from the real ones.
pub(crate) fn description(background_available: bool) -> String {
    let mut text = String::from(INTRO);
    text.push_str(&format!(
        "An optional timeout can be specified (up to {}ms / {} minutes). By default, commands time out after {}ms ({} minutes).\n\n",
        BASH_MAX_TIMEOUT_MS,
        minutes(BASH_MAX_TIMEOUT_MS),
        BASH_DEFAULT_TIMEOUT_MS,
        minutes(BASH_DEFAULT_TIMEOUT_MS)
    ));
    text.push_str(GUIDANCE);
    if background_available {
        text.push_str(BACKGROUND);
    }
    text.push_str(GIT_INVARIANTS);
    text.push_str(NESTED_SHELL);
    text
}
pub(crate) fn prepare(background_available: bool, value: Value) -> Result<Value, ToolRuntimeError> {
    crate::foreground::prepare(ShellKind::Bash, background_available, value)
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
        (ShellKind::Bash, description(jobs.is_some())),
        options,
        shell,
        jobs,
        generation,
        capabilities,
        rewrite,
    )
}
