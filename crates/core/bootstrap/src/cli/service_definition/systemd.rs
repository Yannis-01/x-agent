//! Linux 用户服务单元定义。

use super::LaunchSpec;

pub(super) fn render(spec: &LaunchSpec<'_>) -> String {
    let executable = arg(&format!(":{}", spec.executable));
    let launcher = spec
        .release_root
        .map(|root| {
            let registration = spec
                .launcher_registration()
                .map(|flag| format!(" {}", arg(flag)))
                .unwrap_or_default();
            format!(" \"--root\" {}{registration} \"--\"", arg(root))
        })
        .unwrap_or_default();
    let directory = arg(spec.data_dir);
    let bind = spec.bind;
    let ownership = spec
        .installation
        .map(|id| format!("# {}", crate::cli::service_manager::ownership::marker(id)))
        .unwrap_or_default();
    let managed = if spec.installation.is_some() {
        " \"--managed-service\""
    } else {
        ""
    };
    let extra = spec
        .extra_arguments
        .iter()
        .map(|value| format!(" {}", arg(value)))
        .collect::<String>();
    // ':' 关闭环境变量替换。mixed 先通知主进程排空，超时才强制收束控制组。
    format!(
        r#"{ownership}
[Unit]
Description=CodeAgent local service

[Service]
Type=simple
ExecStart={executable}{launcher} "--data-dir" {directory} "--bind" "{bind}"{managed}{extra}
Restart=no
KillMode=mixed
TimeoutStopSec=90s

[Install]
WantedBy=default.target
"#
    )
}

fn arg(value: &str) -> String {
    let value = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{value}\"")
}
