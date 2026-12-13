//! hypershell proto=3 帧协议客户端（子集）。
//!
//! 帧格式：4 字节大端长度 + UTF-8 JSON，正文 1..=8 MiB。
//! 服务按请求顺序响应，响应原样回传 `id`。本骨架按 id 匹配。
//! 只实现 provider 需要的消息：hello / probe / policy.register /
//! job.run / job.wait / job.kill / job.forget / policy.forget。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PROTO_VERSION: u32 = 3;
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

// ---------- 请求 ----------

#[derive(Debug, Serialize)]
#[serde(tag = "type")]
pub enum Request {
    #[serde(rename = "hello")]
    Hello { id: u64, proto: u32 },
    #[serde(rename = "probe")]
    Probe { id: u64 },
    #[serde(rename = "policy.register")]
    PolicyRegister {
        id: u64,
        /// 可信注册表名称与完整 v1 TOML 恰选其一；均省略时为默认 profile。
        #[serde(skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        workspace: String,
    },
    #[serde(rename = "job.run")]
    JobRun {
        id: u64,
        instance_id: String,
        generation: u64,
        argv: Vec<String>,
        /// 已授权的绝对路径或策略保留变量表达式。
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// 任务环境变量；identity.environment 固定值受保护。
        #[serde(skip_serializing_if = "Option::is_none")]
        env: Option<BTreeMap<String, String>>,
        /// Base64 任务输入，最多 1 MiB。
        #[serde(skip_serializing_if = "Option::is_none")]
        stdin: Option<String>,
        /// 正整数毫秒；Linux 上可收紧策略 wall_time。
        #[serde(skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        /// stdout+stderr 合计预算，协议上限 1 MiB。
        #[serde(skip_serializing_if = "Option::is_none")]
        max_output_bytes: Option<u64>,
        /// 本次任务的文件系统收紧；省略时只受已注册策略约束。
        #[serde(skip_serializing_if = "Option::is_none")]
        restrictions: Option<JobRestrictions>,
    },
    #[serde(rename = "job.wait")]
    JobWait {
        id: u64,
        job_id: String,
        /// 0..=1000
        timeout_ms: u64,
    },
    #[serde(rename = "job.kill")]
    JobKill { id: u64, job_id: String },
    #[serde(rename = "job.forget")]
    JobForget { id: u64, job_id: String },
    #[serde(rename = "policy.forget")]
    PolicyForget {
        id: u64,
        instance_id: String,
        generation: u64,
    },
}


/// 一次任务的文件系统收紧，只能是已注册策略授权范围的子集。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct JobRestrictions {
    #[serde(skip_serializing_if = "JobFilesystem::is_empty")]
    pub filesystem: JobFilesystem,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct JobFilesystem {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub read_only: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub read_write: Vec<String>,
    /// 目录级拒绝。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
}

impl JobFilesystem {
    fn is_empty(&self) -> bool {
        self.read_only.is_empty() && self.read_write.is_empty() && self.deny.is_empty()
    }
}

// ---------- 响应 ----------

/// 结果载荷。骨架只显式建模 provider 消费的字段，
/// 其余（准备报告、摘要、审计指针）以原始 JSON 保留，供诊断透传。
#[derive(Debug, Default, Deserialize)]
pub struct JobResult {
    /// 退出原因；正常退出的码映射到 `exit_code`。
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// 结束原因，例如 exited、timeout、output_limit。
    #[serde(default)]
    pub reason: Option<serde_json::Value>,
    /// 整个进程树是否已回收。
    #[serde(default)]
    pub reaped: Option<bool>,
    /// Base64 编码的 stdout / stderr。
    #[serde(default)]
    pub stdout: Option<String>,
    #[serde(default)]
    pub stderr: Option<String>,
    #[serde(default)]
    pub cleanup: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum Response {
    #[serde(rename = "hello_ok")]
    HelloOk {
        id: u64,
        proto: u32,
        #[serde(default)]
        version: String,
        #[serde(default)]
        features: Vec<String>,
    },
    #[serde(rename = "probe_ok")]
    ProbeOk {
        id: u64,
        #[serde(default)]
        evidence: serde_json::Value,
    },
    #[serde(rename = "policy_ok")]
    PolicyOk {
        id: u64,
        instance_id: String,
        generation: u64,
        #[serde(default)]
        document_hash: String,
    },
    #[serde(rename = "job.started")]
    JobStarted {
        id: u64,
        job_id: String,
        instance_id: String,
        generation: u64,
        #[serde(default)]
        preparation: serde_json::Value,
    },
    #[serde(rename = "job.pending")]
    JobPending { id: u64, job_id: String },
    #[serde(rename = "job.done")]
    JobDone {
        id: u64,
        job_id: String,
        #[serde(default)]
        result: JobResult,
    },
    #[serde(rename = "job.killed")]
    JobKilled { id: u64, job_id: String },
    #[serde(rename = "error")]
    Error {
        id: u64,
        #[serde(default)]
        code: String,
        #[serde(default)]
        message: String,
        #[serde(default)]
        exit_code: Option<i32>,
    },
    /// 未建模的响应类型；新增消息不破坏旧客户端。
    #[serde(other)]
    Other,
}

// ---------- 帧编解码 ----------

pub fn encode_frame(request: &Request) -> serde_json::Result<Vec<u8>> {
    let body = serde_json::to_vec(request)?;
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

pub async fn decode_frame(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
) -> std::io::Result<Response> {
    use tokio::io::AsyncReadExt;
    let mut length = [0u8; 4];
    reader.read_exact(&mut length).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "hypershell frame length out of protocol range",
        ));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("hypershell frame is not valid JSON: {error}"),
        )
    })
}
