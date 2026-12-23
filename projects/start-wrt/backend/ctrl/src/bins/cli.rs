use std::collections::VecDeque;
use std::ffi::OsString;

use rpc_toolkit::{serde_json, CliApp};
use serde_json::Value;

use crate::{init_logging, main_api, CliArgs, CliContext};

pub fn main(args: VecDeque<OsString>) {
    // Intercept local-only subcommands before initializing the syslog logger —
    // these run on the serial console and don't need syslog, and the socket
    // may not exist yet during early boot (which would panic in init_logging).
    match args.front().and_then(|s| s.to_str()) {
        Some(command @ ("flash" | "set-wifi-password")) if !crate::adopt::is_image_install() => {
            eprintln!("{command} runs on a StartWRT firmware image only");
            std::process::exit(1);
        }
        Some("flash") => {
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::flash::run_flash()).map(|_| ()) {
                eprintln!("flash failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("set-wifi-password") => {
            let manual = args.iter().any(|a| a == "--manual");
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::init::set_wifi_password(manual)) {
                eprintln!("set-wifi-password failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("migrate") => {
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::migrate::run(std::path::Path::new("/"))) {
                eprintln!("migrate failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("adopt") => {
            let flags = match adopt_flags(args.iter().skip(1).filter_map(|a| a.to_str())) {
                Ok(flags) => flags,
                Err(unknown) => {
                    eprintln!(
                        "adopt: unrecognized argument '{unknown}'\n\
                         usage: startwrt-cli adopt [--dry-run] [--resolve-conflicts]"
                    );
                    std::process::exit(2);
                }
            };
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::adopt::run_adopt(flags.dry_run, flags.resolve)) {
                eprintln!("adopt failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("prepare") => {
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::adopt::run_prepare()) {
                eprintln!("prepare failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("refresh-dns") => {
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::dns::heal_smartdns_conf("/etc/config")) {
                eprintln!("refresh-dns failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("release-network") => {
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::adopt::run_release_network()) {
                eprintln!("release-network failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("guest-portal") => {
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::adopt::follow_guest_portal()) {
                eprintln!("guest-portal failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some("verify") => {
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::verify::run_verify()) {
                eprintln!("{e}");
                std::process::exit(1);
            }
            return;
        }
        _ => {}
    }

    // Reconstruct args with synthetic argv[0] for clap/rpc-toolkit
    let full_args: Vec<OsString> = std::iter::once(OsString::from("startwrt-cli"))
        .chain(args)
        .collect();

    if !crate::adopt::is_image_install()
        && !guest_serves(cli_app().into_command(), full_args.iter().cloned())
    {
        let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
        if rt
            .block_on(crate::adopt::awaits_adoption(std::path::Path::new("/")))
            .unwrap_or(true)
        {
            eprintln!(
                "StartWRT is not managing this router yet — review with \
                 `startwrt-cli adopt --dry-run`, then run `startwrt-cli adopt`"
            );
            std::process::exit(1);
        }
    }

    init_logging("startwrt-cli");

    if let Err(e) = cli_app().run(full_args) {
        match e.data {
            Some(Value::String(s)) => eprintln!("{}: {}", e.message, s),
            Some(Value::Object(o)) => {
                if let Some(Value::String(s)) = o.get("details") {
                    eprintln!("{}: {}", e.message, s);
                    if let Some(Value::String(s)) = o.get("debug") {
                        tracing::debug!("{}", s)
                    }
                }
            }
            Some(a) => eprintln!("{}: {}", e.message, a),
            None => eprintln!("{}", e.message),
        }

        std::process::exit(exit_status(e.code));
    }
}

#[derive(Debug, Default, PartialEq)]
struct AdoptFlags {
    dry_run: bool,
    resolve: bool,
}

/// `Err` names the first argument that is neither flag.
fn adopt_flags<'a>(args: impl Iterator<Item = &'a str>) -> Result<AdoptFlags, &'a str> {
    let mut flags = AdoptFlags::default();
    for arg in args {
        match arg {
            "--dry-run" => flags.dry_run = true,
            "--resolve-conflicts" => flags.resolve = true,
            unknown => return Err(unknown),
        }
    }
    Ok(flags)
}

fn cli_app() -> CliApp<CliContext, CliArgs> {
    CliApp::new(
        |args: CliArgs| CliContext::init(args).map_err(|e| e.into()),
        main_api(),
    )
    .mutate_command(startos::bins::translate_cli)
}

/// The command names a method `adopt::guest_allows`, or only asks for help.
fn guest_serves(command: clap::Command, args: impl IntoIterator<Item = OsString>) -> bool {
    use clap::error::ErrorKind;
    match command.try_get_matches_from(args) {
        Ok(matches) => {
            let mut method = Vec::new();
            let mut level = &matches;
            while let Some((name, sub)) = level.subcommand() {
                method.push(name);
                level = sub;
            }
            method.is_empty() || crate::adopt::guest_allows(&method.join("."))
        }
        Err(e) => matches!(
            e.kind(),
            ErrorKind::DisplayHelp
                | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
                | ErrorKind::DisplayVersion
        ),
    }
}

/// An RPC error code outside 1–255 exits 1.
fn exit_status(code: i32) -> i32 {
    if (1..=255).contains(&code) {
        code
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::{adopt_flags, cli_app, exit_status, guest_serves, AdoptFlags};

    fn serves(args: &[&str]) -> bool {
        let argv = std::iter::once("startwrt-cli")
            .chain(args.iter().copied())
            .map(std::ffi::OsString::from);
        guest_serves(cli_app().into_command(), argv)
    }

    #[test]
    fn adopt_refuses_an_argument_it_does_not_know() {
        assert_eq!(adopt_flags([].into_iter()), Ok(AdoptFlags::default()));
        assert_eq!(
            adopt_flags(["--dry-run", "--resolve-conflicts"].into_iter()),
            Ok(AdoptFlags {
                dry_run: true,
                resolve: true
            })
        );
        for unknown in ["--help", "--dryrun", "status"] {
            assert_eq!(adopt_flags([unknown].into_iter()), Err(unknown));
        }
    }

    #[test]
    fn an_unadopted_router_runs_only_what_the_rpc_gate_serves() {
        assert!(serves(&["auth", "login"]));
        assert!(serves(&["system", "info"]));
        assert!(serves(&["--help"]));
        assert!(serves(&["lan", "--help"]));
        assert!(serves(&["--host", "https://router.lan", "auth", "login"]));
        assert!(serves(&["--host=https://router.lan", "system", "info"]));
        assert!(serves(&[]));
        for refused in [
            &["system", "apply-remote-access"][..],
            &["--configs-only", "system", "apply-remote-access"],
            &["published-ports", "wan-changed"],
            &["published-ports", "sync-hairpin"],
            &["lan", "get"],
            &["no-such-command"],
        ] {
            assert!(!serves(refused), "{refused:?}");
        }
    }

    #[test]
    fn an_argument_naming_a_served_method_does_not_unlock_its_command() {
        for refused in [
            &["uci", "get", "dhcp.lan.start", "system.info"][..],
            &["uci", "get", "system", "info"],
            &["uci", "get", "auth.x"],
        ] {
            assert!(!serves(refused), "{refused:?}");
        }
    }

    #[test]
    fn exit_status_is_nonzero_for_every_code() {
        assert_eq!(exit_status(7), 7);
        assert_eq!(exit_status(255), 255);
        assert_eq!(exit_status(1024), 1);
        assert_eq!(exit_status(1019), 1);
        assert_eq!(exit_status(-1), 1);
        assert_eq!(exit_status(0), 1);
    }
}
