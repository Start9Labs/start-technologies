//! Ends the connections a loaded WAN blackout rejects.
//!
//! A rule at the top of each profile zone's forward chain labels the new
//! connections fw4 dispatches into it, and one at the top of each egress zone's
//! srcnat chain labels those leaving through that zone. fw4 runs
//! `profiles end-blackout-connections` after every ruleset load; it deletes the
//! tracked connections that carry both labels of a blackout rule fw4 loaded.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use serde_json::Value;
use uciedit::openwrt::FirewallInclude;
use uciedit::{dump_all, parse_all, Arena, Configs, Section};

use crate::conntrack::{self, Connection, Entry};
use crate::invoke::Invoke;
use crate::prelude::*;
use crate::profiles::{
    find_zone_for_interface, resolve_outbound_zone, UciProfile, BLACKOUT_RULE_NAME_PREFIX,
    DEFAULT_WAN_ZONE,
};
use crate::CtrlContext;

/// Holds `<n>.nft` for every label n, each setting label n.
const LABEL_DIR: &str = "/usr/share/startwrt/connection-labels";
const CLEANUP_SCRIPT: &str = "/usr/share/startwrt/end-blackout-connections.sh";
const LABEL_SECTION: &str = "startwrt_label_";
const CLEANUP_SECTION: &str = "startwrt_blackout_connections";
const LABEL_COMMENT: &str = "!startwrt: connection label ";
const LABELS: u8 = 128;
const PROBE: &str = "add table inet startwrt_label_probe
add chain inet startwrt_label_probe probe
add rule inet startwrt_label_probe probe ct label set 127
delete table inet startwrt_label_probe
";

/// Binds a label to the forward chain of each profile's zone and the srcnat
/// chain of each profile's egress zone, while the cleanup is installed.
pub(crate) fn sync(cfgs: &mut Configs) -> Result<(), Error> {
    let chains = labelled_chains(&cfgs["firewall"], &cfgs["startwrt"]);
    bind_labels(&mut cfgs["firewall"], &chains)
}

/// Installs the cleanup and the labels where the kernel can label
/// connections, and removes both where it cannot.
pub async fn heal(uci_root: impl AsRef<Path>) -> Result<(), Error> {
    let uci_root = uci_root.as_ref();
    let supported = labels_supported().await;
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root, &arena, &["firewall", "startwrt"]).await?;
    let before = cfgs["firewall"].dump_str();
    install_cleanup(&mut cfgs["firewall"], supported)?;
    sync(&mut cfgs)?;
    if cfgs["firewall"].dump_str() == before {
        return Ok(());
    }
    cfgs.remove("startwrt");
    dump_all(uci_root, cfgs).await?;
    drop(arena);
    crate::published_ports::reload_firewall();
    Ok(())
}

/// fw4 runs it after every ruleset load. Problems are logged, never returned.
pub async fn end_blackout_connections<C: CtrlContext>(_ctx: C) -> Result<(), Error> {
    if let Err(e) = end_rejected_connections().await {
        tracing::warn!("WAN blackout: open connections were not ended: {e}");
    }
    Ok(())
}

async fn labels_supported() -> bool {
    let mut batch = std::io::Cursor::new(PROBE.as_bytes());
    match tokio::process::Command::new("nft")
        .args(["-f", "-"])
        .input(Some(&mut batch))
        .invoke(ErrorKind::Network.into())
        .await
    {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(
                "the kernel cannot label connections, so a WAN blackout leaves connections \
                 already open running: {e}"
            );
            false
        }
    }
}

fn labelled_chains(
    firewall: &uciedit::Config<'_>,
    profiles: &uciedit::Config<'_>,
) -> BTreeSet<String> {
    let mut chains = BTreeSet::new();
    for section in &profiles.sections {
        let Ok(Some(profile)) = section.get_typed::<UciProfile>() else {
            continue;
        };
        let zone = find_zone_for_interface(firewall, &profile.interface);
        let egress = resolve_outbound_zone(profile.outbound.as_deref().unwrap_or(DEFAULT_WAN_ZONE));
        chains.insert(format!("forward_{zone}"));
        chains.insert(format!("srcnat_{egress}"));
    }
    chains
}

fn label_include(label: u8, chain: &str) -> FirewallInclude {
    FirewallInclude {
        path: format!("{LABEL_DIR}/{label}.nft"),
        kind: Some("nftables".into()),
        position: Some("chain-prepend".into()),
        chain: Some(chain.into()),
    }
}

fn cleanup_include() -> FirewallInclude {
    FirewallInclude {
        path: CLEANUP_SCRIPT.into(),
        kind: Some("script".into()),
        position: None,
        chain: None,
    }
}

fn section_named(section: &Section<'_>, name: &str) -> bool {
    section.name().as_deref() == Some(name)
}

/// The label a section of ours names, or `None` for any other section.
fn label_section(section: &Section<'_>) -> Option<Option<u8>> {
    let name = section.name()?;
    let suffix = name.strip_prefix(LABEL_SECTION)?;
    Some(
        suffix
            .parse::<u8>()
            .ok()
            .filter(|label| *label < LABELS && label.to_string() == suffix),
    )
}

/// Each chain keeps the label it holds; a new chain takes the highest free one.
fn bind_labels(firewall: &mut uciedit::Config<'_>, chains: &BTreeSet<String>) -> Result<(), Error> {
    let enabled = firewall
        .sections
        .iter()
        .any(|section| section_named(section, CLEANUP_SECTION));
    let mut bound: BTreeMap<String, u8> = BTreeMap::new();
    let mut stale = Vec::new();
    for (index, section) in firewall.sections.iter().enumerate() {
        let Some(label) = label_section(section) else {
            continue;
        };
        let chain = (section.ty() == "include")
            .then(|| section.get::<FirewallInclude>().ok())
            .flatten()
            .and_then(|include| include.chain);
        match (label, chain) {
            (Some(label), Some(chain))
                if enabled
                    && chains.contains(&chain)
                    && !bound.contains_key(&chain)
                    && !bound.values().any(|taken| *taken == label) =>
            {
                bound.insert(chain, label);
            }
            _ => stale.push(index),
        }
    }
    for index in stale.into_iter().rev() {
        firewall.sections.remove(index);
    }
    for (chain, label) in &bound {
        let wanted = label_include(*label, chain);
        let name = format!("{LABEL_SECTION}{label}");
        if let Some(section) = firewall
            .sections
            .iter_mut()
            .find(|section| section_named(section, &name))
        {
            if section.get::<FirewallInclude>().ok().as_ref() != Some(&wanted) {
                section.set(&wanted)?;
            }
        }
    }
    if !enabled {
        return Ok(());
    }
    let taken: BTreeSet<u8> = bound.values().copied().collect();
    let mut free = (0..LABELS).rev().filter(|label| !taken.contains(label));
    for chain in chains.iter().filter(|chain| !bound.contains_key(*chain)) {
        let Some(label) = free.next() else {
            tracing::warn!("no connection label is left for {chain}");
            break;
        };
        firewall.append(
            &label_include(label, chain),
            Some(format!("{LABEL_SECTION}{label}").as_str()),
        )?;
    }
    Ok(())
}

fn install_cleanup(firewall: &mut uciedit::Config<'_>, supported: bool) -> Result<(), Error> {
    let wanted = cleanup_include();
    let mut kept = false;
    let mut stale = Vec::new();
    for (index, section) in firewall.sections.iter_mut().enumerate() {
        if !section_named(section, CLEANUP_SECTION) {
            continue;
        }
        if supported && !kept && section.ty() == "include" {
            if section.get::<FirewallInclude>().ok().as_ref() != Some(&wanted) {
                section.set(&wanted)?;
            }
            kept = true;
        } else {
            stale.push(index);
        }
    }
    for index in stale.into_iter().rev() {
        firewall.sections.remove(index);
    }
    if supported && !kept {
        firewall.append(&wanted, Some(CLEANUP_SECTION))?;
    }
    Ok(())
}

async fn end_rejected_connections() -> Result<(), Error> {
    let output = tokio::process::Command::new("nft")
        .args(["-j", "-t", "list", "ruleset"])
        .invoke(ErrorKind::Network.into())
        .await?;
    let ruleset: Value = serde_json::from_slice(&output)
        .map_err(|e| Error::new(eyre!("parsing the ruleset: {e}"), ErrorKind::Network))?;
    let mut cuts = Vec::new();
    for blackout in blackouts(&ruleset) {
        match blackout.cut {
            Ok(cut) => cuts.push((blackout.interface, cut)),
            Err(reason) => tracing::warn!(
                "WAN blackout of {}: connections already open stay open: {reason}",
                blackout.interface
            ),
        }
    }
    if cuts.is_empty() {
        return Ok(());
    }
    let connections = conntrack::connections().await?;
    let only_cuts: Vec<Cut> = cuts.iter().map(|(_, cut)| cut.clone()).collect();
    let ended = rejected(&only_cuts, &connections);
    let count = ended.len();
    conntrack::delete(ended).await?;
    let interfaces: Vec<&str> = cuts
        .iter()
        .map(|(interface, _)| interface.as_str())
        .collect();
    tracing::info!(
        "WAN blackout of {}: ended {count} open connections",
        interfaces.join(", ")
    );
    Ok(())
}

/// The connections one blackout ends: those labelled by both of its zones.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cut {
    ingress: u8,
    egress: u8,
    ipv4: bool,
    ipv6: bool,
}

impl Cut {
    fn covers(&self, connection: &Connection) -> bool {
        let family = match i32::from(connection.family) {
            libc::AF_INET => self.ipv4,
            libc::AF_INET6 => self.ipv6,
            _ => false,
        };
        family
            && (connection.labels >> self.ingress) & 1 == 1
            && (connection.labels >> self.egress) & 1 == 1
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Blackout {
    interface: String,
    cut: Result<Cut, String>,
}

/// Each loaded WAN blackout rule, with the connections it ends or the reason
/// it ends none.
fn blackouts(ruleset: &Value) -> Vec<Blackout> {
    let rules: Vec<&Value> = ruleset["nftables"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("rule"))
        .collect();
    let contested = contested_labels(&rules);
    let comment_prefix = format!("!fw4: {BLACKOUT_RULE_NAME_PREFIX}");
    let mut blackouts = Vec::new();
    for (position, rule) in rules.iter().enumerate() {
        if !in_fw4(rule) {
            continue;
        }
        let Some(interface) = rule["comment"]
            .as_str()
            .and_then(|comment| comment.strip_prefix(&comment_prefix))
        else {
            continue;
        };
        let Some(zone) = rule["chain"]
            .as_str()
            .and_then(|chain| chain.strip_prefix("forward_"))
        else {
            continue;
        };
        blackouts.push(Blackout {
            interface: interface.into(),
            cut: cut(&rules, position, zone, &contested),
        });
    }
    blackouts
}

/// The ingress label marks entry to the zone's chain, so only the rules between
/// it and the blackout could admit a labelled connection the blackout rejects.
fn cut(
    rules: &[&Value],
    position: usize,
    zone: &str,
    contested: &Contested,
) -> Result<Cut, String> {
    let Some((verdict, conditions)) = statements(rules[position]).split_last() else {
        return Err("the loaded rule has no verdict".into());
    };
    let Some(egress) = verdict["jump"]["target"]
        .as_str()
        .and_then(|target| target.strip_prefix("reject_to_"))
    else {
        return Err("the loaded rule does not reject toward an egress zone".into());
    };
    let (ipv4, ipv6) = families(conditions)
        .ok_or_else(|| "the loaded rule does not cover every protocol".to_string())?;
    let chain = format!("forward_{zone}");
    let earlier = &rules[..position];
    if let Some(rule) = earlier
        .iter()
        .find(|rule| in_chain(rule, &chain) && admits(rule, egress))
    {
        return Err(format!(
            "an earlier rule, {}, accepts traffic toward {egress}",
            describe(rule)
        ));
    }
    let ingress = label(earlier, &chain).ok_or_else(|| format!("{chain} labels no connections"))?;
    let egress_chain = format!("srcnat_{egress}");
    let egress_label = label(rules, &egress_chain)
        .ok_or_else(|| format!("{egress_chain} labels no connections"))?;
    for label in [ingress, egress_label] {
        if contested.covers(label) {
            return Err(format!("another rule also sets connection label {label}"));
        }
    }
    Ok(Cut {
        ingress,
        egress: egress_label,
        ipv4,
        ipv6,
    })
}

fn in_fw4(rule: &Value) -> bool {
    rule["family"] == "inet" && rule["table"] == "fw4"
}

fn in_chain(rule: &Value, chain: &str) -> bool {
    in_fw4(rule) && rule["chain"] == chain
}

fn statements(rule: &Value) -> &[Value] {
    rule["expr"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn describe(rule: &Value) -> String {
    match rule["comment"].as_str() {
        Some(comment) => format!("'{comment}'"),
        None => format!("handle {} in {}", rule["handle"], rule["chain"]),
    }
}

/// The families a rule's conditions leave it matching, or `None` when a
/// condition narrows it further.
fn families(conditions: &[Value]) -> Option<(bool, bool)> {
    let (mut ipv4, mut ipv6) = (true, true);
    for condition in conditions {
        if condition.get("counter").is_some() {
            continue;
        }
        let matched = &condition["match"];
        if matched["left"]["meta"]["key"] != "nfproto"
            || !matches!(matched["op"].as_str(), Some("==" | "in"))
        {
            return None;
        }
        let names: Vec<&str> = match &matched["right"] {
            Value::String(name) => vec![name.as_str()],
            right => right["set"]
                .as_array()?
                .iter()
                .map(Value::as_str)
                .collect::<Option<_>>()?,
        };
        ipv4 &= names.contains(&"ipv4");
        ipv6 &= names.contains(&"ipv6");
    }
    (ipv4 || ipv6).then_some((ipv4, ipv6))
}

/// Whether a rule could accept a new connection toward `egress`.
fn admits(rule: &Value, egress: &str) -> bool {
    statements(rule).iter().any(|statement| {
        if let Some(target) = statement["jump"]["target"].as_str() {
            return match target.strip_prefix("accept_to_") {
                Some(zone) => zone == egress,
                None => {
                    target != "handle_reject"
                        && !["reject_to_", "reject_from_", "drop_to_", "drop_from_"]
                            .iter()
                            .any(|policy| target.starts_with(policy))
                }
            };
        }
        ["accept", "goto", "return", "queue", "vmap", "xt"]
            .iter()
            .any(|verdict| statement.get(*verdict).is_some())
    })
}

fn sets_label(statement: &Value) -> bool {
    statement["mangle"]["key"]["ct"]["key"] == "label"
}

/// The label a rule of ours sets, where it sets the one its comment names.
fn own_label(rule: &Value) -> Option<u8> {
    let label: u8 = rule["comment"]
        .as_str()?
        .strip_prefix(LABEL_COMMENT)?
        .parse()
        .ok()?;
    let sets = |statement: &Value| {
        sets_label(statement) && statement["mangle"]["value"].as_u64() == Some(label.into())
    };
    (label < LABELS && statements(rule).iter().any(sets)).then_some(label)
}

fn label(rules: &[&Value], chain: &str) -> Option<u8> {
    rules
        .iter()
        .filter(|rule| in_chain(rule, chain))
        .find_map(|rule| own_label(rule))
}

enum Contested {
    All,
    Labels(BTreeSet<u8>),
}

impl Contested {
    fn covers(&self, label: u8) -> bool {
        match self {
            Contested::All => true,
            Contested::Labels(labels) => labels.contains(&label),
        }
    }
}

/// Labels some rule sets besides the one rule of ours that owns each.
fn contested_labels(rules: &[&Value]) -> Contested {
    let mut owners: BTreeMap<u8, usize> = BTreeMap::new();
    let mut contested = BTreeSet::new();
    for rule in rules {
        if let Some(label) = own_label(rule) {
            *owners.entry(label).or_default() += 1;
            continue;
        }
        for statement in statements(rule).iter().filter(|s| sets_label(s)) {
            match statement["mangle"]["value"]
                .as_u64()
                .and_then(|label| u8::try_from(label).ok())
            {
                Some(label) => {
                    contested.insert(label);
                }
                None => return Contested::All,
            }
        }
    }
    contested.extend(
        owners
            .into_iter()
            .filter(|(_, rules)| *rules > 1)
            .map(|(label, _)| label),
    );
    Contested::Labels(contested)
}

/// The connections the cuts end, with the connections each one expected.
fn rejected(cuts: &[Cut], connections: &[Connection]) -> Vec<Entry> {
    let covered = |connection: &Connection| cuts.iter().any(|cut| cut.covers(connection));
    let masters: HashSet<_> = connections
        .iter()
        .filter(|connection| covered(connection))
        .map(|connection| &connection.original)
        .collect();
    connections
        .iter()
        .filter(|connection| {
            covered(connection)
                || connection
                    .master
                    .as_ref()
                    .is_some_and(|master| masters.contains(master))
        })
        .map(|connection| connection.entry.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uciedit::Config;

    use super::*;
    use crate::conntrack::tests::{connection, id, labels, tuple_nest};

    const CTA_TUPLE_ORIG: u16 = 1;
    const CTA_TUPLE_MASTER: u16 = 14;

    fn includes(firewall: &Config<'_>) -> Vec<(String, FirewallInclude)> {
        firewall
            .sections
            .iter()
            .filter(|section| section.ty() == "include")
            .map(|section| {
                (
                    section.name().unwrap_or_default().into_owned(),
                    section.get::<FirewallInclude>().unwrap(),
                )
            })
            .collect()
    }

    fn profile(interface: &str, outbound: Option<&str>) -> String {
        let outbound = outbound
            .map(|outbound| format!("\toption outbound '{outbound}'\n"))
            .unwrap_or_default();
        format!(
            "\nconfig profile '{interface}'\n\toption fullname '{interface}'\n\toption interface \
             '{interface}'\n\toption vlan_tag '101'\n{outbound}"
        )
    }

    const ZONES: &str = "
config zone
\toption name 'lan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'
\tlist network 'lan'

config zone
\toption name 'wan'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
\tlist network 'wan'
\toption masq '1'

config zone
\toption name 'vlan_guest'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
\tlist network 'guest'
";

    const CLEANUP: &str = "
config include 'startwrt_blackout_connections'
\toption path '/usr/share/startwrt/end-blackout-connections.sh'
\toption type 'script'
";

    fn synced(firewall: &str, profiles: &str) -> String {
        let arena = Arena::new();
        let firewall = arena.alloc(firewall.to_string());
        let profiles = arena.alloc(profiles.to_string());
        let mut firewall = Config::parse_str(&arena, firewall).unwrap();
        let profiles = Config::parse_str(&arena, profiles).unwrap();
        let chains = labelled_chains(&firewall, &profiles);
        bind_labels(&mut firewall, &chains).unwrap();
        firewall.dump_str()
    }

    fn parsed<'a>(arena: &'a Arena, text: &str) -> Config<'a> {
        Config::parse_str(arena, arena.alloc(text.to_string())).unwrap()
    }

    #[test]
    fn each_profile_zone_and_egress_takes_its_own_label_from_the_top() {
        let profiles = [profile("lan", None), profile("guest", Some("wg_abc"))].concat();
        let labelled = synced(&[ZONES, CLEANUP].concat(), &profiles);
        let expected: BTreeMap<u8, String> = [
            (127, "forward_lan"),
            (126, "forward_vlan_guest"),
            (125, "srcnat_vpn_wg_abc"),
            (124, "srcnat_wan"),
        ]
        .into_iter()
        .map(|(label, chain)| (label, chain.to_string()))
        .collect();
        assert_eq!(bindings(&labelled), expected);
        assert_eq!(
            label_include(124, "srcnat_wan"),
            FirewallInclude {
                path: "/usr/share/startwrt/connection-labels/124.nft".into(),
                kind: Some("nftables".into()),
                position: Some("chain-prepend".into()),
                chain: Some("srcnat_wan".into()),
            }
        );
        assert_eq!(synced(&labelled, &profiles), labelled);
    }

    fn bindings(firewall: &str) -> BTreeMap<u8, String> {
        let arena = Arena::new();
        includes(&parsed(&arena, firewall))
            .into_iter()
            .filter_map(|(name, include)| {
                let label = name.strip_prefix(LABEL_SECTION)?.parse().ok()?;
                assert_eq!(include, label_include(label, include.chain.as_deref()?));
                Some((label, include.chain?))
            })
            .collect()
    }

    #[test]
    fn a_chain_keeps_its_label_when_others_come_and_go() {
        let both = [profile("lan", None), profile("guest", None)].concat();
        let first = synced(&[ZONES, CLEANUP].concat(), &both);
        let expected = |pairs: &[(u8, &str)]| -> BTreeMap<u8, String> {
            pairs
                .iter()
                .map(|(label, chain)| (*label, chain.to_string()))
                .collect()
        };
        assert_eq!(
            bindings(&first),
            expected(&[
                (127, "forward_lan"),
                (126, "forward_vlan_guest"),
                (125, "srcnat_wan")
            ])
        );
        let without_lan = synced(&first, &profile("guest", None));
        assert_eq!(
            bindings(&without_lan),
            expected(&[(126, "forward_vlan_guest"), (125, "srcnat_wan")])
        );
        let again = synced(
            &without_lan,
            &[profile("guest", None), profile("lan", None)].concat(),
        );
        assert_eq!(bindings(&again), bindings(&first));
    }

    #[test]
    fn without_the_cleanup_no_chain_is_labelled() {
        let profiles = profile("guest", None);
        let labelled = synced(&[ZONES, CLEANUP].concat(), &profiles);
        assert_eq!(bindings(&labelled).len(), 2);
        let arena = Arena::new();
        let mut firewall = parsed(&arena, &labelled);
        install_cleanup(&mut firewall, false).unwrap();
        let unlabelled = synced(&firewall.dump_str(), &profiles);
        assert_eq!(bindings(&unlabelled), BTreeMap::new());
        assert!(includes(&parsed(&arena, &unlabelled)).is_empty());
        assert_eq!(bindings(&synced(ZONES, &profiles)), BTreeMap::new());
    }

    #[test]
    fn a_damaged_or_duplicate_binding_is_replaced() {
        let damaged = [
            ZONES,
            CLEANUP,
            "
config include 'startwrt_label_7'
\toption path '/tmp/other.nft'
\toption type 'nftables'
\toption position 'chain-append'
\toption chain 'forward_vlan_guest'

config include 'startwrt_label_9'
\toption path '/usr/share/startwrt/connection-labels/9.nft'
\toption type 'nftables'
\toption position 'chain-prepend'
\toption chain 'forward_vlan_guest'

config rule 'startwrt_label_127'
\toption name 'not an include'

config include 'startwrt_label_0127'
\toption path '/usr/share/startwrt/connection-labels/127.nft'
\toption chain 'srcnat_wan'

config include 'startwrt_labels'
\toption path '/etc/mine.nft'
",
        ]
        .concat();
        let synced = synced(&damaged, &profile("guest", None));
        let arena = Arena::new();
        let firewall = parsed(&arena, &synced);
        let ours: Vec<(String, FirewallInclude)> = includes(&firewall)
            .into_iter()
            .filter(|(name, _)| name.starts_with(LABEL_SECTION))
            .collect();
        assert_eq!(
            ours,
            [
                (
                    "startwrt_label_7".to_string(),
                    label_include(7, "forward_vlan_guest")
                ),
                (
                    "startwrt_label_127".to_string(),
                    label_include(127, "srcnat_wan")
                ),
            ]
        );
        assert!(synced.contains("config include 'startwrt_labels'"));
        assert!(!synced.contains("not an include"));
    }

    #[test]
    fn the_cleanup_is_installed_only_where_labels_work() {
        let arena = Arena::new();
        let mut firewall = parsed(&arena, ZONES);
        install_cleanup(&mut firewall, true).unwrap();
        let installed = firewall.dump_str();
        assert_eq!(
            includes(&firewall),
            [(CLEANUP_SECTION.to_string(), cleanup_include())]
        );
        install_cleanup(&mut firewall, true).unwrap();
        assert_eq!(firewall.dump_str(), installed);
        install_cleanup(&mut firewall, false).unwrap();
        assert!(includes(&firewall).is_empty());
    }

    #[test]
    fn every_shipped_label_file_sets_the_label_its_comment_names() {
        let script = include_str!("../../../build/stage-connection-labels.sh");
        assert!(
            script.contains(&format!(
                "'ct label set %d comment \"{LABEL_COMMENT}%d\"\\n'"
            )),
            "{script}"
        );
        assert!(
            script.contains(&format!("seq 0 {}", LABELS - 1)),
            "{script}"
        );
    }

    fn rule(chain: &str, comment: Option<&str>, expr: Value) -> Value {
        json!({ "rule": {
            "family": "inet",
            "table": "fw4",
            "chain": chain,
            "handle": 1,
            "comment": comment,
            "expr": expr,
        } })
    }

    fn label_rule(chain: &str, label: u8) -> Value {
        rule(
            chain,
            Some(&format!("!startwrt: connection label {label}")),
            json!([{ "mangle": { "key": { "ct": { "key": "label" } }, "value": label } }]),
        )
    }

    fn jump(target: &str) -> Value {
        json!({ "jump": { "target": target } })
    }

    fn counter() -> Value {
        json!({ "counter": { "packets": 0, "bytes": 0 } })
    }

    /// fw4's forward path as it loads on a router with a Guest profile in a blackout.
    fn loaded(blackout: Value) -> Vec<Value> {
        vec![
            json!({ "metainfo": { "json_schema_version": 1 } }),
            rule(
                "forward",
                None,
                json!([
                    { "match": { "op": "==", "left": { "meta": { "key": "l4proto" } }, "right": { "set": ["tcp", "udp"] } } },
                    { "flow": { "op": "add", "flowtable": "@ft" } },
                ]),
            ),
            rule(
                "forward",
                Some("!startwrt: Accept hairpinned port forwards"),
                json!([
                    { "match": { "op": "in", "left": { "ct": { "key": "status" } }, "right": "dnat" } },
                    { "accept": null },
                ]),
            ),
            rule(
                "forward",
                Some("!fw4: Handle forwarded flows"),
                json!([{ "vmap": {
                    "key": { "ct": { "key": "state" } },
                    "data": { "set": [["established", { "accept": null }], ["related", { "accept": null }]] },
                } }]),
            ),
            rule(
                "forward",
                Some("!fw4: Handle lan IPv4/IPv6 forward traffic"),
                json!([
                    { "match": { "op": "==", "left": { "meta": { "key": "iifname" } }, "right": "br-lan.1" } },
                    jump("forward_lan"),
                ]),
            ),
            rule(
                "forward",
                Some("!fw4: Handle vlan_guest IPv4/IPv6 forward traffic"),
                json!([
                    { "match": { "op": "==", "left": { "meta": { "key": "iifname" } }, "right": "br-lan.101" } },
                    jump("forward_vlan_guest"),
                ]),
            ),
            rule("forward", None, json!([jump("handle_reject")])),
            label_rule("forward_lan", 127),
            label_rule("forward_vlan_guest", 126),
            rule(
                "forward_vlan_guest",
                Some("!fw4: Accept vlan_guest to lan forwarding"),
                json!([jump("accept_to_lan")]),
            ),
            blackout,
            rule(
                "forward_vlan_guest",
                Some("!fw4: Accept vlan_guest to wan forwarding"),
                json!([jump("accept_to_wan")]),
            ),
            label_rule("srcnat_wan", 124),
            rule(
                "srcnat_wan",
                Some("!fw4: Masquerade IPv4 wan traffic"),
                json!([
                    { "match": { "op": "==", "left": { "meta": { "key": "nfproto" } }, "right": "ipv4" } },
                    { "masquerade": null },
                ]),
            ),
        ]
    }

    fn guest_blackout(expr: Value) -> Value {
        rule("forward_vlan_guest", Some("!fw4: WAN-Schedule-guest"), expr)
    }

    fn ruleset(items: Vec<Value>) -> Value {
        json!({ "nftables": items })
    }

    fn outcome(items: Vec<Value>) -> Vec<Blackout> {
        blackouts(&ruleset(items))
    }

    fn ended_by(expr: Value) -> Result<Cut, String> {
        let mut found = outcome(loaded(guest_blackout(expr)));
        assert_eq!(found.len(), 1);
        found.remove(0).cut
    }

    #[test]
    fn a_loaded_blackout_ends_connections_labelled_by_its_zone_and_egress() {
        assert_eq!(
            outcome(loaded(guest_blackout(json!([
                counter(),
                jump("reject_to_wan")
            ])))),
            [Blackout {
                interface: "guest".into(),
                cut: Ok(Cut {
                    ingress: 126,
                    egress: 124,
                    ipv4: true,
                    ipv6: true,
                }),
            }]
        );
    }

    #[test]
    fn a_family_bound_blackout_ends_that_familys_connections() {
        let nfproto = |right: Value| json!({ "match": { "op": "==", "left": { "meta": { "key": "nfproto" } }, "right": right } });
        let cut = ended_by(json!([
            nfproto(json!("ipv6")),
            counter(),
            jump("reject_to_wan")
        ]))
        .unwrap();
        assert_eq!((cut.ipv4, cut.ipv6), (false, true));
        let both = ended_by(json!([
            nfproto(json!({ "set": ["ipv4", "ipv6"] })),
            jump("reject_to_wan")
        ]))
        .unwrap();
        assert_eq!((both.ipv4, both.ipv6), (true, true));
    }

    fn position_of(items: &[Value], comment: &str) -> usize {
        items
            .iter()
            .position(|item| item["rule"]["comment"] == comment)
            .unwrap()
    }

    fn with_rule(at: impl Fn(&[Value]) -> usize, extra: Value) -> Result<Cut, String> {
        let mut items = loaded(guest_blackout(json!([counter(), jump("reject_to_wan")])));
        items.insert(at(&items), extra);
        outcome(items).remove(0).cut
    }

    #[test]
    fn a_blackout_that_spares_traffic_ends_nothing() {
        let tcp_only = json!([
            { "match": { "op": "==", "left": { "meta": { "key": "l4proto" } }, "right": "tcp" } },
            counter(),
            jump("reject_to_wan"),
        ]);
        assert!(ended_by(tcp_only).is_err());
        assert!(ended_by(json!([counter(), jump("drop_to_wan")])).is_err());

        let whitelist = rule(
            "forward_vlan_guest",
            Some("!fw4: WAN-WL-guest-1.1.1.1"),
            json!([
                { "match": { "op": "==", "left": { "payload": { "protocol": "ip", "field": "daddr" } }, "right": "1.1.1.1" } },
                jump("accept_to_wan"),
            ]),
        );
        let before_blackout = |items: &[Value]| position_of(items, "!fw4: WAN-Schedule-guest");
        assert_eq!(
            with_rule(before_blackout, whitelist.clone()),
            Err("an earlier rule, '!fw4: WAN-WL-guest-1.1.1.1', accepts traffic toward wan".into())
        );
        let after_blackout = |items: &[Value]| before_blackout(items) + 1;
        assert!(with_rule(after_blackout, whitelist).is_ok());

        let after_label = |items: &[Value]| at_label(items, "forward_vlan_guest");
        for verdict in [
            json!({ "accept": null }),
            json!({ "goto": { "target": "forward_lan" } }),
            json!({ "return": null }),
            json!({ "jump": { "target": "custom_accepts" } }),
            json!({ "vmap": { "key": { "ct": { "key": "state" } }, "data": { "set": [] } } }),
        ] {
            let earlier = rule("forward_vlan_guest", None, json!([verdict.clone()]));
            assert!(with_rule(after_label, earlier).is_err(), "{verdict}");
        }
        for verdict in [
            jump("accept_to_lan"),
            jump("reject_to_wan"),
            jump("drop_from_vlan_guest"),
            jump("handle_reject"),
            json!({ "drop": null }),
            json!({ "mangle": { "key": { "meta": { "key": "mark" } }, "value": 1 } }),
        ] {
            let earlier = rule("forward_vlan_guest", None, json!([verdict.clone()]));
            assert!(with_rule(after_label, earlier).is_ok(), "{verdict}");
        }
    }

    #[test]
    fn a_connection_accepted_before_the_zone_chain_carries_no_zone_label() {
        let accept_all = rule(
            "forward",
            Some("!fw4: Allow-Any-To-WAN"),
            json!([counter(), jump("accept_to_wan")]),
        );
        let before_dispatch =
            |items: &[Value]| position_of(items, "!fw4: Handle lan IPv4/IPv6 forward traffic");
        assert!(with_rule(before_dispatch, accept_all).is_ok());
    }

    fn at_label(items: &[Value], chain: &str) -> usize {
        items
            .iter()
            .position(|item| {
                item["rule"]["chain"] == chain
                    && item["rule"]["comment"]
                        .as_str()
                        .is_some_and(|comment| comment.starts_with(LABEL_COMMENT))
            })
            .unwrap()
            + 1
    }

    #[test]
    fn a_blackout_without_both_labels_ends_nothing() {
        let blackout = guest_blackout(json!([counter(), jump("reject_to_wan")]));
        let unlabelled_egress: Vec<Value> = loaded(blackout.clone())
            .into_iter()
            .filter(|item| item["rule"]["chain"] != "srcnat_wan")
            .collect();
        assert_eq!(
            outcome(unlabelled_egress)[0].cut,
            Err("srcnat_wan labels no connections".into())
        );
        let is_zone_label = |item: &Value| {
            item["rule"]["chain"] == "forward_vlan_guest"
                && item["rule"]["expr"][0].get("mangle").is_some()
        };
        let unlabelled_zone: Vec<Value> = loaded(blackout.clone())
            .into_iter()
            .filter(|item| !is_zone_label(item))
            .collect();
        assert_eq!(
            outcome(unlabelled_zone)[0].cut,
            Err("forward_vlan_guest labels no connections".into())
        );
        let mut late_label: Vec<Value> = loaded(blackout)
            .into_iter()
            .filter(|item| !is_zone_label(item))
            .collect();
        late_label.push(label_rule("forward_vlan_guest", 126));
        assert!(outcome(late_label)[0].cut.is_err());
        let mismatched = rule(
            "forward_vlan_guest",
            Some("!startwrt: connection label 126"),
            json!([{ "mangle": { "key": { "ct": { "key": "label" } }, "value": 125 } }]),
        );
        let forged: Vec<Value> = loaded(guest_blackout(json!([counter(), jump("reject_to_wan")])))
            .into_iter()
            .map(|item| {
                if is_zone_label(&item) {
                    mismatched.clone()
                } else {
                    item
                }
            })
            .collect();
        assert!(outcome(forged)[0].cut.is_err());
    }

    #[test]
    fn a_label_another_rule_sets_is_not_trusted() {
        let blackout = guest_blackout(json!([counter(), jump("reject_to_wan")]));
        let setter = |value: Value| {
            json!({ "rule": {
                "family": "inet",
                "table": "mangler",
                "chain": "prerouting",
                "handle": 9,
                "expr": [{ "mangle": { "key": { "ct": { "key": "label" } }, "value": value } }],
            } })
        };
        let with = |extra: Value| {
            let mut items = loaded(blackout.clone());
            items.push(extra);
            outcome(items).remove(0).cut
        };
        assert!(with(setter(json!(124))).is_err());
        assert!(with(setter(json!("vip"))).is_err());
        assert!(with(setter(json!(3))).is_ok());
        assert!(with(label_rule("forward_lan", 126)).is_err());
    }

    fn guest(family: i32, bits: &[u8], source: &str, destination: &str) -> Connection {
        connection(
            family,
            &[
                tuple_nest(CTA_TUPLE_ORIG, source, destination, &[]),
                labels(bits),
                id(7),
            ],
        )
    }

    #[test]
    fn a_cut_ends_connections_with_both_labels_and_those_they_expected() {
        let cut = Cut {
            ingress: 126,
            egress: 124,
            ipv4: true,
            ipv6: false,
        };
        let outbound = guest(libc::AF_INET, &[126, 124], "192.168.101.20", "1.1.1.1");
        let to_lan = guest(libc::AF_INET, &[126], "192.168.101.20", "192.168.1.30");
        let from_lan = guest(libc::AF_INET, &[127, 124], "192.168.1.30", "1.1.1.1");
        let ipv6 = guest(
            libc::AF_INET6,
            &[126, 124],
            "fd00:0:0:65::20",
            "2606:4700::1111",
        );
        let data = connection(
            libc::AF_INET,
            &[
                tuple_nest(CTA_TUPLE_ORIG, "1.1.1.1", "192.168.101.20", &[]),
                tuple_nest(CTA_TUPLE_MASTER, "192.168.101.20", "1.1.1.1", &[]),
            ],
        );
        let unrelated = connection(
            libc::AF_INET,
            &[
                tuple_nest(CTA_TUPLE_ORIG, "1.1.1.1", "192.168.1.30", &[]),
                tuple_nest(CTA_TUPLE_MASTER, "192.168.1.30", "1.1.1.1", &[]),
            ],
        );
        let connections = [
            outbound.clone(),
            to_lan,
            from_lan,
            ipv6,
            data.clone(),
            unrelated,
        ];
        assert_eq!(rejected(&[cut], &connections), [outbound.entry, data.entry]);
    }
}
