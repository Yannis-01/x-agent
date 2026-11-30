//! Content identity for settings, deliberately independent of serde's map and number formatting.
use core_contracts::settings::{EffectiveHash, LayerHash, SettingsError};
use num_bigint::BigInt;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub fn missing_hash() -> LayerHash {
    LayerHash::from_bytes(Sha256::digest([0]).into())
}

pub fn layer_hash(document: &Map<String, Value>) -> Result<LayerHash, SettingsError> {
    let mut bytes = vec![1];
    encode_object(document, &mut bytes)?;
    Ok(LayerHash::from_bytes(Sha256::digest(bytes).into()))
}

pub fn effective_hash(document: &Map<String, Value>) -> Result<EffectiveHash, SettingsError> {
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

fn encode_object(obj: &Map<String, Value>, out: &mut Vec<u8>) -> Result<(), SettingsError> {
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
        Value::Number(n) => out.extend(normalize_number(n.as_str())?.bytes()),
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

// Only valid JSON number tokens reach this function. Never materialize a string of
// zeros proportional to an input exponent (including exponents beyond i64).
fn normalize_number(original: &str) -> Result<String, SettingsError> {
    let negative = original.starts_with('-');
    let unsigned = original.strip_prefix('-').unwrap_or(original);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{integer}{fraction}");
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Ok("0".into());
    }
    let leading = digits.len() - significant.len();
    let significant = significant.trim_end_matches('0');
    let exponent: BigInt = exponent
        .parse()
        .map_err(|_| SettingsError::SourceSyntax("invalid decimal exponent".into()))?;
    let k: BigInt = exponent + BigInt::from(integer.len()) - BigInt::from(leading) - 1;
    let mut out = if negative {
        "-".to_owned()
    } else {
        String::new()
    };
    if let Ok(k @ -6..=20) = i32::try_from(&k) {
        let point = k + 1;
        if point <= 0 {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', (-point) as usize));
            out.push_str(significant);
        } else {
            let point = point as usize;
            let split = point.min(significant.len());
            out.push_str(&significant[..split]);
            if split < significant.len() {
                out.push('.');
                out.push_str(&significant[split..]);
            } else {
                out.extend(std::iter::repeat_n('0', point - split));
            }
        }
    } else {
        out.push_str(&significant[..1]);
        if significant.len() > 1 {
            out.push('.');
            out.push_str(&significant[1..]);
        }
        out.push('e');
        out.push_str(&k.to_string());
    }
    Ok(out)
}
