use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
};

use clap::{Arg, ArgAction, ArgMatches, Command, builder::ValueParser, error::ErrorKind};
use cmdline_contracts::{
    ArgumentError, CommandIntent, CommandRole, CommandRoute, CommandSpec, HelpRequest, HelpScope,
    OptionValue,
};

const OUTPUT_OPTION: &str = "output-format";

/// Supported presentation formats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputFormat {
    /// Text for a terminal.
    #[default]
    Text,
    /// A JSON result envelope.
    Json,
}

impl OutputFormat {
    /// CLI values in help order.
    pub const NAMES: [&'static str; 2] = ["text", "json"];
}

/// The command and presentation format to dispatch.
#[derive(Debug)]
pub struct ParsedInvocation {
    /// Canonical command intent.
    pub intent: CommandIntent,
    /// Selected presentation format.
    pub format: OutputFormat,
}

/// A parameter error and the format in which to report it.
#[derive(Debug)]
pub struct ParseError {
    /// User-facing argument diagnostic.
    pub error: ArgumentError,
    /// Selected format, or text when format selection itself failed.
    pub format: OutputFormat,
}

/// Converts registered command declarations to a clap parser.
pub struct InvocationParser;

impl InvocationParser {
    /// Parse one invocation using the registered definitions.
    pub fn parse(
        args: &[OsString],
        specs: &[CommandSpec],
        default: OutputFormat,
    ) -> Result<ParsedInvocation, ParseError> {
        if let Some(fallback) = specs
            .iter()
            .find(|spec| spec.route == CommandRoute::Fallback)
            && !has_explicit_selector(args, specs)
        {
            return Ok(ParsedInvocation {
                intent: CommandIntent {
                    id: fallback.id.clone(),
                    raw_args: args.to_vec().into(),
                    ..Default::default()
                },
                format: default,
            });
        }
        let format = output_format(args, default).map_err(|error| ParseError {
            error,
            format: OutputFormat::Text,
        })?;
        parse_intent(args, specs)
            .map(|intent| ParsedInvocation { intent, format })
            .map_err(|error| ParseError { error, format })
    }

    /// Check the intent again after normalization and before the pre-execution event.
    pub fn validate(spec: &CommandSpec, intent: &CommandIntent) -> Result<(), ArgumentError> {
        if intent.id != spec.id
            || intent
                .positionals
                .keys()
                .any(|key| !spec.positionals.iter().any(|arg| &arg.name == key))
            || spec
                .positionals
                .iter()
                .any(|arg| arg.required && !intent.positionals.contains_key(&arg.name))
            || intent.options.iter().any(|(key, value)| {
                !spec.options.iter().any(|arg| {
                    &arg.name == key && arg.takes_value == matches!(value, OptionValue::Text(_))
                })
            })
            || intent.help.is_some() != (spec.role == CommandRole::Help)
        {
            return Err(ArgumentError(format!("invalid arguments for {}", spec.id)));
        }
        Ok(())
    }
}

fn has_explicit_selector(args: &[OsString], specs: &[CommandSpec]) -> bool {
    // A leading format option can modify a registered management command. On its own it
    // belongs to the fallback, which has its own formats and prompt arguments.
    let mut command_args = args;
    while let Some((first, rest)) = command_args.split_first() {
        if first == "--output-format" {
            match rest.split_first() {
                Some((value, tail)) if !value.as_encoded_bytes().starts_with(b"-") => {
                    command_args = tail;
                }
                _ => break,
            }
        } else if matches_flag(first, "--output-format") {
            command_args = rest;
        } else {
            break;
        }
    }
    let first = command_args.first();
    if specs.iter().any(|spec| match &spec.route {
        CommandRoute::Subcommand {
            path,
            parent_aliases,
        } => first.is_some_and(|first| {
            path.first()
                .into_iter()
                .chain(parent_aliases)
                .any(|name| first == name.as_str())
        }),
        _ => false,
    }) {
        return true;
    }

    args.iter().take_while(|arg| *arg != "--").any(|arg| {
        specs.iter().any(|spec| match &spec.route {
            CommandRoute::Flag(flags) => flags.iter().any(|flag| matches_flag(arg, flag)),
            _ => false,
        })
    })
}

fn matches_flag(arg: &OsStr, flag: &str) -> bool {
    let arg = arg.as_encoded_bytes();
    if let Some(long) = arg.strip_prefix(b"--") {
        let name = long.split(|byte| *byte == b'=').next().unwrap_or_default();
        return flag.as_bytes().strip_prefix(b"--") == Some(name);
    }
    // Clap accepts short flag clusters and values attached to a short flag.
    matches!(flag.as_bytes(), [b'-', short] if arg.get(1) == Some(short)) && arg.starts_with(b"-")
}

fn output_format(args: &[OsString], default: OutputFormat) -> Result<OutputFormat, ArgumentError> {
    let mut tokens = args.iter();
    let mut selected = None;
    while let Some(token) = tokens.next() {
        if token == "--" {
            break;
        }
        let value = if token == "--output-format" {
            tokens.next().and_then(|value| value.to_str())
        } else if let Some(value) = token
            .to_str()
            .and_then(|token| token.strip_prefix("--output-format="))
        {
            Some(value)
        } else {
            continue;
        };
        if selected.is_some() {
            return Err(ArgumentError(
                "--output-format may be specified once".into(),
            ));
        }
        selected = Some(match value {
            Some("text") => OutputFormat::Text,
            Some("json") => OutputFormat::Json,
            _ => {
                return Err(ArgumentError(
                    "--output-format requires text or json".into(),
                ));
            }
        });
    }
    Ok(selected.unwrap_or(default))
}

fn parse_intent(args: &[OsString], specs: &[CommandSpec]) -> Result<CommandIntent, ArgumentError> {
    let help = specs.iter().find(|spec| spec.role == CommandRole::Help);
    let command = build_parser(specs, help);
    let matches = command
        .try_get_matches_from(
            std::iter::once(OsString::from("codeagent")).chain(args.iter().cloned()),
        )
        .map_err(|error| parse_diagnostic(error, args, specs))?;
    let path = matched_path(&matches);
    let selected = select(specs, &matches, &path, help)?;
    let mut intent = CommandIntent {
        id: selected.id.clone(),
        raw_args: args.to_vec().into(),
        ..Default::default()
    };
    if selected.role == CommandRole::Help {
        intent.help = Some(HelpRequest {
            scope: if path.is_empty() {
                HelpScope::Root
            } else {
                HelpScope::Command(path.iter().map(|name| (*name).to_owned()).collect())
            },
            commands: specs
                .iter()
                .filter(|spec| spec.route != CommandRoute::Fallback)
                .cloned()
                .collect(),
            output_formats: &OutputFormat::NAMES,
        });
    } else if let Some(value) = valued_flag(selected) {
        if let Some(text) = matches.get_one::<String>(&flag_arg_id(selected)) {
            intent.positionals.insert(value.name.clone(), text.into());
        }
        for option in &selected.options {
            let id = option_arg_id(selected, &option.name);
            let found = if option.takes_value {
                matches
                    .get_one::<String>(&id)
                    .cloned()
                    .map(OptionValue::Text)
            } else {
                matches.get_flag(&id).then_some(OptionValue::Present)
            };
            if let Some(found) = found {
                intent.options.insert(option.name.clone(), found);
            }
        }
    } else if matches!(selected.route, CommandRoute::Subcommand { .. }) {
        let leaf = path
            .iter()
            .try_fold(&matches, |current, part| current.subcommand_matches(part))
            .ok_or_else(|| ArgumentError("unavailable command arguments".into()))?;
        for arg in &selected.positionals {
            if let Some(value) = leaf.get_one::<String>(&arg.name) {
                intent.positionals.insert(arg.name.clone(), value.clone());
            }
        }
        for arg in &selected.options {
            let value = if arg.takes_value {
                leaf.get_one::<String>(&arg.name)
                    .cloned()
                    .map(OptionValue::Text)
            } else {
                leaf.get_flag(&arg.name).then_some(OptionValue::Present)
            };
            if let Some(value) = value {
                intent.options.insert(arg.name.clone(), value);
            }
        }
    }
    Ok(intent)
}

fn select<'a>(
    specs: &'a [CommandSpec],
    matches: &ArgMatches,
    path: &[&str],
    help: Option<&'a CommandSpec>,
) -> Result<&'a CommandSpec, ArgumentError> {
    let mut chosen = None;
    let wants_help = help.is_some_and(|spec| matches.get_flag(&flag_arg_id(spec)));
    for spec in specs.iter().filter(|spec| spec.role != CommandRole::Help) {
        let active = match &spec.route {
            CommandRoute::Flag(_) if flag_is_valued(spec) => {
                matches.contains_id(&flag_arg_id(spec))
            }
            CommandRoute::Flag(_) => matches.get_flag(&flag_arg_id(spec)),
            CommandRoute::Subcommand {
                path: command_path, ..
            } => command_path.as_slice() == path,
            CommandRoute::Fallback => false,
        };
        if !active {
            continue;
        }
        let compatible_with_help = match &spec.route {
            CommandRoute::Flag(_) => path.is_empty() && spec.role == CommandRole::Version,
            CommandRoute::Subcommand { .. } => true,
            CommandRoute::Fallback => false,
        };
        if chosen.is_some() || (wants_help && !compatible_with_help) {
            return Err(ArgumentError("select one main command".into()));
        }
        chosen = Some(spec);
    }
    if wants_help {
        return help.ok_or_else(|| ArgumentError("no command selected".into()));
    }
    chosen
        .filter(|spec| path.is_empty() || matches!(spec.route, CommandRoute::Subcommand { .. }))
        .ok_or_else(|| {
            let message = match path {
                [parent] => format!("missing subcommand\n\nUsage: codeagent {parent} <COMMAND>"),
                _ => "no command selected".into(),
            };
            ArgumentError(message)
        })
}

/// The single value a root flag carries, when it declares exactly one positional.
fn valued_flag(spec: &CommandSpec) -> Option<&cmdline_contracts::PositionalSpec> {
    (spec.role == CommandRole::Command
        && matches!(spec.route, CommandRoute::Flag(_))
        && spec.positionals.len() == 1)
        .then(|| &spec.positionals[0])
}

fn flag_is_valued(spec: &CommandSpec) -> bool {
    valued_flag(spec).is_some()
}

/// Root-level options of a valued flag are keyed by the flag so they cannot collide with other arguments.
fn option_arg_id(spec: &CommandSpec, name: &str) -> String {
    format!("flag.{}.option.{name}", spec.id)
}

fn flag_arg_id(spec: &CommandSpec) -> String {
    // Declared positional and option names cannot contain a dot.
    format!("flag.{}", spec.id)
}

fn build_parser(specs: &[CommandSpec], help: Option<&CommandSpec>) -> Command {
    let mut root = command("codeagent".into()).arg(
        Arg::new(OUTPUT_OPTION)
            .long(OUTPUT_OPTION)
            .global(true)
            .value_parser(OutputFormat::NAMES),
    );
    let mut groups: BTreeMap<&str, (Command, Vec<&str>)> = BTreeMap::new();
    for spec in specs {
        match &spec.route {
            CommandRoute::Flag(names) => {
                let value = valued_flag(spec).map(|value| value.name.clone());
                let mut arg = Arg::new(flag_arg_id(spec))
                    .action(if value.is_some() {
                        ArgAction::Set
                    } else {
                        ArgAction::SetTrue
                    })
                    .help(spec.description.clone());
                let mut long_set = false;
                let mut short_set = false;
                for name in names {
                    if let Some(long) = name.strip_prefix("--") {
                        arg = if long_set {
                            arg.visible_alias(long.to_owned())
                        } else {
                            arg.long(long.to_owned())
                        };
                        long_set = true;
                    } else if let Some(short) = name
                        .strip_prefix('-')
                        .and_then(|short| short.chars().next())
                    {
                        arg = if short_set {
                            arg.visible_short_alias(short)
                        } else {
                            arg.short(short)
                        };
                        short_set = true;
                    }
                }
                if let Some(value) = value {
                    arg = arg.value_name(value).value_parser(ValueParser::string());
                }
                root = root.arg(arg.global(spec.role == CommandRole::Help));
                // 带值的顶层标记把选项声明在根上，和标记一起解析。
                for option in &spec.options {
                    root = root.arg(
                        Arg::new(option_arg_id(spec, &option.name))
                            .long(option.name.clone())
                            .help(option.description.clone())
                            .action(if option.takes_value {
                                ArgAction::Set
                            } else {
                                ArgAction::SetTrue
                            }),
                    );
                }
            }
            CommandRoute::Subcommand {
                path,
                parent_aliases,
            } => match path.as_slice() {
                [name] => root = root.subcommand(leaf(name, spec, help)),
                [parent, name] => {
                    let (group, aliases) = groups
                        .entry(parent)
                        .or_insert_with(|| (command(parent.clone()), Vec::new()));
                    for alias in parent_aliases {
                        if !aliases.contains(&alias.as_str()) {
                            aliases.push(alias);
                        }
                    }
                    *group = std::mem::take(group).subcommand(leaf(name, spec, help));
                }
                _ => {}
            },
            CommandRoute::Fallback => {}
        }
    }
    for (group, aliases) in groups.into_values() {
        root = root.subcommand(group.visible_aliases(aliases.into_iter().map(str::to_owned)));
    }
    root
}

fn command(name: String) -> Command {
    Command::new(name)
        .disable_help_flag(true)
        .disable_help_subcommand(true)
        .disable_version_flag(true)
}

fn leaf(name: &str, spec: &CommandSpec, help: Option<&CommandSpec>) -> Command {
    let mut leaf = command(name.to_owned()).about(spec.description.clone());
    for arg in &spec.positionals {
        let spec = Arg::new(arg.name.clone())
            .help(arg.description.clone())
            .value_parser(ValueParser::string());
        leaf = leaf.arg(match (arg.required, help) {
            (true, Some(help)) => spec.required_unless_present(flag_arg_id(help)),
            (true, None) => spec.required(true),
            (false, _) => spec,
        });
    }
    for arg in &spec.options {
        leaf = leaf.arg(
            Arg::new(arg.name.clone())
                .long(arg.name.clone())
                .help(arg.description.clone())
                .action(if arg.takes_value {
                    ArgAction::Set
                } else {
                    ArgAction::SetTrue
                }),
        );
    }
    leaf
}

fn matched_path(matches: &ArgMatches) -> Vec<&str> {
    let mut path = Vec::new();
    let mut current = matches;
    while let Some((name, next)) = current.subcommand() {
        path.push(name);
        current = next;
    }
    path
}

fn parse_diagnostic(error: clap::Error, args: &[OsString], specs: &[CommandSpec]) -> ArgumentError {
    let mut message = error.to_string();
    if matches!(
        error.kind(),
        ErrorKind::InvalidSubcommand | ErrorKind::UnknownArgument
    ) {
        for spec in specs {
            if let CommandRoute::Subcommand {
                path,
                parent_aliases,
            } = &spec.route
                && let [parent, _] = path.as_slice()
                && args.first().is_some_and(|arg| {
                    arg == parent.as_str()
                        || parent_aliases.iter().any(|alias| arg == alias.as_str())
                })
            {
                message.push_str(&format!("\nUsage: codeagent {parent} <COMMAND>\n"));
                break;
            }
        }
    }
    ArgumentError(message)
}
