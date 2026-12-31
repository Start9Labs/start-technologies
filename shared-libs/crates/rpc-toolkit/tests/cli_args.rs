use clap::{CommandFactory, FromArgMatches};
use rpc_toolkit::{Nullable, Patch};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, PartialEq, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
struct SetThing {
    #[visit(cli(help = "help.arg.thing-id"))]
    thing_id: String,
    #[serde(default, skip_serializing_if = "Patch::is_keep")]
    #[visit(cli(
        long,
        help = "help.arg.display-name",
        clear_help = "help.arg.clear-display-name"
    ))]
    display_name: Patch<String>,
    #[visit(cli(long, clear_long = "default-port"))]
    port: Nullable<u16>,
    #[visit(cli(long))]
    enabled: bool,
    /// How chatty to be.
    ///
    /// Higher is louder.
    #[visit(cli(long, short))]
    verbose_mode: Option<u8>,
    #[serde(default, skip_serializing_if = "Patch::is_keep")]
    #[visit(cli(long = "server"))]
    servers: Patch<Vec<String>>,
    #[visit(cli(long = "signer", clear_long = "clear"))]
    signers: Vec<String>,
    #[serde(rename = "dryRun")]
    #[visit(cli(long, flag))]
    dry: bool,
    #[visit(cli(skip))]
    secret: Nullable<String>,
    #[serde(default)]
    transport: Transport,
}
rpc_toolkit::visit_cli!(SetThing);

#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
struct Transport(Vec<String>);
rpc_toolkit::cli_rpc_only!(Transport);

fn parse(args: &[&str]) -> Result<SetThing, clap::Error> {
    let matches = SetThing::command()
        .no_binary_name(true)
        .try_get_matches_from(args)?;
    SetThing::from_arg_matches(&matches)
}

const BASE: &[&str] = &[
    "box",
    "--default-port",
    "--enabled",
    "true",
    "--signer",
    "k1",
];

fn with(extra: &[&'static str]) -> Vec<&'static str> {
    BASE.iter().copied().chain(extra.iter().copied()).collect()
}

#[test]
fn omitted_patch_flags_keep_and_clear_flags_clear() {
    let thing = parse(BASE).unwrap();
    assert_eq!(thing.thing_id, "box");
    assert_eq!(thing.display_name, Patch::Keep);
    assert_eq!(thing.servers, Patch::Keep);
    assert_eq!(
        parse(&with(&["--display-name", "Box"]))
            .unwrap()
            .display_name,
        Patch::Set("Box".to_owned())
    );
    assert_eq!(
        parse(&with(&["--clear-display-name"]))
            .unwrap()
            .display_name,
        Patch::Clear
    );
    assert!(parse(&with(&["--display-name", "Box", "--clear-display-name"])).is_err());
}

#[test]
fn patch_lists_repeat_their_flag() {
    assert_eq!(
        parse(&with(&["--server", "a", "--server", "b"]))
            .unwrap()
            .servers,
        Patch::Set(vec!["a".to_owned(), "b".to_owned()])
    );
    assert_eq!(
        parse(&with(&["--clear-server"])).unwrap().servers,
        Patch::Clear
    );
}

#[test]
fn nullable_requires_a_value_or_its_clear_flag() {
    assert_eq!(parse(BASE).unwrap().port, Nullable(None));
    let set = parse(&[
        "box",
        "--port",
        "4445",
        "--enabled",
        "false",
        "--signer",
        "k1",
    ])
    .unwrap();
    assert_eq!(set.port, Nullable(Some(4445)));
    assert!(!set.enabled);
    assert!(parse(&["box", "--enabled", "true", "--signer", "k1"]).is_err());
    assert!(parse(&with(&["--port", "1"])).is_err());
    assert!(parse(&["box", "--port", "x", "--enabled", "true", "--signer", "k1"]).is_err());
}

#[test]
fn bools_take_an_explicit_value_unless_they_are_flags() {
    assert!(parse(&["box", "--default-port", "--signer", "k1"]).is_err());
    assert!(parse(&["box", "--default-port", "--enabled", "--signer", "k1"]).is_err());
    assert!(!parse(BASE).unwrap().dry);
    assert!(parse(&with(&["--dry"])).unwrap().dry);
}

#[test]
fn required_lists_need_values_or_their_clear_flag() {
    assert!(parse(&["box", "--default-port", "--enabled", "true"]).is_err());
    assert_eq!(
        parse(&["box", "--default-port", "--enabled", "true", "--clear"])
            .unwrap()
            .signers,
        Vec::<String>::new()
    );
    assert!(parse(&with(&["--clear"])).is_err());
}

#[test]
fn options_short_flags_and_skipped_fields() {
    assert_eq!(parse(BASE).unwrap().verbose_mode, None);
    assert_eq!(parse(&with(&["-v", "3"])).unwrap().verbose_mode, Some(3));
    assert_eq!(parse(BASE).unwrap().secret, Nullable(None));
    assert_eq!(parse(BASE).unwrap().transport, Transport::default());
    assert!(SetThing::command()
        .get_arguments()
        .all(|arg| arg.get_id() != "secret" && arg.get_id() != "transport"));
}

#[test]
fn params_are_keyed_by_serde_name() {
    let matches = SetThing::command()
        .no_binary_name(true)
        .try_get_matches_from(with(&["--display-name", "Box", "--dry"]))
        .unwrap();
    let params = rpc_toolkit::cli_args::parse_params::<SetThing>(&matches);
    assert_eq!(
        params,
        imbl_value::json!({
            "thingId": "box",
            "displayName": "Box",
            "port": null,
            "enabled": true,
            "signers": ["k1"],
            "dryRun": true,
            "secret": null,
        })
    );
}

#[test]
fn help_keys_and_positionals_come_from_metadata() {
    let command = SetThing::command();
    let arg = |id: &str| {
        command
            .get_arguments()
            .find(|arg| arg.get_id() == id)
            .unwrap()
    };
    assert!(arg("thing_id").is_positional());
    assert_eq!(
        arg("display_name").get_help().unwrap().to_string(),
        "help.arg.display-name"
    );
    assert_eq!(
        arg("clear-display-name").get_help().unwrap().to_string(),
        "help.arg.clear-display-name"
    );
    assert_eq!(arg("port").get_long(), Some("port"));
    let value_names = |id: &str| -> Vec<String> {
        arg(id)
            .get_value_names()
            .unwrap_or_default()
            .iter()
            .map(|name| name.to_string())
            .collect()
    };
    assert_eq!(value_names("thing_id"), ["THING_ID"]);
    assert_eq!(value_names("display_name"), ["DISPLAY_NAME"]);
    assert!(value_names("dry").is_empty());
    assert_eq!(
        arg("verbose_mode").get_help().unwrap().to_string(),
        "How chatty to be"
    );
    assert_eq!(
        arg("verbose_mode").get_long_help().unwrap().to_string(),
        "How chatty to be.\n\nHigher is louder."
    );
    assert_eq!(arg("default-port").get_long(), Some("default-port"));
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, clap::ValueEnum)]
#[serde(rename_all = "camelCase")]
enum Security {
    Starttls,
    Tls,
}
rpc_toolkit::cli_value_enum!(Security);

#[derive(Debug, Deserialize, Serialize, PartialEq, visit_rs::VisitFields)]
struct SetSecurity {
    #[visit(cli(long))]
    security: Security,
    #[serde(default, skip_serializing_if = "Patch::is_keep")]
    #[visit(cli(long))]
    fallback: Patch<Security>,
}
rpc_toolkit::visit_cli!(SetSecurity);

#[test]
fn value_enums_parse_their_clap_names_and_list_them() {
    let parse = |args: &[&str]| {
        SetSecurity::command()
            .no_binary_name(true)
            .try_get_matches_from(args)
            .and_then(|matches| SetSecurity::from_arg_matches(&matches))
    };
    let parsed = parse(&["--security", "tls", "--fallback", "starttls"]).unwrap();
    assert_eq!(parsed.security, Security::Tls);
    assert_eq!(parsed.fallback, Patch::Set(Security::Starttls));
    assert!(parse(&["--security", "ssl"]).is_err());
    let command = SetSecurity::command();
    let security = command
        .get_arguments()
        .find(|arg| arg.get_id() == "security")
        .unwrap();
    let names: Vec<_> = security
        .get_possible_values()
        .iter()
        .map(|value| value.get_name().to_owned())
        .collect();
    assert_eq!(names, ["starttls", "tls"]);
}
