//! Content identity for settings, deliberately independent of serde's map and number formatting.
use core_contracts::settings::{Document, SettingsValue as Value};
use core_contracts::settings::{EffectiveHash, LayerHash, SettingsError};
use sha2::{Digest, Sha256};

pub fn missing_hash() -> LayerHash {
    LayerHash::from_bytes(Sha256::digest([0]).into())
}

pub fn layer_hash(document: &Document) -> Result<LayerHash, SettingsError> {
    let mut bytes = vec![1];
    encode_object(document, &mut bytes)?;
    Ok(LayerHash::from_bytes(Sha256::digest(bytes).into()))
}

pub fn effective_hash(document: &Document) -> Result<EffectiveHash, SettingsError> {
    let mut bytes = Vec::new();
    encode_object(document, &mut bytes)?;
    Ok(EffectiveHash::from_bytes(Sha256::digest(bytes).into()))
}

/// Stable key for JSON equality, including exact decimal equivalence in array merges.
pub(crate) fn canonical_value(value: &Value) -> Result<Vec<u8>, SettingsError> {
    let mut bytes = Vec::new();
    encode(value, &mut bytes)?;
    Ok(bytes)
}

fn encode_object(obj: &Document, out: &mut Vec<u8>) -> Result<(), SettingsError> {
    let mut entries: Vec<_> = obj.iter().collect();
    entries.sort_unstable_by(|(a, _), (b, _)| a.as_bytes().cmp(b.as_bytes()));
    out.push(b'{');
    for (i, (key, value)) in entries.into_iter().enumerate() {
        if i != 0 {
            out.push(b',');
        }
        encode_string(key, out);
        out.push(b':');
        encode(value, out)?;
    }
    out.push(b'}');
    Ok(())
}

fn encode(value: &Value, out: &mut Vec<u8>) -> Result<(), SettingsError> {
    match value {
        Value::Object(map) => encode_object(map, out)?,
        Value::Array(arr) => {
            out.push(b'[');
            for (i, item) in arr.iter().enumerate() {
                if i != 0 {
                    out.push(b',');
                }
                encode(item, out)?;
            }
            out.push(b']');
        }
        Value::String(s) => encode_string(s, out),
        Value::Number(n) => out.extend(n.canonical().bytes()),
        Value::Bool(true) => out.extend(b"true"),
        Value::Bool(false) => out.extend(b"false"),
        Value::Null => out.extend(b"null"),
    }
    Ok(())
}

fn encode_string(s: &str, out: &mut Vec<u8>) {
    let hex = b"0123456789abcdef";
    out.push(b'"');
    for b in s.bytes() {
        match b {
            b'\\' | b'"' => out.extend([b'\\', b]),
            0..=31 => out.extend([
                b'\\',
                b'u',
                b'0',
                b'0',
                hex[usize::from(b >> 4)],
                hex[usize::from(b & 15)],
            ]),
            _ => out.push(b),
        }
    }
    out.push(b'"');
}
