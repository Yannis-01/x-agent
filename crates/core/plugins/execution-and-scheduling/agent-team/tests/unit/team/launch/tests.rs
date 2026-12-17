//! 分屏命令构造与执行：argv 逐项相等、转义、后端不匹配，以及启动器经子进程入口取回 pane。
//!
//! 命令构造是纯函数，转义用例直接断言字符串；执行用例用记录型 `SubprocessExecutor` 替身，
//! 不真的启动 tmux / iTerm2。入口见 `src/team/launch.rs` 里的 `#[cfg(test)] #[path]`。

use std::ffi::OsStr;
use std::sync::Mutex;

use subprocess_contracts::{
    CapturedStream, SubprocessError, SubprocessFuture, SubprocessHandle, SubprocessOutcome,
};

use super::*;

/// 一份 tmux 启动规格；用例按需改后端与形态。
fn tmux_spec() -> LaunchSpec {
    LaunchSpec {
        backend: RuntimeBackend::Tmux,
        external_tmux: false,
        team_name: "alpha".to_owned(),
        member_name: "scout".to_owned(),
        cwd: PathBuf::from("/work/project"),
        program: PathBuf::from("/opt/bin/codeagent"),
        args: vec![
            "--team-member".to_owned(),
            "/data/teams/alpha/members/m1/spec.json".to_owned(),
        ],
    }
}

#[test]
fn an_inside_tmux_split_passes_every_argument_through_argv() {
    let argv = tmux_argv(&tmux_spec()).expect("tmux spec");

    assert_eq!(
        argv,
        vec![
            "split-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-c",
            "/work/project",
            "--",
            "/opt/bin/codeagent",
            "--team-member",
            "/data/teams/alpha/members/m1/spec.json",
        ]
    );
}

#[test]
fn an_external_tmux_session_gets_a_sanitized_name() {
    let spec = LaunchSpec {
        external_tmux: true,
        member_name: "scout 1; rm -rf /".to_owned(),
        ..tmux_spec()
    };
    let argv = tmux_argv(&spec).expect("tmux spec");

    assert_eq!(argv[0], "new-session");
    assert_eq!(argv[5], "-s");
    assert_eq!(argv[6], "codeagent-alpha-scout-1--rm--rf--");
    // `-c` 与程序仍按 argv 原样传递：名字被过滤，不改变命令结构。
    assert_eq!(argv[7], "-c");
    assert_eq!(argv[9], "--");
}

#[test]
fn the_session_name_is_bounded_and_never_empty() {
    let spec = LaunchSpec {
        team_name: "x".repeat(200),
        member_name: "y".repeat(200),
        ..tmux_spec()
    };
    let name = tmux_session_name(&spec);
    assert!(name.len() <= 64, "session names must stay bounded");
    assert!(name.starts_with("codeagent-"));

    let empty = LaunchSpec {
        team_name: String::new(),
        member_name: String::new(),
        ..tmux_spec()
    };
    assert_eq!(tmux_session_name(&empty), "codeagent-member");
}

#[test]
fn a_tmux_launcher_rejects_a_non_tmux_spec() {
    let spec = LaunchSpec {
        backend: RuntimeBackend::Iterm2,
        ..tmux_spec()
    };
    let error = tmux_argv(&spec).expect_err("wrong backend");
    assert_eq!(error.code(), "internal");
}

#[test]
fn shell_quoting_keeps_single_quotes_inside_one_argument() {
    assert_eq!(shell_quote("plain"), "'plain'");
    assert_eq!(shell_quote("a b"), "'a b'");
    assert_eq!(shell_quote("it's"), "'it'\\''s'");
    assert_eq!(shell_quote(""), "''");
    assert_eq!(shell_quote("$HOME; rm -rf /"), "'$HOME; rm -rf /'");
}

#[test]
fn the_iterm2_script_has_both_escaping_layers() {
    let spec = LaunchSpec {
        backend: RuntimeBackend::Iterm2,
        cwd: PathBuf::from("/work/it's a dir"),
        member_name: "scout\"quoted".to_owned(),
        args: vec!["--spec".to_owned(), "/tmp/spec.json".to_owned()],
        ..tmux_spec()
    };
    let script = iterm2_script(&spec).expect("iTerm2 spec");

    assert!(script.starts_with("tell application \"iTerm2\""));
    assert!(script.contains("split vertically with default profile command"));
    // POSIX 层：目录里的单引号被写成 `'\''`；AppleScript 层：引号被反斜杠转义。
    assert!(script.contains("/work/it'\\\\''s a dir"), "{script}");
    assert!(!script.contains("scout\"quoted"));
}

#[test]
fn apple_script_escaping_replaces_control_characters() {
    assert_eq!(escape_applescript("a\\b\"c"), "a\\\\b\\\"c");
    assert_eq!(escape_applescript("a\nb\tc"), "a b c");
}

#[test]
fn an_iterm2_launcher_rejects_a_non_iterm2_spec() {
    let error = iterm2_script(&tmux_spec()).expect_err("wrong backend");
    assert_eq!(error.code(), "internal");
}

/// 记录调用的子进程入口：解析成固定路径、spawn 时记下参数并返回固定标准输出。
struct RecordingExecutor {
    /// 每次 spawn 的 `(program, args, cwd)`。
    calls: Mutex<Vec<(PathBuf, Vec<String>, PathBuf)>>,
    /// 子进程的标准输出（tmux 形态里是 pane 标识）。
    stdout: String,
    /// 是否让子进程以非零状态退出。
    fails: bool,
}

impl RecordingExecutor {
    /// 记录一次调用并返回固定结果的替身。
    fn new(stdout: &str, fails: bool) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            stdout: stdout.to_owned(),
            fails,
        }
    }
}

impl SubprocessExecutor for RecordingExecutor {
    fn resolve_executable<'a>(
        &'a self,
        command: &'a OsStr,
        _env: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        Box::pin(async move { Ok(PathBuf::from("/usr/bin").join(command)) })
    }

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        let args = spec
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        self.calls.lock().expect("recording executor lock").push((
            spec.program.clone(),
            args,
            spec.cwd.clone(),
        ));
        Ok(Arc::new(Finished {
            stdout: self.stdout.clone(),
            exit_code: if self.fails { 1 } else { 0 },
        }))
    }
}

/// 立刻以固定状态结束的子进程句柄。
struct Finished {
    /// 标准输出文本。
    stdout: String,
    /// 退出码。
    exit_code: i32,
}

impl SubprocessHandle for Finished {
    fn wait(&self) -> SubprocessFuture<'_, SubprocessOutcome> {
        Box::pin(async move {
            Ok(SubprocessOutcome {
                exit_code: Some(self.exit_code),
                signal: None,
                stdout: CapturedStream {
                    bytes: self.stdout.as_bytes().to_vec(),
                    truncated: false,
                    total_bytes: self.stdout.len() as u64,
                },
                stderr: CapturedStream::default(),
            })
        })
    }

    fn terminate(&self) -> SubprocessFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn the_launcher_reads_the_pane_id_from_tmux_stdout() {
    let executor = Arc::new(RecordingExecutor::new("%7\n", false));
    let launcher = SubprocessPaneLauncher::new(executor.clone());

    let pane = launcher.launch(&tmux_spec()).await.expect("the pane opens");

    assert_eq!(pane.backend, RuntimeBackend::Tmux);
    assert_eq!(pane.pane_id.as_deref(), Some("%7"));
    let calls = executor.calls.lock().expect("recording executor lock");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, PathBuf::from("/usr/bin/tmux"));
    assert_eq!(calls[0].1, tmux_argv(&tmux_spec()).expect("tmux argv"));
    assert_eq!(calls[0].2, PathBuf::from("/work/project"));
}

#[tokio::test]
async fn a_non_zero_exit_is_a_runtime_error() {
    let executor = Arc::new(RecordingExecutor::new("", true));
    let launcher = SubprocessPaneLauncher::new(executor);

    let error = launcher
        .launch(&tmux_spec())
        .await
        .expect_err("a failed tmux command must fail the launch");

    assert_eq!(error.code(), "runtime");
}

#[tokio::test]
async fn the_iterm2_launcher_runs_osascript_and_has_no_pane_id() {
    let executor = Arc::new(RecordingExecutor::new("", false));
    let launcher = SubprocessPaneLauncher::new(executor.clone());
    let spec = LaunchSpec {
        backend: RuntimeBackend::Iterm2,
        ..tmux_spec()
    };

    let pane = launcher.launch(&spec).await.expect("the split opens");

    assert_eq!(pane.backend, RuntimeBackend::Iterm2);
    assert_eq!(pane.pane_id, None);
    let calls = executor.calls.lock().expect("recording executor lock");
    assert_eq!(calls[0].0, PathBuf::from("/usr/bin/osascript"));
    assert_eq!(calls[0].1[0], "-e");
    assert!(calls[0].1[1].contains("iTerm2"));
}

#[tokio::test]
async fn closing_a_pane_without_an_id_is_a_no_op() {
    let executor = Arc::new(RecordingExecutor::new("", false));
    let launcher = SubprocessPaneLauncher::new(executor.clone());
    let pane = LaunchedPane {
        backend: RuntimeBackend::Iterm2,
        pane_id: None,
        cwd: PathBuf::from("/work/project"),
    };

    launcher.close(&pane).await.expect("nothing to close");
    assert!(executor.calls.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn closing_a_tmux_pane_uses_kill_pane() {
    let executor = Arc::new(RecordingExecutor::new("", false));
    let launcher = SubprocessPaneLauncher::new(executor.clone());
    let pane = LaunchedPane {
        backend: RuntimeBackend::Tmux,
        pane_id: Some("%9".to_owned()),
        cwd: PathBuf::from("/work/project"),
    };

    launcher.close(&pane).await.expect("kill-pane runs");
    let calls = executor.calls.lock().expect("recording executor lock");
    assert_eq!(calls[0].0, PathBuf::from("/usr/bin/tmux"));
    assert_eq!(calls[0].1, vec!["kill-pane", "-t", "%9"]);
}
