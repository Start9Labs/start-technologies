use std::collections::HashSet;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::process::Command as StdCommand;

use chrono::Utc;
use imbl_value::Value;
use ipnet::IpNet;
use nix::sys::signal::{self, Signal};
use nix::unistd::Pid;
use rpc_toolkit::{from_fn_async, from_fn_async_local, HandlerExt, ParentHandler};
use serde::{Deserialize, Serialize};
use tracing::instrument;
use uciedit::openwrt::{FirewallRule, FirewallTarget};
use uciedit::{dump_all, parse_all, Arena, Configs, TypedSection};

use crate::error::{Error, ErrorKind};
use crate::invoke::Invoke;
use crate::prelude::*;
use crate::utils::{DeserializeStdin, HandlerExtSerde as _};
use crate::{CliContext, CtrlContext, ServerContext};

#[derive(Debug, TypedSection)]
#[uci(ty = "preferences")]
pub(crate) struct UciPreferences {
    #[uci(default_value = "UciPreferences::default().language")]
    pub language: String,
    #[uci(default_value = "UciPreferences::default().theme")]
    pub theme: String,
    #[uci(default_value = "UciPreferences::default().remote_access")]
    pub remote_access: String,
}

impl Default for UciPreferences {
    fn default() -> Self {
        Self {
            language: "en_US".to_string(),
            theme: "system".to_string(),
            remote_access: "never".to_string(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
struct SystemInfoResponse {
    version: String,
    git_hash: String,
    language: String,
    date: String,
    theme: String,
    remote_access: String,
    timezone: String,
}
rpc_toolkit::reflect_ts!(SystemInfoResponse);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
struct VersionInfo {
    version: String,
    release_notes: String,
}
rpc_toolkit::reflect_ts!(VersionInfo);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
struct SetPreferencesReq {
    language: Option<String>,
    theme: Option<String>,
    remote_access: Option<String>,
}
rpc_toolkit::reflect_ts!(SetPreferencesReq);

/// The `startwrt.preferences` section, defaulted when absent.
pub(crate) fn preferences(cfg: &uciedit::Config<'_>) -> Result<UciPreferences, Error> {
    let mut prefs = UciPreferences::default();
    cfg.try_each(|name, p: UciPreferences| {
        if name == Some("preferences") {
            prefs = p;
        }
        Ok::<_, Error>(())
    })?;
    Ok(prefs)
}

#[instrument(skip_all)]
async fn info<C: CtrlContext>(ctx: C) -> Result<SystemInfoResponse, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt"]).await?;

    let prefs = preferences(&cfgs["startwrt"])?;

    // Read timezone from system UCI config (spaces → underscores for IANA format)
    let timezone = String::from_utf8(
        tokio::process::Command::new("uci")
            .args(["get", "system.@system[0].zonename"])
            .invoke(ErrorKind::Filesystem.into())
            .await
            .unwrap_or_default(),
    )
    .ok()
    .map(|s| s.trim().replace(' ', "_"))
    .unwrap_or_default();

    Ok(SystemInfoResponse {
        version: env!("CARGO_PKG_VERSION").to_string(),
        git_hash: crate::rpc::GIT_HASH.to_string(),
        language: prefs.language,
        date: Utc::now().to_rfc3339(),
        theme: prefs.theme,
        remote_access: prefs.remote_access,
        timezone,
    })
}

/// Default registry URL used when no UCI config override exists.
pub(crate) const DEFAULT_REGISTRY_URL: &str = "https://startwrt-registry.start9.com";

async fn newer_versions(_ctx: ServerContext) -> Result<Vec<VersionInfo>, Error> {
    // Read registry URL from UCI config (fallback to default)
    let registry_url = read_registry_url().unwrap_or_else(|| DEFAULT_REGISTRY_URL.to_string());

    let versions = match crate::update::fetch_versions(&registry_url).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("Failed to check for updates: {e}");
            return Ok(Vec::new());
        }
    };

    let platform = crate::registry::device_info::DeviceInfo::load()
        .map(|d| d.os.platform)
        .unwrap_or_else(|_| "unknown".to_string());

    let current: &str = env!("CARGO_PKG_VERSION");

    let mut result: Vec<VersionInfo> = versions
        .into_iter()
        .filter(|(ver, info)| {
            crate::registry::os::asset_for_platform(info, &platform).is_some()
                && is_newer_version(ver, current)
        })
        .map(|(ver, info)| VersionInfo {
            version: ver,
            release_notes: info.release_notes.localized_for(Some("en_US"), None),
        })
        .collect();
    // Sort ascending by semver precedence. The map above iterates in
    // lexicographic key order, which mis-ranks multi-digit pre-releases
    // (`0.1.0-beta.10` sorts before `0.1.0-beta.9`); the frontend treats the
    // last element as the newest, so the ordering must be semver-correct.
    result.sort_by(|a, b| cmp_versions(&a.version, &b.version));
    Ok(result)
}

/// Parse a version string as semver, tolerating an optional leading `v`.
/// Returns `None` for strings that are not valid semver.
fn parse_version(v: &str) -> Option<semver::Version> {
    semver::Version::parse(v.strip_prefix('v').unwrap_or(v)).ok()
}

/// Compare two version strings by semver precedence.
///
/// This honours the pre-release suffix per the semver spec, so
/// `0.1.0-beta.3 < 0.1.0-beta.4 < 0.1.0`. A plain `(major, minor, patch)`
/// compare collapses every `0.1.0-beta.N` to `0.1.0`, which makes an OTA
/// between two betas never register as "newer". Strings that are not valid
/// semver sort *below* any version that is; two unparseable strings are
/// `Equal`.
pub(crate) fn cmp_versions(a: &str, b: &str) -> std::cmp::Ordering {
    match (parse_version(a), parse_version(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// `true` iff `candidate` is strictly newer than `current` by semver.
fn is_newer_version(candidate: &str, current: &str) -> bool {
    cmp_versions(candidate, current) == std::cmp::Ordering::Greater
}

/// Read the registry URL from UCI config `startwrt.system.registry`.
pub(crate) fn read_registry_url() -> Option<String> {
    StdCommand::new("uci")
        .args(["get", "startwrt.system.registry"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

const VALID_LANGUAGES: &[&str] = &["en_US", "es_ES", "de_DE", "fr_FR", "pl_PL"];
const VALID_THEMES: &[&str] = &["dark", "light", "system"];
const VALID_REMOTE_ACCESS: &[&str] = &["never", "behind-nat", "always"];

const REMOTE_RULE_PREFIX: &str = "startwrt_remote_";
const REMOTE_ACCESS_PORTS: &[&str] = &["80", "443", "22"];

const ULA_PREFIX: &str = "fc00::/7";

const RFC1918_BLOCKS: &[(&str, &str)] = &[
    ("ipv4_10", "10.0.0.0/8"),
    ("ipv4_172", "172.16.0.0/12"),
    ("ipv4_192", "192.168.0.0/16"),
];

fn is_private_ipv4(ip: &Ipv4Addr) -> bool {
    RFC1918_BLOCKS
        .iter()
        .any(|(_, block)| block.parse::<IpNet>().unwrap().contains(&IpAddr::V4(*ip)))
}

pub(crate) fn has_global_ipv6(addrs: &[Ipv6Addr]) -> bool {
    addrs.iter().any(|addr| {
        // 2000::/3 — first 3 bits are 001
        let first = addr.segments()[0];
        (0x2000..=0x3fff).contains(&first)
    })
}

/// Whether `addr` falls within the `prefix_len`-bit network `prefix` (their top
/// `prefix_len` bits match). `prefix_len == 0` matches everything; `> 128`
/// matches nothing.
pub(crate) fn addr_in_prefix(addr: Ipv6Addr, prefix: Ipv6Addr, prefix_len: u8) -> bool {
    if prefix_len == 0 {
        return true;
    }
    if prefix_len > 128 {
        return false;
    }
    let mask = u128::MAX << (128 - prefix_len);
    (u128::from(addr) & mask) == (u128::from(prefix) & mask)
}

pub(crate) async fn get_wan_ipv4() -> Result<Option<Ipv4Addr>, Error> {
    let stdout = match tokio::process::Command::new("ubus")
        .args(["call", "network.interface.wan", "status"])
        .invoke(ErrorKind::Network.into())
        .await
    {
        Ok(out) => out,
        Err(_) => return Ok(None),
    };
    let json: serde_json::Value = match serde_json::from_slice(&stdout) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let addr_str = json
        .pointer("/ipv4-address/0/address")
        .and_then(|v| v.as_str());
    match addr_str {
        Some(s) => Ok(s.parse().ok()),
        None => Ok(None),
    }
}

/// Every IPv4 address on the `wan` interface, in ubus order. Empty when the
/// interface is down or ubus is unavailable.
pub(crate) fn wan_ipv4_addrs() -> Vec<Ipv4Addr> {
    read_wan_ipv4_addrs().unwrap_or_default()
}

/// `None` when ubus is unavailable; empty when the interface is down.
pub(crate) fn read_wan_ipv4_addrs() -> Option<Vec<Ipv4Addr>> {
    Some(
        read_wan_ipv4_networks()?
            .into_iter()
            .map(|net| net.addr())
            .collect(),
    )
}

/// Every IPv4 address on the `wan` interface with its prefix length, in ubus
/// order. `None` when ubus is unavailable; empty when the interface is down.
pub(crate) fn read_wan_ipv4_networks() -> Option<Vec<ipnet::Ipv4Net>> {
    let out = StdCommand::new("ubus")
        .args(["call", "network.interface.wan", "status"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let json = serde_json::from_slice::<serde_json::Value>(&out.stdout).ok()?;
    Some(crate::subnets::parse_ubus_ipv4(&json))
}

pub async fn get_wan_ipv6s() -> Result<Vec<Ipv6Addr>, Error> {
    let stdout = match tokio::process::Command::new("ubus")
        .args(["call", "network.interface.wan6", "status"])
        .invoke(ErrorKind::Network.into())
        .await
    {
        Ok(out) => out,
        Err(_) => return Ok(Vec::new()),
    };
    let json: serde_json::Value = match serde_json::from_slice(&stdout) {
        Ok(v) => v,
        Err(_) => return Ok(Vec::new()),
    };
    let mut addrs = Vec::new();
    if let Some(arr) = json.get("ipv6-address").and_then(|v| v.as_array()) {
        for entry in arr {
            if let Some(s) = entry.get("address").and_then(|v| v.as_str()) {
                if let Ok(addr) = s.parse() {
                    addrs.push(addr);
                }
            }
        }
    }
    // Also check prefix-assignment local addresses (DHCPv6-PD)
    if let Some(arr) = json
        .get("ipv6-prefix-assignment")
        .and_then(|v| v.as_array())
    {
        for entry in arr {
            if let Some(s) = entry
                .pointer("/local-address/address")
                .and_then(|v| v.as_str())
            {
                if let Ok(addr) = s.parse() {
                    addrs.push(addr);
                }
            }
        }
    }
    Ok(addrs)
}

/// Length of the largest global prefix delegated to `wan6`, read from netifd.
/// `None` without a global delegation or when ubus is unavailable.
pub async fn read_wan6_delegated_prefix_len() -> Option<u8> {
    let stdout = tokio::process::Command::new("ubus")
        .args(["call", "network.interface.wan6", "status"])
        .invoke(ErrorKind::Network.into())
        .await
        .ok()?;
    let json = serde_json::from_slice::<serde_json::Value>(&stdout).ok()?;
    delegated_prefix_len(&json)
}

fn delegated_prefix_len(status: &serde_json::Value) -> Option<u8> {
    status
        .get("ipv6-prefix")?
        .as_array()?
        .iter()
        .filter(|entry| {
            entry
                .get("address")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<Ipv6Addr>().ok())
                .is_some_and(|addr| has_global_ipv6(&[addr]))
        })
        .filter_map(|entry| u8::try_from(entry.get("mask")?.as_u64()?).ok())
        .min()
}

struct RemoteAccessRuleSpec {
    suffix: Option<&'static str>,
    family: Option<&'static str>,
    src_ip: Option<&'static str>,
}

fn remote_access_rule_specs(
    mode: &str,
    wan_ipv4: Option<Ipv4Addr>,
    wan_ipv6s: &[Ipv6Addr],
) -> Vec<RemoteAccessRuleSpec> {
    match mode {
        "always" => vec![RemoteAccessRuleSpec {
            suffix: None,
            family: None,
            src_ip: None,
        }],
        "behind-nat" => {
            let mut specs = Vec::new();
            if wan_ipv4.is_some_and(|ip| is_private_ipv4(&ip)) {
                for &(suffix, block) in RFC1918_BLOCKS {
                    specs.push(RemoteAccessRuleSpec {
                        suffix: Some(suffix),
                        family: Some("ipv4"),
                        src_ip: Some(block),
                    });
                }
            }
            if !wan_ipv6s.is_empty() && !has_global_ipv6(wan_ipv6s) {
                specs.push(RemoteAccessRuleSpec {
                    suffix: Some("ipv6"),
                    family: Some("ipv6"),
                    src_ip: Some(ULA_PREFIX),
                });
            }
            specs
        }
        _ => Vec::new(),
    }
}

pub(crate) fn is_remote_access_section(section: &uciedit::Section<'_>) -> bool {
    section.ty() == "rule"
        && (section
            .name()
            .is_some_and(|name| name.starts_with(REMOTE_RULE_PREFIX))
            || section.lines.iter().any(|line| {
                matches!(
                    line,
                    uciedit::Line::Option { option, value, .. }
                        if option.as_str() == "name"
                            && value.as_str().starts_with(REMOTE_RULE_PREFIX)
                )
            }))
}

/// Remote Access rule statements in order, decoded as libuci reads them.
fn remote_access_statements(
    firewall: &uciedit::Config<'_>,
) -> Vec<(&'static str, String, Option<String>)> {
    firewall
        .sections
        .iter()
        .filter(|section| is_remote_access_section(section))
        .flat_map(|section| &section.lines)
        .filter_map(|line| match line {
            uciedit::Line::Section { ty, name, .. } => Some((
                "config",
                ty.unquoted_string(),
                name.map(|name| name.unquoted_string()),
            )),
            uciedit::Line::Option { option, value, .. } => Some((
                "option",
                option.unquoted_string(),
                Some(value.unquoted_string()),
            )),
            uciedit::Line::List { list, item, .. } => {
                Some(("list", list.unquoted_string(), Some(item.unquoted_string())))
            }
            _ => None,
        })
        .collect()
}

/// Whether the Remote Access rules changed.
pub(crate) fn apply_remote_access_config(
    cfgs: &mut Configs,
    mode: &str,
    wan_ipv4: Option<Ipv4Addr>,
    wan_ipv6s: &[Ipv6Addr],
) -> bool {
    let before = remote_access_statements(&cfgs["firewall"]);
    cfgs["firewall"]
        .sections
        .retain(|section| !is_remote_access_section(section));

    for spec in remote_access_rule_specs(mode, wan_ipv4, wan_ipv6s) {
        for &port in REMOTE_ACCESS_PORTS {
            let name = match spec.suffix {
                Some(suffix) => format!("{REMOTE_RULE_PREFIX}{port}_{suffix}"),
                None => format!("{REMOTE_RULE_PREFIX}{port}"),
            };
            let rule = FirewallRule {
                name: name.clone(),
                src: "wan".to_string(),
                src_ip: spec.src_ip.map(str::to_string),
                dest_port: Some(port.to_string()),
                proto: vec!["tcp".to_string()],
                target: FirewallTarget::ACCEPT,
                family: spec.family.map(str::to_string),
                ..Default::default()
            };
            cfgs["firewall"].append(&rule, Some(name.as_str())).ok();
        }
    }
    remote_access_statements(&cfgs["firewall"]) != before
}

/// Decodes an address from `/proc/net/tcp{,6}`: hex 32-bit words in host (little-endian)
/// byte order, then a hex port. An IPv4-mapped IPv6 address decodes as IPv4.
fn parse_proc_addr(field: &str) -> Option<(IpAddr, u16)> {
    let (addr, port) = field.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let mut octets = (0..addr.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(addr.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    for word in octets.chunks_mut(4) {
        word.reverse();
    }
    let ip = match octets.len() {
        4 => IpAddr::from(<[u8; 4]>::try_from(octets).ok()?),
        16 => IpAddr::from(<[u8; 16]>::try_from(octets).ok()?),
        _ => return None,
    };
    Some((ip.to_canonical(), port))
}

fn remote_access_admits(
    mode: &str,
    source: IpAddr,
    wan_ipv4: Option<Ipv4Addr>,
    wan_ipv6s: &[Ipv6Addr],
) -> bool {
    remote_access_rule_specs(mode, wan_ipv4, wan_ipv6s)
        .iter()
        .any(|spec| {
            spec.src_ip
                .is_none_or(|prefix| prefix.parse::<IpNet>().unwrap().contains(&source))
        })
}

/// Socket inodes of established SSH sessions to a WAN address from a source `admits` rejects.
fn rejected_wan_ssh_inodes(
    table: &str,
    wan: &[IpAddr],
    admits: impl Fn(IpAddr) -> bool,
) -> HashSet<u64> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 10 || fields[3] != "01" {
                return None;
            }
            let (local, port) = parse_proc_addr(fields[1])?;
            let (remote, _) = parse_proc_addr(fields[2])?;
            if port != 22 || !wan.contains(&local) || admits(remote) {
                return None;
            }
            fields[9].parse::<u64>().ok().filter(|&inode| inode != 0)
        })
        .collect()
}

/// Scan all `/proc/<pid>/fd/` entries for socket inodes matching the given set.
/// If a match is found and the process is `dropbear`, send SIGTERM.
fn kill_dropbear_by_inodes(inodes: &HashSet<u64>) {
    let proc = Path::new("/proc");
    let Ok(entries) = fs::read_dir(proc) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        let Ok(pid_num) = pid_str.parse::<i32>() else {
            continue;
        };

        let fd_dir = proc.join(pid_str).join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else {
            continue;
        };

        let mut matched = false;
        for fd in fds.flatten() {
            let Ok(link) = fs::read_link(fd.path()) else {
                continue;
            };
            let link_str = link.to_string_lossy();
            // symlink target looks like "socket:[12345]"
            if let Some(inode_str) = link_str
                .strip_prefix("socket:[")
                .and_then(|s| s.strip_suffix(']'))
            {
                if let Ok(inode) = inode_str.parse::<u64>() {
                    if inodes.contains(&inode) {
                        matched = true;
                        break;
                    }
                }
            }
        }

        if matched {
            // Verify this is a dropbear process before killing
            let comm_path = proc.join(pid_str).join("comm");
            if let Ok(comm) = fs::read_to_string(&comm_path) {
                if comm.trim() == "dropbear" {
                    let _ = signal::kill(Pid::from_raw(pid_num), Signal::SIGTERM);
                }
            }
        }
    }
}

/// Ends WAN-side SSH sessions from sources the Remote Access mode no longer admits.
fn kill_rejected_wan_ssh_sessions(mode: &str, wan_ipv4: Option<Ipv4Addr>, wan_ipv6s: &[Ipv6Addr]) {
    let wan: Vec<IpAddr> = wan_ipv4
        .map(IpAddr::V4)
        .into_iter()
        .chain(wan_ipv6s.iter().copied().map(IpAddr::V6))
        .collect();
    if wan.is_empty() {
        return;
    }
    let admits = |source| remote_access_admits(mode, source, wan_ipv4, wan_ipv6s);
    let mut inodes = HashSet::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(content) = fs::read_to_string(table) {
            inodes.extend(rejected_wan_ssh_inodes(&content, &wan, &admits));
        }
    }
    if !inodes.is_empty() {
        kill_dropbear_by_inodes(&inodes);
    }
}

struct RemoteAccessActivation {
    _lock: startos::util::FileLock,
    pending: std::path::PathBuf,
}

impl RemoteAccessActivation {
    async fn acquire(effectful: bool) -> Result<Option<Self>, Error> {
        if !effectful {
            return Ok(None);
        }
        Self::lock("/var/run/startwrt-remote-access.pending".into())
            .await
            .map(Some)
    }

    async fn lock(pending: std::path::PathBuf) -> Result<Self, Error> {
        let lock = startos::util::FileLock::new(pending.with_extension("lock"), true).await?;
        Ok(Self {
            _lock: lock,
            pending,
        })
    }

    /// Activation remains pending across process exit until the reload succeeds.
    async fn mark_pending(&self) -> Result<(), Error> {
        tokio::fs::File::create(&self.pending).await?;
        Ok(())
    }

    async fn activate(
        &self,
        mode: &str,
        wan_ipv4: Option<Ipv4Addr>,
        wan_ipv6s: &[Ipv6Addr],
    ) -> Result<(), Error> {
        self.activate_pending(|| async {
            let result = tokio::process::Command::new("/etc/init.d/firewall")
                .arg("reload")
                .invoke(ErrorKind::Network.into())
                .await;
            // Established sessions outlive the reload through conntrack.
            kill_rejected_wan_ssh_sessions(mode, wan_ipv4, wan_ipv6s);
            result?;
            Ok(())
        })
        .await
    }

    async fn activate_pending(
        &self,
        reload: impl AsyncFnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if tokio::fs::try_exists(&self.pending).await? {
            reload().await?;
            tokio::fs::remove_file(&self.pending).await?;
        }
        Ok(())
    }
}

async fn check_unchanged(uci_root: &Path, cfgs: &Configs<'_>) -> Result<(), uciedit::Error> {
    for (name, cfg) in cfgs.iter() {
        let path = uci_root.join(name);
        let modified = match tokio::fs::metadata(&path).await {
            Ok(meta) => meta.modified().map(|time| Some(time.into())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
        .map_err(|cause| uciedit::Error::Io {
            cause,
            src: uciedit::Source::Path(path.clone()),
        })?;
        if modified != cfg.modified {
            return Err(uciedit::Error::Conflict {
                src: uciedit::Source::Path(path),
            });
        }
    }
    Ok(())
}

#[instrument(skip_all)]
pub async fn apply_remote_access<C: CtrlContext>(ctx: C) -> Result<Value, Error> {
    let activation = RemoteAccessActivation::acquire(ctx.effectful()).await?;
    let mut retries = 4;
    let (mode, wan_ipv4, wan_ipv6s) = loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt", "firewall"]).await?;

        let prefs = preferences(&cfgs["startwrt"])?;

        let (wan_ipv4, wan_ipv6s) = if ctx.effectful() {
            (get_wan_ipv4().await?, get_wan_ipv6s().await?)
        } else {
            (None, Vec::new())
        };

        let uci_root = ctx.uci_root();
        let result =
            if apply_remote_access_config(&mut cfgs, &prefs.remote_access, wan_ipv4, &wan_ipv6s) {
                if let Some(activation) = &activation {
                    activation.mark_pending().await?;
                }
                dump_all(&uci_root, cfgs).await
            } else {
                check_unchanged(&uci_root, &cfgs).await
            };
        match result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                return Err(err.into());
            }
            Ok(()) => break (prefs.remote_access, wan_ipv4, wan_ipv6s),
        }
    };
    let activated = if let Some(activation) = &activation {
        activation.activate(&mode, wan_ipv4, &wan_ipv6s).await
    } else {
        Ok(())
    };
    if let (Some(pc), Some(wan)) = (crate::port_control::PORT_CONTROL.get(), wan_ipv4) {
        let pc = pc.clone();
        tokio::spawn(async move { pc.sync_sni_fallback(wan).await });
    }
    activated?;
    Ok(Value::Null)
}

#[instrument(skip_all)]
async fn set_preferences<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<SetPreferencesReq>,
) -> Result<Value, Error> {
    if let Some(lang) = &req.language {
        if !VALID_LANGUAGES.contains(&lang.as_str()) {
            return Err(Error::new(
                eyre!("invalid language: {lang}"),
                ErrorKind::InvalidValue,
            ));
        }
    }
    if let Some(theme) = &req.theme {
        if !VALID_THEMES.contains(&theme.as_str()) {
            return Err(Error::new(
                eyre!("invalid theme: {theme}"),
                ErrorKind::InvalidValue,
            ));
        }
    }
    if let Some(ra) = &req.remote_access {
        if !VALID_REMOTE_ACCESS.contains(&ra.as_str()) {
            return Err(Error::new(
                eyre!("invalid remoteAccess: {ra}"),
                ErrorKind::InvalidValue,
            ));
        }
    }

    let needs_firewall = req.remote_access.is_some();
    let activation = RemoteAccessActivation::acquire(needs_firewall && ctx.effectful()).await?;
    let configs: &[&str] = if needs_firewall {
        &["startwrt", "firewall"]
    } else {
        &["startwrt"]
    };

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, configs).await?;

        // Find existing preferences section or create one
        let mut found = false;
        let mut new_mode = None;
        for section in &mut cfgs["startwrt"].sections {
            if section.name().as_deref() == Some("preferences") {
                if let Some(mut prefs) = section.get_typed::<UciPreferences>()? {
                    if let Some(lang) = &req.language {
                        prefs.language = lang.clone();
                    }
                    if let Some(theme) = &req.theme {
                        prefs.theme = theme.clone();
                    }
                    if let Some(ra) = &req.remote_access {
                        new_mode = Some(ra.clone());
                        prefs.remote_access = ra.clone();
                    }
                    section.set(&prefs)?;
                    found = true;
                    break;
                }
            }
        }

        if !found {
            let mut prefs = UciPreferences::default();
            if let Some(lang) = &req.language {
                prefs.language = lang.clone();
            }
            if let Some(theme) = &req.theme {
                prefs.theme = theme.clone();
            }
            if let Some(ra) = &req.remote_access {
                new_mode = Some(ra.clone());
                prefs.remote_access = ra.clone();
            }
            cfgs["startwrt"].append(&prefs, Some("preferences"))?;
        }

        // Apply firewall rules if remote_access changed
        if let Some(mode) = &new_mode {
            let (wan_ipv4, wan_ipv6s) = if ctx.effectful() {
                (get_wan_ipv4().await?, get_wan_ipv6s().await?)
            } else {
                (None, Vec::new())
            };
            apply_remote_access_config(&mut cfgs, mode, wan_ipv4, &wan_ipv6s);
            if let Some(activation) = &activation {
                activation.mark_pending().await?;
            }
        }

        match dump_all(ctx.uci_root(), cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                if needs_firewall {
                    crate::activity::log(
                        "system",
                        "remote-access",
                        false,
                        &format!(
                            "Failed to update remote access to '{}'",
                            new_mode.as_deref().unwrap_or("unknown")
                        ),
                        Some(&err.to_string()),
                    );
                }
                return Err(err.into());
            }
            Ok(()) => {
                if let Some(mode) = &new_mode {
                    crate::activity::log(
                        "system",
                        "remote-access",
                        true,
                        &format!("Updated remote access to '{}'", mode),
                        None,
                    );
                    if let Some(activation) = &activation {
                        let (wan_ipv4, wan_ipv6s) = (get_wan_ipv4().await?, get_wan_ipv6s().await?);
                        activation.activate(mode, wan_ipv4, &wan_ipv6s).await?;
                    }
                }
                return Ok(Value::Null);
            }
        }
    }
}

/// Must not open the activity log: the wipe deletes its directory.
pub(crate) async fn wipe_overlay_and_reboot() -> Result<(), Error> {
    run_firstboot().await?;
    tokio::process::Command::new("reboot")
        .invoke(ErrorKind::Filesystem.into())
        .await?;
    Ok(())
}

async fn run_firstboot() -> Result<(), Error> {
    tokio::process::Command::new("firstboot")
        .arg("-y")
        .invoke(ErrorKind::Filesystem.into())
        .await?;
    Ok(())
}

async fn wipe_overlay() -> Result<(), Error> {
    if let Err(e) = run_firstboot().await {
        crate::activity::log(
            "system",
            "factory-reset",
            false,
            "Failed to initiate factory reset",
            Some(&e.to_string()),
        );
        return Err(e);
    }

    crate::activity::log(
        "system",
        "factory-reset",
        true,
        "Factory reset initiated",
        None,
    );

    Ok(())
}

#[instrument(skip_all)]
async fn factory_reset(_ctx: ServerContext) -> Result<(), Error> {
    wipe_overlay().await?;

    // Spawn reboot after a short delay so the HTTP response can reach the client
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if let Err(e) = tokio::process::Command::new("reboot")
            .invoke(ErrorKind::Filesystem.into())
            .await
        {
            tracing::error!("failed to reboot: {e}");
        }
    });

    Ok(())
}

#[instrument(skip_all)]
async fn restart(_ctx: ServerContext) -> Result<(), Error> {
    crate::activity::log("system", "restart", true, "System restart initiated", None);

    crate::boot::record_reboot(crate::boot::RunState::Restarting);
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if let Err(e) = tokio::process::Command::new("reboot")
            .invoke(ErrorKind::Filesystem.into())
            .await
        {
            crate::boot::record_running();
            tracing::error!("failed to reboot: {e}");
        }
    });

    Ok(())
}

#[derive(Debug, Deserialize, Serialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetTimezoneParams {
    /// IANA timezone name, e.g. "America/New_York"
    pub timezone: String,
}
rpc_toolkit::reflect_ts!(SetTimezoneParams);

/// Resolve a POSIX TZ string for an IANA name using the on-device LuCI
/// zoneinfo table — the same authoritative source LuCI itself uses. The table
/// (`/usr/share/ucode/luci/zoneinfo.uc`, autogenerated from tzdata) is exposed
/// over ubus as `luci.getTimezones`, which returns
/// `{ "<IANA>": { "tzstring": "<POSIX>", ... }, ... }`. Returns `None` if the
/// name isn't in the table. We never ship or hand-maintain this mapping.
pub(crate) async fn resolve_posix_tz(iana: &str) -> Result<Option<String>, Error> {
    // UTC isn't in the generated table (LuCI prepends it as a special case); the
    // POSIX string "UTC" is what OpenWrt ships as the default in /etc/config/system.
    if iana == "UTC" || iana == "Etc/UTC" {
        return Ok(Some("UTC".to_string()));
    }
    let output = tokio::process::Command::new("ubus")
        .args(["call", "luci", "getTimezones"])
        .invoke(ErrorKind::Filesystem.into())
        .await?;
    let json: serde_json::Value = serde_json::from_slice(&output)
        .map_err(|e| Error::new(eyre!("parsing getTimezones: {e}"), ErrorKind::Filesystem))?;
    Ok(json
        .get(iana)
        .and_then(|v| v.get("tzstring"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string()))
}

/// List every IANA timezone name the device can resolve, sourced from the
/// on-device LuCI zoneinfo table (`ubus call luci getTimezones`). Backs the
/// settings dropdown so the offered list is exactly the set the device can set.
async fn get_timezones(_ctx: ServerContext) -> Result<Vec<String>, Error> {
    let output = tokio::process::Command::new("ubus")
        .args(["call", "luci", "getTimezones"])
        .invoke(ErrorKind::Filesystem.into())
        .await?;
    let json: serde_json::Value = serde_json::from_slice(&output)
        .map_err(|e| Error::new(eyre!("parsing getTimezones: {e}"), ErrorKind::Filesystem))?;
    let mut zones: Vec<String> = json
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    zones.sort();
    // UTC isn't in the table; LuCI prepends it as an explicit choice. Mirror that.
    let mut result = vec!["UTC".to_string()];
    result.extend(zones);
    Ok(result)
}

/// Set the system timezone.
///
/// The frontend sends only the IANA name; the backend resolves the matching
/// POSIX TZ string from the device's authoritative LuCI zoneinfo table
/// (`resolve_posix_tz`). OpenWrt writes the POSIX string to `/etc/TZ` on
/// `system reload`, which makes `date`, `cron`, and all libc time functions use
/// the correct local time. No `zoneinfo` package needed. crond caches the zone
/// at launch, so we restart it afterward to pick up the new `/etc/TZ`.
#[instrument(skip_all)]
pub(crate) async fn set_timezone<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(params): DeserializeStdin<SetTimezoneParams>,
) -> Result<(), Error> {
    if !ctx.effectful() {
        return Ok(());
    }

    // Store the IANA name verbatim (underscores), matching modern LuCI's writer
    // and the zoneinfo table keys, so `luci.getTimezones`' active flag agrees.
    let zonename = params.timezone.as_str();

    // Skip if unchanged
    let current = String::from_utf8(
        tokio::process::Command::new("uci")
            .args(["get", "system.@system[0].zonename"])
            .invoke(ErrorKind::UciEdit.into())
            .await
            .unwrap_or_default(),
    )
    .unwrap_or_default();
    if current.trim() == zonename {
        return Ok(());
    }

    // Resolve the POSIX TZ string from the device's authoritative table.
    // An unknown name (e.g. an exotic browser zone during setup) leaves the
    // device on its existing zone — UTC by default — so log that fallback.
    let posix_tz = match resolve_posix_tz(&params.timezone).await? {
        Some(tz) => tz,
        None => {
            crate::activity::log(
                "system",
                "timezone-updated",
                false,
                &format!("Timezone '{}' not recognized; kept UTC", params.timezone),
                Some("not found in zoneinfo table"),
            );
            return Err(Error::new(
                eyre!("unknown timezone: {}", params.timezone),
                ErrorKind::InvalidRequest,
            ));
        }
    };

    // Set the display name (IANA)
    crate::run_quiet_async(
        tokio::process::Command::new("uci")
            .args(["set", &format!("system.@system[0].zonename={zonename}")]),
    )
    .await
    .map_err(|e| Error::new(eyre!("setting zonename: {e}"), ErrorKind::UciEdit))?;

    // Set the POSIX TZ string — this is what actually controls time conversion
    crate::run_quiet_async(
        tokio::process::Command::new("uci")
            .args(["set", &format!("system.@system[0].timezone={posix_tz}")]),
    )
    .await
    .map_err(|e| Error::new(eyre!("setting timezone: {e}"), ErrorKind::UciEdit))?;

    crate::run_quiet_async(tokio::process::Command::new("uci").args(["commit", "system"]))
        .await
        .map_err(|e| Error::new(eyre!("committing system config: {e}"), ErrorKind::UciEdit))?;

    // Reload writes the POSIX TZ string to /etc/TZ
    crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/system").arg("reload"))
        .await
        .map_err(|e| Error::new(eyre!("reloading system: {e}"), ErrorKind::Filesystem))?;

    // crond reads its zone from /etc/TZ at launch and caches it, so restart it
    // to re-base wall-clock schedules (WiFi blackout, WAN) on the new local time.
    crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/cron").arg("restart"))
        .await
        .map_err(|e| Error::new(eyre!("restarting cron: {e}"), ErrorKind::Filesystem))?;
    crate::wifi::apply_blackout(ctx.uci_root()).await?;

    crate::activity::log(
        "system",
        "timezone-updated",
        true,
        &format!("Set timezone to {}", params.timezone),
        None,
    );

    Ok(())
}

pub fn system<C: CtrlContext>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "info",
            from_fn_async_local(info::<C>)
                .with_metadata("authenticated", Value::Bool(false))
                .with_display_serializable(),
        )
        .subcommand(
            "newer-versions",
            from_fn_async(newer_versions)
                .with_metadata("authenticated", Value::Bool(false))
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "update",
            from_fn_async(crate::update::update_system)
                .with_metadata("get_signer", Value::Bool(true))
                .no_cli(),
        )
        .subcommand(
            "update",
            from_fn_async(crate::update::cli_update_system)
                .no_display()
                .with_about("Update StartWRT and show its progress"),
        )
        .subcommand(
            "set-preferences",
            from_fn_async_local(set_preferences::<C>).with_display_serializable(),
        )
        .subcommand(
            "apply-remote-access",
            from_fn_async_local(apply_remote_access::<C>).no_display(),
        )
        .subcommand(
            "restart",
            from_fn_async(restart)
                .no_display()
                .with_about("Reboot the device")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "factory-reset",
            from_fn_async(factory_reset)
                .no_display()
                .with_about("Wipe overlay and reboot (factory reset)")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-timezone",
            from_fn_async(set_timezone::<C>).no_display(),
        )
        .subcommand(
            "get-timezones",
            from_fn_async(get_timezones)
                .with_metadata("authenticated", Value::Bool(false))
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "logs",
            from_fn_async(crate::logs::get_logs)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "logs-follow",
            from_fn_async(crate::logs::follow_logs)
                .with_metadata("get_signer", Value::Bool(true))
                .no_cli(),
        )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use rpc_toolkit::Context;
    use tokio::runtime::Runtime;

    use super::*;

    #[derive(Clone)]
    struct TestContext(PathBuf);

    impl Context for TestContext {
        fn runtime(&self) -> Option<Arc<Runtime>> {
            None
        }
    }

    impl CtrlContext for TestContext {
        fn uci_root(&self) -> PathBuf {
            self.0.clone()
        }
        fn effectful(&self) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn set_preferences_takes_only_the_listed_remote_access_modes() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(dir.path(), "");
        let set = |mode: &str| {
            set_preferences(
                TestContext(dir.path().to_path_buf()),
                DeserializeStdin(SetPreferencesReq {
                    language: None,
                    theme: None,
                    remote_access: Some(mode.to_string()),
                }),
            )
        };
        let stored = || std::fs::read_to_string(dir.path().join("startwrt")).unwrap();

        for mode in ["never", "behind-nat", "always"] {
            set(mode).await.unwrap();
            assert!(
                stored().contains(&format!("option remote_access '{mode}'")),
                "{}",
                stored()
            );
        }
        for mode in ["default", "Always", ""] {
            assert_eq!(set(mode).await.unwrap_err().kind, ErrorKind::InvalidValue);
            assert!(stored().contains("option remote_access 'always'"), "{mode}");
        }
    }

    #[test]
    fn test_cmp_versions_prerelease() {
        use std::cmp::Ordering;
        // Pre-release ordering — the case the old tuple compare got wrong.
        assert_eq!(cmp_versions("0.1.0-beta.3", "0.1.0-beta.4"), Ordering::Less);
        assert_eq!(
            cmp_versions("0.1.0-beta.4", "0.1.0-beta.3"),
            Ordering::Greater
        );
        assert_eq!(
            cmp_versions("0.1.0-beta.3", "0.1.0-beta.3"),
            Ordering::Equal
        );
        // A pre-release is older than its own final release.
        assert_eq!(cmp_versions("0.1.0-beta.4", "0.1.0"), Ordering::Less);
        // The numeric core still dominates the pre-release tag.
        assert_eq!(cmp_versions("0.2.0-beta.1", "0.1.0"), Ordering::Greater);
        assert_eq!(cmp_versions("v1.2.3", "1.2.3"), Ordering::Equal);
        // Unparseable strings sort below anything that parses.
        assert_eq!(cmp_versions("garbage", "0.1.0-beta.3"), Ordering::Less);
        assert_eq!(cmp_versions("nonsense", "rubbish"), Ordering::Equal);

        assert!(is_newer_version("0.1.0-beta.4", "0.1.0-beta.3"));
        assert!(!is_newer_version("0.1.0-beta.3", "0.1.0-beta.4"));
        assert!(!is_newer_version("0.1.0-beta.3", "0.1.0-beta.3"));
    }

    #[test]
    fn test_is_private_ipv4() {
        // RFC1918 ranges
        assert!(is_private_ipv4(&"10.0.0.1".parse().unwrap()));
        assert!(is_private_ipv4(&"10.255.255.255".parse().unwrap()));
        assert!(is_private_ipv4(&"172.16.0.1".parse().unwrap()));
        assert!(is_private_ipv4(&"172.31.255.255".parse().unwrap()));
        assert!(is_private_ipv4(&"192.168.0.1".parse().unwrap()));
        assert!(is_private_ipv4(&"192.168.255.255".parse().unwrap()));

        // Not private
        assert!(!is_private_ipv4(&"8.8.8.8".parse().unwrap()));
        assert!(!is_private_ipv4(&"100.64.0.1".parse().unwrap())); // CGNAT
        assert!(!is_private_ipv4(&"172.32.0.1".parse().unwrap()));
        assert!(!is_private_ipv4(&"1.2.3.4".parse().unwrap()));
    }

    fn proc_addr(ip: &str, port: u16) -> String {
        let octets: Vec<u8> = match ip.parse::<IpAddr>().unwrap() {
            IpAddr::V4(ip) => ip.octets().to_vec(),
            IpAddr::V6(ip) => ip.octets().to_vec(),
        };
        let hex: String = octets
            .chunks(4)
            .flat_map(|word| word.iter().rev())
            .map(|byte| format!("{byte:02X}"))
            .collect();
        format!("{hex}:{port:04X}")
    }

    fn proc_table(rows: &[(&str, u16, &str, &str, u64)]) -> String {
        let mut table = String::from("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n");
        for (i, (local, port, remote, state, inode)) in rows.iter().enumerate() {
            table.push_str(&format!(
                "{i:4}: {} {} {state} 00000000:00000000 00:00000000 00000000     0        0 {inode} 1 0000000000000000 20 4 30 10 -1\n",
                proc_addr(local, *port),
                proc_addr(remote, 50000),
            ));
        }
        table
    }

    #[test]
    fn test_parse_proc_addr() {
        assert_eq!(
            parse_proc_addr("0100007F:0016"),
            Some(("127.0.0.1".parse().unwrap(), 22))
        );
        assert_eq!(
            parse_proc_addr("B80D0120000000000000000001000000:0016"),
            Some(("2001:db8::1".parse().unwrap(), 22))
        );
        assert_eq!(
            parse_proc_addr("0000000000000000FFFF00000200140A:0016"),
            Some(("10.20.0.2".parse().unwrap(), 22))
        );
        assert_eq!(parse_proc_addr("0100007F"), None);
        assert_eq!(parse_proc_addr("01007F:0016"), None);
    }

    #[test]
    fn test_rejected_wan_ssh_inodes_ipv4() {
        let table = proc_table(&[
            ("10.20.0.2", 22, "10.20.0.50", "01", 1),
            ("10.20.0.2", 22, "8.8.8.8", "01", 2),
            ("10.20.0.2", 443, "8.8.8.8", "01", 3),
            ("192.168.1.1", 22, "192.168.1.25", "01", 4),
            ("10.20.0.2", 22, "8.8.4.4", "06", 5),
        ]);
        let rejected = |mode: &str, wan: &str| {
            let wan_ip: Ipv4Addr = wan.parse().unwrap();
            let mut inodes: Vec<u64> =
                rejected_wan_ssh_inodes(&table, &[IpAddr::V4(wan_ip)], |src| {
                    remote_access_admits(mode, src, Some(wan_ip), &[])
                })
                .into_iter()
                .collect();
            inodes.sort();
            inodes
        };
        assert_eq!(rejected("never", "10.20.0.2"), vec![1, 2]);
        let dual_stack = proc_table(&[
            ("::ffff:10.20.0.2", 22, "::ffff:10.20.0.50", "01", 7),
            ("::ffff:10.20.0.2", 22, "::ffff:8.8.8.8", "01", 8),
        ]);
        let wan_ip: Ipv4Addr = "10.20.0.2".parse().unwrap();
        assert_eq!(
            rejected_wan_ssh_inodes(&dual_stack, &[IpAddr::V4(wan_ip)], |src| {
                remote_access_admits("behind-nat", src, Some(wan_ip), &[])
            }),
            HashSet::from([8])
        );
        assert_eq!(rejected("behind-nat", "10.20.0.2"), vec![2]);
        assert_eq!(rejected("always", "10.20.0.2"), Vec::<u64>::new());
        let public_wan = proc_table(&[("203.0.113.5", 22, "10.20.0.50", "01", 6)]);
        let wan_ip: Ipv4Addr = "203.0.113.5".parse().unwrap();
        assert_eq!(
            rejected_wan_ssh_inodes(&public_wan, &[IpAddr::V4(wan_ip)], |src| {
                remote_access_admits("behind-nat", src, Some(wan_ip), &[])
            }),
            HashSet::from([6])
        );
    }

    #[test]
    fn test_rejected_wan_ssh_inodes_ipv6() {
        let table = proc_table(&[
            ("fd00::1", 22, "fd12::5", "01", 1),
            ("fd00::1", 22, "2001:db8::5", "01", 2),
        ]);
        let rejected = |wan_ipv6s: &[Ipv6Addr]| {
            let wan: Vec<IpAddr> = vec!["fd00::1".parse().unwrap()];
            let mut inodes: Vec<u64> = rejected_wan_ssh_inodes(&table, &wan, |src| {
                remote_access_admits("behind-nat", src, None, wan_ipv6s)
            })
            .into_iter()
            .collect();
            inodes.sort();
            inodes
        };
        assert_eq!(rejected(&["fd00::1".parse().unwrap()]), vec![2]);
        assert_eq!(
            rejected(&["fd00::1".parse().unwrap(), "2001:db8::9".parse().unwrap()]),
            vec![1, 2]
        );
    }

    #[test]
    fn test_remote_access_admits_source_ranges() {
        let wan_ipv4 = Some("10.20.0.2".parse().unwrap());
        let wan_ipv6s = ["fd00::1".parse().unwrap()];
        for source in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "fc00::1",
            "fdff::1",
        ] {
            assert!(
                remote_access_admits("behind-nat", source.parse().unwrap(), wan_ipv4, &wan_ipv6s),
                "{source}"
            );
        }
        for source in [
            "100.64.0.1",
            "172.32.0.1",
            "8.8.8.8",
            "fe00::1",
            "fe80::1",
            "2001:db8::1",
        ] {
            assert!(
                !remote_access_admits("behind-nat", source.parse().unwrap(), wan_ipv4, &wan_ipv6s),
                "{source}"
            );
        }
    }

    #[test]
    fn test_has_global_ipv6() {
        let gua: Ipv6Addr = "2001:db8::1".parse().unwrap();
        let ula: Ipv6Addr = "fd00::1".parse().unwrap();
        let link_local: Ipv6Addr = "fe80::1".parse().unwrap();

        assert!(has_global_ipv6(&[gua]));
        assert!(has_global_ipv6(&[ula, gua]));
        assert!(!has_global_ipv6(&[ula]));
        assert!(!has_global_ipv6(&[link_local]));
        assert!(!has_global_ipv6(&[]));

        // 2000::/3 boundaries (is_gua now relies on this range).
        assert!(!has_global_ipv6(&["1fff::1".parse().unwrap()])); // just below
        assert!(has_global_ipv6(&["2000::1".parse().unwrap()])); // lower edge
        assert!(has_global_ipv6(&["3fff::1".parse().unwrap()])); // upper edge
        assert!(!has_global_ipv6(&["4000::1".parse().unwrap()])); // just above
    }

    fn setup_firewall_config(dir: &std::path::Path, startwrt_content: &str) {
        std::fs::write(dir.join("startwrt"), startwrt_content).unwrap();
        std::fs::write(
            dir.join("firewall"),
            "\
config zone wan
\toption name 'wan'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
",
        )
        .unwrap();
    }

    async fn count_remote_rules(dir: &std::path::Path) -> usize {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["firewall"]).await.unwrap();
        cfgs["firewall"]
            .sections
            .iter()
            .filter(|s| {
                s.get::<FirewallRule>()
                    .ok()
                    .map_or(false, |r| r.name.starts_with(REMOTE_RULE_PREFIX))
            })
            .count()
    }

    async fn get_remote_rule_families(dir: &std::path::Path) -> Vec<Option<String>> {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["firewall"]).await.unwrap();
        cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| {
                let rule = s.get::<FirewallRule>().ok()?;
                if rule.name.starts_with(REMOTE_RULE_PREFIX) {
                    Some(rule.family.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    async fn get_remote_rule_src_ips(dir: &std::path::Path) -> Vec<Option<String>> {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["firewall"]).await.unwrap();
        cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| {
                let rule = s.get::<FirewallRule>().ok()?;
                if rule.name.starts_with(REMOTE_RULE_PREFIX) {
                    Some(rule.src_ip.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    #[tokio::test]
    async fn test_apply_always() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'always'\n",
        );

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        apply_remote_access_config(&mut cfgs, "always", None, &[]);
        dump_all(dir.path(), cfgs).await.unwrap();

        assert_eq!(count_remote_rules(dir.path()).await, 3);
        // All rules should have no family restriction
        for family in get_remote_rule_families(dir.path()).await {
            assert_eq!(family, None);
        }
        // `always` is an explicit opt-in: rules stay unscoped (any source).
        for src_ip in get_remote_rule_src_ips(dir.path()).await {
            assert_eq!(src_ip, None);
        }
    }

    #[tokio::test]
    async fn test_apply_never() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'never'\n",
        );

        // First add some rules
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        apply_remote_access_config(&mut cfgs, "always", None, &[]);
        dump_all(dir.path(), cfgs).await.unwrap();
        assert_eq!(count_remote_rules(dir.path()).await, 3);

        // Now apply "never" — should remove them all
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        apply_remote_access_config(&mut cfgs, "never", None, &[]);
        dump_all(dir.path(), cfgs).await.unwrap();
        assert_eq!(count_remote_rules(dir.path()).await, 0);
    }

    #[tokio::test]
    async fn test_apply_behind_nat_ipv4_private_ipv6_public() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'behind-nat'\n",
        );

        let wan_ipv4: Ipv4Addr = "192.168.1.1".parse().unwrap();
        let wan_ipv6: Ipv6Addr = "2001:db8::1".parse().unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        apply_remote_access_config(&mut cfgs, "behind-nat", Some(wan_ipv4), &[wan_ipv6]);
        dump_all(dir.path(), cfgs).await.unwrap();

        // Public IPv6 → no IPv6 rule. IPv4 behind NAT → one rule per RFC1918
        // range × 3 ports = 9 rules.
        assert_eq!(count_remote_rules(dir.path()).await, 9);
        for family in get_remote_rule_families(dir.path()).await {
            assert_eq!(family, Some("ipv4".to_string()));
        }
        let src_ips = get_remote_rule_src_ips(dir.path()).await;
        assert!(src_ips.iter().all(|s| s.is_some()));
        assert!(src_ips.iter().any(|s| s.as_deref() == Some("10.0.0.0/8")));
        assert!(src_ips
            .iter()
            .any(|s| s.as_deref() == Some("172.16.0.0/12")));
        assert!(src_ips
            .iter()
            .any(|s| s.as_deref() == Some("192.168.0.0/16")));
    }

    #[tokio::test]
    async fn test_apply_behind_nat_both_private() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'behind-nat'\n",
        );

        let wan_ipv4: Ipv4Addr = "10.0.0.1".parse().unwrap();
        let wan_ipv6: Ipv6Addr = "fd00::1".parse().unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        apply_remote_access_config(&mut cfgs, "behind-nat", Some(wan_ipv4), &[wan_ipv6]);
        dump_all(dir.path(), cfgs).await.unwrap();

        // Both private — IPv4 gets one rule per RFC1918 range, IPv6 one for the
        // ULA supernet. (3 ranges + 1) × 3 ports = 12 rules.
        assert_eq!(count_remote_rules(dir.path()).await, 12);
        let families = get_remote_rule_families(dir.path()).await;
        assert_eq!(
            families
                .iter()
                .filter(|f| f.as_deref() == Some("ipv4"))
                .count(),
            9
        );
        assert_eq!(
            families
                .iter()
                .filter(|f| f.as_deref() == Some("ipv6"))
                .count(),
            3
        );
        let src_ips = get_remote_rule_src_ips(dir.path()).await;
        assert!(
            src_ips.iter().all(|s| s.is_some()),
            "default-mode rules must be src_ip-scoped: {src_ips:?}"
        );
        assert!(src_ips.iter().any(|s| s.as_deref() == Some("10.0.0.0/8")));
        assert!(src_ips
            .iter()
            .any(|s| s.as_deref() == Some("172.16.0.0/12")));
        assert!(src_ips
            .iter()
            .any(|s| s.as_deref() == Some("192.168.0.0/16")));
        assert!(src_ips.iter().any(|s| s.as_deref() == Some("fc00::/7")));
    }

    #[tokio::test]
    async fn test_apply_behind_nat_both_public() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'behind-nat'\n",
        );

        let wan_ipv4: Ipv4Addr = "8.8.8.8".parse().unwrap();
        let wan_ipv6: Ipv6Addr = "2001:db8::1".parse().unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        apply_remote_access_config(&mut cfgs, "behind-nat", Some(wan_ipv4), &[wan_ipv6]);
        dump_all(dir.path(), cfgs).await.unwrap();

        // Both public — no rules should be created
        assert_eq!(count_remote_rules(dir.path()).await, 0);
    }

    #[tokio::test]
    async fn test_apply_behind_nat_no_wan() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'behind-nat'\n",
        );

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        apply_remote_access_config(&mut cfgs, "behind-nat", None, &[]);
        dump_all(dir.path(), cfgs).await.unwrap();

        // No WAN at all — no rules should be created
        assert_eq!(count_remote_rules(dir.path()).await, 0);
    }

    #[tokio::test]
    async fn test_apply_behind_nat_ipv4_only() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'behind-nat'\n",
        );

        let wan_ipv4: Ipv4Addr = "192.168.1.1".parse().unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        apply_remote_access_config(&mut cfgs, "behind-nat", Some(wan_ipv4), &[]);
        dump_all(dir.path(), cfgs).await.unwrap();

        // Private IPv4, no IPv6 — one IPv4 rule per RFC1918 range × 3 ports.
        assert_eq!(count_remote_rules(dir.path()).await, 9);
        for family in get_remote_rule_families(dir.path()).await {
            assert_eq!(family, Some("ipv4".to_string()));
        }
        let src_ips = get_remote_rule_src_ips(dir.path()).await;
        assert!(src_ips.iter().any(|s| s.as_deref() == Some("10.0.0.0/8")));
        assert!(src_ips
            .iter()
            .any(|s| s.as_deref() == Some("172.16.0.0/12")));
        assert!(src_ips
            .iter()
            .any(|s| s.as_deref() == Some("192.168.0.0/16")));
    }

    #[tokio::test]
    async fn test_apply_behind_nat_ipv6_ula_only() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'behind-nat'\n",
        );

        let wan_ipv6: Ipv6Addr = "fd00::1".parse().unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        apply_remote_access_config(&mut cfgs, "behind-nat", None, &[wan_ipv6]);
        dump_all(dir.path(), cfgs).await.unwrap();

        // No IPv4, ULA-only IPv6 — IPv6-only rules
        assert_eq!(count_remote_rules(dir.path()).await, 3);
        for family in get_remote_rule_families(dir.path()).await {
            assert_eq!(family, Some("ipv6".to_string()));
        }
        // Source-scoped to ULA so a globally-routed client can never match.
        for src_ip in get_remote_rule_src_ips(dir.path()).await {
            assert_eq!(src_ip.as_deref(), Some("fc00::/7"));
        }
    }

    #[tokio::test]
    async fn test_apply_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'always'\n",
        );

        // Apply twice
        for _ in 0..2 {
            let arena = Arena::new();
            let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
                .await
                .unwrap();
            apply_remote_access_config(&mut cfgs, "always", None, &[]);
            dump_all(dir.path(), cfgs).await.unwrap();
        }

        // Should still have exactly 4 rules, not 8
        assert_eq!(count_remote_rules(dir.path()).await, 3);
    }

    fn pin_and_stat(path: &Path) -> (u64, std::time::SystemTime) {
        use std::time::{Duration, SystemTime};

        let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(past)
            .unwrap();
        stat_file(path)
    }

    fn stat_file(path: &Path) -> (u64, std::time::SystemTime) {
        use std::os::unix::fs::MetadataExt;

        let meta = std::fs::metadata(path).unwrap();
        (meta.ino(), meta.modified().unwrap())
    }

    #[tokio::test]
    async fn remote_access_activation_retries_until_reload_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let pending = dir.path().join("remote-access.pending");
        let activation = RemoteAccessActivation::lock(pending.clone()).await.unwrap();
        activation
            .activate_pending(async || panic!("unexpected reload"))
            .await
            .unwrap();
        activation.mark_pending().await.unwrap();
        assert!(activation
            .activate_pending(async || Err(std::io::Error::other("reload failed").into()))
            .await
            .is_err());
        drop(activation);

        let activation = RemoteAccessActivation::lock(pending).await.unwrap();
        let mut reloads = 0;
        activation
            .activate_pending(async || {
                reloads += 1;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(reloads, 1);
        activation
            .activate_pending(async || panic!("unexpected reload"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn apply_remote_access_skips_write_when_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'always'\n",
        );

        let ctx = TestContext(dir.path().to_path_buf());
        apply_remote_access(ctx.clone()).await.unwrap();
        assert_eq!(count_remote_rules(dir.path()).await, 3);

        // Trailing unrelated rule exercises non-EOF remote-access sections.
        let mut firewall = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        firewall.push_str(
            "\nconfig rule custom_rule\n\toption name 'custom_rule'\n\toption src 'wan'\n\toption proto 'tcp'\n\toption target 'ACCEPT'\n",
        );
        std::fs::write(dir.path().join("firewall"), firewall).unwrap();

        let fw_before = pin_and_stat(&dir.path().join("firewall"));
        let sw_before = pin_and_stat(&dir.path().join("startwrt"));

        apply_remote_access(ctx.clone()).await.unwrap();

        assert_eq!(
            stat_file(&dir.path().join("firewall")),
            fw_before,
            "unchanged apply_remote_access must not rewrite firewall"
        );
        assert_eq!(
            stat_file(&dir.path().join("startwrt")),
            sw_before,
            "unchanged apply_remote_access must not rewrite startwrt"
        );

        // `uci commit firewall` quotes every section name it writes.
        let quoted: String = std::fs::read_to_string(dir.path().join("firewall"))
            .unwrap()
            .lines()
            .map(|line| match line.strip_prefix("config rule ") {
                Some(name) => format!("config rule '{name}'\n"),
                None => format!("{line}\n"),
            })
            .collect();
        std::fs::write(dir.path().join("firewall"), quoted).unwrap();
        let fw_before = pin_and_stat(&dir.path().join("firewall"));
        let sw_before = pin_and_stat(&dir.path().join("startwrt"));
        apply_remote_access(ctx).await.unwrap();
        assert_eq!(stat_file(&dir.path().join("firewall")), fw_before);
        assert_eq!(stat_file(&dir.path().join("startwrt")), sw_before);

        // Default `never` mode with no remote-access rules is also a no-op.
        let never_dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            never_dir.path(),
            "config preferences preferences\n\toption remote_access 'never'\n",
        );
        let fw_before = pin_and_stat(&never_dir.path().join("firewall"));
        let sw_before = pin_and_stat(&never_dir.path().join("startwrt"));
        apply_remote_access(TestContext(never_dir.path().to_path_buf()))
            .await
            .unwrap();
        assert_eq!(stat_file(&never_dir.path().join("firewall")), fw_before);
        assert_eq!(stat_file(&never_dir.path().join("startwrt")), sw_before);

        // No-op freshness check flags concurrent writes to either firewall or startwrt.
        for (name, content) in [
            ("firewall", "config zone wan\n"),
            (
                "startwrt",
                "config preferences preferences\n\toption remote_access 'always'\n",
            ),
        ] {
            let arena = Arena::new();
            let cfgs = parse_all(never_dir.path(), &arena, &["startwrt", "firewall"])
                .await
                .unwrap();
            assert!(check_unchanged(never_dir.path(), &cfgs).await.is_ok());

            std::fs::write(never_dir.path().join(name), content).unwrap();
            assert!(matches!(
                check_unchanged(never_dir.path(), &cfgs).await,
                Err(uciedit::Error::Conflict { src: uciedit::Source::Path(path) })
                    if path.ends_with(name)
            ));
        }
    }

    #[tokio::test]
    async fn apply_remote_access_rewrites_on_mode_or_rule_drift() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'always'\n",
        );
        let ctx = TestContext(dir.path().to_path_buf());
        apply_remote_access(ctx.clone()).await.unwrap();
        assert_eq!(count_remote_rules(dir.path()).await, 3);

        // Missing rule triggers rewrite.
        {
            let arena = Arena::new();
            let mut cfgs = parse_all(dir.path(), &arena, &["firewall"]).await.unwrap();
            cfgs["firewall"]
                .sections
                .retain(|s| s.name().as_deref() != Some("startwrt_remote_22"));
            dump_all(dir.path(), cfgs).await.unwrap();
        }
        let fw_before = pin_and_stat(&dir.path().join("firewall"));
        apply_remote_access(ctx.clone()).await.unwrap();
        assert_ne!(stat_file(&dir.path().join("firewall")), fw_before);
        assert_eq!(count_remote_rules(dir.path()).await, 3);

        // Extra stale rule triggers rewrite.
        let mut fw = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        fw.push_str(
            "\nconfig rule startwrt_remote_80_ipv6\n\toption name 'startwrt_remote_80_ipv6'\n\toption src 'wan'\n\toption src_ip 'fc00::/7'\n\toption dest_port '80'\n\toption proto 'tcp'\n\toption target 'ACCEPT'\n\toption family 'ipv6'\n",
        );
        std::fs::write(dir.path().join("firewall"), fw).unwrap();
        let fw_before = pin_and_stat(&dir.path().join("firewall"));
        apply_remote_access(ctx.clone()).await.unwrap();
        assert_ne!(stat_file(&dir.path().join("firewall")), fw_before);
        assert_eq!(count_remote_rules(dir.path()).await, 3);

        // Stray list option on an existing remote rule triggers rewrite.
        let fw = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        let drifted = fw.replacen(
            "\toption target 'ACCEPT'\n",
            "\toption target 'ACCEPT'\n\tlist src_ip '10.0.0.0/8'\n",
            1,
        );
        std::fs::write(dir.path().join("firewall"), drifted).unwrap();
        let fw_before = pin_and_stat(&dir.path().join("firewall"));
        apply_remote_access(ctx.clone()).await.unwrap();
        assert_ne!(stat_file(&dir.path().join("firewall")), fw_before);
        assert!(!std::fs::read_to_string(dir.path().join("firewall"))
            .unwrap()
            .contains("list src_ip"));

        // Duplicate single-valued option (uciedit first-wins vs fw4 last-wins) triggers rewrite.
        let fw = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        let drifted = fw.replacen(
            "\toption target 'ACCEPT'\n",
            "\toption target 'ACCEPT'\n\toption target 'DROP'\n",
            1,
        );
        std::fs::write(dir.path().join("firewall"), drifted).unwrap();
        let fw_before = pin_and_stat(&dir.path().join("firewall"));
        apply_remote_access(ctx.clone()).await.unwrap();
        assert_ne!(stat_file(&dir.path().join("firewall")), fw_before);
        assert!(!std::fs::read_to_string(dir.path().join("firewall"))
            .unwrap()
            .contains("DROP"));

        // Malformed anonymous remote rule (fails FirewallRule parse) is detected and removed.
        let mut fw = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        fw.push_str("\nconfig rule\n\toption name 'startwrt_remote_broken'\n");
        std::fs::write(dir.path().join("firewall"), fw).unwrap();
        let fw_before = pin_and_stat(&dir.path().join("firewall"));
        apply_remote_access(ctx.clone()).await.unwrap();
        assert_ne!(stat_file(&dir.path().join("firewall")), fw_before);
        assert!(!std::fs::read_to_string(dir.path().join("firewall"))
            .unwrap()
            .contains("startwrt_remote_broken"));

        // Mode change from `always` to `never` removes rules.
        std::fs::write(
            dir.path().join("startwrt"),
            "config preferences preferences\n\toption remote_access 'never'\n",
        )
        .unwrap();
        let fw_before = pin_and_stat(&dir.path().join("firewall"));
        apply_remote_access(ctx).await.unwrap();
        assert_ne!(stat_file(&dir.path().join("firewall")), fw_before);
        assert_eq!(count_remote_rules(dir.path()).await, 0);
    }

    #[tokio::test]
    async fn apply_remote_access_config_reports_wan_ip_and_rule_changes() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall_config(
            dir.path(),
            "config preferences preferences\n\toption remote_access 'behind-nat'\n",
        );

        let private_a: Ipv4Addr = "192.168.1.2".parse().unwrap();
        let private_b: Ipv4Addr = "10.0.0.5".parse().unwrap();
        let public_v4: Ipv4Addr = "203.0.113.5".parse().unwrap();
        let ula_v6: Ipv6Addr = "fd00::1".parse().unwrap();
        let gua_v6: Ipv6Addr = "2001:db8::1".parse().unwrap();

        let apply = |mode: &str, wan_ipv4: Option<Ipv4Addr>, wan_ipv6s: Vec<Ipv6Addr>| {
            let root = dir.path().to_path_buf();
            let mode = mode.to_string();
            async move {
                let arena = Arena::new();
                let mut cfgs = parse_all(&root, &arena, &["startwrt", "firewall"])
                    .await
                    .unwrap();
                let changed = apply_remote_access_config(&mut cfgs, &mode, wan_ipv4, &wan_ipv6s);
                if changed {
                    dump_all(&root, cfgs).await.unwrap();
                }
                changed
            }
        };

        assert!(apply("behind-nat", Some(private_a), vec![]).await);
        assert_eq!(count_remote_rules(dir.path()).await, 9);
        assert!(!apply("behind-nat", Some(private_a), vec![]).await);
        assert!(!apply("behind-nat", Some(private_b), vec![]).await);

        // Private -> public IPv4 transition removes rules; repeat is a no-op.
        assert!(apply("behind-nat", Some(public_v4), vec![]).await);
        assert_eq!(count_remote_rules(dir.path()).await, 0);
        assert!(!apply("behind-nat", Some(public_v4), vec![]).await);

        // ULA -> GUA IPv6 transition adds then removes the 3 ULA rules.
        assert!(apply("behind-nat", None, vec![ula_v6]).await);
        assert_eq!(count_remote_rules(dir.path()).await, 3);
        assert!(!apply("behind-nat", None, vec![ula_v6]).await);
        assert!(apply("behind-nat", None, vec![gua_v6]).await);
        assert_eq!(count_remote_rules(dir.path()).await, 0);
    }

    #[test]
    fn delegated_prefix_len_reads_netifd_mask() {
        let status = serde_json::json!({
            "ipv6-prefix": [
                { "address": "fd12:3456:789a::", "mask": 48 },
                { "address": "2001:db8:0:100::", "mask": 64 },
            ]
        });
        assert_eq!(delegated_prefix_len(&status), Some(64));

        let status = serde_json::json!({
            "ipv6-prefix": [
                { "address": "2001:db8:0:100::", "mask": 60 },
                { "address": "2001:db8:1::", "mask": 56 },
            ]
        });
        assert_eq!(delegated_prefix_len(&status), Some(56));

        let status = serde_json::json!({ "ipv6-prefix": [] });
        assert_eq!(delegated_prefix_len(&status), None);
        assert_eq!(delegated_prefix_len(&serde_json::json!({})), None);
    }
}
