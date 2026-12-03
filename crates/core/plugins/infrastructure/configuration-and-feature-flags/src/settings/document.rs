//! Lossless settings-object decoding. Preserve unknown decimal values and reject ambiguous
//! duplicate keys before the writer can lose data. Comments are removed only outside strings.
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError, SettingsValue};
use std::fmt;

pub fn parse_flag(input: &str) -> Result<Document, SettingsError> {
    match serde_json::from_str::<SettingsValue>(input).map_err(syntax)? {
        SettingsValue::Object(map) => Ok(map),
        _ => Err(SettingsError::SourceSyntax(
            "settings root must be an object".into(),
        )),
    }
}

pub fn parse_file(bytes: &[u8]) -> Result<Document, SettingsError> {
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
