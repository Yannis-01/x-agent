//! Compile the owning crate's local event catalog. No YAML parser is linked into the application.
use heck::ToUpperCamelCase;
use proc_macro2::{Ident, TokenStream};
use quote::quote;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    num::NonZeroU32,
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    domain: String,
    owner: String,
    events: BTreeMap<String, Event>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    version: NonZeroU32,
    levels: Vec<String>,
    #[serde(default)]
    attributes: BTreeMap<String, Attribute>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attribute {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default = "required")]
    required: bool,
    #[serde(default)]
    values: Vec<String>,
}

fn required() -> bool {
    true
}

/// Invoke from build.rs. The host supplies its existing tracing target.
pub fn compile(target: &str) {
    compile_with_context(target, &[]);
}

/// Only the host adapter supplies correlation fields. Business attributes cannot override them.
pub fn compile_with_context(target: &str, context_fields: &[&str]) {
    compile_with_routes(target, context_fields, &[]);
}

/// Host-owned routing override for one catalog domain. Detached diagnostics have no span parent.
pub struct Route<'a> {
    pub domain: &'a str,
    pub target: &'a str,
    pub detached: bool,
}

/// Keep local audits and host diagnostics isolated from the default exporter.
pub fn compile_with_routes(target: &str, context_fields: &[&str], routes: &[Route<'_>]) {
    println!("cargo:rerun-if-changed=observability.yaml");
    let source = fs::read_to_string("observability.yaml").expect("cannot read observability.yaml");
    let generated = generate(&source, target, context_fields, routes)
        .unwrap_or_else(|e| panic!("observability.yaml: {e}"));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("missing Cargo OUT_DIR"));
    fs::write(out.join("observability.rs"), generated).expect("cannot write generated events");
}

fn validate_name(name: &str) -> Result<(), String> {
    if !name.starts_with(|c: char| c.is_ascii_lowercase())
        || name.ends_with('_')
        || name.contains("__")
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    {
        return Err(format!("expected lower_snake_case, got `{name}`"));
    }
    Ok(())
}

fn ident(name: &str) -> Result<Ident, String> {
    syn::parse_str(name).map_err(|_| format!("invalid Rust identifier `{name}`"))
}

fn type_name(name: &str, used: &mut BTreeSet<String>) -> Result<Ident, String> {
    let name = name.to_upper_camel_case();
    if !used.insert(name.clone()) {
        return Err(format!("duplicate generated type or variant `{name}`"));
    }
    ident(&name)
}

fn enum_definition(name: &Ident, values: &[String]) -> Result<TokenStream, String> {
    if values.is_empty() {
        return Err(format!("{name} requires enum values"));
    }
    let mut used = BTreeSet::new();
    let mut variants = Vec::new();
    for value in values {
        validate_name(value)?;
        variants.push(type_name(value, &mut used)?);
    }
    Ok(quote! {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum #name { #(#variants),* }
        impl #name {
            pub fn as_str(self) -> &'static str {
                match self { #(Self::#variants => #values),* }
            }
        }
    })
}

fn attribute_field(key: &str, full_name: &str, context_fields: &[Ident]) -> Result<Ident, String> {
    validate_name(key)?;
    if context_fields.iter().any(|field| field == key)
        || matches!(
            key,
            "message"
                | "event_version"
                | "component"
                | "signal_kind"
                | "journey_id"
                | "trace_id"
                | "span_id"
                | "parent_span_id"
                | "trace_flags"
        )
    {
        return Err(format!("{full_name}: reserved attribute `{key}`"));
    }
    ident(key)
}

fn display_value(field: &Ident, required: bool) -> TokenStream {
    if required {
        quote!(%self.#field)
    } else {
        quote!(self.#field.map(|value| value.to_string()))
    }
}

fn enum_value(field: &Ident, enum_name: &Ident, required: bool) -> TokenStream {
    if required {
        quote!(self.#field.as_str())
    } else {
        quote!(self.#field.map(#enum_name::as_str))
    }
}

#[derive(Default)]
struct EventAttributes {
    definitions: TokenStream,
    fields: Vec<TokenStream>,
    attributes: Vec<TokenStream>,
    borrowed: bool,
}

impl EventAttributes {
    fn field_type_and_value(
        &mut self,
        attr: &Attribute,
        field: &Ident,
        name: &str,
        full_name: &str,
        key: &str,
        used: &mut BTreeSet<String>,
    ) -> Result<(TokenStream, TokenStream), String> {
        if attr.kind != "enum" && !attr.values.is_empty() {
            return Err(format!("{full_name}.{key}: only enums accept values"));
        }
        match attr.kind.as_str() {
            "string" => {
                self.borrowed = true;
                Ok((quote!(&'a str), quote!(self.#field)))
            }
            "display" => {
                self.borrowed = true;
                Ok((
                    quote!(&'a dyn ::std::fmt::Display),
                    display_value(field, attr.required),
                ))
            }
            "enum" => {
                let enum_name = type_name(&format!("{name}_{key}"), used)?;
                self.definitions
                    .extend(enum_definition(&enum_name, &attr.values)?);
                Ok((
                    quote!(#enum_name),
                    enum_value(field, &enum_name, attr.required),
                ))
            }
            "bool" | "u16" | "u32" | "u64" | "i64" | "f64" => {
                let primitive = ident(&attr.kind)?;
                Ok((quote!(#primitive), quote!(self.#field)))
            }
            kind => Err(format!("{full_name}.{key}: unsupported type `{kind}`")),
        }
    }
}

fn generate_attributes(
    name: &str,
    full_name: &str,
    event: &Event,
    used: &mut BTreeSet<String>,
    context_fields: &[Ident],
) -> Result<EventAttributes, String> {
    let mut output = EventAttributes::default();
    for (key, attr) in &event.attributes {
        let field = attribute_field(key, full_name, context_fields)?;
        let (field_type, value) =
            output.field_type_and_value(attr, &field, name, full_name, key, used)?;
        let field_type = if attr.required {
            field_type
        } else {
            quote!(::std::option::Option<#field_type>)
        };
        output.fields.push(quote!(pub #field: #field_type));
        output.attributes.push(quote!(#field = #value));
    }
    Ok(output)
}

fn generate_event(
    name: &str,
    event: &Event,
    domain: &str,
    route: &Route<'_>,
    used: &mut BTreeSet<String>,
    context_fields: &[Ident],
) -> Result<TokenStream, String> {
    let target = route.target;
    let parent = route.detached.then(|| quote!(parent: None,));
    validate_name(name)?;
    let ty = type_name(name, used)?;
    let full_name = format!("{domain}.{name}");
    let version = event.version.get();
    let EventAttributes {
        definitions,
        fields,
        attributes,
        borrowed,
    } = generate_attributes(name, &full_name, event, used, context_fields)?;
    let lifetime = borrowed.then(|| quote!(<'a>));
    let mut output = quote! {
        #definitions
        pub struct #ty #lifetime { #(#fields,)* }
        impl #lifetime sealed::Event for #ty #lifetime {}
    };
    if event.levels.is_empty() {
        return Err(format!("{full_name}: missing levels"));
    }
    let logger_lifetime = (!context_fields.is_empty()).then(|| quote!(<'_>));
    let mut levels = BTreeSet::new();
    for level in &event.levels {
        if !matches!(level.as_str(), "debug" | "info" | "warn" | "error") || !levels.insert(level) {
            return Err(format!("{full_name}: invalid or duplicate level `{level}`"));
        }
        let method = ident(level)?;
        let bound = ident(&format!("{}Event", level.to_upper_camel_case()))?;
        output.extend(quote! {
            impl #lifetime sealed::#bound for #ty #lifetime {
                fn emit(self, _logger: &Logger #logger_lifetime) {
                    tracing::#method!(name: #full_name, target: #target, #parent event_version = #version,
                        #(#context_fields = _logger.#context_fields,)* #(#attributes,)* #full_name);
                }
            }
        });
    }
    Ok(output)
}

fn parse_catalogs(source: &str) -> Result<Vec<Catalog>, String> {
    // A single file can cover several domains owned by the same crate.
    let mut catalogs = Vec::new();
    for document in serde_yaml::Deserializer::from_str(source) {
        // Parsing as a mapping first rejects duplicate keys.
        let doc = serde_yaml::Value::deserialize(document).map_err(|e| e.to_string())?;
        let catalog: Catalog = serde_yaml::from_value(doc).map_err(|e| e.to_string())?;
        for part in catalog.domain.split('.') {
            validate_name(part)?;
        }
        if catalog.owner.trim().is_empty() || catalog.events.is_empty() {
            return Err("owner and at least one event are required".into());
        }
        if catalogs
            .first()
            .is_some_and(|first: &Catalog| first.owner != catalog.owner)
        {
            return Err("all domains in a catalog must share an owner".into());
        }
        catalogs.push(catalog);
    }
    if catalogs.is_empty() {
        return Err("empty catalog".into());
    }
    Ok(catalogs)
}

fn validate_context_fields(context_fields: &[&str]) -> Result<Vec<Ident>, String> {
    let mut fields = Vec::new();
    for name in context_fields {
        validate_name(name)?;
        let field = ident(name)?;
        if fields.contains(&field)
            || matches!(
                *name,
                "message" | "event_version" | "signal_kind" | "component" | "journey_id"
            )
        {
            return Err(format!("invalid context field: {name}"));
        }
        fields.push(field);
    }
    Ok(fields)
}

fn generate_logger(
    catalogs: &[Catalog],
    fields: &[Ident],
    used: &mut BTreeSet<String>,
) -> Result<TokenStream, String> {
    let logger_lifetime = (!fields.is_empty()).then(|| quote!(<'_>));
    let mut output = if fields.is_empty() {
        quote! {
            pub struct Logger;
            #[allow(non_upper_case_globals)]
            pub const log: Logger = Logger;
        }
    } else {
        quote! {
            #[derive(Default)]
            pub struct Logger<'a> { #(pub #fields: Option<&'a str>,)* }
        }
    };
    let levels: BTreeSet<_> = catalogs
        .iter()
        .flat_map(|catalog| catalog.events.values())
        .flat_map(|event| &event.levels)
        .collect();
    let mut bounds = TokenStream::new();
    for level in levels {
        validate_name(level)?;
        let bound = type_name(&format!("{level}_event"), used)?;
        let method = ident(level)?;
        bounds.extend(quote!(pub trait #bound: Event { fn emit(self, logger: &super::Logger #logger_lifetime); }));
        output.extend(quote! {
            impl Logger #logger_lifetime {
                pub fn #method(&self, event: impl sealed::#bound) { event.emit(self); }
            }
        });
    }
    output.extend(quote!(mod sealed { pub trait Event {} #bounds }));
    Ok(output)
}

fn validate_routes<'a, 'r>(
    catalogs: &[Catalog],
    routes: &'r [Route<'a>],
) -> Result<BTreeMap<&'a str, &'r Route<'a>>, String> {
    let mut overrides = BTreeMap::new();
    for route in routes {
        if route.target.trim().is_empty()
            || !catalogs.iter().any(|c| c.domain == route.domain)
            || overrides.insert(route.domain, route).is_some()
        {
            return Err(format!("invalid or duplicate route for {}", route.domain));
        }
    }
    Ok(overrides)
}

fn generate(
    source: &str,
    target: &str,
    context_fields: &[&str],
    routes: &[Route<'_>],
) -> Result<String, String> {
    let catalogs = parse_catalogs(source)?;
    let fields = validate_context_fields(context_fields)?;
    let mut used = BTreeSet::from([String::from("Logger")]);
    let mut output = generate_logger(&catalogs, &fields, &mut used)?;
    let overrides = validate_routes(&catalogs, routes)?;
    for catalog in &catalogs {
        let default = Route {
            domain: &catalog.domain,
            target,
            detached: false,
        };
        let route = overrides
            .get(catalog.domain.as_str())
            .copied()
            .unwrap_or(&default);
        for (name, event) in &catalog.events {
            output.extend(generate_event(
                name,
                event,
                &catalog.domain,
                route,
                &mut used,
                &fields,
            )?);
        }
    }
    let file = syn::parse2(output).map_err(|e| format!("generated invalid Rust: {e}"))?;
    Ok(prettyplease::unparse(&file))
}

#[cfg(test)]
#[path = "../tests/unit/catalog.rs"]
mod tests;
