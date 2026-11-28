use cordis_rs::sdk::validation::{ConfigSchema, PathSegment, ValidationError, ValidationIssue};
use serde_json::{Value, json};

fn issue(message: &str) -> ValidationError {
    ValidationError::new([ValidationIssue::new(message).at(["port".into()])])
}
fn port(input: Value) -> Result<Value, ValidationError> {
    let text = input.as_str().unwrap_or("").trim();
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(issue("port must be a decimal integer"));
    }
    let value = text
        .parse::<u32>()
        .ok()
        .filter(|value| (1..=65535).contains(value))
        .ok_or_else(|| issue("port must be between 1 and 65535"))?;
    Ok(json!(value))
}
fn main() {
    let fixtures: Vec<Value> =
        serde_json::from_str(include_str!("../tests/fixtures/config_cases.json")).unwrap();
    let mut output = serde_json::Map::new();
    for fixture in fixtures {
        let fixed = fixture.clone();
        let schema = ConfigSchema::new(move |input| match fixed["kind"].as_str().unwrap() {
            "identity" => Ok(input),
            "port" => port(input),
            "reject" => Err(ValidationError::new(
                fixed["issues"].as_array().unwrap().iter().map(|issue| {
                    let path =
                        issue["path"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|key| match key {
                                Value::String(key) => PathSegment::Field(key.clone()),
                                Value::Number(index) => PathSegment::Index(
                                    usize::try_from(index.as_u64().unwrap()).unwrap(),
                                ),
                                _ => unreachable!("fixture path segment"),
                            });
                    ValidationIssue::new(issue["message"].as_str().unwrap()).at(path)
                }),
            )),
            _ => unreachable!("fixture kind"),
        });
        let result = match schema.validate(fixture["input"].clone()) {
            Ok(value) => json!({"ok": true, "value": value}),
            Err(error) => json!({"ok": false, "message": error.to_string()}),
        };
        output.insert(fixture["name"].as_str().unwrap().to_owned(), result);
    }
    println!("{}", Value::Object(output));
}
