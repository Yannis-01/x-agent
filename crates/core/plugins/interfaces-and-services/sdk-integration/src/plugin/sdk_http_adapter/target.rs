use axum::http::{StatusCode, uri::PathAndQuery};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use std::{collections::BTreeMap, io};

#[derive(Clone)]
pub(super) struct MappedTarget {
    pub path: BTreeMap<&'static str, String>,
    pub query: String,
}

pub(super) struct Target {
    template: &'static str,
    source: Option<matchit::Router<()>>,
}

impl Target {
    pub(super) fn new(
        source: &'static str,
        template: &'static str,
        has_mapper: bool,
    ) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid target path or unknown capture",
            )
        };
        if !template.starts_with('/') || template.contains(['?', '#']) {
            return Err(invalid());
        }
        template.parse::<PathAndQuery>().map_err(|_| invalid())?;
        let source = if template.contains(['{', '}']) {
            for segment in template.split('/').filter(|s| s.contains(['{', '}'])) {
                let name = capture(segment).ok_or_else(invalid)?;
                if !has_mapper && !source.split('/').any(|s| capture(s) == Some(name)) {
                    return Err(invalid());
                }
            }
            let mut matcher = matchit::Router::new();
            matcher.insert(source, ()).map_err(io::Error::other)?;
            Some(matcher)
        } else {
            None
        };
        Ok(Self { template, source })
    }

    pub(super) fn render(
        &self,
        entry: &str,
        query: Option<&str>,
        mapped: Option<&MappedTarget>,
    ) -> Result<PathAndQuery, StatusCode> {
        if let Some(mapped) = mapped
            && mapped.path.keys().any(|name| {
                !self
                    .template
                    .split('/')
                    .any(|seg| capture(seg) == Some(*name))
            })
        {
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        let mut path = match &self.source {
            None => self.template.to_owned(),
            Some(source) => {
                let matched = source
                    .at(entry)
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                let mut rendered = String::new();
                for segment in self.template[1..].split('/') {
                    rendered.push('/');
                    match capture(segment) {
                        Some(name) => {
                            if let Some(value) = mapped.and_then(|m| m.path.get(name)) {
                                if value.is_empty() {
                                    return Err(StatusCode::BAD_REQUEST);
                                }
                                const SEGMENT: percent_encoding::AsciiSet = NON_ALPHANUMERIC
                                    .remove(b'-')
                                    .remove(b'_')
                                    .remove(b'.')
                                    .remove(b'~');
                                rendered.extend(utf8_percent_encode(value, &SEGMENT));
                            } else {
                                rendered.push_str(
                                    matched
                                        .params
                                        .get(name)
                                        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?,
                                );
                            }
                        }
                        None => rendered.push_str(segment),
                    }
                }
                rendered
            }
        };
        let query = mapped.map(|m| m.query.as_str()).or(query);
        if let Some(query) = query.filter(|q| !q.is_empty()) {
            path.push('?');
            path.push_str(query);
        }
        path.parse().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    }
}

fn capture(segment: &str) -> Option<&str> {
    let name = segment.strip_prefix('{')?.strip_suffix('}')?;
    (!name.is_empty() && !name.starts_with('*') && !name.contains(['{', '}'])).then_some(name)
}
