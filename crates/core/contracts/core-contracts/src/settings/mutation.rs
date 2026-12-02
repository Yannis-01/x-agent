use super::SettingsValue as Value;
use super::{Document, LayerHash, WritableSource};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum SettingsEdit {
    Set { path: String, value: Value },
    Remove { path: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingsMutation {
    Patch(Document),
    Edits(Vec<SettingsEdit>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WriteFields {
    pub source: WritableSource,
    pub hash: LayerHash,
    #[serde(flatten)]
    pub mutation: SettingsMutation,
}

impl<'de> Deserialize<'de> for WriteFields {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            source: WritableSource,
            hash: LayerHash,
            #[serde(default, deserialize_with = "provided")]
            patch: Option<Value>,
            #[serde(default, deserialize_with = "provided")]
            edits: Option<Vec<SettingsEdit>>,
        }
        fn provided<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
            d: D,
        ) -> Result<Option<T>, D::Error> {
            T::deserialize(d).map(Some)
        }
        let Wire {
            source,
            hash,
            patch,
            edits,
        } = Wire::deserialize(deserializer)?;
        match (patch, edits) {
            (Some(Value::Object(patch)), None) => Ok(Self::patch(source, hash, patch)),
            (Some(_), None) => Err(serde::de::Error::custom("patch must be a settings object")),
            (None, Some(edits)) => Ok(Self::edits(source, hash, edits)),
            _ => Err(serde::de::Error::custom(
                "Exactly one of patch and edits is required",
            )),
        }
    }
}

impl WriteFields {
    pub fn patch(source: WritableSource, hash: LayerHash, patch: Document) -> Self {
        Self {
            source,
            hash,
            mutation: SettingsMutation::Patch(patch),
        }
    }
    pub fn edits(source: WritableSource, hash: LayerHash, edits: Vec<SettingsEdit>) -> Self {
        Self {
            source,
            hash,
            mutation: SettingsMutation::Edits(edits),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteResult {
    pub changed: bool,
    pub hash: LayerHash,
}
