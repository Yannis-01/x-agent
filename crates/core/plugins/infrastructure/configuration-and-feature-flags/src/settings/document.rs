//! Lossless settings-object decoding. Preserve unknown decimal values and reject ambiguous
//! duplicate keys before the writer can lose data. Comments are removed only outside strings.
use core_contracts::settings::SettingsError;
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::{Map, Value, value::RawValue};
use std::fmt;

type Object = Map<String, Value>;

pub fn parse_flag(input: &str) -> Result<Object, SettingsError> {
    let raw: &RawValue = serde_json::from_str(input).map_err(syntax)?;
    match parse_value(raw, 0)? {
        Value::Object(map) => Ok(map),
        _ => Err(SettingsError::SourceSyntax(
            "settings root must be an object".into(),
        )),
    }
}

pub fn parse_file(bytes: &[u8]) -> Result<Object, SettingsError> {
    let text = if let Some(utf16) = bytes.strip_prefix(&[0xff, 0xfe]) {
        decode_utf16(utf16, u16::from_le_bytes)?
    } else if let Some(utf16) = bytes.strip_prefix(&[0xfe, 0xff]) {
        decode_utf16(utf16, u16::from_be_bytes)?
    } else {
        std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
            .map_err(syntax)?
            .to_owned()
    };
    parse_flag(&strip_jsonc(text)?)
}

fn syntax(e: impl fmt::Display) -> SettingsError {
    SettingsError::SourceSyntax(e.to_string())
}

fn decode_utf16(input: &[u8], convert: fn([u8; 2]) -> u16) -> Result<String, SettingsError> {
    if !input.len().is_multiple_of(2) {
        return Err(syntax("truncated UTF-16 code unit"));
    }
    char::decode_utf16(input.as_chunks::<2>().0.iter().copied().map(convert))
        .collect::<Result<String, _>>()
        .map_err(syntax)
}

fn strip_jsonc(text: String) -> Result<String, SettingsError> {
    let mut bytes = text.into_bytes();
    let mut i = 0;
    let mut previous = None;
    let mut last_comma = None;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                previous = Some(b'"');
                last_comma = None;
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n') {
                    bytes[i] = b' ';
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let start = i;
                let Some(rel) = bytes[i + 2..].windows(2).position(|s| s == b"*/") else {
                    return Err(syntax("unterminated block comment"));
                };
                i += 4 + rel;
                for b in &mut bytes[start..i] {
                    if !matches!(*b, b'\r' | b'\n') {
                        *b = b' ';
                    }
                }
                continue;
            }
            b' ' | b'\n' | b'\r' | b'\t' => {
                i += 1;
                continue;
            }
            b',' if !matches!(previous, None | Some(b'[' | b'{' | b',' | b':')) => {
                last_comma = Some(i);
            }
            b']' | b'}' => {
                if let Some(comma) = last_comma.take() {
                    bytes[comma] = b' ';
                }
            }
            _ => last_comma = None,
        }
        previous = Some(bytes[i]);
        i += 1;
    }
    String::from_utf8(bytes).map_err(syntax)
}

// Reading members as RawValue avoids serde_json's private arbitrary_precision number
// tag colliding with a real user-provided key of the same name in an unknown object.
fn parse_value(raw: &RawValue, depth: usize) -> Result<Value, SettingsError> {
    if depth > 128 {
        return Err(syntax("settings nesting exceeds 128 levels"));
    }
    let text = raw.get();
    match text.as_bytes()[0] {
        b'{' => {
            let mut de = serde_json::Deserializer::from_str(text);
            de.deserialize_map(ObjectVisitor(depth))
                .map(Value::Object)
                .map_err(syntax)
        }
        b'[' => {
            let elements: Vec<&RawValue> = serde_json::from_str(text).map_err(syntax)?;
            elements
                .into_iter()
                .map(|v| parse_value(v, depth + 1))
                .collect::<Result<_, _>>()
                .map(Value::Array)
        }
        _ => Value::deserialize(&mut serde_json::Deserializer::from_str(text)).map_err(syntax),
    }
}

struct ObjectVisitor(usize);
impl<'de> Visitor<'de> for ObjectVisitor {
    type Value = Object;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a settings object")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Object, M::Error> {
        use serde::de::Error;
        let mut obj = Object::new();
        while let Some((name, raw)) = map.next_entry::<String, &'de RawValue>()? {
            if obj.contains_key(&name) {
                return Err(M::Error::custom("duplicate member in settings object"));
            }
            let val = parse_value(raw, self.0 + 1).map_err(M::Error::custom)?;
            obj.insert(name, val);
        }
        Ok(obj)
    }
}
