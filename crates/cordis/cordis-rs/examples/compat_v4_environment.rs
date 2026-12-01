use cordis_rs::sdk::environment::{Environment, EnvironmentBuilder};
use serde_json::{Value, json};
fn main() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../tests/fixtures/environment_cases.json")).unwrap();
    let mut output = serde_json::Map::new();
    for case in cases {
        let base = Environment::from_pairs(
            case["base"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| (key.clone(), value.as_str().unwrap())),
        )
        .unwrap();
        let mut builder = EnvironmentBuilder::new(base);
        for file in case["files"].as_array().unwrap() {
            builder.add_dotenv(file.as_str().unwrap()).unwrap();
        }
        let environment = builder.finish().unwrap();
        output.insert(
            format!("env_{}", case["name"].as_str().unwrap()),
            json!(
                environment
                    .iter()
                    .collect::<std::collections::BTreeMap<_, _>>()
            ),
        );
    }
    println!("{}", Value::Object(output));
}
