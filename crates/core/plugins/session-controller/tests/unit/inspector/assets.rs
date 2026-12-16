//! Every element id referenced by the page scripts must exist in the document.
//!
//! A missing id turns into a `null.textContent` exception in the browser and
//! silently stops the rest of the detail pane from rendering.

use super::{NETWORK, SHELL};
use std::collections::BTreeSet;

fn values<'a>(html: &'a str, prefix: &str, suffix: &str) -> BTreeSet<&'a str> {
    let mut values = BTreeSet::new();
    let mut rest = html;
    while let Some(start) = rest.find(prefix) {
        let tail = &rest[start + prefix.len()..];
        let Some(end) = tail.find(suffix) else {
            break;
        };
        values.insert(&tail[..end]);
        rest = &tail[end + suffix.len()..];
    }
    values
}

fn missing(html: &str, references: BTreeSet<&str>) -> BTreeSet<String> {
    let ids = values(html, "id=\"", "\"");
    references
        .into_iter()
        .filter(|reference| !ids.contains(*reference))
        .map(str::to_owned)
        .collect()
}

#[test]
fn network_page_only_references_existing_ids() {
    let missing = missing(NETWORK, values(NETWORK, "$('", "')"));
    assert!(missing.is_empty(), "missing network ids: {missing:?}");
}

#[test]
fn shell_page_only_references_existing_ids() {
    let missing = missing(SHELL, values(SHELL, "getElementById('", "')"));
    assert!(missing.is_empty(), "missing shell ids: {missing:?}");
}

/// UT for the network page describing attempt capture.
///
/// # Brief
/// The page carries the `sent` / `finished` badge styles and names the model
/// service `model-request` events as a capture source.
#[test]
fn ut_network_page_documents_attempt_capture() {
    for fragment in [".state.sent", ".state.finished", "model-request"] {
        assert!(NETWORK.contains(fragment), "missing {fragment:?}");
    }
}
