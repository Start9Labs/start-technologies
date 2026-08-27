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
            // Package-mode takeover (run by the apk postinst, or by hand).
            // Local-only like flash/verify: runs before syslog may be ready.
            // `--dry-run` reports what adoption would change and writes nothing.
            let dry_run = args.iter().any(|a| a == "--dry-run");
            let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
            if let Err(e) = rt.block_on(crate::adopt::run_adopt(dry_run)) {
                eprintln!("adopt failed: {e}");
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

    init_logging("startwrt-cli");

    // Reconstruct args with synthetic argv[0] for clap/rpc-toolkit
    let full_args = std::iter::once(OsString::from("startwrt-cli")).chain(args);

    if let Err(e) = CliApp::new(
        |args: CliArgs| CliContext::init(args).map_err(|e| e.into()),
        main_api(),
    )
    .mutate_command(startos::bins::translate_cli)
    .run(full_args)
    {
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
    use super::exit_status;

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
