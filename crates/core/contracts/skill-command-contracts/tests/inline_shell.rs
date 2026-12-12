//! 正文里的内联命令：找出命令、执行并替换为输出，以及关闭时的行为。
//!
//! 开关是整个进程共用的一份，所以用到它的测试都先取得同一把锁，结束时恢复
//! 原来的值。

use codeagent_extension_assets::Shell;
use shell_contracts::{
    ShellExecution, ShellExecutor, ShellExecutorService, ShellFuture, ShellKind, ShellOutcome,
    ShellRequest,
};
use skill_command_contracts::{InlineShell, InlineShellError, enabled, find_commands, set_enabled};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// 一个不启动进程的执行服务：记下收到的请求，按命令的内容给出结果。
#[derive(Default)]
struct FakeShell {
    requests: Mutex<Vec<(ShellKind, String, PathBuf)>>,
}

impl FakeShell {
    fn requests(&self) -> Vec<(ShellKind, String, PathBuf)> {
        self.requests.lock().unwrap().clone()
    }
}

impl ShellExecutor for FakeShell {
    fn execute(&self, request: ShellRequest) -> ShellFuture<'_> {
        Box::pin(async move {
            self.requests.lock().unwrap().push((
                request.kind,
                request.script.clone(),
                request.cwd.clone(),
            ));
            let outcome = match request.script.as_str() {
                "say hi" => outcome(0, "hi\n", ""),
                "warn" => outcome(0, "", "careful\n"),
                "boom" => outcome(1, "out\n", ""),
                "hang" => ShellOutcome {
                    timed_out: true,
                    ..outcome(0, "", "")
                },
                other => outcome(0, &format!("{other} done\n"), ""),
            };
            Ok(outcome)
        })
    }
}

fn outcome(exit_code: i32, stdout: &str, stderr: &str) -> ShellOutcome {
    ShellOutcome {
        exit_code: Some(exit_code),
        signal: None,
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
        truncated: false,
        timed_out: false,
        cancelled: false,
        execution: ShellExecution::Local,
    }
}

/// 取得锁，并把开关设成给定的值。离开作用域时释放锁，并恢复原来的值。
struct Switched {
    previous: bool,
    _lock: MutexGuard<'static, ()>,
}

fn switch(value: bool) -> Switched {
    static LOCK: Mutex<()> = Mutex::new(());
    let lock = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous = enabled();
    set_enabled(value);
    Switched {
        previous,
        _lock: lock,
    }
}

impl Drop for Switched {
    fn drop(&mut self) {
        set_enabled(self.previous);
    }
}

fn executor(shell: Arc<FakeShell>) -> InlineShell {
    let shared: Arc<dyn ShellExecutor> = shell;
    InlineShell::new(Arc::new(move || {
        Some(Arc::new(ShellExecutorService::from_shared(shared.clone())))
    }))
}

fn commands(content: &str) -> Vec<(String, bool)> {
    find_commands(content)
        .into_iter()
        .map(|command| (command.text, command.is_block))
        .collect()
}

#[test]
fn inline_commands_are_found_only_after_whitespace() {
    assert_eq!(
        commands("Run !`say hi` now"),
        [("say hi".to_owned(), false)]
    );
    assert_eq!(commands("!`say hi`"), [("say hi".to_owned(), false)]);
    assert_eq!(
        commands("Before\n```!\nsay hi\n```\nAfter"),
        [("say hi".to_owned(), true)]
    );
    assert_eq!(commands("```! say hi ```"), [("say hi".to_owned(), true)]);
    // The marker of a block need not follow whitespace.
    assert_eq!(commands("x```!say hi```"), [("say hi".to_owned(), true)]);
    // An assignment, a marker glued to other text and `$!` are not commands.
    assert_eq!(commands("PATH=!`say hi`"), []);
    assert_eq!(commands("foo!`say hi`"), []);
    assert_eq!(commands("$!`say hi`"), []);
    // Empty and unclosed commands are skipped.
    assert_eq!(commands("!`` and !`   `"), []);
    assert_eq!(commands("!`say hi"), []);
    assert_eq!(commands("```!\nsay hi"), []);
    // Commands keep their order.
    assert_eq!(
        commands("!`one` then\n```!\ntwo\n```\n!`three`"),
        [
            ("one".to_owned(), false),
            ("two".to_owned(), true),
            ("three".to_owned(), false)
        ]
    );
}

#[tokio::test]
async fn commands_run_in_order_and_are_replaced_by_their_output() {
    let _switch = switch(true);
    let shell = Arc::new(FakeShell::default());
    let content = "Hello !`say hi`\n```!\nwarn\n```\nBye 中文 🙂";
    let expanded = executor(Arc::clone(&shell))
        .expand(content, Shell::Bash, Path::new("."), Some("session-1"))
        .await
        .unwrap();
    assert_eq!(expanded, "Hello hi\n[stderr]\ncareful\nBye 中文 🙂");
    let requests = shell.requests();
    assert_eq!(
        requests
            .iter()
            .map(|(_, script, _)| script.as_str())
            .collect::<Vec<_>>(),
        ["say hi", "warn"]
    );
    assert!(
        requests
            .iter()
            .all(|(kind, _, cwd)| { *kind == ShellKind::Bash && cwd.is_absolute() })
    );
}

#[tokio::test]
async fn the_shell_of_the_frontmatter_is_used() {
    let _switch = switch(true);
    let shell = Arc::new(FakeShell::default());
    let work = std::env::temp_dir();
    executor(Arc::clone(&shell))
        .expand("!`say hi`", Shell::PowerShell, &work, None)
        .await
        .unwrap();
    let requests = shell.requests();
    assert_eq!(requests[0].0, ShellKind::PowerShell);
    assert_eq!(requests[0].2, work);
}

#[tokio::test]
async fn a_failing_command_stops_the_expansion() {
    let _switch = switch(true);
    let shell = Arc::new(FakeShell::default());
    let error = executor(Arc::clone(&shell))
        .expand("A !`boom` B", Shell::Bash, Path::new("."), None)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        InlineShellError::Failed {
            command: "boom".to_owned(),
            output: "exit code 1: out".to_owned(),
        }
    );
    let error = executor(Arc::clone(&shell))
        .expand("```!\nhang\n```", Shell::Bash, Path::new("."), None)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        InlineShellError::Failed {
            command: "hang".to_owned(),
            output: "the command timed out".to_owned(),
        }
    );
}

#[tokio::test]
async fn inline_commands_are_disabled_by_default() {
    let _switch = switch(false);
    assert!(!enabled());
    let shell = Arc::new(FakeShell::default());
    let error = executor(Arc::clone(&shell))
        .expand("A !`say hi` B", Shell::Bash, Path::new("."), None)
        .await
        .unwrap_err();
    assert_eq!(error, InlineShellError::Disabled);
    assert!(shell.requests().is_empty(), "nothing is run while disabled");
}

#[tokio::test]
async fn text_without_commands_is_returned_as_it_is() {
    let _switch = switch(false);
    let shell = Arc::new(FakeShell::default());
    let content = "Plain text with `code` and ```rust\nfn main() {}\n```.";
    let expanded = executor(Arc::clone(&shell))
        .expand(content, Shell::Bash, Path::new("."), None)
        .await
        .unwrap();
    assert_eq!(expanded, content);
    assert!(shell.requests().is_empty());
}

#[tokio::test]
async fn without_the_shell_service_nothing_is_run() {
    let _switch = switch(true);
    let error = InlineShell::new(Arc::new(|| None))
        .expand("!`say hi`", Shell::Bash, Path::new("."), None)
        .await
        .unwrap_err();
    assert_eq!(error, InlineShellError::Unavailable);
}
