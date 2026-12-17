//! Workflow 脚本的静态合同校验。
//!
//! 校验只读脚本文本，不执行、不派生、不落盘；每次调用给出稳定的错误码与
//! 逐条修复建议，供模型或脚本作者定点修改。判定顺序固定：
//! 空脚本 → Markdown 围栏 → 禁用能力 → 非确定性 → TS 语法 → 额外导出 →
//! 旧包装 → `meta` 定位与字段 → 空脚本判定 → 串行反模式。
//!
//! 关键字与调用计数在**掩码视图**上匹配：字符串内容、模板字符串与注释被替换
//! 为空格，字节长度保持不变，因此 `"import fs"` 或注释里的 `Date.now()` 不会
//! 误报，而同一位置仍能用于回溯原文。

/// 错误码：脚本为空，或既无 `agent()` 调用也无返回值。
pub const EMPTY_SCRIPT: &str = "empty_script";

/// 错误码：脚本里出现 Markdown 代码围栏。
pub const MARKDOWN_FENCE: &str = "markdown_fence";

/// 错误码：脚本使用了合同禁止的能力（`import`、`process`、`fs`、`globalThis`、`yield`）。
pub const CAPABILITY: &str = "capability";

/// 错误码：脚本使用了非确定性来源（`Date.now`、`Math.random`、`new Date()`）。
pub const NONDETERMINISTIC: &str = "nondeterministic";

/// 错误码：脚本使用了 TypeScript 语法。
pub const TYPESCRIPT: &str = "typescript";

/// 错误码：脚本导出超过 `meta` 一处，或使用了 `export default`。
pub const EXPORT: &str = "export";

/// 错误码：脚本使用了旧的 `workflow(...)` 包装。
pub const LEGACY_WRAPPER: &str = "legacy_wrapper";

/// 错误码：脚本没有 `meta` 字面量。
pub const META_MISSING: &str = "meta_missing";

/// 错误码：`meta` 不是第一条语句。
pub const META_NOT_FIRST: &str = "meta_not_first";

/// 错误码：`meta` 缺少必需字段或字段不合法。
pub const META_FIELD: &str = "meta_field";

/// 错误码：脚本串行调用 `agent()` 过多且没有并发或顺序原语。
pub const SERIAL_MEGA: &str = "serial_mega";

/// 一条合同诊断：稳定错误码、固定说明、修复建议与最小可运行正例。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    /// 稳定错误码，供调用方按码分支；不会随文案变化。
    pub code: &'static str,
    /// 固定说明；不包含脚本内容、提示词或路径。
    pub message: &'static str,
    /// 修复建议：一句话说明怎么改。
    pub fix: &'static str,
    /// 最小可运行正例，供脚本作者对照。
    pub example: &'static str,
}

/// 通过校验的脚本元信息。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Meta {
    /// 工作流名称。
    pub name: String,
    /// 工作流描述。
    pub description: String,
    /// 阶段标题，按声明顺序。
    pub phases: Vec<String>,
}

impl Meta {
    /// 构造一份通过校验的元信息；字段由 [`validate`] 从脚本字面量中取出。
    fn new(name: String, description: String, phases: Vec<String>) -> Self {
        Self {
            name,
            description,
            phases,
        }
    }
}

/// 校验一段 Workflow 脚本。
///
/// 成功时返回脚本 `meta` 的解析结果；失败时返回全部诊断，按判定顺序排列。
/// 校验不执行脚本，也不读取脚本以外的任何输入。
pub fn validate(source: &str) -> Result<Meta, Vec<Diagnostic>> {
    let mut diagnostics = Vec::new();
    if source.trim().is_empty() {
        diagnostics.push(diagnostic(EMPTY_SCRIPT));
        return Err(diagnostics);
    }
    let fenced = source.contains("```");
    if fenced {
        diagnostics.push(diagnostic(MARKDOWN_FENCE));
    }
    let code = mask(source);
    if has_forbidden_capability(&code) {
        diagnostics.push(diagnostic(CAPABILITY));
    }
    if has_nondeterminism(&code) {
        diagnostics.push(diagnostic(NONDETERMINISTIC));
    }
    if has_typescript(&code) {
        diagnostics.push(diagnostic(TYPESCRIPT));
    }
    if has_extra_export(&code) {
        diagnostics.push(diagnostic(EXPORT));
    }
    if has_legacy_wrapper(&code) {
        diagnostics.push(diagnostic(LEGACY_WRAPPER));
    }
    // 带围栏的脚本已经不可用，不再要求它具备可解析的 meta 与主体。
    if fenced {
        return Err(diagnostics);
    }
    let meta = match parse_meta(source, &code) {
        Ok(meta) => Some(meta),
        Err(meta_diagnostics) => {
            diagnostics.extend(meta_diagnostics);
            None
        }
    };
    if !has_agent_or_return(&code) {
        diagnostics.push(diagnostic(EMPTY_SCRIPT));
    }
    if is_serial_mega(&code) {
        diagnostics.push(diagnostic(SERIAL_MEGA));
    }
    match meta {
        Some(meta) if diagnostics.is_empty() => Ok(meta),
        _ => Err(diagnostics),
    }
}

/// 按错误码取固定的说明、修复建议与最小正例。
fn diagnostic(code: &'static str) -> Diagnostic {
    match code {
        EMPTY_SCRIPT => Diagnostic {
            code,
            message: "the script is empty or has neither an agent() call nor a return value",
            fix: "write a meta literal, at least one agent() call, and return the result",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }\nconst result = await agent('do the work')\nreturn result",
        },
        MARKDOWN_FENCE => Diagnostic {
            code,
            message: "the script contains a Markdown code fence",
            fix: "remove the ``` fences and submit the raw script",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }\nreturn 1",
        },
        CAPABILITY => Diagnostic {
            code,
            message: "the script uses a capability that is not allowed",
            fix: "remove import/process/fs/globalThis/yield; reach the workspace only through agent()",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }\nreturn await agent('inspect the workspace')",
        },
        NONDETERMINISTIC => Diagnostic {
            code,
            message: "the script uses a non-deterministic value",
            fix: "remove Date.now, Math.random and new Date(); derive values from args or agent() results",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }\nreturn await agent('stamp the result')",
        },
        TYPESCRIPT => Diagnostic {
            code,
            message: "the script uses TypeScript syntax",
            fix: "write plain JavaScript without interfaces, enums, type annotations or `as`",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }\nreturn 1",
        },
        EXPORT => Diagnostic {
            code,
            message: "the script exports more than the meta literal",
            fix: "keep a single `export const meta` and remove every other export",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }\nreturn 1",
        },
        LEGACY_WRAPPER => Diagnostic {
            code,
            message: "the script uses the legacy workflow(...) wrapper",
            fix: "declare `const meta = { ... }` as the first statement instead",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }",
        },
        META_MISSING => Diagnostic {
            code,
            message: "the script has no meta literal",
            fix: "start the script with `export const meta = { name, description, phases }`",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }",
        },
        META_NOT_FIRST => Diagnostic {
            code,
            message: "the meta literal is not the first statement",
            fix: "move the meta literal to the first statement; only whitespace and comments may precede it",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }",
        },
        META_FIELD => Diagnostic {
            code,
            message: "the meta literal is missing a required field",
            fix: "declare name, description and a non-empty phases array of { title } objects",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }",
        },
        _ => Diagnostic {
            code: SERIAL_MEGA,
            message: "the script calls agent() serially too many times",
            fix: "use parallel(), sequential() or pipeline() after a few serial calls",
            example: "export const meta = { name: 'demo', description: 'demo', phases: [{ title: 'run' }] }\nconst files = await agent('list files')\nawait parallel(files.map(file => () => agent(`inspect ${file}`)))\nreturn files",
        },
    }
}

/// 掩码视图：字符串、模板字符串与注释替换为空格，字节长度不变。
fn mask(source: &str) -> Vec<u8> {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let len = bytes.len();
    let mut index = 0;
    while index < len {
        match bytes[index] {
            b'/' if index + 1 < len && bytes[index + 1] == b'/' => {
                let mut cursor = index;
                while cursor < len && bytes[cursor] != b'\n' {
                    out[cursor] = b' ';
                    cursor += 1;
                }
                index = cursor;
            }
            b'/' if index + 1 < len && bytes[index + 1] == b'*' => {
                let mut cursor = index;
                while cursor < len {
                    out[cursor] = b' ';
                    if bytes[cursor] == b'*' && cursor + 1 < len && bytes[cursor + 1] == b'/' {
                        out[cursor + 1] = b' ';
                        cursor += 2;
                        break;
                    }
                    cursor += 1;
                }
                index = cursor;
            }
            b'\'' | b'"' => {
                index = mask_quoted(bytes, &mut out, index, bytes[index]);
            }
            b'`' if index + 2 < len && bytes[index + 1] == b'`' && bytes[index + 2] == b'`' => {
                // 围栏原样保留在代码视图里，交给围栏规则处理。
                index += 3;
            }
            b'`' => {
                index = mask_quoted(bytes, &mut out, index, b'`');
            }
            _ => index += 1,
        }
    }
    out
}

/// 把从 `start` 开始的引号字符串（或模板字符串）替换为空格，返回结束后的下标。
fn mask_quoted(bytes: &[u8], out: &mut [u8], start: usize, quote: u8) -> usize {
    let len = bytes.len();
    out[start] = b' ';
    let mut cursor = start + 1;
    while cursor < len {
        if bytes[cursor] == b'\\' {
            out[cursor] = b' ';
            if cursor + 1 < len {
                out[cursor + 1] = b' ';
            }
            cursor += 2;
            continue;
        }
        if bytes[cursor] == quote {
            out[cursor] = b' ';
            return cursor + 1;
        }
        out[cursor] = b' ';
        cursor += 1;
    }
    cursor
}

/// 在代码视图里查找一个词或调用；边界按标识符字符判断。
fn contains_token(code: &[u8], needle: &str) -> bool {
    find_token(code, needle).is_some()
}

/// 返回代码视图里第一个命中的下标。
fn find_token(code: &[u8], needle: &str) -> Option<usize> {
    let needle_bytes = needle.as_bytes();
    if needle_bytes.is_empty() || needle_bytes.len() > code.len() {
        return None;
    }
    let starts_with_ident = is_ident_byte(needle_bytes[0]);
    let ends_with_ident = is_ident_byte(needle_bytes[needle_bytes.len() - 1]);
    for index in 0..=code.len() - needle_bytes.len() {
        if &code[index..index + needle_bytes.len()] != needle_bytes {
            continue;
        }
        if starts_with_ident && index > 0 && is_ident_byte(code[index - 1]) {
            continue;
        }
        let end = index + needle_bytes.len();
        if ends_with_ident && end < code.len() && is_ident_byte(code[end]) {
            continue;
        }
        return Some(index);
    }
    None
}

/// 标识符字符：ASCII 字母、数字、下划线、`$`。
fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// 统计 `agent(` 调用的次数，`subagent(` 与 `agentType` 不计。
fn agent_call_count(code: &[u8]) -> usize {
    let needle = b"agent(";
    let mut count = 0;
    let mut index = 0;
    while index + needle.len() <= code.len() {
        if &code[index..index + needle.len()] == needle
            && (index == 0 || !is_ident_byte(code[index - 1]))
        {
            count += 1;
            index += needle.len();
            continue;
        }
        index += 1;
    }
    count
}

/// 是否含有禁用能力。
fn has_forbidden_capability(code: &[u8]) -> bool {
    contains_token(code, "import ")
        || contains_token(code, "require(")
        || contains_token(code, "process.")
        || contains_token(code, "fs.")
        || contains_token(code, "globalThis")
        || contains_token(code, "yield ")
}

/// 是否使用非确定性来源。
fn has_nondeterminism(code: &[u8]) -> bool {
    contains_token(code, "Date.now")
        || contains_token(code, "Math.random")
        || contains_token(code, "new Date(")
}

/// 是否使用 TypeScript 语法。
fn has_typescript(code: &[u8]) -> bool {
    contains_token(code, "interface ")
        || contains_token(code, "enum ")
        || contains_token(code, "namespace ")
        || contains_token(code, "satisfies ")
        || contains_token(code, " as ")
        || contains_token(code, "import type")
}

/// 是否导出超过 `meta` 一处，或使用 `export default`。
fn has_extra_export(code: &[u8]) -> bool {
    if contains_token(code, "export default") {
        return true;
    }
    let mut count = 0;
    let mut index = 0;
    while let Some(found) = find_token(&code[index..], "export ") {
        count += 1;
        index += found + "export ".len();
    }
    count > 1
}

/// 是否使用旧的 `workflow(...)` 包装。
fn has_legacy_wrapper(code: &[u8]) -> bool {
    contains_token(code, "workflow(")
}

/// 是否既没有 `agent()` 调用也没有 `return`。
fn has_agent_or_return(code: &[u8]) -> bool {
    agent_call_count(code) > 0 || contains_token(code, "return")
}

/// 是否串行调用 `agent()` 过多且缺少并发或顺序原语。
fn is_serial_mega(code: &[u8]) -> bool {
    agent_call_count(code) >= 6
        && !contains_token(code, "parallel(")
        && !contains_token(code, "sequential(")
        && !contains_token(code, "pipeline(")
}

/// 跳过空白与（已被掩码的）注释。
fn skip_whitespace(code: &[u8], mut index: usize) -> usize {
    while index < code.len() && code[index].is_ascii_whitespace() {
        index += 1;
    }
    index
}

/// 读取一个标识符，返回文本与结束下标。
fn read_ident(code: &[u8], start: usize) -> (String, usize) {
    let mut end = start;
    while end < code.len() && is_ident_byte(code[end]) {
        end += 1;
    }
    let ident = String::from_utf8_lossy(&code[start..end]).into_owned();
    (ident, end)
}

/// 解析 `meta` 定位与字面量；失败时返回诊断。
fn parse_meta(source: &str, code: &[u8]) -> Result<Meta, Vec<Diagnostic>> {
    let mut index = skip_whitespace(code, 0);
    let (first, after_first) = read_ident(code, index);
    index = skip_whitespace(code, after_first);
    match first.as_str() {
        "export" => {
            let (second, after_second) = read_ident(code, index);
            if second != "const" {
                return Err(meta_error(code));
            }
            index = skip_whitespace(code, after_second);
            let (third, after_third) = read_ident(code, index);
            if third != "meta" {
                return Err(meta_error(code));
            }
            index = skip_whitespace(code, after_third);
        }
        "const" => {
            let (second, after_second) = read_ident(code, index);
            if second != "meta" {
                return Err(meta_error(code));
            }
            index = skip_whitespace(code, after_second);
        }
        _ => return Err(meta_error(code)),
    }
    if code.get(index) != Some(&b'=') {
        return Err(meta_error(code));
    }
    index = skip_whitespace(code, index + 1);
    if code.get(index) != Some(&b'{') {
        return Err(meta_error(code));
    }
    let end = matching_brace(source, index).ok_or_else(|| vec![diagnostic(META_FIELD)])?;
    let literal = &source[index..=end];
    parse_meta_literal(literal).map_err(|diagnostic| vec![diagnostic])
}

/// 定位失败时区分"没有 meta"与"meta 不是第一条语句"。
fn meta_error(code: &[u8]) -> Vec<Diagnostic> {
    if contains_token(code, "meta") {
        vec![diagnostic(META_NOT_FIRST)]
    } else {
        vec![diagnostic(META_MISSING)]
    }
}

/// 在原文里找到与 `start` 处 `{` 配对的 `}`，跳过字符串与注释。
fn matching_brace(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut depth = 0i32;
    let mut index = start;
    while index < len {
        match bytes[index] {
            b'\'' | b'"' | b'`' => {
                index = skip_quoted(bytes, index, bytes[index]);
                continue;
            }
            b'/' if index + 1 < len && bytes[index + 1] == b'/' => {
                while index < len && bytes[index] != b'\n' {
                    index += 1;
                }
                continue;
            }
            b'/' if index + 1 < len && bytes[index + 1] == b'*' => {
                index += 2;
                while index + 1 < len && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                    index += 1;
                }
                index = (index + 2).min(len);
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// 跳过一段引号字符串，返回结束下标。
fn skip_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let len = bytes.len();
    let mut index = start + 1;
    while index < len {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index] == quote {
            return index + 1;
        }
        index += 1;
    }
    index
}

/// 解析一个 `meta` 对象字面量。
fn parse_meta_literal(literal: &str) -> Result<Meta, Diagnostic> {
    let bytes = literal.as_bytes();
    let mut index = 0;
    let mut depth = 0i32;
    let mut name = None;
    let mut description = None;
    let mut phases = Vec::new();
    while index < bytes.len() {
        match bytes[index] {
            b'{' | b'[' => {
                depth += 1;
                index += 1;
            }
            b'}' | b']' => {
                depth -= 1;
                index += 1;
            }
            b'\'' | b'"' => {
                index = skip_quoted(bytes, index, bytes[index]);
            }
            b'`' => {
                index = skip_quoted(bytes, index, b'`');
            }
            byte if byte.is_ascii_alphabetic() && depth == 1 => {
                let (ident, after_ident) = read_ident(bytes, index);
                let mut cursor = skip_whitespace(bytes, after_ident);
                if bytes.get(cursor) == Some(&b':') {
                    cursor = skip_whitespace(bytes, cursor + 1);
                    match ident.as_str() {
                        "name" => {
                            let (value, next) = parse_string(bytes, cursor)?;
                            name = Some(value);
                            index = next;
                        }
                        "description" => {
                            let (value, next) = parse_string(bytes, cursor)?;
                            description = Some(value);
                            index = next;
                        }
                        "phases" => {
                            let (titles, next) = parse_phases(bytes, cursor)?;
                            phases = titles;
                            index = next;
                        }
                        _ => {
                            index = skip_value(bytes, cursor)?;
                        }
                    }
                } else {
                    index = after_ident;
                }
            }
            _ => index += 1,
        }
    }
    match (name, description) {
        (Some(name), Some(description)) if !phases.is_empty() => {
            Ok(Meta::new(name, description, phases))
        }
        _ => Err(diagnostic(META_FIELD)),
    }
}

/// 解析一个字符串字面量，返回解码后的文本与结束下标。
fn parse_string(bytes: &[u8], start: usize) -> Result<(String, usize), Diagnostic> {
    let Some(&quote) = bytes.get(start) else {
        return Err(diagnostic(META_FIELD));
    };
    if quote != b'\'' && quote != b'"' && quote != b'`' {
        return Err(diagnostic(META_FIELD));
    }
    let mut decoded = Vec::new();
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => {
                let Some(&escaped) = bytes.get(index + 1) else {
                    return Err(diagnostic(META_FIELD));
                };
                match escaped {
                    b'n' => decoded.push(b'\n'),
                    b't' => decoded.push(b'\t'),
                    b'r' => decoded.push(b'\r'),
                    b'u' => {
                        let Some(hex) = bytes.get(index + 2..index + 6) else {
                            return Err(diagnostic(META_FIELD));
                        };
                        let hex = std::str::from_utf8(hex).map_err(|_| diagnostic(META_FIELD))?;
                        let value =
                            u32::from_str_radix(hex, 16).map_err(|_| diagnostic(META_FIELD))?;
                        let character =
                            char::from_u32(value).ok_or_else(|| diagnostic(META_FIELD))?;
                        let mut buffer = [0_u8; 4];
                        decoded.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
                        index += 6;
                        continue;
                    }
                    other => decoded.push(other),
                }
                index += 2;
            }
            byte if byte == quote => {
                let text = String::from_utf8(decoded).map_err(|_| diagnostic(META_FIELD))?;
                return Ok((text, index + 1));
            }
            other => {
                decoded.push(other);
                index += 1;
            }
        }
    }
    Err(diagnostic(META_FIELD))
}

/// 解析 `phases` 数组，收集其中所有 `title` 字符串。
fn parse_phases(bytes: &[u8], start: usize) -> Result<(Vec<String>, usize), Diagnostic> {
    if bytes.get(start) != Some(&b'[') {
        return Err(diagnostic(META_FIELD));
    }
    let mut index = start;
    let mut depth = 0i32;
    let mut titles = Vec::new();
    while index < bytes.len() {
        match bytes[index] {
            b'[' | b'{' => {
                depth += 1;
                index += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Ok((titles, index + 1));
                }
                index += 1;
            }
            b'}' => {
                depth -= 1;
                index += 1;
            }
            b'\'' | b'"' | b'`' => {
                index = skip_quoted(bytes, index, bytes[index]);
            }
            byte if byte.is_ascii_alphabetic() => {
                let (ident, after_ident) = read_ident(bytes, index);
                let mut cursor = skip_whitespace(bytes, after_ident);
                if ident == "title" && bytes.get(cursor) == Some(&b':') {
                    cursor = skip_whitespace(bytes, cursor + 1);
                    let (title, next) = parse_string(bytes, cursor)?;
                    titles.push(title);
                    index = next;
                } else {
                    index = after_ident;
                }
            }
            _ => index += 1,
        }
    }
    Err(diagnostic(META_FIELD))
}

/// 跳过任意一个值（未知 meta 键用），返回结束下标。
fn skip_value(bytes: &[u8], start: usize) -> Result<usize, Diagnostic> {
    let mut index = start;
    let mut depth = 0i32;
    while index < bytes.len() {
        match bytes[index] {
            b'\'' | b'"' | b'`' => {
                if depth == 0 {
                    return Ok(skip_quoted(bytes, index, bytes[index]));
                }
                index = skip_quoted(bytes, index, bytes[index]);
            }
            b'{' | b'[' => {
                depth += 1;
                index += 1;
            }
            b'}' | b']' => {
                if depth == 0 {
                    return Ok(index);
                }
                depth -= 1;
                index += 1;
            }
            b',' if depth == 0 => return Ok(index),
            _ => index += 1,
        }
    }
    Ok(index)
}
