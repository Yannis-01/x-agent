//! Output and error channels exercised through CLI dispatch.

mod support;

use serde_json::{Value, json};
use support::{Failure, Fixture};

#[tokio::test]
async fn sdv_json_results() {
    for (flag, expected) in [
        (
            "--object",
            json!({"version": "1.2.3", "product": "CodeAgent"}),
        ),
        ("--array", json!([1, 2])),
    ] {
        let mut fixture = Fixture::new(&["--output-format", "json", flag]).await;
        fixture.start().await;
        assert_eq!(fixture.exit_code().await, 0);
        let output: Value = serde_json::from_str(&fixture.stdout.text()).unwrap();
        assert_eq!(output["ok"], true);
        assert_eq!(output["data"], expected);
        assert!(fixture.stderr.text().is_empty());
        fixture.stop().await;
    }
}

#[tokio::test]
async fn sdv_invalid_arguments() {
    for args in [
        &["--output-format", "yaml"][..],
        &["--output-format"][..],
        &["--unknown"][..],
    ] {
        let mut fixture = Fixture::new(args).await;
        fixture.start().await;
        assert_eq!(fixture.exit_code().await, 1);
        assert!(fixture.stdout.text().is_empty());
        assert!(!fixture.stderr.text().is_empty());
        fixture.stop().await;
    }
    let mut fixture = Fixture::new(&["--output-format=json", "--unknown"]).await;
    fixture.start().await;
    assert_eq!(fixture.exit_code().await, 1);
    let output: Value = serde_json::from_str(&fixture.stdout.text()).unwrap();
    assert_eq!(output["ok"], false);
    assert_eq!(output["error"]["code"], "cli.invalid_arguments");
    fixture.stop().await;
}

#[tokio::test]
async fn sdv_output_failures() {
    for mode in [Failure::Write, Failure::Flush] {
        let mut fixture = Fixture::new(&["inspect", "show", "x"]).await;
        fixture.stdout.fail(mode);
        fixture.start().await;
        assert_eq!(fixture.exit_code().await, 2);
        assert!(fixture.stderr.text().contains("CLI output failed"));
        let root = fixture.root.clone();
        fixture.stop().await;
        assert!(root.get::<cmdline_contracts::CommandRegistry>().is_err());
    }
}
