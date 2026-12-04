use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::path::Path;
use std::sync::OnceLock;

use rust_i18n::t;

pub mod completions;
pub mod container_cli;
pub mod deprecated;
#[cfg(target_os = "linux")]
pub mod fde_capture;
pub mod fde_prepare;
#[cfg(target_os = "linux")]
mod native_tool;
#[cfg(target_os = "linux")]
mod os_image;
pub mod registry;
pub mod start_cli;
pub mod start_init;
pub mod startd;
pub mod tunnel;
pub mod unshare_userns;

/// Each product wrapper's `main()` sets this to its own crate `CARGO_PKG_VERSION`; the shared
/// bins report it as `--version`, so each product shows its own version rather than start-core's.
pub static PRODUCT_VERSION: OnceLock<&'static str> = OnceLock::new();

/// The product version set by the wrapper, or start-core's own version as a fallback.
pub fn product_version() -> &'static str {
    PRODUCT_VERSION
        .get()
        .copied()
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// The start-cli crate version, baked in by `build.rs` from `projects/start-cli/Cargo.toml`. The
/// start-cli applet reports this rather than [`product_version`] so it shows the CLI version even
/// when bundled in `startbox` (the OS's `start-cli` is a symlink to `startbox`, which otherwise
/// carries the OS version). start-core hosts the applet, so it owns the applet's version.
pub fn cli_version() -> &'static str {
    env!("START_CLI_VERSION")
}

/// The StartOS release version, baked in by `build.rs` from root `package.json`. That manifest,
/// not any `Cargo.toml`, is the source of truth: the OS version carries a revision segment
/// (0.4.0.1) that SemVer — and so Cargo — cannot express.
pub fn startos_version() -> &'static str {
    env!("STARTOS_VERSION")
}

pub fn set_locale_from_env() {
    let lang = std::env::var("LANG").ok();
    let lang = lang
        .as_deref()
        .map_or("C", |l| l.strip_suffix(".UTF-8").unwrap_or(l));
    set_locale(lang)
}

pub fn set_locale(lang: &str) {
    rust_i18n::set_locale(
        crate::best_locale(lang, rust_i18n::available_locales!()).unwrap_or(lang),
    );
}

/// Help text that is not a locale key stays as written.
pub fn translate_cli(mut cmd: clap::Command) -> clap::Command {
    fn translate(s: impl std::fmt::Display) -> String {
        let s = s.to_string();
        crate::_rust_i18n_try_translate(&rust_i18n::locale(), &s)
            .map(std::borrow::Cow::into_owned)
            .unwrap_or(s)
    }
    if let Some(s) = cmd.get_about() {
        let s = translate(s);
        cmd = cmd.about(s);
    }
    if let Some(s) = cmd.get_long_about() {
        let s = translate(s);
        cmd = cmd.long_about(s);
    }
    if let Some(s) = cmd.get_before_help() {
        let s = translate(s);
        cmd = cmd.before_help(s);
    }
    if let Some(s) = cmd.get_before_long_help() {
        let s = translate(s);
        cmd = cmd.before_long_help(s);
    }
    if let Some(s) = cmd.get_after_help() {
        let s = translate(s);
        cmd = cmd.after_help(s);
    }
    if let Some(s) = cmd.get_after_long_help() {
        let s = translate(s);
        cmd = cmd.after_long_help(s);
    }

    let arg_ids = cmd
        .get_arguments()
        .map(|a| a.get_id().clone())
        .collect::<Vec<_>>();
    for id in arg_ids {
        cmd = cmd.mut_arg(id, |arg| {
            let arg = if let Some(s) = arg.get_help() {
                let s = translate(s);
                arg.help(s)
            } else {
                arg
            };
            if let Some(s) = arg.get_long_help() {
                let s = translate(s);
                arg.long_help(s)
            } else {
                arg
            }
        });
    }
    for cmd in cmd.get_subcommands_mut() {
        *cmd = translate_cli(cmd.clone());
    }

    cmd
}

#[cfg(test)]
pub(crate) fn with_manifest_version(command: clap::Command, product: &Path) -> clap::Command {
    let manifest = std::fs::read_to_string(product.join("Cargo.toml")).unwrap();
    let manifest: serde_toml::Table = serde_toml::from_str(&manifest).unwrap();
    command.version(manifest["package"]["version"].as_str().unwrap().to_owned())
}

#[derive(Default)]
pub struct MultiExecutable {
    default: Option<&'static str>,
    bins: BTreeMap<&'static str, fn(VecDeque<OsString>)>,
}
impl MultiExecutable {
    pub fn enable_startd(&mut self) -> &mut Self {
        self.bins.insert("startd", startd::main);
        self.bins
            .insert("embassyd", |_| deprecated::renamed("embassyd", "startd"));
        self.bins
            .insert("embassy-init", |_| deprecated::removed("embassy-init"));
        self
    }
    pub fn enable_start_cli(&mut self) -> &mut Self {
        self.bins.insert("start-cli", start_cli::main);
        self.bins.insert("embassy-cli", |_| {
            deprecated::renamed("embassy-cli", "start-cli")
        });
        self.bins
            .insert("embassy-sdk", |_| deprecated::removed("embassy-sdk"));
        self
    }
    pub fn enable_start_container(&mut self) -> &mut Self {
        self.bins.insert("start-container", container_cli::main);
        self
    }
    pub fn enable_start_registryd(&mut self) -> &mut Self {
        self.bins.insert("start-registryd", registry::main);
        self
    }
    pub fn enable_start_registry(&mut self) -> &mut Self {
        self.bins.insert("start-registry", registry::cli);
        self
    }
    pub fn enable_start_tunneld(&mut self) -> &mut Self {
        self.bins.insert("start-tunneld", tunnel::main);
        self
    }
    pub fn enable_start_tunnel(&mut self) -> &mut Self {
        self.bins.insert("start-tunnel", tunnel::cli);
        self
    }
    pub fn enable_fde_prepare(&mut self) -> &mut Self {
        self.bins.insert("start-fde-prepare", fde_prepare::main);
        #[cfg(target_os = "linux")]
        {
            self.bins.insert("start-fde-capture", fde_capture::capture);
            self.bins.insert("start-fde-release", fde_capture::release);
            self.bins.insert("start-fde-stop", fde_capture::stop);
            self.bins.insert(
                crate::fde::public_image::SOURCE_APPLET,
                os_image::assemble_source,
            );
        }
        self
    }
    pub fn enable_os_image_tools(&mut self) -> &mut Self {
        #[cfg(target_os = "linux")]
        {
            self.bins.insert(
                include_str!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../../projects/start-os/build/lib/scripts/os-public-source-prune-name"
                ))
                .trim(),
                os_image::prune_sources,
            );
            self.bins.insert(
                include_str!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../../projects/start-os/build/lib/scripts/os-image-prune-name"
                ))
                .trim(),
                os_image::prune_image,
            );
        }
        self
    }
    pub fn enable_unshare_userns(&mut self) -> &mut Self {
        self.bins.insert("unshare-userns", unshare_userns::main);
        self
    }

    pub fn set_default(&mut self, name: &str) -> &mut Self {
        if let Some((name, _)) = self.bins.get_key_value(name) {
            self.default = Some(*name);
        } else {
            panic!("{}", t!("bins.mod.does-not-exist", name = name));
        }
        self
    }

    fn select_executable(&self, name: &str) -> Option<fn(VecDeque<OsString>)> {
        self.bins.get(&name).copied()
    }

    pub fn execute(&self) {
        #[cfg(feature = "backtrace-on-stack-overflow")]
        unsafe {
            backtrace_on_stack_overflow::enable()
        };

        // ring = rustls process-default provider; the dual-provider build can't auto-pick one.
        tokio_rustls::rustls::crypto::ring::default_provider()
            .install_default()
            .ok();

        set_locale_from_env();

        let mut popped = Vec::with_capacity(2);
        let mut args = std::env::args_os().collect::<VecDeque<_>>();

        for _ in 0..2 {
            if let Some(s) = args.pop_front() {
                if let Some(name) = Path::new(&*s).file_name().and_then(|s| s.to_str()) {
                    if name == "--contents" {
                        for name in self.bins.keys() {
                            println!("{name}");
                        }
                        return;
                    }
                    if let Some(x) = self.select_executable(&name) {
                        args.push_front(s);
                        return x(args);
                    }
                }
                popped.push(s);
            }
        }
        if let Some(default) = self.default {
            while let Some(arg) = popped.pop() {
                args.push_front(arg);
            }
            return self.bins[default](args);
        }
        let args = std::env::args().collect::<VecDeque<_>>();
        eprintln!(
            "{}",
            t!(
                "bins.mod.unknown-executable",
                name = args
                    .get(1)
                    .or_else(|| args.get(0))
                    .map(|s| s.as_str())
                    .unwrap_or("N/A")
            )
        );
        std::process::exit(1);
    }
}

/// Assert that no subcommand of `root` redeclares an argument an ancestor owns.
///
/// `ParentHandler<_, P>` renders `P` as the parent command's arguments and each
/// subcommand's own `Params` beneath it, then merges the two serialized objects
/// with `combine`, which rejects a duplicate key. A subcommand that redeclares
/// one is therefore uninvokable both ways: pass the value once and the ancestor
/// consumes it, leaving the subcommand's copy missing; pass it twice and the
/// merge fails. Clap sees two separate commands, so nothing catches it until the
/// command is run. Inherit with `.with_inherited(...)` and take the ancestor's
/// params as the handler's last argument instead.
#[cfg(test)]
pub(crate) fn assert_no_shadowed_args(root: clap::Command) {
    use std::collections::BTreeSet;

    fn declared(cmd: &clap::Command) -> BTreeSet<String> {
        cmd.get_arguments()
            .filter(|a| !a.is_global_set())
            .map(|a| a.get_id().to_string())
            .filter(|id| id != "help" && id != "version")
            .collect()
    }

    fn walk(
        cmd: &clap::Command,
        path: &str,
        ancestors: &BTreeSet<String>,
        found: &mut Vec<String>,
    ) {
        let own = declared(cmd);
        for id in own.intersection(ancestors) {
            found.push(format!("{path} <{id}>"));
        }
        let ancestors: BTreeSet<String> = ancestors.union(&own).cloned().collect();
        for sub in cmd.get_subcommands() {
            walk(
                sub,
                &format!("{path} {}", sub.get_name()),
                &ancestors,
                found,
            );
        }
    }

    // Root configuration is parsed separately from subcommand parameters.
    let mut found = Vec::new();
    for sub in root.get_subcommands() {
        walk(sub, sub.get_name(), &BTreeSet::new(), &mut found);
    }
    assert!(
        found.is_empty(),
        "these subcommands redeclare an ancestor's argument and cannot be invoked:\n  {}",
        found.join("\n  ")
    );
}

/// Replaces every page in the directory, removing pages for deleted commands.
#[cfg(test)]
fn export_manpages(command: clap::Command, dir: &str) {
    std::fs::create_dir_all(dir).unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "1") {
            std::fs::remove_file(path).unwrap();
        }
    }
    clap_mangen::generate_to(command, dir).unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let page = std::fs::read_to_string(&path).unwrap();
        let page = page
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(path, format!("{page}\n")).unwrap();
    }
}
