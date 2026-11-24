//! 当前已授权会话的产物目录投影。终端仅展示文件标识和摘要。

use super::{Screen, safe_line};
use crate::Result;
use agent_client_sdk::Client;
use std::io::Write;

#[cfg(test)]
#[path = "../../tests/unit/screen/artifacts/tests.rs"]
mod tests;

impl<W: Write> Screen<W> {
    pub(crate) async fn show_artifacts(&mut self, client: &Client, next: bool) -> Result<()> {
        if !client
            .capabilities()
            .features
            .iter()
            .any(|feature| feature == "session_artifacts")
        {
            return Err("当前服务未提供会话产物列表。".into());
        }
        let after = if next {
            Some(
                self.artifact_page_after
                    .as_deref()
                    .ok_or("没有下一页产物。")?,
            )
        } else {
            None
        };
        // 只读取当前会话的公开目录，分页不接受手工输入的会话或文件路径。
        let page = client.list_session_artifacts(self.session(), after).await?;
        self.artifact_page_after = page.next_after;
        if page.artifacts.is_empty() {
            self.line("当前页没有产物。")?;
        }
        for item in page.artifacts {
            writeln!(
                self.output,
                "{}.txt · SHA-256 {}",
                safe_line(&item.artifact_id),
                safe_line(&item.content_digest)
            )?;
        }
        if self.artifact_page_after.is_some() {
            self.line("使用 /artifacts next 查看下一页。")?;
        }
        Ok(())
    }
}
