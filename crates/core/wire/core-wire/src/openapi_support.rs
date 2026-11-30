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

pub(crate) fn serialize_additional_properties<S: serde::Serializer, T: Serialize>(
    fields: &std::collections::BTreeMap<String, T>,
    declared: &[&str],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if let Some(key) = declared.iter().find(|key| fields.contains_key(**key)) {
        return Err(serde::ser::Error::custom(format_args!(
            "additional property duplicates declared field {key}"
        )));
    }
    fields.serialize(serializer)
}

pub(crate) mod command_uuids {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    fn validate<E: serde::de::Error>(values: &[String]) -> Result<(), E> {
        if values.is_empty() || values.iter().any(String::is_empty) {
            return Err(E::custom(
                "commandUuids must contain at least one non-empty entry",
            ));
        }
        Ok(())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<String>, D::Error> {
        let values = Vec::<String>::deserialize(input)?;
        validate(&values)?;
        Ok(values)
    }

    pub fn serialize<S: Serializer>(values: &[String], output: S) -> Result<S::Ok, S::Error> {
        validate::<serde::de::value::Error>(values).map_err(serde::ser::Error::custom)?;
        values.serialize(output)
    }
}
