//! Content identity for settings, deliberately independent of serde's map and number formatting.
use configuration_and_feature_flags_contracts::settings::{
    Document, SettingsNumber, SettingsValue as Value,
};
use configuration_and_feature_flags_contracts::settings::{
    EffectiveHash, LayerHash, SettingsError,
};
use sha2::{Digest, Sha256};

pub fn missing_hash() -> LayerHash {
    LayerHash::from_bytes(Sha256::digest([0]).into())
}

pub fn layer_hash(document: &Document) -> Result<LayerHash, SettingsError> {
    let mut bytes = vec![1];
    encode_object(document, &mut bytes)?;
    Ok(LayerHash::from_bytes(Sha256::digest(bytes).into()))
}

pub fn combined_layer_hash(
    settings_hash: LayerHash,
    cac_present_hash: Option<LayerHash>,
) -> LayerHash {
    let Some(cac_hash) = cac_present_hash else {
        return settings_hash;
    };
    let mut bytes = Vec::with_capacity(1 + 32 + 32);
    bytes.push(2);
    bytes.extend_from_slice(settings_hash.as_bytes());
    bytes.extend_from_slice(cac_hash.as_bytes());
    LayerHash::from_bytes(Sha256::digest(bytes).into())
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
        Value::Number(n) => encode_number(n, out),
        Value::Bool(true) => out.extend(b"true"),
        Value::Bool(false) => out.extend(b"false"),
        Value::Null => out.extend(b"null"),
    }
    Ok(())
}

// Preserve the existing hash vectors: use fixed notation for leading exponents -6..=20.
fn encode_number(number: &SettingsNumber, out: &mut Vec<u8>) {
    let (negative, digits, exponent) = number.decimal_parts();
    let digits = digits.as_bytes();
    if negative {
        out.push(b'-');
    }
    if let Ok(k @ -6..=20) = exponent.parse::<i32>() {
        let point = k + 1;
        if point <= 0 {
            out.extend_from_slice(b"0.");
            out.extend(std::iter::repeat_n(b'0', (-point) as usize));
            out.extend_from_slice(digits);
        } else {
            let point = point as usize;
            let split = point.min(digits.len());
            out.extend_from_slice(&digits[..split]);
            if split < digits.len() {
                out.push(b'.');
                out.extend_from_slice(&digits[split..]);
            } else {
                out.extend(std::iter::repeat_n(b'0', point - split));
            }
        }
    } else {
        out.push(digits[0]);
        if digits.len() > 1 {
            out.push(b'.');
            out.extend_from_slice(&digits[1..]);
        }
        out.push(b'e');
        out.extend_from_slice(exponent.as_bytes());
    }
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
