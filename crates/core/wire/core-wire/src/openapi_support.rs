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

impl<const VALUE: bool> schemars::JsonSchema for LiteralBool<VALUE> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        format!("LiteralBool_{VALUE}").into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({"type": "boolean", "const": VALUE})
    }
}

pub(crate) fn singleton_const(schema: &mut schemars::Schema) {
    if let Some([value]) = schema
        .get("enum")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
    {
        let value = value.clone();
        schema.remove("enum");
        schema.insert("const".into(), value);
    }
}

pub(crate) fn exclusive_union(schema: &mut schemars::Schema) {
    if let Some(variants) = schema.remove("anyOf") {
        schema.insert("oneOf".into(), variants);
    }
}

pub(crate) fn implicit_additional_properties(schema: &mut schemars::Schema) {
    if schema
        .get("additionalProperties")
        .is_some_and(|value| value == true)
    {
        schema.remove("additionalProperties");
    }
}

/// Required nullable field; serde's custom deserializer distinguishes null from absence.
pub(crate) struct Nullable<T>(std::marker::PhantomData<T>);

impl<T: schemars::JsonSchema> schemars::JsonSchema for Nullable<T> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        Option::<T>::schema_name()
    }
    fn inline_schema() -> bool {
        true
    }
    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        generator.subschema_for::<Option<T>>()
    }
}

/// Keeps a nullable union's non-null branch intact, including named references.
pub(crate) struct NullableUnion<T>(std::marker::PhantomData<T>);

impl<T: schemars::JsonSchema> schemars::JsonSchema for NullableUnion<T> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        Option::<T>::schema_name()
    }
    fn inline_schema() -> bool {
        true
    }
    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({"anyOf":[generator.subschema_for::<T>(), {"type":"null"}]})
    }
}

pub(crate) fn implicit_type(schema: &mut schemars::Schema) {
    schema.remove("type");
}

pub(crate) fn without_number_format(schema: &mut schemars::Schema) {
    schema.remove("format");
}

pub(crate) fn nonempty_strings(schema: &mut schemars::Schema) {
    if let Some(items) = schema.get_mut("items") {
        items["minLength"] = 1.into();
    }
}

pub(crate) fn object_schema(schema: &mut schemars::Schema) {
    schema.ensure_object();
}

pub(crate) fn string_map_values(schema: &mut schemars::Schema) {
    if let Some(values) = schema.get_mut("additionalProperties") {
        values["propertyNames"] = serde_json::json!({"type":"string"});
        if values["additionalProperties"] == true {
            values["additionalProperties"] = serde_json::json!({});
        }
    }
}

pub(crate) fn empty_properties(schema: &mut schemars::Schema) {
    schema
        .ensure_object()
        .entry("properties")
        .or_insert_with(|| serde_json::json!({}));
}

pub(crate) fn empty_required(schema: &mut schemars::Schema) {
    schema
        .ensure_object()
        .entry("required")
        .or_insert_with(|| serde_json::json!([]));
}

pub(crate) fn nullable_safe_integer(schema: &mut schemars::Schema) {
    if let Some(branch) = schema
        .get_mut("anyOf")
        .and_then(|branches| branches.get_mut(0))
        .and_then(serde_json::Value::as_object_mut)
    {
        branch.remove("format");
        branch.insert("minimum".into(), (-9_007_199_254_740_991_i64).into());
        branch.insert("maximum".into(), 9_007_199_254_740_991_i64.into());
    }
}

pub(crate) fn plugin_options_tuple(schema: &mut schemars::Schema) {
    if let Some(options) = schema
        .get_mut("prefixItems")
        .and_then(|items| items.get_mut(1))
    {
        options["propertyNames"] = serde_json::json!({"type":"string"});
        if options["additionalProperties"] == true {
            options["additionalProperties"] = serde_json::json!({});
        }
    }
}

pub(crate) fn unrestricted_string_first(schema: &mut schemars::Schema) {
    if let Some(branches) = schema
        .get_mut("anyOf")
        .and_then(serde_json::Value::as_array_mut)
    {
        branches.sort_by_key(|branch| branch.get("enum").is_some());
    }
}

pub(crate) fn unformatted_items(schema: &mut schemars::Schema) {
    if let Some(items) = schema
        .get_mut("items")
        .and_then(serde_json::Value::as_object_mut)
    {
        items.remove("format");
    }
}

pub(crate) fn unconstrained_items(schema: &mut schemars::Schema) {
    if schema.get("items").is_some_and(|items| items == true) {
        schema.insert("items".into(), serde_json::json!({}));
    }
}

pub(crate) fn open_properties(schema: &mut schemars::Schema) {
    if schema
        .get("additionalProperties")
        .is_some_and(|value| value == true)
    {
        schema.insert("additionalProperties".into(), serde_json::json!({}));
    }
}
