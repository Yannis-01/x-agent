//! A JSON settings value retains the number token used on disk. This allows an
//! unrelated setting to be edited without rounding integers or decimal fractions.
use super::{Document, SettingsNumber};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{Error, MapAccess, Visitor},
};
use serde_json::value::RawValue;
use std::fmt;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum SettingsValue {
    #[default]
    Null,
    Bool(bool),
    Number(SettingsNumber),
    String(String),
    Array(Vec<Self>),
    Object(Document),
}

impl SettingsValue {
    pub(super) fn from_serializable<T: Serialize>(value: &T) -> serde_json::Result<Self> {
        parse_value(&serde_json::value::to_raw_value(value)?, 0)
    }
    pub fn as_number(&self) -> Option<&SettingsNumber> {
        if let Self::Number(value) = self {
            Some(value)
        } else {
            None
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Self::String(value) = self {
            Some(value)
        } else {
            None
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        if let Self::Bool(value) = self {
            Some(*value)
        } else {
            None
        }
    }
    pub fn as_array(&self) -> Option<&Vec<Self>> {
        if let Self::Array(value) = self {
            Some(value)
        } else {
            None
        }
    }
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Self>> {
        if let Self::Array(value) = self {
            Some(value)
        } else {
            None
        }
    }
    pub fn as_object(&self) -> Option<&Document> {
        if let Self::Object(value) = self {
            Some(value)
        } else {
            None
        }
    }
    pub fn as_object_mut(&mut self) -> Option<&mut Document> {
        if let Self::Object(value) = self {
            Some(value)
        } else {
            None
        }
    }
    pub fn get(&self, key: &str) -> Option<&Self> {
        self.as_object()?.get(key)
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
    pub fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }
    pub fn is_number(&self) -> bool {
        matches!(self, Self::Number(_))
    }
    pub fn is_boolean(&self) -> bool {
        matches!(self, Self::Bool(_))
    }
    pub fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }
    pub fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }
}

impl std::ops::Index<&str> for SettingsValue {
    type Output = Self;
    fn index(&self, key: &str) -> &Self {
        self.get(key).unwrap_or(&Self::Null)
    }
}
impl std::ops::Index<usize> for SettingsValue {
    type Output = Self;
    fn index(&self, index: usize) -> &Self {
        self.as_array()
            .and_then(|items| items.get(index))
            .unwrap_or(&Self::Null)
    }
}
impl std::ops::IndexMut<&str> for SettingsValue {
    fn index_mut(&mut self, key: &str) -> &mut Self {
        if self.is_null() {
            *self = Self::Object(Document::new());
        }
        self.as_object_mut()
            .expect("settings value must be an object")
            .entry(key.to_owned())
            .or_default()
    }
}
impl std::ops::IndexMut<usize> for SettingsValue {
    fn index_mut(&mut self, index: usize) -> &mut Self {
        &mut self
            .as_array_mut()
            .expect("settings value must be an array")[index]
    }
}
impl PartialEq<str> for SettingsValue {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == Some(other)
    }
}
impl PartialEq<&str> for SettingsValue {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(*other)
    }
}
impl PartialEq<bool> for SettingsValue {
    fn eq(&self, other: &bool) -> bool {
        self.as_bool() == Some(*other)
    }
}
impl PartialEq<serde_json::Value> for SettingsValue {
    fn eq(&self, other: &serde_json::Value) -> bool {
        use serde_json::Value;
        match (self, other) {
            (Self::Null, Value::Null) => true,
            (Self::String(a), Value::String(b)) => a == b,
            (Self::Bool(a), Value::Bool(b)) => a == b,
            (Self::Number(a), Value::Number(b)) => a.as_str() == b.to_string(),
            (Self::Array(a), Value::Array(b)) => a == b,
            (Self::Object(a), Value::Object(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(k, v)| b.get(k).is_some_and(|other| v == other))
            }
            _ => false,
        }
    }
}
impl fmt::Display for SettingsValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&serde_json::to_string(self).map_err(|_| fmt::Error)?)
    }
}

impl From<serde_json::Value> for SettingsValue {
    fn from(value: serde_json::Value) -> Self {
        use serde_json::Value;
        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(value),
            Value::Number(value) => Self::Number(SettingsNumber(
                RawValue::from_string(value.to_string()).expect("serde_json number is valid JSON"),
            )),
            Value::String(value) => Self::String(value),
            Value::Array(values) => Self::Array(values.into_iter().map(Self::from).collect()),
            Value::Object(values) => Self::Object(
                values
                    .into_iter()
                    .map(|(k, v)| (k, Self::from(v)))
                    .collect(),
            ),
        }
    }
}

impl From<&str> for SettingsValue {
    fn from(value: &str) -> Self {
        Self::String(value.into())
    }
}
impl From<String> for SettingsValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}
impl From<bool> for SettingsValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

macro_rules! from_integer {
    ($($integer:ty),+) => { $(
        impl From<$integer> for SettingsValue {
            fn from(value: $integer) -> Self {
                let raw = RawValue::from_string(value.to_string()).expect("integer is valid JSON");
                Self::Number(SettingsNumber(raw))
            }
        }
    )+ };
}
from_integer!(
    u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
);

impl From<f64> for SettingsValue {
    fn from(value: f64) -> Self {
        Self::from(serde_json::Value::from(value))
    }
}
impl From<f32> for SettingsValue {
    fn from(value: f32) -> Self {
        Self::from(serde_json::Value::from(value))
    }
}

impl<'de> Deserialize<'de> for SettingsValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        parse_value(&raw, 0).map_err(D::Error::custom)
    }
}

fn parse_value(raw: &RawValue, depth: usize) -> Result<SettingsValue, serde_json::Error> {
    if depth > 128 {
        return Err(serde_json::Error::custom(
            "settings nesting exceeds 128 levels",
        ));
    }
    let text = raw.get();
    match text.as_bytes()[0] {
        b'{' => serde_json::Deserializer::from_str(text)
            .deserialize_map(ObjectVisitor(depth))
            .map(SettingsValue::Object),
        b'[' => {
            let elements: Vec<&RawValue> = serde_json::from_str(text)?;
            elements
                .into_iter()
                .map(|value| parse_value(value, depth + 1))
                .collect::<Result<_, _>>()
                .map(SettingsValue::Array)
        }
        b'"' => serde_json::from_str(text).map(SettingsValue::String),
        b't' => Ok(SettingsValue::Bool(true)),
        b'f' => Ok(SettingsValue::Bool(false)),
        b'n' => Ok(SettingsValue::Null),
        _ => Ok(SettingsValue::Number(SettingsNumber(raw.to_owned()))),
    }
}

struct ObjectVisitor(usize);
impl<'de> Visitor<'de> for ObjectVisitor {
    type Value = Document;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a settings object")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Document, M::Error> {
        let mut obj = Document::new();
        while let Some((key, raw)) = map.next_entry::<String, &'de RawValue>()? {
            if obj.contains_key(&key) {
                return Err(M::Error::custom("duplicate member in settings object"));
            }
            obj.insert(key, parse_value(raw, self.0 + 1).map_err(M::Error::custom)?);
        }
        Ok(obj)
    }
}
