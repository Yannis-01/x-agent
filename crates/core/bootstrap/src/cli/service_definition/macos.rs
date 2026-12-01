//! macOS 用户级 LaunchAgent 定义。

use super::{LaunchSpec, xml};

pub(super) fn render(spec: &LaunchSpec<'_>) -> String {
    let executable = xml(spec.executable);
    let launcher = spec
        .release_root
        .map(|root| {
            let registration = spec
                .launcher_registration()
                .map(|flag| format!("<string>{flag}</string>"))
                .unwrap_or_default();
            format!(
                "\n    <string>--root</string><string>{}</string>{registration}<string>--</string>",
                xml(root)
            )
        })
        .unwrap_or_default();
    let directory = xml(spec.data_dir);
    let bind = spec.bind;
    let label = spec
        .installation
        .map(|id| format!("local.codeagent.{id}"))
        .unwrap_or_else(|| "local.codeagent.server".to_owned());
    let ownership = spec
        .installation
        .map(|id| {
            format!(
                "<!-- {} -->",
                crate::cli::service_manager::ownership::marker(id)
            )
        })
        .unwrap_or_default();
    let managed = if spec.installation.is_some() {
        "<string>--managed-service</string>"
    } else {
        ""
    };
    let extra = spec
        .extra_arguments
        .iter()
        .map(|arg| format!("\n    <string>{}</string>", xml(arg)))
        .collect::<String>();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
{ownership}
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key><array>
    <string>{executable}</string>{launcher}
    <string>--data-dir</string><string>{directory}</string>
    <string>--bind</string><string>{bind}</string>
    {managed}{extra}
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><false/>
  <key>ExitTimeOut</key><integer>90</integer>
</dict></plist>
"#
    )
}
