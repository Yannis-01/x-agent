//! CodeAgent v1 的 Protobuf 消息与 Worker gRPC 契约，以及生态 sidecar 边界契约 C-B 的通道编解码（[`boundary`]）。

pub mod v1 {
    pub mod client {
        tonic::include_proto!("codeagent.v1.client");
    }

    pub mod common {
        tonic::include_proto!("codeagent.v1.common");
    }

    pub mod plugin {
        tonic::include_proto!("codeagent.v1.plugin");
    }

    pub mod worker {
        tonic::include_proto!("codeagent.v1.worker");
    }
}

pub use v1::{client, common, plugin, worker};

/// 与生成代码使用同一套定义的发布 descriptor set。
pub const FILE_DESCRIPTOR_SET: &[u8] = tonic::include_file_descriptor_set!("codeagent.v1");

pub mod boundary;
