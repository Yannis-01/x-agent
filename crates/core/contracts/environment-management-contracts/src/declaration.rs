//! 插件声明的变量、作用域与来源信息。仅包含元数据。
use std::panic::Location;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    /// Core-local overrides above the inherited process value. Never mutates the OS process.
    Temporary,
    /// The current OS user's persistent environment.
    User,
    /// The persistent environment for the machine.
    System,
}

/// Non-negative integer values. Invalid inherited values use the component's
/// default, while an explicit out-of-range write is rejected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegerRule {
    pub range: std::ops::RangeInclusive<u64>,
    pub default: u64,
}

impl IntegerRule {
    pub fn parse(&self, value: &std::ffi::OsStr) -> Option<u64> {
        value
            .to_str()?
            .parse::<u64>()
            .ok()
            .filter(|v| self.range.contains(v))
    }
}

/// Field names are literal OS names, including e.g. ProgramFiles(x86).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Field {
    pub name: String,
    pub sensitive: bool,
    pub description: String,
    pub integer: Option<IntegerRule>,
    writable: Vec<Scope>,
    source: &'static Location<'static>,
}

impl Field {
    #[track_caller]
    pub fn new(name: &str) -> Self {
        Self {
            source: Location::caller(),
            name: name.into(),
            sensitive: false,
            description: String::new(),
            integer: None,
            writable: Vec::new(),
        }
    }

    /// Location of the component declaration before crossing service boundaries.
    pub fn source(&self) -> &'static Location<'static> {
        self.source
    }

    pub fn integer(mut self, range: std::ops::RangeInclusive<u64>, default: u64) -> Self {
        self.integer = Some(IntegerRule { range, default });
        self
    }

    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }

    pub fn description(mut self, text: &str) -> Self {
        self.description = text.to_owned();
        self
    }

    pub fn writable(mut self, scope: Scope) -> Self {
        if !self.can_write(scope) {
            self.writable.push(scope);
        }
        self
    }

    pub fn can_write(&self, scope: Scope) -> bool {
        self.writable.contains(&scope)
    }
}

/// Only the declaration location and metadata, never the value.
#[derive(Clone, Debug)]
pub struct Declaration {
    pub owner: String,
    pub field: Field,
    pub file: &'static str,
    pub line: u32,
}
