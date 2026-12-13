//! 平台注册命令与定义文件的生命周期。

#[cfg(any(windows, test))]
use super::Write;
use super::ownership;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
use super::receipt;
use super::{Action, OsStr, Path, PathBuf, io};
#[cfg(any(unix, test))]
use super::{fs, install_definition};

pub(super) enum Manager {
    #[cfg(any(windows, test))]
    Windows {
        program: PathBuf,
        task: String,
        sid: String,
    },
    #[cfg(any(target_os = "macos", test))]
    Macos {
        file: PathBuf,
        service: String,
        domain: String,
    },
    #[cfg(any(target_os = "linux", test))]
    Systemd { file: PathBuf, unit: String },
}

impl Manager {
    #[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
    pub(super) fn registration_adopted(
        &self,
        expected: &str,
        query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<bool> {
        let _ = expected;
        match self {
            #[cfg(any(windows, test))]
            Self::Windows { .. } => match self.verify_execution(expected, query) {
                Ok(()) => Ok(true),
                Err(_) if self.windows_task_absent(query)? => Ok(false),
                Err(error) => Err(error),
            },
            #[cfg(any(target_os = "linux", test))]
            Self::Systemd { file, unit, .. } => {
                let line = format!(
                    "# {}",
                    ownership::marker(
                        unit.strip_prefix("codeagent-")
                            .and_then(|id| id.strip_suffix(".service"))
                            .ok_or_else(ownership::mismatch)?
                    )
                );
                ownership::require_definition(file, &line)?;
                if !receipt::digest(ownership::definition_contents(file)?.as_bytes())
                    .eq_ignore_ascii_case(expected)
                {
                    // 平台上的定义属于另一次安装，本次请求确定未被接管：保留旧定义，
                    // 由调用方撤回本次预写的绑定和收据。
                    return Ok(false);
                }
                let output = query(
                    Path::new("/usr/bin/systemctl"),
                    &[
                        "--user".as_ref(),
                        "show".as_ref(),
                        "--property=UnitFileState".as_ref(),
                        "--value".as_ref(),
                        unit.as_ref(),
                    ],
                )?;
                let state = output.ok_or_else(ownership::mismatch)?;
                Ok(std::str::from_utf8(&state)
                    .map_err(|_| ownership::mismatch())?
                    .trim()
                    == "enabled")
            }
            #[cfg(any(target_os = "macos", test))]
            Self::Macos { file, service, .. } => {
                let line = format!(
                    "<!-- {} -->",
                    ownership::marker(
                        service
                            .rsplit_once('/')
                            .and_then(|(_, label)| label.strip_prefix("local.codeagent."))
                            .ok_or_else(ownership::mismatch)?
                    )
                );
                ownership::require_definition(file, &line)?;
                if !receipt::digest(ownership::definition_contents(file)?.as_bytes())
                    .eq_ignore_ascii_case(expected)
                {
                    // 同上：定义摘要不符表示本次请求未被接管，旧定义保持不变。
                    return Ok(false);
                }
                match query(
                    Path::new("/bin/launchctl"),
                    &["print".as_ref(), service.as_ref()],
                )? {
                    Some(output) => {
                        ownership::require_loaded_path(&output, file, true).map(|_| true)
                    }
                    None => Ok(false),
                }
            }
            #[cfg(not(any(windows, target_os = "linux", target_os = "macos", test)))]
            _ => Err(super::invalid()),
        }
    }

    pub(super) fn definition_digest(&self, definition: &str) -> io::Result<String> {
        match self {
            #[cfg(any(windows, test))]
            Self::Windows { .. } => ownership::task_execution_digest(definition.as_bytes()),
            #[cfg(any(target_os = "macos", target_os = "linux", test))]
            _ => Ok(receipt::digest(definition.as_bytes())),
        }
    }

    pub(super) fn verify_execution(
        &self,
        expected: &str,
        query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<()> {
        #[cfg(not(any(windows, test)))]
        let _ = query;
        let actual = match self {
            #[cfg(any(windows, test))]
            Self::Windows { .. } => ownership::task_execution_digest(&self.windows_task(query)?)?,
            #[cfg(any(target_os = "macos", test))]
            Self::Macos { file, .. } => {
                receipt::digest(ownership::definition_contents(file)?.as_bytes())
            }
            #[cfg(any(target_os = "linux", test))]
            Self::Systemd { file, .. } => {
                receipt::digest(ownership::definition_contents(file)?.as_bytes())
            }
        };
        if actual != expected {
            return Err(ownership::mismatch());
        }
        Ok(())
    }

    pub(super) fn install(
        &self,
        definition: &str,
        expected: &str,
        run: &impl Fn(&Path, &[&OsStr]) -> io::Result<bool>,
        query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<()> {
        #[cfg(any(windows, test))]
        if matches!(self, Self::Windows { .. }) && self.verify_execution(expected, query).is_ok() {
            // 只有任务与生成定义完全一致时，才能修复未写完的本地收据。
            return Ok(());
        }
        #[cfg(not(any(windows, test)))]
        let _ = expected;
        self.apply(Action::Install, Some(definition), run, query)
    }

    #[cfg(any(target_os = "macos", target_os = "linux", test))]
    pub(super) fn unix_registration_absent(
        &self,
        query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<bool> {
        let file = match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Macos { file, .. } => file,
            #[cfg(any(target_os = "linux", test))]
            Self::Systemd { file, .. } => file,
            #[cfg(test)]
            _ => return Err(ownership::mismatch()),
        };
        match fs::symlink_metadata(file) {
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Macos {
                service, domain, ..
            } => {
                let launchctl = Path::new("/bin/launchctl");
                if query(launchctl, &["print".as_ref(), domain.as_ref()])?.is_none() {
                    return Err(io::Error::other("macOS service domain is unavailable"));
                }
                Ok(query(launchctl, &["print".as_ref(), service.as_ref()])?.is_none())
            }
            #[cfg(any(target_os = "linux", test))]
            Self::Systemd { unit, .. } => {
                let systemctl = Path::new("/usr/bin/systemctl");
                for command in ["list-units", "list-unit-files"] {
                    // A filtered query can return status 1 for an empty list. Check both
                    // successful inventories before discarding a recovery receipt.
                    let args = [
                        "--user",
                        command,
                        "--all",
                        "--plain",
                        "--no-legend",
                        "--no-pager",
                    ]
                    .map(OsStr::new);
                    let output = query(systemctl, &args)?.ok_or_else(|| {
                        io::Error::other("systemd user service inventory is unavailable")
                    })?;
                    let inventory = std::str::from_utf8(&output).map_err(io::Error::other)?;
                    if inventory
                        .lines()
                        .any(|line| line.split_ascii_whitespace().next() == Some(unit.as_str()))
                    {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            #[cfg(test)]
            _ => Err(ownership::mismatch()),
        }
    }

    #[cfg(any(windows, test))]
    pub(super) fn require_windows_task(
        &self,
        query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<()> {
        self.windows_task(query).map(|_| ())
    }

    #[cfg(any(windows, test))]
    fn windows_task(
        &self,
        query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<Vec<u8>> {
        match self {
            Self::Windows { program, task, sid } => {
                let id = task
                    .strip_prefix("CodeAgent-")
                    .ok_or_else(ownership::mismatch)?;
                let output = query_windows_task(program, task.as_ref(), query)?
                    .ok_or_else(ownership::mismatch)?;
                ownership::require_task(&output, task, id, sid)?;
                Ok(output)
            }
            #[cfg(test)]
            _ => Err(ownership::mismatch()),
        }
    }

    #[cfg(any(windows, test))]
    pub(super) fn windows_task_absent(
        &self,
        query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<bool> {
        match self {
            Self::Windows { program, task, .. } => {
                if query_windows_task(program, task.as_ref(), query)?.is_some() {
                    return Ok(false);
                }
                // 按名查询的失败可能是任务不存在，也可能是管理器或访问权限异常。
                let rows = query(
                    program,
                    &[
                        "/Query".as_ref(),
                        "/FO".as_ref(),
                        "CSV".as_ref(),
                        "/NH".as_ref(),
                    ],
                )?
                .ok_or_else(|| io::Error::other("Windows task inventory is unavailable"))?;
                task_missing_from_inventory(&rows, task)
            }
            #[cfg(test)]
            _ => Err(super::invalid()),
        }
    }

    #[cfg(any(windows, test))]
    pub(super) fn disarm(
        &self,
        run: &impl Fn(&Path, &[&OsStr]) -> io::Result<bool>,
    ) -> io::Result<()> {
        match self {
            Self::Windows { program, task, .. } => require(run(
                program,
                &[
                    "/Change".as_ref(),
                    "/TN".as_ref(),
                    task.as_ref(),
                    "/Disable".as_ref(),
                ],
            )?),
            #[cfg(test)]
            _ => Err(super::invalid()),
        }
    }

    pub(super) fn native(id: &str) -> io::Result<Self> {
        #[cfg(windows)]
        {
            let mut buffer = [0_u16; 260];
            // 从系统 API 获得程序路径，不依赖调用者的 PATH。
            let length = unsafe {
                windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                )
            } as usize;
            if length == 0 || length >= buffer.len() {
                return Err(io::Error::other("Windows task manager is unavailable"));
            }
            let directory = String::from_utf16(&buffer[..length]).map_err(io::Error::other)?;
            Ok(Self::Windows {
                program: PathBuf::from(directory).join("schtasks.exe"),
                task: format!("CodeAgent-{id}"),
                sid: crate::cli::service_definition::current_windows_sid()?,
            })
        }
        #[cfg(target_os = "linux")]
        {
            let config = crate::env_access::ENVIRONMENT
                .var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(Ok)
                .unwrap_or_else(|| home().map(|path| path.join(".config")))?;
            let unit = format!("codeagent-{id}.service");
            Ok(Self::Systemd {
                file: config.join("systemd/user").join(&unit),
                unit,
            })
        }
        #[cfg(target_os = "macos")]
        {
            let output = std::process::Command::new("/usr/bin/id")
                .arg("-u")
                .output()?;
            let uid = std::str::from_utf8(&output.stdout)
                .map_err(io::Error::other)?
                .trim();
            if !output.status.success() || uid.parse::<u32>().ok().filter(|uid| *uid > 0).is_none()
            {
                return Err(io::Error::other(
                    "the current macOS GUI user is unavailable",
                ));
            }
            let domain = format!("gui/{uid}");
            let label = format!("local.codeagent.{id}");
            Ok(Self::Macos {
                file: home()?
                    .join("Library/LaunchAgents")
                    .join(format!("{label}.plist")),
                service: format!("{domain}/{label}"),
                domain,
            })
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = id;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "user service management is unavailable",
            ))
        }
    }

    pub(super) fn apply(
        &self,
        action: Action,
        definition: Option<&str>,
        run: &impl Fn(&Path, &[&OsStr]) -> io::Result<bool>,
        query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<()> {
        match self {
            #[cfg(any(windows, test))]
            Self::Windows { program, task, .. } => {
                if action != Action::Install {
                    self.require_windows_task(query)?;
                }
                let task = OsStr::new(task);
                let invoke = |words: &[&str]| {
                    let args = words.iter().map(OsStr::new).collect::<Vec<_>>();
                    require(run(program, &args)?)
                };
                match action {
                    Action::Install => {
                        if query_windows_task(program, task, query)?.is_some() {
                            return Err(io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                "Windows task name is already registered",
                            ));
                        }
                        let mut source = tempfile::Builder::new().suffix(".xml").tempfile()?;
                        let definition = definition.ok_or_else(super::invalid)?.replacen(
                            "encoding=\"UTF-8\"",
                            "encoding=\"UTF-16\"",
                            1,
                        );
                        source.write_all(&[0xff, 0xfe])?;
                        let body: Vec<_> = definition
                            .encode_utf16()
                            .flat_map(u16::to_le_bytes)
                            .collect();
                        source.write_all(&body)?;
                        source.as_file().sync_all()?;
                        // 无覆盖开关，同名任务冲突时由任务计划程序保留现有注册。
                        require(run(
                            program,
                            &[
                                "/Create".as_ref(),
                                "/TN".as_ref(),
                                task,
                                "/XML".as_ref(),
                                source.path().as_os_str(),
                            ],
                        )?)
                    }
                    Action::Start => {
                        invoke(&["/Run", "/TN", task.to_str().expect("generated task name")])
                    }
                    Action::Status => Ok(()),
                    Action::Uninstall => {
                        invoke(&[
                            "/Delete",
                            "/TN",
                            task.to_str().expect("generated task name"),
                            "/F",
                        ])?;
                        require_unregistered(query_windows_task(program, task, query)?.is_none())
                    }
                    Action::Stop => Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "Windows stop requires its drain event",
                    )),
                }
            }
            #[cfg(any(target_os = "linux", test))]
            Self::Systemd { unit, file } => {
                let systemctl = Path::new("/usr/bin/systemctl");
                let id = unit
                    .strip_prefix("codeagent-")
                    .and_then(|id| id.strip_suffix(".service"))
                    .ok_or_else(ownership::mismatch)?;
                let line = format!("# {}", ownership::marker(id));
                let read_property = |property: &str| {
                    query(
                        systemctl,
                        &[
                            "--user".as_ref(),
                            "show".as_ref(),
                            property.as_ref(),
                            "--value".as_ref(),
                            unit.as_ref(),
                        ],
                    )
                };
                let verify_unit = |permit_reload| {
                    if let Some(output) = read_property("--property=FragmentPath")?
                        && ownership::require_loaded_path(&output, file, false)?
                    {
                        ownership::require_definition(file, &line)?;
                        // 同一文件路径不能证明实际单元没有已加载的覆盖配置。
                        let overrides = read_property("--property=DropInPaths")?
                            .ok_or_else(ownership::mismatch)?;
                        let stale = read_property("--property=NeedDaemonReload")?
                            .ok_or_else(ownership::mismatch)?;
                        if !overrides.iter().all(u8::is_ascii_whitespace) {
                            return Err(ownership::mismatch());
                        }
                        return match std::str::from_utf8(&stale)
                            .map_err(|_| ownership::mismatch())?
                            .trim()
                        {
                            "no" => Ok(false),
                            "yes" if permit_reload => Ok(true),
                            _ => Err(ownership::mismatch()),
                        };
                    }
                    Ok(false)
                };
                if action != Action::Install {
                    ownership::require_definition(file, &line)?;
                }
                let invoke = |words: &[&str]| {
                    let args = std::iter::once(OsStr::new("--user"))
                        .chain(words.iter().map(OsStr::new))
                        .collect::<Vec<_>>();
                    require(run(systemctl, &args)?)
                };
                if verify_unit(action == Action::Uninstall)? {
                    // 卸载重试时只重载已经验证的定义，重新核对来源后再停用和删除。
                    invoke(&["daemon-reload"])?;
                    verify_unit(false)?;
                }
                match action {
                    Action::Install => {
                        let definition = definition.ok_or_else(super::invalid)?;
                        if !definition.lines().any(|candidate| candidate == line) {
                            return Err(ownership::mismatch());
                        }
                        install_definition(file, definition)?;
                        invoke(&["daemon-reload"])?;
                        invoke(&["enable", unit])
                    }
                    Action::Start => invoke(&["start", unit]),
                    Action::Status => invoke(&["show", unit]),
                    Action::Stop => invoke(&["stop", unit]),
                    Action::Uninstall => {
                        invoke(&["disable", "--now", unit])?;
                        ownership::require_definition(file, &line)?;
                        let definition = ownership::definition_contents(file)?;
                        remove_definition(file)?;
                        let unregister = || {
                            invoke(&["daemon-reload"])?;
                            require_unregistered(
                                read_property("--property=FragmentPath")?.is_none_or(|output| {
                                    output.iter().all(u8::is_ascii_whitespace)
                                }),
                            )
                        };
                        if let Err(error) = unregister() {
                            // 单元仍处于停用状态。恢复同一份定义供调用者在下次操作时核验和重试。
                            install_definition(file, &definition)?;
                            return Err(error);
                        }
                        Ok(())
                    }
                }
            }
            #[cfg(any(target_os = "macos", test))]
            Self::Macos {
                service,
                file,
                domain,
            } => {
                let launch = Path::new("/bin/launchctl");
                let (_, label) = service.rsplit_once('/').ok_or_else(ownership::mismatch)?;
                let id = label
                    .strip_prefix("local.codeagent.")
                    .ok_or_else(ownership::mismatch)?;
                let line = format!("<!-- {} -->", ownership::marker(id));
                if action != Action::Install {
                    ownership::require_definition(file, &line)?;
                }
                let loaded = match query(launch, &["print".as_ref(), service.as_ref()])? {
                    Some(output) => {
                        ownership::require_loaded_path(&output, file, true)?;
                        ownership::require_definition(file, &line)?;
                        true
                    }
                    None => false,
                };
                let invoke = |verb: &str| run(launch, &[OsStr::new(verb), OsStr::new(service)]);
                let bootstrap = || {
                    require(run(
                        launch,
                        &["bootstrap".as_ref(), OsStr::new(domain), file.as_os_str()],
                    )?)
                };
                match action {
                    Action::Install => {
                        let definition = definition.ok_or_else(super::invalid)?;
                        if !definition.lines().any(|candidate| candidate == line) {
                            return Err(ownership::mismatch());
                        }
                        install_definition(file, definition)?;
                        if loaded { Ok(()) } else { bootstrap() }
                    }
                    Action::Start => {
                        if loaded {
                            require(invoke("kickstart")?)
                        } else {
                            bootstrap()
                        }
                    }
                    Action::Status => Ok(()),
                    Action::Stop => {
                        if loaded {
                            require(invoke("bootout")?)
                        } else {
                            Ok(())
                        }
                    }
                    Action::Uninstall => {
                        if loaded {
                            require(invoke("bootout")?)?;
                            require_unregistered(
                                query(launch, &["print".as_ref(), service.as_ref()])?.is_none(),
                            )?;
                        }
                        ownership::require_definition(file, &line)?;
                        remove_definition(file)
                    }
                }
            }
            #[cfg(not(any(windows, target_os = "linux", target_os = "macos", test)))]
            _ => {
                let _ = (action, definition, run, query);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "user service management is unavailable",
                ))
            }
        }
    }
}

#[cfg(any(windows, test))]
fn query_windows_task(
    program: &Path,
    task: &OsStr,
    query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
) -> io::Result<Option<Vec<u8>>> {
    query(
        program,
        &["/Query".as_ref(), "/TN".as_ref(), task, "/XML".as_ref()],
    )
}

#[cfg(any(windows, test))]
fn task_missing_from_inventory(output: &[u8], task: &str) -> io::Result<bool> {
    let wide = output
        .strip_prefix(&[0xff, 0xfe])
        .or_else(|| output.starts_with(&[b'"', 0]).then_some(output));
    let rows = if let Some(body) = wide {
        let (words, remainder) = body.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(ownership::mismatch());
        }
        let text: Vec<_> = words.iter().copied().map(u16::from_le_bytes).collect();
        String::from_utf16(&text).map_err(|_| ownership::mismatch())?
    } else {
        let body = output.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(output);
        // 任务名由 ASCII 生成，其他项可能按 Windows 控制台代码页导出。
        String::from_utf8_lossy(body).into_owned()
    };
    let expected = format!(r"\{task}");
    for row in rows.lines().filter(|row| !row.trim().is_empty()) {
        let name = row
            .strip_prefix('"')
            .and_then(|record| record.split_once(r#"",""#))
            .filter(|(name, _)| name.starts_with('\\'))
            .map(|(name, _)| name)
            .ok_or_else(ownership::mismatch)?;
        if name.eq_ignore_ascii_case(&expected) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn home() -> io::Result<PathBuf> {
    crate::env_access::ENVIRONMENT
        .var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::other("the current user directory is unavailable"))
}

#[cfg(any(unix, test))]
fn remove_definition(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(super::invalid()),
        Err(error) => Err(error),
    }
}

fn require(success: bool) -> io::Result<()> {
    if success {
        Ok(())
    } else {
        Err(io::Error::other("platform user service operation failed"))
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
fn require_unregistered(absent: bool) -> io::Result<()> {
    // 仅在平台不再报告定义后，调用方才可移除数据目录中的注册收据。
    if absent {
        Ok(())
    } else {
        Err(io::Error::other(
            "platform user service registration remains",
        ))
    }
}
