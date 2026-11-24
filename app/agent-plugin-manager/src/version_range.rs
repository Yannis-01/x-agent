//! Manifest 中的兼容版本范围。

use semver::VersionReq;

pub(crate) fn parse_range(input: &str) -> Result<VersionReq, semver::Error> {
    match VersionReq::parse(input) {
        Ok(parsed) => return Ok(parsed),
        Err(error) if input.split_whitespace().count() < 2 => return Err(error),
        Err(_) => {}
    }

    // 详设允许用空格分隔比较项。转换成 semver 支持的逗号语法，保留非法空项供校验。
    let mut clauses = Vec::new();
    for clause in input.split(',') {
        let mut tokens = clause.split_whitespace().peekable();
        if tokens.peek().is_none() {
            clauses.push(String::new());
        }
        while let Some(token) = tokens.next() {
            let item = match token {
                "<" | "<=" | ">" | ">=" | "=" | "~" | "^" => match tokens.next() {
                    Some(version) => format!("{token}{version}"),
                    None => token.to_owned(),
                },
                _ => token.to_owned(),
            };
            clauses.push(item);
        }
    }
    VersionReq::parse(&clauses.join(", "))
}
