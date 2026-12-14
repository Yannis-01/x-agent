//! Behavior-preservation ratchet for the literal route inventory in
//! `src/lib.rs`.
//!
//! The design goal is for bootstrap to stop owning `/api/` routes. Until the
//! HTTP boundary has moved, this test pins the exact set of route paths that
//! are written as string literals in `src/lib.rs`, so every addition, removal,
//! or rename shows up as a reviewable baseline change.
//!
//! Scope: only `.route(...)` calls whose first argument is a string literal
//! are extracted. Routes brought in by `.merge(...)` live in other modules and
//! are out of scope. Paths referenced through constants or array elements
//! (for example `model_http::CATALOG_PATH`) cannot be resolved with plain
//! string handling and are not part of this inventory either.

use std::collections::BTreeSet;

const ROUTER_SOURCE: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"));
const INVENTORY: &str = include_str!("../fixtures/route_inventory.txt");

#[test]
fn literal_route_inventory_matches_baseline() {
    let actual = extract_literal_routes(ROUTER_SOURCE);
    let expected = parse_inventory(INVENTORY);

    let missing: Vec<&str> = expected.difference(&actual).map(String::as_str).collect();
    let extra: Vec<&str> = actual.difference(&expected).map(String::as_str).collect();

    assert!(
        missing.is_empty() && extra.is_empty(),
        "bootstrap literal route inventory does not match the baseline.\n\
         missing (in baseline, not in src/lib.rs): {missing:?}\n\
         extra (in src/lib.rs, not in baseline): {extra:?}\n\
         If the route table changed intentionally, update \
         crates/core/bootstrap/tests/fixtures/route_inventory.txt and keep \
         the HTTP boundary migration plan in sync."
    );
}

fn extract_literal_routes(source: &str) -> BTreeSet<String> {
    let mut routes = BTreeSet::new();
    let mut cursor = 0;

    while let Some(offset) = source[cursor..].find(".route") {
        let after_name = cursor + offset + ".route".len();
        let arguments = source[after_name..].trim_start();
        if let Some(arguments) = arguments.strip_prefix('(') {
            if let Some(path) = parse_string_literal(arguments.trim_start()) {
                routes.insert(path);
            }
        }
        cursor = after_name;
    }

    routes
}

fn parse_string_literal(input: &str) -> Option<String> {
    let mut chars = input.chars();
    if chars.next()? != '"' {
        return None;
    }

    let mut value = String::new();
    let mut escaped = false;
    for ch in chars {
        if escaped {
            escaped = false;
            match ch {
                'n' => value.push('\n'),
                'r' => value.push('\r'),
                't' => value.push('\t'),
                '\\' => value.push('\\'),
                '"' => value.push('"'),
                '\'' => value.push('\''),
                '0' => value.push('\0'),
                other => {
                    // Preserve unknown escapes so the baseline mirrors the source.
                    value.push('\\');
                    value.push(other);
                }
            }
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(value);
        } else {
            value.push(ch);
        }
    }

    None
}

fn parse_inventory(inventory: &str) -> BTreeSet<String> {
    inventory
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}
