use serde::{Deserialize, Deserializer, Serialize};

/// A boolean field whose wire value is fixed by the schema.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "bool", into = "bool")]
pub struct LiteralBool<const VALUE: bool>;

impl<const VALUE: bool> TryFrom<bool> for LiteralBool<VALUE> {
    type Error = &'static str;

    fn try_from(value: bool) -> Result<Self, Self::Error> {
        if value == VALUE {
            Ok(Self)
        } else {
            Err("boolean does not match its schema literal")
        }
    }
}

impl<const VALUE: bool> From<LiteralBool<VALUE>> for bool {
    fn from(_: LiteralBool<VALUE>) -> bool {
        VALUE
    }
}

pub(crate) fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

pub(crate) fn nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}
