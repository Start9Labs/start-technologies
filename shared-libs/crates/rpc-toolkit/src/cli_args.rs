//! Clap bindings derived from `visit-rs` field reflection.
//!
//! A params struct deriving `visit_rs::VisitFields` and `serde::Deserialize` opts
//! in with [`visit_cli!`](crate::visit_cli), which implements clap's
//! `CommandFactory`, `Args` and `FromArgMatches` from its fields. Each field's
//! type supplies its arguments through [`CliArg`]; its CLI metadata lives in
//! `#[visit(cli(...))]`:
//!
//! - `long`, `long = "name"`, `short`, `short = 'c'`: named flags; a field with
//!   neither is positional.
//! - `help = "..."`, `value_name = "..."`.
//! - `clear_long = "name"`, `clear_help = "..."`: the flag that clears a
//!   [`Patch`] or [`Nullable`] field, or empties a required `Vec`. The default
//!   name is `clear-<long>`.
//! - `flag`: a `bool` set by presence instead of `--name true|false`.
//! - `skip`: no argument; the field takes [`CliArg::skipped`].
//!
//! [`cli_value!`](crate::cli_value) makes a `FromStr + Serialize` type a scalar,
//! and [`cli_rpc_only!`](crate::cli_rpc_only) marks a type with no CLI argument.
//!
//! Parsed values are keyed by the field's serde name, honouring `serde(rename)`
//! and the container's `serde(rename_all)`, and deserialize into the struct.

use std::path::PathBuf;
use std::str::FromStr;

use clap::builder::{TypedValueParser, ValueParser};
use clap::{Arg, ArgAction, ArgMatches, Command};
use imbl_value::{InOMap, InternedString, Value};
use serde::de::DeserializeOwned;
use serde::Serialize;
use visit_rs::metadata::{AttributeMeta, MetaValue};
use visit_rs::{Named, Static, StructInfo, TypeInfo, Visit, VisitFieldsStaticNamed, Visitor};

use crate::{Nullable, Patch};

/// A single CLI token type; its parser yields the token's JSON value.
pub trait CliValue {
    fn value_parser() -> ValueParser;
}

/// Parses a token with `FromStr` and serializes the result.
pub fn parse_from_str<T: FromStr + Serialize>(token: &str) -> Result<Value, String>
where
    T::Err: std::fmt::Display,
{
    let value = T::from_str(token).map_err(|e| e.to_string())?;
    imbl_value::to_value(&value).map_err(|e| e.to_string())
}

/// Parses a `ValueEnum` token, keeping its possible values for help.
pub fn value_enum_parser<T>() -> ValueParser
where
    T: clap::ValueEnum + Serialize + Clone + Send + Sync + 'static,
{
    ValueParser::new(
        clap::builder::EnumValueParser::<T>::new()
            .try_map(|value| imbl_value::to_value(&value).map_err(|e| e.to_string())),
    )
}

/// A field type's CLI arguments and the JSON value they produce.
pub trait CliArg {
    fn cli_args(field: &CliField) -> Vec<Arg>;
    /// The field's value, or `None` to omit its key.
    fn cli_parse(field: &CliField, matches: &ArgMatches) -> Option<Value>;
    /// The value of a `cli(skip)` field, or `None` to omit its key.
    fn skipped() -> Option<Value> {
        None
    }
}

/// One field's CLI metadata.
#[derive(Debug, Clone)]
pub struct CliField {
    /// The clap argument id.
    pub id: &'static str,
    /// The serde key of the parsed value.
    pub key: String,
    pub long: Option<String>,
    pub short: Option<char>,
    pub help: Option<&'static str>,
    /// Doc-comment help, used without `help`, as clap's derive does.
    pub doc: Option<(String, Option<String>)>,
    pub value_name: Option<&'static str>,
    pub clear_long: Option<String>,
    pub clear_help: Option<&'static str>,
    pub flag: bool,
    pub skip: bool,
}

impl CliField {
    fn from_meta(id: &'static str, key: String, meta: &[AttributeMeta]) -> Self {
        let mut field = CliField {
            id,
            key,
            long: None,
            short: None,
            help: None,
            doc: doc_help(meta),
            value_name: None,
            clear_long: None,
            clear_help: None,
            flag: false,
            skip: false,
        };
        for item in nested(meta, &["visit", "cli"]) {
            match item {
                AttributeMeta::Path { path } => match *path {
                    "long" => field.long = Some(kebab(id)),
                    "short" => field.short = id.chars().next(),
                    "flag" => field.flag = true,
                    "skip" => field.skip = true,
                    _ => (),
                },
                AttributeMeta::NameValue { path, value, .. } => match (*path, value) {
                    ("long", MetaValue::Str(s)) => field.long = Some((*s).to_owned()),
                    ("short", MetaValue::Unparsed(s)) => {
                        field.short = s.trim_matches('\'').chars().next()
                    }
                    ("help", MetaValue::Str(s)) => field.help = Some(s),
                    ("value_name", MetaValue::Str(s)) => field.value_name = Some(s),
                    ("clear_long", MetaValue::Str(s)) => field.clear_long = Some((*s).to_owned()),
                    ("clear_help", MetaValue::Str(s)) => field.clear_help = Some(s),
                    _ => (),
                },
                _ => (),
            }
        }
        field
    }

    /// The argument's names and help.
    pub fn named_arg(&self) -> Arg {
        let mut arg = Arg::new(self.id);
        if let Some(long) = &self.long {
            arg = arg.long(long.clone());
        }
        if let Some(short) = self.short {
            arg = arg.short(short);
        }
        if let Some(help) = self.help {
            arg = arg.help(help);
        } else if let Some((help, long_help)) = &self.doc {
            arg = arg.help(help.clone());
            if let Some(long_help) = long_help {
                arg = arg.long_help(long_help.clone());
            }
        }
        arg
    }

    /// The value argument, named or positional per the metadata.
    pub fn value_arg(&self) -> Arg {
        self.named_arg().action(ArgAction::Set).value_name(
            self.value_name
                .map(str::to_owned)
                .unwrap_or_else(|| self.id.trim_start_matches("r#").to_ascii_uppercase()),
        )
    }

    pub fn is_positional(&self) -> bool {
        self.long.is_none() && self.short.is_none()
    }

    /// The clear flag's id, which is also its long name.
    pub fn clear_id(&self) -> String {
        self.clear_long.clone().unwrap_or_else(|| {
            format!(
                "clear-{}",
                self.long.clone().unwrap_or_else(|| kebab(self.id))
            )
        })
    }

    /// The flag that clears this field.
    pub fn clear_arg(&self) -> Arg {
        let id = self.clear_id();
        let mut arg = Arg::new(id.clone())
            .long(id)
            .action(ArgAction::SetTrue)
            .conflicts_with(self.id);
        if let Some(help) = self.clear_help {
            arg = arg.help(help);
        }
        arg
    }

    pub fn cleared(&self, matches: &ArgMatches) -> bool {
        matches.get_flag(&self.clear_id())
    }
}

/// The summary paragraph without its final period, and the full text when it
/// has more paragraphs.
fn doc_help(meta: &[AttributeMeta]) -> Option<(String, Option<String>)> {
    let lines: Vec<&str> = meta
        .iter()
        .filter_map(|item| match item {
            AttributeMeta::NameValue {
                path: "doc",
                value: MetaValue::Str(s),
                ..
            } => Some(s.trim()),
            _ => None,
        })
        .collect();
    let paragraphs: Vec<String> = lines
        .split(|line| line.is_empty())
        .filter(|paragraph| !paragraph.is_empty())
        .map(|paragraph| paragraph.join(" "))
        .collect();
    let summary = paragraphs.first()?;
    let help = summary.strip_suffix('.').unwrap_or(summary).to_owned();
    let long_help = (paragraphs.len() > 1).then(|| paragraphs.join("\n\n"));
    Some((help, long_help))
}

fn nested<'a>(meta: &'a [AttributeMeta], path: &[&str]) -> &'a [AttributeMeta] {
    let Some((head, tail)) = path.split_first() else {
        return meta;
    };
    for item in meta {
        if let AttributeMeta::List { path, items } = item {
            if path == head {
                let found = nested(items, tail);
                if !found.is_empty() {
                    return found;
                }
            }
        }
    }
    &[]
}

fn kebab(ident: &str) -> String {
    ident.trim_start_matches("r#").replace('_', "-")
}

fn serde_rename(meta: &[AttributeMeta]) -> Option<&'static str> {
    nested(meta, &["serde"]).iter().find_map(|item| match item {
        AttributeMeta::NameValue {
            path: "rename",
            value: MetaValue::Str(s),
            ..
        } => Some(*s),
        AttributeMeta::List {
            path: "rename",
            items,
        } => items.iter().find_map(|item| match item {
            AttributeMeta::NameValue {
                path: "deserialize",
                value: MetaValue::Str(s),
                ..
            } => Some(*s),
            _ => None,
        }),
        _ => None,
    })
}

fn rename_all(meta: &[AttributeMeta]) -> Option<&'static str> {
    nested(meta, &["serde"]).iter().find_map(|item| match item {
        AttributeMeta::NameValue {
            path: "rename_all",
            value: MetaValue::Str(s),
            ..
        } => Some(*s),
        AttributeMeta::List {
            path: "rename_all",
            items,
        } => items.iter().find_map(|item| match item {
            AttributeMeta::NameValue {
                path: "deserialize",
                value: MetaValue::Str(s),
                ..
            } => Some(*s),
            _ => None,
        }),
        _ => None,
    })
}

/// Applies a serde `rename_all` rule to a snake_case field name.
pub fn apply_rename_all(rule: Option<&str>, field: &str) -> String {
    let field = field.trim_start_matches("r#");
    let pascal = || {
        field
            .split('_')
            .map(|word| {
                let mut chars = word.chars();
                chars
                    .next()
                    .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
                    .unwrap_or_default()
            })
            .collect::<String>()
    };
    match rule {
        Some("lowercase") => field.to_ascii_lowercase(),
        Some("UPPERCASE") => field.to_ascii_uppercase(),
        Some("PascalCase") => pascal(),
        Some("camelCase") => {
            let pascal = pascal();
            let mut chars = pascal.chars();
            chars
                .next()
                .map(|c| c.to_ascii_lowercase().to_string() + chars.as_str())
                .unwrap_or_default()
        }
        Some("SCREAMING_SNAKE_CASE") => field.to_ascii_uppercase(),
        Some("kebab-case") => field.replace('_', "-"),
        Some("SCREAMING-KEBAB-CASE") => field.to_ascii_uppercase().replace('_', "-"),
        _ => field.to_owned(),
    }
}

fn field_of(
    name: Option<&'static str>,
    meta: &[AttributeMeta],
    rule: Option<&'static str>,
) -> CliField {
    let id = name.expect("visit_cli requires named fields");
    let key = serde_rename(meta)
        .map(str::to_owned)
        .unwrap_or_else(|| apply_rename_all(rule, id));
    CliField::from_meta(id, key, meta)
}

/// Collects a struct's clap arguments.
pub struct CliCommandVisitor {
    rule: Option<&'static str>,
    pub args: Vec<Arg>,
}
impl Visitor for CliCommandVisitor {
    type Result = ();
}
impl<T: CliArg> Visit<CliCommandVisitor> for Named<'_, Static<T>> {
    fn visit(&self, visitor: &mut CliCommandVisitor) {
        let field = field_of(self.name, self.metadata, visitor.rule);
        if !field.skip {
            visitor.args.extend(T::cli_args(&field));
        }
    }
}

/// Builds a struct's serde-keyed params from parsed arguments.
pub struct CliParseVisitor<'a> {
    rule: Option<&'static str>,
    matches: &'a ArgMatches,
    pub params: InOMap<InternedString, Value>,
}
impl Visitor for CliParseVisitor<'_> {
    type Result = ();
}
impl<'a, T: CliArg> Visit<CliParseVisitor<'a>> for Named<'_, Static<T>> {
    fn visit(&self, visitor: &mut CliParseVisitor<'a>) {
        let field = field_of(self.name, self.metadata, visitor.rule);
        let value = if field.skip {
            T::skipped()
        } else {
            T::cli_parse(&field, visitor.matches)
        };
        if let Some(value) = value {
            visitor.params.insert(field.key.into(), value);
        }
    }
}

/// Adds a struct's arguments to a command.
pub fn augment_args<T>(mut cmd: Command) -> Command
where
    T: TypeInfo + StructInfo + VisitFieldsStaticNamed<CliCommandVisitor>,
{
    let mut visitor = CliCommandVisitor {
        rule: rename_all(T::DECLARATION.metadata),
        args: Vec::new(),
    };
    T::visit_fields_static_named(&mut visitor).for_each(drop);
    for arg in visitor.args {
        cmd = cmd.arg(arg);
    }
    cmd
}

/// A command holding a struct's arguments.
pub fn command<T>() -> Command
where
    T: TypeInfo + StructInfo + VisitFieldsStaticNamed<CliCommandVisitor>,
{
    augment_args::<T>(Command::new(kebab(&apply_rename_all(
        Some("snake_case"),
        T::DECLARATION.name,
    ))))
}

/// The serde-keyed params a struct's arguments produce.
pub fn parse_params<T>(matches: &ArgMatches) -> Value
where
    T: TypeInfo + StructInfo + for<'a> VisitFieldsStaticNamed<CliParseVisitor<'a>>,
{
    let mut visitor = CliParseVisitor {
        rule: rename_all(T::DECLARATION.metadata),
        matches,
        params: InOMap::new(),
    };
    T::visit_fields_static_named(&mut visitor).for_each(drop);
    Value::Object(visitor.params)
}

/// Deserializes a struct from its parsed arguments.
pub fn from_arg_matches<T>(matches: &ArgMatches) -> Result<T, clap::Error>
where
    T: TypeInfo
        + StructInfo
        + DeserializeOwned
        + for<'a> VisitFieldsStaticNamed<CliParseVisitor<'a>>,
{
    imbl_value::from_value(parse_params::<T>(matches))
        .map_err(|e| clap::Error::raw(clap::error::ErrorKind::ValueValidation, e))
}

/// Implements clap's `Parser`, `CommandFactory`, `Args` and `FromArgMatches` for a params
/// struct from its `visit-rs` fields.
#[macro_export]
macro_rules! visit_cli {
    ($ty:ty) => {
        impl $crate::clap::CommandFactory for $ty {
            fn command() -> $crate::clap::Command {
                $crate::cli_args::command::<$ty>()
            }
            fn command_for_update() -> $crate::clap::Command {
                <$ty as $crate::clap::CommandFactory>::command()
            }
        }
        impl $crate::clap::Args for $ty {
            fn augment_args(cmd: $crate::clap::Command) -> $crate::clap::Command {
                $crate::cli_args::augment_args::<$ty>(cmd)
            }
            fn augment_args_for_update(cmd: $crate::clap::Command) -> $crate::clap::Command {
                $crate::cli_args::augment_args::<$ty>(cmd)
            }
        }
        impl $crate::clap::Parser for $ty {}
        impl $crate::clap::FromArgMatches for $ty {
            fn from_arg_matches(
                matches: &$crate::clap::ArgMatches,
            ) -> ::core::result::Result<Self, $crate::clap::Error> {
                $crate::cli_args::from_arg_matches::<$ty>(matches)
            }
            fn update_from_arg_matches(
                &mut self,
                matches: &$crate::clap::ArgMatches,
            ) -> ::core::result::Result<(), $crate::clap::Error> {
                *self = $crate::cli_args::from_arg_matches::<$ty>(matches)?;
                Ok(())
            }
        }
    };
}

/// Makes `FromStr + Serialize` types CLI scalars: required as plain fields,
/// and usable inside `Option`, `Vec`, `Patch` and `Nullable`.
#[macro_export]
macro_rules! cli_value {
    ($($ty:ty),* $(,)?) => { $(
        impl $crate::cli_args::CliValue for $ty {
            fn value_parser() -> $crate::clap::builder::ValueParser {
                $crate::clap::builder::ValueParser::new($crate::cli_args::parse_from_str::<$ty>)
            }
        }
        $crate::__cli_scalar!($ty);
    )* };
}

/// Makes `clap::ValueEnum + Serialize` types CLI scalars, as `cli_value!`.
#[macro_export]
macro_rules! cli_value_enum {
    ($($ty:ty),* $(,)?) => { $(
        impl $crate::cli_args::CliValue for $ty {
            fn value_parser() -> $crate::clap::builder::ValueParser {
                $crate::cli_args::value_enum_parser::<$ty>()
            }
        }
        $crate::__cli_scalar!($ty);
    )* };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __cli_scalar {
    ($ty:ty) => {
        impl $crate::cli_args::CliPayload for $ty {
            fn configure(arg: $crate::clap::Arg, _: bool) -> $crate::clap::Arg {
                $crate::cli_args::configure_scalar::<$ty>(arg)
            }
            fn read(
                id: &str,
                matches: &$crate::clap::ArgMatches,
            ) -> Option<$crate::imbl_value::Value> {
                $crate::cli_args::read_scalar(id, matches)
            }
        }
        impl $crate::cli_args::CliArg for $ty {
            fn cli_args(field: &$crate::cli_args::CliField) -> Vec<$crate::clap::Arg> {
                vec![field.payload_arg::<$ty>().required(true)]
            }
            fn cli_parse(
                field: &$crate::cli_args::CliField,
                matches: &$crate::clap::ArgMatches,
            ) -> Option<$crate::imbl_value::Value> {
                $crate::cli_args::read_scalar(field.id, matches)
            }
        }
    };
}

/// Marks types with no CLI argument; their fields take serde's default.
#[macro_export]
macro_rules! cli_rpc_only {
    ($($ty:ty),* $(,)?) => { $(
        impl $crate::cli_args::CliArg for $ty {
            fn cli_args(_: &$crate::cli_args::CliField) -> Vec<$crate::clap::Arg> {
                Vec::new()
            }
            fn cli_parse(
                _: &$crate::cli_args::CliField,
                _: &$crate::clap::ArgMatches,
            ) -> Option<$crate::imbl_value::Value> {
                None
            }
        }
    )* };
}

/// The value an `Option`, `Patch` or `Nullable` carries: one token, or a
/// repeated argument for a `Vec`.
pub trait CliPayload {
    fn configure(arg: Arg, positional: bool) -> Arg;
    /// The parsed value, or `None` when the argument is absent.
    fn read(id: &str, matches: &ArgMatches) -> Option<Value>;
}

#[doc(hidden)]
pub fn configure_scalar<T: CliValue + 'static>(arg: Arg) -> Arg {
    arg.action(ArgAction::Set).value_parser(T::value_parser())
}

#[doc(hidden)]
pub fn read_scalar(id: &str, matches: &ArgMatches) -> Option<Value> {
    matches.get_one::<Value>(id).cloned()
}

impl CliField {
    /// The value argument configured for a payload type.
    pub fn payload_arg<T: CliPayload>(&self) -> Arg {
        T::configure(self.value_arg(), self.is_positional())
    }
}

crate::cli_value!(
    String,
    PathBuf,
    InternedString,
    char,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    f32,
    f64,
    std::net::IpAddr,
    std::net::Ipv4Addr,
    std::net::Ipv6Addr,
    std::net::SocketAddr,
    url::Url,
);
#[cfg(feature = "ipnet")]
crate::cli_value!(ipnet::IpNet, ipnet::Ipv4Net, ipnet::Ipv6Net);

impl CliValue for bool {
    fn value_parser() -> ValueParser {
        ValueParser::new(clap::builder::BoolValueParser::new().map(Value::Bool))
    }
}

/// `true` or `false`.
impl CliPayload for bool {
    fn configure(arg: Arg, _: bool) -> Arg {
        configure_scalar::<bool>(arg)
    }
    fn read(id: &str, matches: &ArgMatches) -> Option<Value> {
        read_scalar(id, matches)
    }
}

/// `--<field> true|false`, required; `cli(flag)` makes it a presence flag.
impl CliArg for bool {
    fn cli_args(field: &CliField) -> Vec<Arg> {
        if field.flag {
            vec![field.named_arg().action(ArgAction::SetTrue)]
        } else {
            vec![field.payload_arg::<bool>().required(true)]
        }
    }
    fn cli_parse(field: &CliField, matches: &ArgMatches) -> Option<Value> {
        if field.flag {
            Some(Value::Bool(matches.get_flag(field.id)))
        } else {
            read_scalar(field.id, matches)
        }
    }
    fn skipped() -> Option<Value> {
        Some(Value::Bool(false))
    }
}

/// A repeated argument; positional lists take one or more values.
impl<T: CliValue + 'static> CliPayload for Vec<T> {
    fn configure(arg: Arg, positional: bool) -> Arg {
        let arg = arg
            .action(ArgAction::Append)
            .value_parser(T::value_parser());
        if positional {
            arg.num_args(1..)
        } else {
            arg
        }
    }
    fn read(id: &str, matches: &ArgMatches) -> Option<Value> {
        matches
            .get_many::<Value>(id)
            .map(|values| Value::Array(values.cloned().collect()))
    }
}

/// Optional; absent omits the key.
impl<T: CliPayload> CliArg for Option<T> {
    fn cli_args(field: &CliField) -> Vec<Arg> {
        vec![field.payload_arg::<T>()]
    }
    fn cli_parse(field: &CliField, matches: &ArgMatches) -> Option<Value> {
        T::read(field.id, matches)
    }
}

/// Zero or more values; with `clear_long`, at least one value or the clear
/// flag, which sends an empty list.
impl<T: CliValue + 'static> CliArg for Vec<T> {
    fn cli_args(field: &CliField) -> Vec<Arg> {
        let value = field.payload_arg::<Vec<T>>();
        if field.clear_long.is_some() {
            vec![
                value.required_unless_present(field.clear_id()),
                field.clear_arg(),
            ]
        } else {
            vec![value]
        }
    }
    fn cli_parse(field: &CliField, matches: &ArgMatches) -> Option<Value> {
        Some(
            <Vec<T> as CliPayload>::read(field.id, matches)
                .unwrap_or_else(|| Value::Array(Default::default())),
        )
    }
    fn skipped() -> Option<Value> {
        Some(Value::Array(Default::default()))
    }
}

/// `--<field> <VAL>` sets, `--clear-<field>` clears, neither keeps.
impl<T: CliPayload> CliArg for Patch<T> {
    fn cli_args(field: &CliField) -> Vec<Arg> {
        vec![field.payload_arg::<T>(), field.clear_arg()]
    }
    fn cli_parse(field: &CliField, matches: &ArgMatches) -> Option<Value> {
        if field.cleared(matches) {
            Some(Value::Null)
        } else {
            T::read(field.id, matches)
        }
    }
}

/// `--<field> <VAL>` sets and `--clear-<field>` clears; one is required.
impl<T: CliPayload> CliArg for Nullable<T> {
    fn cli_args(field: &CliField) -> Vec<Arg> {
        vec![
            field
                .payload_arg::<T>()
                .required_unless_present(field.clear_id()),
            field.clear_arg(),
        ]
    }
    fn cli_parse(field: &CliField, matches: &ArgMatches) -> Option<Value> {
        if field.cleared(matches) {
            Some(Value::Null)
        } else {
            T::read(field.id, matches)
        }
    }
    fn skipped() -> Option<Value> {
        Some(Value::Null)
    }
}
