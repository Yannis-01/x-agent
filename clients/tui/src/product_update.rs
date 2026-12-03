use crate::{Result, screen::safe_line};
use core_sdk::{Client, ClientError, UpdateStream};
use std::{
    error::Error,
    fmt,
    io::{self, Write},
    process::ExitCode,
    time::Duration,
};
use tokio::sync::mpsc;
use updates_and_operations_contracts::updates::UpdateError;
use updates_and_operations_contracts::wire::{
    ApplyRequest, DownloadRequest, InstallRequest, InstallResult, UpdateCheck, UpdateFrame,
    UpdateInfo, UpdateKind, VersionAccess,
};

pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);

pub(crate) enum Action {
    Prompt,
    Check,
    Prepare,
    Apply,
}

#[derive(Default)]
pub(crate) struct Updates {
    dialog: Option<Dialog>,
    staged: Option<String>,
    disabled_at: Option<String>,
    available: Option<String>,
}

#[derive(Clone)]
struct Dialog {
    target: Option<Target>,
    required: bool,
    silent_failure: bool,
    retry: bool,
}

impl Dialog {
    fn exit_code(&self) -> ExitCode {
        if self.required {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }

    fn from_check(check: &UpdateCheck) -> Self {
        Self {
            target: Target::from_check(check),
            required: check.silent_update_failed
                || check
                    .update
                    .as_ref()
                    .is_some_and(|offer| offer.force == Some(true))
                || check
                    .offer
                    .as_ref()
                    .is_some_and(|offer| offer.kind == UpdateKind::Forced),
            silent_failure: check.silent_update_failed,
            retry: false,
        }
    }

    fn show(&self, output: &mut impl Write) -> io::Result<()> {
        if self.required {
            writeln!(output, "版本更新提醒")?;
            if self.silent_failure {
                writeln!(output, "后台更新已停止重试，需要手动更新。")?;
            }
        }
        if let Some(target) = &self.target {
            let label = if self.required {
                "需要更新至"
            } else {
                "可更新至"
            };
            writeln!(output, "{label} {}。", safe_line(&target.update.version))?;
        } else {
            writeln!(output, "当前没有可安装的更新，请重新检查。")?;
        }
        self.choices(output)
    }

    fn choices(&self, output: &mut impl Write) -> io::Result<()> {
        let accept = if self.target.is_none() {
            "重新检查"
        } else if self.retry {
            "重试更新"
        } else {
            "确认更新"
        };
        let decline = if self.required {
            "退出应用"
        } else {
            "取消"
        };
        writeln!(output, "请选择。回车或输入 1 {accept}，输入 2 {decline}。")?;
        if self.required && self.target.is_some() {
            writeln!(output, "输入 /update check 重新检查。")?;
        }
        output.flush()
    }
}

#[derive(Clone)]
struct Target {
    update: UpdateInfo,
    commit_id: Option<String>,
    offer_id: Option<String>,
}

impl Target {
    fn staged_matches(&self, check: &UpdateCheck) -> bool {
        if check.staged_version.as_deref() != Some(self.update.version.as_str()) {
            return false;
        }
        let commit_matches = |expected: &str, actual: &str| {
            expected.len() >= 7
                && actual.len() >= 7
                && (expected == actual
                    || (expected.len() > actual.len() && expected.starts_with(actual))
                    || (actual.len() > expected.len() && actual.starts_with(expected)))
        };
        if let Some(expected) = &self.commit_id {
            let mut matches = check
                .staged_commit_id
                .as_deref()
                .is_some_and(|actual| commit_matches(expected, actual));
            if let Some(expected) = &self.update.sha256 {
                matches &= check
                    .staged_sha256
                    .as_deref()
                    .is_some_and(|actual| actual.eq_ignore_ascii_case(expected));
            }
            return matches;
        }
        self.update.sha256.as_ref().is_some_and(|expected| {
            check
                .staged_sha256
                .as_deref()
                .is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
        })
    }

    fn from_check(check: &UpdateCheck) -> Option<Self> {
        let update = check.available_update()?;
        if update.version.is_empty() || update.download_url.is_empty() {
            return None;
        }
        let commit_id = check
            .offer
            .as_ref()
            .filter(|offer| {
                offer.package.package_version == update.version
                    && offer.package.download_url == update.download_url
            })
            .and_then(|offer| offer.package.commit_id.clone());
        Some(Self {
            update,
            commit_id,
            offer_id: check.offer_id.clone(),
        })
    }

    fn same_offer(&self, other: &Self) -> bool {
        self.offer_id == other.offer_id
            && self.update.version == other.update.version
            && self.commit_id == other.commit_id
            && self.update.sha256 == other.update.sha256
            && (self.commit_id.is_some()
                || self.update.sha256.is_some()
                || self.update.download_url == other.update.download_url)
    }
}

pub(crate) enum BackgroundCheck {
    Denied(Box<VersionAccess>),
    Update(Option<Box<UpdateCheck>>),
}

pub(crate) fn background_check(
    client: &Client,
    check_access: bool,
) -> Option<impl Future<Output = BackgroundCheck> + use<>> {
    background_check_with_admission(client, check_access, None)
}

pub(crate) fn background_check_with_admission(
    client: &Client,
    check_access: bool,
    admitted: Option<std::sync::Arc<tokio::sync::Notify>>,
) -> Option<impl Future<Output = BackgroundCheck> + use<>> {
    let advertised = client
        .capabilities()
        .features
        .iter()
        .any(|feature| feature == updates_and_operations_contracts::wire::FEATURE);
    advertised.then(|| {
        let client = client.clone();
        async move {
            if check_access {
                let denial = check_denial(&client).await;
                if let Some(denial) = denial {
                    return BackgroundCheck::Denied(Box::new(denial));
                }
                if let Some(admitted) = admitted {
                    admitted.notify_one();
                }
            }
            BackgroundCheck::Update(client.check_update().await.ok().map(Box::new))
        }
    })
}

async fn check_denial(client: &Client) -> Option<VersionAccess> {
    client.check_version_access().await.ok()?.into_denial()
}

fn report_denial(output: &mut impl Write, denial: &VersionAccess) -> io::Result<ExitCode> {
    let version = denial
        .current_version
        .as_deref()
        .filter(|version| !version.trim().is_empty())
        .map(|version| format!(" {} ", safe_line(version)))
        .unwrap_or_default();
    writeln!(
        output,
        "当前版本{version}不在您的灰度授权范围内，请回退到已获授权的版本。"
    )?;
    if let Some(package) = &denial.rollback_package {
        writeln!(
            output,
            "可回退到版本 {}。",
            safe_line(&package.package_version)
        )?;
        writeln!(output, "下载地址 {}", safe_line(&package.download_url))?;
    }
    output.flush()?;
    Ok(ExitCode::SUCCESS)
}

impl Updates {
    pub(crate) async fn enter(
        &mut self,
        client: &Client,
        output: &mut impl Write,
        input: &mut mpsc::Receiver<io::Result<String>>,
    ) -> Result<Option<ExitCode>> {
        if let Some(check) = background_check(client, true) {
            writeln!(output, "正在检查更新。")?;
            output.flush()?;
            let mut check = Box::pin(check);
            let background = loop {
                tokio::select! {
                    background = &mut check => break background,
                    line = input.recv() => {
                        let Some(line) = line else { return Ok(Some(self.exit_code())) };
                        let line = line?;
                        if line.trim() == "/quit" {
                            return Ok(Some(self.exit_code()));
                        }
                        writeln!(output, "正在检查更新，请稍后重试。")?;
                        output.flush()?;
                    }
                }
            };
            if let Some(exit) = self.observe(background, output)? {
                return Ok(Some(exit));
            }
        }
        while self.has_dialog() {
            let Some(line) = input.recv().await else {
                return Ok(Some(self.exit_code()));
            };
            if let Some(code) = self.respond(Some(client), output, &line?, input).await? {
                return Ok(Some(code));
            }
        }
        Ok(None)
    }

    pub(crate) fn observe(
        &mut self,
        background: BackgroundCheck,
        output: &mut impl Write,
    ) -> io::Result<Option<ExitCode>> {
        let check = match background {
            BackgroundCheck::Denied(denial) => return report_denial(output, &denial).map(Some),
            BackgroundCheck::Update(check) => check,
        };
        if let Some(check) = check {
            self.report_status(&check, output, false)?;
            let refreshed = Dialog::from_check(&check);
            if let Some(shown) = self.dialog.take() {
                if !self.dismiss_obsolete_dialog(&shown, &refreshed, &check, output)? {
                    if refreshed.required && !matches_dialog(&shown, &refreshed) {
                        self.show_changed(refreshed, output)?;
                    } else {
                        self.dialog = Some(shown);
                    }
                }
                output.flush()?;
                return Ok(None);
            }
            if check.background_preparation && !check.silent_update_failed {
                self.available = None;
            } else if refreshed.required {
                self.open(refreshed, output)?;
            } else {
                self.report_available(refreshed.target.as_ref(), output, false)?;
            }
        }
        output.flush()?;
        Ok(None)
    }

    pub(crate) fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    pub(crate) fn disconnected(&mut self) {
        if self.dialog.as_ref().is_some_and(|dialog| !dialog.required) {
            self.dialog = None;
        }
    }

    pub(crate) fn exit_code(&self) -> ExitCode {
        if self.dialog.as_ref().is_some_and(|dialog| dialog.required) {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }

    pub(crate) fn show_staged(&self, output: &mut impl Write) -> io::Result<()> {
        if let Some(version) = &self.staged {
            writeln!(output, "{}", staged_message(&safe_line(version)))?;
        }
        Ok(())
    }

    pub(crate) async fn execute(
        &mut self,
        action: Action,
        client: &Client,
        output: &mut impl Write,
        input: &mut mpsc::Receiver<io::Result<String>>,
    ) -> Result<Option<ExitCode>> {
        if let Some(denial) = check_denial(client).await {
            return Ok(Some(report_denial(output, &denial)?));
        }
        if matches!(action, Action::Prepare) {
            let complete = wait_for_update(input, async {
                report_progress(client.prepare_update().await?, output).await
            })
            .await?;
            if let Some(receipt) = &complete.receipt {
                self.observe_receipt(receipt);
            } else {
                let check = client.check_update().await?;
                self.report_status(&check, output, true)?;
            }
            return Ok(complete.should_exit.then_some(ExitCode::SUCCESS));
        }
        writeln!(output, "正在检查更新。")?;
        output.flush()?;
        let check = client.check_update().await?;
        let displayed = self.report_status(&check, output, true)?;
        let dialog = Dialog::from_check(&check);
        if matches!(action, Action::Check) && report_background(&check, &dialog, output)? {
            return Ok(None);
        }
        if dialog.required || (dialog.target.is_some() && matches!(action, Action::Prompt)) {
            self.open(dialog, output)?;
        } else if let Some(target) = dialog.target.as_ref() {
            if matches!(action, Action::Apply) {
                match self.install(client, output, target, input).await {
                    Ok(exit) => return Ok(exit.then_some(ExitCode::SUCCESS)),
                    Err(error) if !offer_changed(error.as_ref()) => return Err(error),
                    Err(_) => {}
                }
                writeln!(output, "正在重新检查更新。")?;
                output.flush()?;
                return self.confirm(client, output, &dialog, input, true).await;
            }
            self.report_available(Some(target), output, true)?;
        } else if !displayed {
            writeln!(output, "当前版本没有可用更新。")?;
        }
        Ok(None)
    }

    pub(crate) async fn respond(
        &mut self,
        client: Option<&Client>,
        output: &mut impl Write,
        line: &str,
        input: &mut mpsc::Receiver<io::Result<String>>,
    ) -> Result<Option<ExitCode>> {
        let code = self.exit_code();
        let mut dialog = self.dialog.take().expect("update dialog is open");
        let line = line.trim();
        match line {
            "/quit" => Ok(Some(code)),
            "2" | "n" | "N" | "\u{1b}" => {
                if dialog.required {
                    return Ok(Some(code));
                }
                writeln!(output, "已取消更新。")?;
                output.flush()?;
                Ok(None)
            }
            "" | "1" | "/update apply" | "/update --force" | "/update -f" | "/update check" => {
                if let Some(client) = client {
                    match self
                        .confirm(client, output, &dialog, input, line == "/update check")
                        .await
                    {
                        Ok(result) => return Ok(result),
                        Err(error) => {
                            writeln!(output, "更新失败。{}", safe_line(&error.to_string()))?;
                            if !dialog.required {
                                output.flush()?;
                                return Ok(None);
                            }
                            dialog.retry = true;
                        }
                    }
                } else {
                    writeln!(output, "正在重新认证，请在重新订阅后重试更新。")?;
                }
                dialog.choices(output)?;
                self.dialog = Some(dialog);
                Ok(None)
            }
            _ => {
                dialog.choices(output)?;
                self.dialog = Some(dialog);
                Ok(None)
            }
        }
    }

    async fn confirm(
        &mut self,
        client: &Client,
        output: &mut impl Write,
        dialog: &Dialog,
        input: &mut mpsc::Receiver<io::Result<String>>,
        mut check_only: bool,
    ) -> Result<Option<ExitCode>> {
        loop {
            if let Some(denial) = check_denial(client).await {
                return Ok(Some(report_denial(output, &denial)?));
            }
            let check = {
                let check = client.check_update();
                tokio::pin!(check);
                loop {
                    tokio::select! {
                        result = &mut check => break result?,
                        line = input.recv() => {
                            let Some(line) = line else {
                                return Ok(Some(dialog.exit_code()));
                            };
                            let line = line?;
                            let line = line.trim();
                            if matches!(line, "2" | "n" | "N" | "\u{1b}") && !dialog.required {
                                // 与对话内的取消一致：关闭普通更新对话并返回会话。
                                writeln!(output, "已取消更新。")?;
                                output.flush()?;
                                return Ok(None);
                            }
                            if matches!(line, "/quit" | "2" | "n" | "N" | "\u{1b}") {
                                return Ok(Some(dialog.exit_code()));
                            }
                        }
                    }
                }
            };
            self.report_status(&check, output, true)?;
            let refreshed = Dialog::from_check(&check);
            if self.dismiss_obsolete_dialog(dialog, &refreshed, &check, output)? {
                return Ok(None);
            }
            let confirmed_target_staged = dialog
                .target
                .as_ref()
                .is_some_and(|target| target.staged_matches(&check));
            let refreshed_target_staged = refreshed
                .target
                .as_ref()
                .is_some_and(|target| target.staged_matches(&check));
            let staged_for_exit = if dialog.required {
                confirmed_target_staged
            } else {
                refreshed_target_staged
            };
            if dialog.required && !refreshed.required && !confirmed_target_staged {
                return Err("无法确认强制更新状态，请重新检查。".into());
            }
            if staged_for_exit && check.staged_version.is_some() && !refreshed.required {
                output.flush()?;
                return Ok(if check_only {
                    None
                } else {
                    dialog.required.then_some(ExitCode::SUCCESS)
                });
            }
            if refreshed.required && !dialog.required {
                self.show_changed(refreshed, output)?;
                return Ok(None);
            }
            let target = refreshed.target.as_ref().ok_or("当前没有可安装的更新。")?;
            if !matches_dialog(dialog, &refreshed) {
                self.show_changed(refreshed, output)?;
                return Ok(None);
            }
            if check_only {
                self.open(refreshed, output)?;
                return Ok(None);
            }
            match self.install(client, output, target, input).await {
                Ok(exit) => return Ok((dialog.required || exit).then_some(ExitCode::SUCCESS)),
                Err(error) if offer_changed(error.as_ref()) => {
                    writeln!(output, "正在重新检查更新。")?;
                    output.flush()?;
                    check_only = true;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn dismiss_obsolete_dialog(
        &mut self,
        shown: &Dialog,
        refreshed: &Dialog,
        check: &UpdateCheck,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        if report_background(check, refreshed, output)? {
            if shown.required && !check.force_update_cleared {
                return Ok(false);
            }
            self.available = None;
            return Ok(true);
        }
        if shown.required && check.force_update_cleared && !refreshed.required {
            writeln!(output, "强制更新要求已解除。")?;
            self.report_available(refreshed.target.as_ref(), output, true)?;
            output.flush()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn show_changed(&mut self, dialog: Dialog, output: &mut impl Write) -> io::Result<()> {
        writeln!(output, "更新目标已变化，请重新确认。")?;
        self.open(dialog, output)
    }

    fn open(&mut self, dialog: Dialog, output: &mut impl Write) -> io::Result<()> {
        dialog.show(output)?;
        self.dialog = Some(dialog);
        Ok(())
    }

    fn report_available(
        &mut self,
        target: Option<&Target>,
        output: &mut impl Write,
        repeat: bool,
    ) -> io::Result<()> {
        notice(
            output,
            &mut self.available,
            target.map(|target| target.update.version.as_str()),
            repeat,
            |version| format!("可更新至 {version}。输入 /update 查看。"),
        )?;
        Ok(())
    }

    fn observe_receipt(&mut self, receipt: &InstallResult) {
        self.staged = (!receipt.activated).then(|| receipt.installed_version.clone());
    }

    fn report_status(
        &mut self,
        check: &UpdateCheck,
        output: &mut impl Write,
        repeat: bool,
    ) -> io::Result<bool> {
        let staged = notice(
            output,
            &mut self.staged,
            check.staged_version.as_deref(),
            repeat,
            staged_message,
        )?;
        let disabled = notice(
            output,
            &mut self.disabled_at,
            check.disabled_at.as_deref(),
            repeat,
            |deadline| format!("当前版本将于 {deadline} 停用。"),
        )?;
        Ok(staged || disabled)
    }
}

fn matches_dialog(shown: &Dialog, refreshed: &Dialog) -> bool {
    shown.required == refreshed.required
        && shown.silent_failure == refreshed.silent_failure
        && match (&shown.target, &refreshed.target) {
            (Some(shown), Some(refreshed)) => shown.same_offer(refreshed),
            (None, None) => true,
            _ => false,
        }
}

fn report_background(
    check: &UpdateCheck,
    dialog: &Dialog,
    output: &mut impl Write,
) -> io::Result<bool> {
    if check.background_preparation
        && !check.silent_update_failed
        && let Some(target) = &dialog.target
    {
        writeln!(
            output,
            "后台正在准备版本 {}。",
            safe_line(&target.update.version)
        )?;
        output.flush()?;
        return Ok(true);
    }
    Ok(false)
}

async fn wait_for_update<T>(
    input: &mut mpsc::Receiver<io::Result<String>>,
    update: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::pin!(update);
    loop {
        tokio::select! {
            result = &mut update => {
                // Remove remaining input from the download/install phase before returning to a prompt.
                for _ in 0..input.len() {
                    let _ = input.try_recv();
                }
                return result;
            }
            _ = input.recv(), if !input.is_closed() || !input.is_empty() => {}
        }
    }
}

fn notice(
    output: &mut impl Write,
    last: &mut Option<String>,
    next: Option<&str>,
    repeat: bool,
    message: impl FnOnce(&str) -> String,
) -> io::Result<bool> {
    let changed = last.as_deref() != next;
    if changed {
        *last = next.map(str::to_owned);
    }
    if let Some(value) = next.filter(|_| changed || repeat) {
        writeln!(output, "{}", message(&safe_line(value)))?;
        return Ok(true);
    }
    Ok(false)
}

fn staged_message(version: &str) -> String {
    format!("版本 {version} 已暂存，重启后生效。")
}

impl Updates {
    async fn install(
        &mut self,
        client: &Client,
        output: &mut impl Write,
        target: &Target,
        input: &mut mpsc::Receiver<io::Result<String>>,
    ) -> Result<bool> {
        let version = target.update.version.as_str();
        let result = wait_for_update(input, async {
            if client.supports_apply_update() {
                let offer_id = target.offer_id.clone().ok_or("服务未返回更新目标标识。")?;
                writeln!(output, "正在准备版本 {}。", safe_line(version))?;
                output.flush()?;
                let stream = client.apply_update(&ApplyRequest { offer_id }).await?;
                return report_progress(stream, output)
                    .await?
                    .receipt
                    .ok_or_else(|| "服务未返回安装回执。".into());
            }
            writeln!(output, "正在下载版本 {}。", safe_line(version))?;
            output.flush()?;
            let stream = client
                .download_update(&DownloadRequest {
                    url: target.update.download_url.clone(),
                    sha256: target.update.sha256.clone(),
                    dest_path: None,
                })
                .await?;
            let path = report_progress(stream, output)
                .await?
                .local_path
                .filter(|path| !path.is_empty())
                .ok_or("服务未返回下载凭据。")?;
            writeln!(output, "正在安装版本 {}。", safe_line(version))?;
            output.flush()?;
            Ok(client
                .install_update(&InstallRequest { local_path: path })
                .await?)
        })
        .await?;
        if !result.success {
            return Err(result.message.into());
        }
        if result.installed_version != version {
            return Err("安装回执与已确认版本不一致。".into());
        }
        writeln!(output, "{}", safe_line(&result.message))?;
        output.flush()?;
        self.observe_receipt(&result);
        Ok(result.should_exit)
    }
}

#[derive(Debug)]
struct UpdateFailure {
    code: Option<String>,
    message: String,
}

impl fmt::Display for UpdateFailure {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(&self.message)
    }
}

impl Error for UpdateFailure {}

fn offer_changed(error: &(dyn Error + 'static)) -> bool {
    let code = UpdateError::OfferChanged.code();
    error
        .downcast_ref::<UpdateFailure>()
        .is_some_and(|failure| failure.code.as_deref() == Some(code))
        || matches!(error.downcast_ref::<ClientError>(), Some(ClientError::Api(problem)) if problem.code == code)
}

struct UpdateCompletion {
    local_path: Option<String>,
    should_exit: bool,
    receipt: Option<InstallResult>,
}

async fn report_progress(
    mut stream: UpdateStream,
    output: &mut impl Write,
) -> Result<UpdateCompletion> {
    let mut displayed = 0;
    while let Some(frame) = stream.next_frame().await? {
        match frame {
            UpdateFrame::Progress {
                downloaded,
                total,
                percent,
            } => {
                let progress = if total == 0 {
                    downloaded / (16 * 1024 * 1024)
                } else {
                    percent as u64 / 10
                };
                if progress > displayed {
                    displayed = progress;
                    if total == 0 {
                        writeln!(output, "已下载 {} MiB。", downloaded / (1024 * 1024))?;
                    } else {
                        writeln!(output, "已下载 {percent:.0}%。")?;
                    }
                    output.flush()?;
                }
            }
            UpdateFrame::Complete {
                success,
                local_path,
                message,
                error_code,
                should_exit,
                receipt,
            } => {
                if !success {
                    return Err(UpdateFailure {
                        code: error_code,
                        message,
                    }
                    .into());
                }
                if receipt.is_none() {
                    writeln!(output, "{}", safe_line(&message))?;
                    output.flush()?;
                }
                return Ok(UpdateCompletion {
                    local_path,
                    should_exit: should_exit.unwrap_or(false),
                    receipt,
                });
            }
        }
    }
    Err("更新流未返回结果。".into())
}
