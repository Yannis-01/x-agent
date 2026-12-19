//! 现代 JSONL 行的行首快扫助手：只读顶层字段并跳过不需要的值，不做整行反序列化。
//! 供写侧初始化与摘要计数等只需要少量顶层元信息的扫描复用。

pub(super) fn skip_ws(line: &[u8], mut at: usize) -> usize {
    while matches!(line.get(at), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        at += 1;
    }
    at
}

/// 读取不带转义的 JSON 字符串内容（返回不含引号的字节切片与结束后位置）。
pub(super) fn plain_string(line: &[u8], at: usize) -> Option<(&[u8], usize)> {
    if line.get(at) != Some(&b'"') {
        return None;
    }
    let start = at + 1;
    let mut index = start;
    loop {
        let byte = *line.get(index)?;
        match byte {
            b'"' => return Some((&line[start..index], index + 1)),
            b'\\' | 0x00..=0x1F => return None,
            _ => index += 1,
        }
    }
}

pub(super) fn parse_u64(line: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut index = at;
    let mut value = 0_u64;
    let mut digits = 0_usize;
    while let Some(byte) = line.get(index) {
        if !byte.is_ascii_digit() {
            break;
        }
        value = value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
        digits += 1;
        index += 1;
    }
    (digits > 0).then_some((value, index))
}

/// 跳过一个 JSON 值；用于快扫时越过行首的 timestamp 等字段。
pub(super) fn skip_json_value(line: &[u8], at: usize) -> Option<usize> {
    match line.get(at)? {
        b'"' => skip_string_value(line, at),
        b'{' | b'[' => skip_container(line, at),
        b't' => skip_literal(line, at, b"true"),
        b'f' => skip_literal(line, at, b"false"),
        b'n' => skip_literal(line, at, b"null"),
        b'-' | b'0'..=b'9' => skip_number(line, at),
        _ => None,
    }
}

/// 跳过一个可能含转义序列的 JSON 字符串（值字段常含 Windows 路径等反斜杠转义）。
pub(super) fn skip_string_value(line: &[u8], at: usize) -> Option<usize> {
    if line.get(at) != Some(&b'"') {
        return None;
    }
    let mut index = at + 1;
    loop {
        match *line.get(index)? {
            b'"' => return Some(index + 1),
            b'\\' => {
                let escaped = *line.get(index + 1)?;
                // `\uXXXX` 的十六进制位不是引号或反斜杠，按普通字符继续扫描即可。
                if escaped == b'u' {
                    if !line
                        .get(index + 2..index + 6)?
                        .iter()
                        .all(u8::is_ascii_hexdigit)
                    {
                        return None;
                    }
                    index += 6;
                } else {
                    index += 2;
                }
            }
            0x00..=0x1F => return None,
            _ => index += 1,
        }
    }
}

fn skip_literal(line: &[u8], at: usize, literal: &[u8]) -> Option<usize> {
    line.get(at..at + literal.len())?
        .eq(literal)
        .then_some(at + literal.len())
}

fn skip_number(line: &[u8], at: usize) -> Option<usize> {
    let mut index = at;
    if line.get(index) == Some(&b'-') {
        index += 1;
    }
    match line.get(index)? {
        b'0' => index += 1,
        b'1'..=b'9' => {
            index += 1;
            while line.get(index).is_some_and(u8::is_ascii_digit) {
                index += 1;
            }
        }
        _ => return None,
    }
    if line.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while line.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if start == index {
            return None;
        }
    }
    if matches!(line.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(line.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let start = index;
        while line.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if start == index {
            return None;
        }
    }
    Some(index)
}

fn skip_container(line: &[u8], at: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut index = at;
    let mut in_string = false;
    while let Some(&byte) = line.get(index) {
        if in_string {
            match byte {
                b'\\' => index += 1,
                b'"' => in_string = false,
                _ => {}
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(index + 1);
                    }
                }
                _ => {}
            }
        }
        index += 1;
    }
    None
}
