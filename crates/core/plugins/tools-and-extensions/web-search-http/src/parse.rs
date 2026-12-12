//! Pure request rendering and reply parsing. Nothing here touches the
//! network; the shapes are supplied by host configuration so one provider can
//! serve search APIs with different envelopes.

/// How the result array is found in a reply: by an explicit path when the host
/// configures one, otherwise by the same bounded search the CLI performs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResponseShape {
    path: Option<Vec<String>>,
}

/// Object keys that commonly hold a search hit array, most specific first.
const RESULT_KEYS: [&str; 8] = [
    "results",
    "hits",
    "items",
    "webpages",
    "organic",
    "documents",
    "data",
    "result",
];
/// Nesting depth above which a reply is no longer searched for a result array.
const MAX_SEARCH_DEPTH: usize = 3;

impl ResponseShape {
    /// Locate the array through an explicit path.
    pub fn new<I>(path: I) -> Result<Self, String>
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        let path: Vec<String> = path.into_iter().map(Into::into).collect();
        if path.is_empty() {
            return Err("result path must name at least one key".into());
        }
        Ok(Self { path: Some(path) })
    }

    /// Locate the array by searching the reply, as the CLI does.
    pub fn detect() -> Self {
        Self { path: None }
    }

    /// Whether an explicit path is configured.
    pub fn is_explicit(&self) -> bool {
        self.path.is_some()
    }

    /// Follow one explicit path to the array of hits.
    fn at_path<'a>(
        &self,
        reply: &'a serde_json::Value,
        path: &[String],
    ) -> Option<&'a [serde_json::Value]> {
        let mut current = reply;
        for key in path {
            current = current.as_object()?.get(key)?;
        }
        current.as_array().map(Vec::as_slice)
    }

    /// The configured path, or every array the search finds, outermost first.
    pub fn candidates<'a>(&self, reply: &'a serde_json::Value) -> Vec<&'a [serde_json::Value]> {
        match &self.path {
            Some(path) => self.at_path(reply, path).into_iter().collect(),
            None => {
                let mut found = Vec::new();
                collect_arrays(reply, 0, &mut found);
                found
            }
        }
    }
}

/// Collect arrays under the common result keys, in key preference order at
/// each level, without descending past the depth bound.
fn collect_arrays<'a>(
    value: &'a serde_json::Value,
    depth: usize,
    found: &mut Vec<&'a [serde_json::Value]>,
) {
    if depth > MAX_SEARCH_DEPTH {
        return;
    }
    let Some(object) = value.as_object() else {
        return;
    };
    for key in RESULT_KEYS {
        let Some(child) = object.get(key) else {
            continue;
        };
        if let Some(array) = child.as_array() {
            found.push(array);
            continue;
        }
        collect_arrays(child, depth + 1, found);
    }
}

/// The highest-ranked object key that the hit carries.
fn field<'a>(hit: &'a serde_json::Value, names: &[String]) -> Option<&'a str> {
    for name in names {
        if let Some(value) = hit.get(name).filter(|value| !value.is_null()) {
            if let Some(text) = value.as_str() {
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

/// One normalized hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub url: String,
    pub title: Option<String>,
    pub snippet: Option<String>,
    pub summary: Option<String>,
    pub published_at: Option<String>,
}

/// Whether `text` is an absolute http(s) URL.
pub fn is_http_url(text: &str) -> bool {
    url::Url::parse(text)
        .ok()
        .is_some_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// Map every hit that has a usable URL; hits without one are skipped.
pub fn extract_hits(
    hits: &[serde_json::Value],
    url_fields: &[String],
    title_fields: &[String],
    snippet_fields: &[String],
    summary_fields: &[String],
    published_fields: &[String],
) -> Vec<SearchHit> {
    hits.iter()
        .filter_map(|hit| {
            let url = field(hit, url_fields)?;
            if !is_http_url(url) {
                return None;
            }
            Some(SearchHit {
                url: url.trim().to_owned(),
                title: field(hit, title_fields).map(str::to_owned),
                summary: field(hit, summary_fields).map(str::to_owned),
                snippet: field(hit, snippet_fields).map(str::to_owned),
                published_at: field(hit, published_fields).map(str::to_owned),
            })
        })
        .collect()
}

/// The provider's own answer text, when it returns one.
pub fn extract_summary(reply: &serde_json::Value, fields: &[String]) -> Option<String> {
    fields.iter().find_map(|path| {
        let mut current = reply;
        for key in path.split('.') {
            current = current.as_object()?.get(key)?;
        }
        current
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned)
    })
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;
