//! 对签名包中的插件状态 Schema 进行离线验证。迁移结果以宿主校验为准。

use super::PackageView;
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

mod shape;
mod strict_json;
#[cfg(test)]
#[path = "../../tests/unit/plugin_management/state_schema/tests.rs"]
mod tests;

use shape::Shape;

const MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum StateSchemaError {
    #[error("the signed package does not include its declared state schema")]
    Missing,
    #[error("state schema is invalid or uses unsupported JSON Schema rules")]
    Unsupported,
    #[error("state payload violates the signed schema")]
    InvalidState,
}

pub struct VerifiedStateSchema {
    shape: Shape,
    digest: String,
}

impl VerifiedStateSchema {
    pub fn from_package(package: &dyn PackageView) -> Result<Self, StateSchemaError> {
        let name = &package.plugin().manifest.state_schema;
        let (_, schema) = package
            .files()
            .find(|(path, _)| *path == name)
            .ok_or(StateSchemaError::Missing)?;
        Self::parse(schema)
    }

    fn parse(bytes: &[u8]) -> Result<Self, StateSchemaError> {
        let schema = parse_document(bytes).ok_or(StateSchemaError::Unsupported)?;
        let shape = Shape::compile(&schema, 0)?;
        Ok(Self {
            shape,
            digest: hex::encode(Sha256::digest(bytes)),
        })
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn validate(&self, bytes: &[u8]) -> Result<(), StateSchemaError> {
        let state = parse_document(bytes).ok_or(StateSchemaError::InvalidState)?;
        // 私有状态的传输与存储共同使用有界 JSON 对象。
        if state.is_object() && self.shape.matches(&state) {
            Ok(())
        } else {
            Err(StateSchemaError::InvalidState)
        }
    }
}

fn parse_document(bytes: &[u8]) -> Option<Value> {
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return None;
    }
    strict_json::parse(bytes).ok()
}
