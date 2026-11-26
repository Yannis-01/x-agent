//! 严格解析声明清单，定义签名载荷的确定性编码。

use super::{ZipPackageError, archive::safe_path, is_metadata};
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, Visitor},
};
use std::{collections::BTreeMap, fmt};

pub(super) struct Checksums(BTreeMap<String, [u8; 32]>);

impl Checksums {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, ZipPackageError> {
        serde_json::from_slice(bytes)
            .map_err(|error| ZipPackageError::InvalidChecksums(error.to_string()))
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, &[u8; 32])> {
        self.0.iter().map(|(name, digest)| (name.as_str(), digest))
    }

    pub(super) fn contains(&self, path: &str) -> bool {
        self.0.contains_key(path)
    }

    pub(super) fn digest(&self, path: &str) -> Option<&[u8; 32]> {
        self.0.get(path)
    }

    pub(super) fn signing_payload(&self, manifest: &[u8], checksums_bytes: &[u8]) -> Vec<u8> {
        let mut payload = b"codeagent.plugin-package.v1\0".to_vec();
        append_field(&mut payload, manifest);
        append_field(&mut payload, checksums_bytes);
        payload.extend_from_slice(&(self.0.len() as u64).to_be_bytes());
        for (path, digest) in self.iter() {
            append_field(&mut payload, path.as_bytes());
            payload.extend_from_slice(digest);
        }
        payload
    }
}

fn append_field(payload: &mut Vec<u8>, bytes: &[u8]) {
    payload.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    payload.extend_from_slice(bytes);
}

impl<'de> Deserialize<'de> for Checksums {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ChecksumsVisitor;

        impl<'de> Visitor<'de> for ChecksumsVisitor {
            type Value = Checksums;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object mapping unique archive paths to SHA-256 digests")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                const MAX_DECLARATIONS: usize = 64;
                let mut digests = BTreeMap::new();
                while let Some((name, digest)) = access.next_entry::<String, String>()? {
                    if digests.len() == MAX_DECLARATIONS {
                        return Err(A::Error::custom("too many checksum declarations"));
                    }
                    if !safe_path(&name) || is_metadata(&name) {
                        return Err(A::Error::custom(format!(
                            "unsafe checksum declaration: {name}"
                        )));
                    }
                    let mut bytes = [0; 32];
                    hex::decode_to_slice(digest, &mut bytes).map_err(A::Error::custom)?;
                    if digests.insert(name, bytes).is_some() {
                        return Err(A::Error::custom("duplicate checksum path"));
                    }
                }
                Ok(Checksums(digests))
            }
        }

        deserializer.deserialize_map(ChecksumsVisitor)
    }
}
