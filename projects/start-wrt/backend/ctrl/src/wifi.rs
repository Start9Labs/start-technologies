use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rpc_toolkit::{from_fn, from_fn_async_local, HandlerExt as _, ParentHandler};
use serde::{Deserialize, Serialize};
use uciedit::openwrt::{
    NetworkBridgeVlan, WifiChannel, WifiDevice, WifiDynamicVlan, WifiInterface, WifiMode,
    WifiStation, WifiVlan,
};
use uciedit::{
    dump_all, parse_all, read_all, Arena, Config, Configs, Line, Section, Token, TypedSection,
};

pub use crate::ethernet::DEFAULT_LAN_BRIDGE;
use crate::lan::LAN_INTERFACE;
use crate::prelude::*;
use crate::profiles::{self, ProfileId, ProfileIdOpt};
use crate::utils::{DeserializeStdin, HandlerExtSerde as _};
use crate::CtrlContext;

/// WPA2-PSK length bounds. Hostapd accepts 8–63 ASCII chars (passphrase form);
/// the 64-hex-char raw-PMK form isn't exposed through this API. Reject out-of-
/// range lengths at the API boundary so the user gets a clean error instead of
/// hostapd silently refusing to start the AP.
const MIN_PSK_LEN: usize = 8;
const MAX_PSK_LEN: usize = 63;

const REGULATORY_DB: &str = "/lib/firmware/regulatory.db";

/// Whether wifi needs a full restart or just a PSK hot-reload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WifiRestart {
    /// New VLANs or interface config changes — full restart needed
    Full,
    /// Only PSK entries changed — hot reload sufficient
    PskOnly,
}

/// Returns the UCI section names of all wifi-iface sections in AP mode.
pub fn find_ap_interface_names(cfgs: &Configs) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    cfgs["wireless"].try_each(|name, iface: WifiInterface| {
        if iface.mode == WifiMode::AP {
            names.push(
                name.ok_or_else(|| {
                    Error::new(
                        eyre!("unnamed wireless interface"),
                        ErrorKind::UnnamedWirelessInterface,
                    )
                })?
                .to_string(),
            );
        }
        Ok::<_, Error>(())
    })?;
    Ok(names)
}

pub(crate) fn append_profile_vlan(
    wireless: &mut Config<'_>,
    ap: &str,
    interface: &str,
    vid: u16,
) -> Result<(), Error> {
    wireless.append(
        &WifiVlan {
            name: interface.into(),
            network: interface.into(),
            vid,
            iface: Some(ap.into()),
        },
        None,
    )?;
    Ok(())
}

#[derive(Default)]
pub(crate) struct AdminWifiVlanRepair {
    pub changed: bool,
    /// Whether Admin has bindings at the corrected ID. A retry can find them
    /// written but not loaded.
    pub has_corrected_bindings: bool,
}

#[derive(Clone, Copy)]
enum AdminWifiMapping {
    Lan { index: usize, vid: u16 },
    Preserve,
}

/// Each access point's binding at either ID. `None` when a section without an
/// `iface`, which netifd applies to every access point, holds either ID.
fn admin_wifi_mappings(
    wireless: &Config<'_>,
    from: u16,
    to: u16,
) -> Option<BTreeMap<String, AdminWifiMapping>> {
    let mut mappings = BTreeMap::new();
    for (index, section) in wireless.sections.iter().enumerate() {
        let kind = section.ty();
        if kind != WifiVlan::TY && kind != WifiStation::TY {
            continue;
        }
        let Some(vid) = section
            .option("vid")
            .and_then(|vid| vid.parse::<u16>().ok())
            .filter(|&vid| vid == from || vid == to)
        else {
            continue;
        };
        let aps = section.words("iface");
        let admin_network =
            matches!(section.words("network").as_slice(), [network] if network == LAN_INTERFACE);
        let mapping = match aps.as_slice() {
            [] => return None,
            [_] if kind == WifiStation::TY => continue,
            [_] if admin_network && section.option("name").is_some() => {
                AdminWifiMapping::Lan { index, vid }
            }
            _ => AdminWifiMapping::Preserve,
        };
        for ap in aps {
            mappings
                .entry(ap)
                .and_modify(|binding| *binding = AdminWifiMapping::Preserve)
                .or_insert(mapping);
        }
    }
    Some(mappings)
}

/// Moves tagged Admin passwords with the mappings they select.
/// Shared or ambiguous bindings retain their tags.
pub(crate) fn repair_admin_wifi_vlan(
    cfgs: &mut Configs,
    from: u16,
    to: u16,
) -> Result<AdminWifiVlanRepair, Error> {
    let has_bridge_vlan = cfgs["network"].sections.iter().any(|section| {
        section
            .get::<NetworkBridgeVlan>()
            .is_ok_and(|vlan| vlan.vlan == to && vlan.device == DEFAULT_LAN_BRIDGE)
    });
    let wireless = &mut cfgs["wireless"];
    let mut repaired = AdminWifiVlanRepair::default();
    let Some(mappings) = admin_wifi_mappings(wireless, from, to) else {
        return Ok(repaired);
    };
    let mut moved_aps = BTreeSet::new();
    for section in &mut wireless.sections {
        let Ok(station) = section.get::<WifiStation>() else {
            continue;
        };
        let Some(vid) = station.vid.filter(|&vid| vid == from || vid == to) else {
            continue;
        };
        let aps = section.words("iface");
        let [ap] = aps.as_slice() else {
            continue;
        };
        let mapping = mappings.get(ap);
        if matches!(mapping, Some(AdminWifiMapping::Preserve)) {
            continue;
        }
        let selects_admin = matches!(
            mapping,
            Some(AdminWifiMapping::Lan { vid: mapped, .. }) if *mapped == vid
        );
        if station.label.is_none() && !selects_admin {
            continue;
        }
        if vid == from {
            repaired.changed |= section.set_option("vid", to);
            moved_aps.insert(ap.clone());
        }
        repaired.has_corrected_bindings = true;
    }
    for ap in moved_aps {
        match mappings.get(&ap) {
            Some(AdminWifiMapping::Lan { index, vid }) if *vid == from => {
                wireless.sections[*index].set_option("vid", to);
            }
            None if has_bridge_vlan => append_profile_vlan(wireless, &ap, LAN_INTERFACE, to)?,
            _ => (),
        }
    }
    Ok(repaired)
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, visit_rs::VisitFields)]
pub struct Password<Id: Ord> {
    pub label: String,
    pub profile: Option<Id>,
    pub password: String,
}
rpc_toolkit::reflect_ts!(impl [Id: Ord] for Password<Id> where [Option<Id>: rpc_toolkit::ts::TS]);

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct WifiRadio {
    pub band: String,
    pub channel: String,
    /// Channel width in MHz. Null when the radio's mode sets none; null on
    /// `set` keeps the current width.
    #[serde(default)]
    pub width: Option<u32>,
    pub enabled: bool,
    pub broadcast: bool,
    /// The channel the radio is on, when known. `set` ignores it.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub operating_channel: Option<u32>,
}
rpc_toolkit::reflect_ts!(WifiRadio);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct Wifi<Id: Ord = ProfileId> {
    pub ssid: String,
    pub broadcast_separately: bool,
    /// Unset runs the world regulatory domain.
    pub country: Option<String>,
    pub radios: BTreeMap<String, WifiRadio>,
    pub passwords: BTreeSet<Password<Id>>,
}
rpc_toolkit::reflect_ts!(impl [Id: Ord] for Wifi<Id> where [BTreeSet<Password<Id>>: rpc_toolkit::ts::TS]);

/// `wifi.set` request: the desired WiFi config. With `preview`, nothing is
/// applied and the result lists the Wi-Fi devices that keep settings for a
/// profile losing its last password.
#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct WifiSetRequest {
    #[serde(flatten)]
    pub wifi: Wifi<ProfileIdOpt>,
    #[serde(default)]
    pub preview: bool,
}
rpc_toolkit::reflect_ts!(WifiSetRequest);

#[derive(Debug, Serialize, Deserialize, Default, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct WifiSetResult {
    /// Filled by a preview only.
    pub leaving_profile: Vec<crate::published_ports::DeviceLeavingProfile>,
}
rpc_toolkit::reflect_ts!(WifiSetResult);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct WifiRegulatory {
    /// ISO 3166-1 alpha-2 codes the regulatory database defines.
    pub countries: Vec<String>,
    /// What an access point may use under the current country, by band.
    pub bands: BTreeMap<String, BandChannels>,
}
rpc_toolkit::reflect_ts!(WifiRegulatory);

#[derive(Debug, Serialize, Deserialize, Default, PartialEq, Eq, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct BandChannels {
    pub channels: Vec<ApChannel>,
    /// Widths automatic channel selection can serve without radar-detection
    /// channels, from a primary channel in the default channel list.
    pub auto_widths: Vec<u32>,
}
rpc_toolkit::reflect_ts!(BandChannels);

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, visit_rs::VisitFields)]
pub struct ApChannel {
    pub channel: u32,
    /// Widths in MHz whose every bonded channel is usable.
    pub widths: Vec<u32>,
}
rpc_toolkit::reflect_ts!(ApChannel);

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct BlackoutWindow {
    pub start_time: String,
    pub end_time: String,
    pub days: [bool; 7],
}
rpc_toolkit::reflect_ts!(BlackoutWindow);

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitFields)]
pub struct BlackoutWindows {
    pub windows: Vec<BlackoutWindow>,
}
rpc_toolkit::reflect_ts!(BlackoutWindows);

/// `wifi.blackout-set` request: the blackout windows plus a confirmation flag.
/// A window covering the router's current time turns Wi-Fi off as soon as it is
/// saved, for every device on it. When the flag is false, `blackout-set` applies
/// nothing and reports that in `BlackoutSetResult` for a confirmation dialog;
/// with the flag true it saves the windows and applies them at once.
#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct BlackoutSetRequest {
    #[serde(flatten)]
    pub windows: BlackoutWindows,
    #[serde(default)]
    pub confirm_immediate_blackout: bool,
}
rpc_toolkit::reflect_ts!(BlackoutSetRequest);

#[derive(Debug, Serialize, Deserialize, Default, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct BlackoutSetResult {
    /// True (and nothing applied) when a window covers the current time and the
    /// caller hasn't confirmed yet. False once the change is applied.
    pub pending_immediate_blackout: bool,
}
rpc_toolkit::reflect_ts!(BlackoutSetResult);

/// Canonical UCI store for WiFi blackout windows (singleton section
/// `config wifi_blackout 'blackout'` in the `startwrt` config). The crontab is a
/// disposable projection regenerated from this on every write, so deconfliction
/// can drop/merge cron edges without losing the windows. Each entry is the
/// "start|end|days" list form shared with profile WAN schedules.
#[derive(Debug, TypedSection, Default)]
#[uci(ty = "wifi_blackout")]
pub(crate) struct UciWifiBlackout {
    #[uci(default)]
    pub windows: Vec<String>,
}

pub fn wifi<C: CtrlContext + Clone>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "get",
            from_fn_async_local(get::<C>).with_display_serializable(),
        )
        .subcommand(
            "set",
            from_fn_async_local(set::<C>).with_display_serializable(),
        )
        .subcommand(
            "edit",
            from_fn_async_local(edit::<C>).with_display_serializable(),
        )
        .subcommand(
            "blackout-get",
            from_fn_async_local(blackout_get::<C>).with_display_serializable(),
        )
        .subcommand(
            "blackout-set",
            from_fn_async_local(blackout_set::<C>).with_display_serializable(),
        )
        .subcommand(
            "blackout-apply",
            from_fn_async_local(blackout_apply::<C>)
                .no_ts()
                .no_display(),
        )
        .subcommand(
            "generate-password",
            from_fn(generate_password::<C>).with_display_serializable(),
        )
        .subcommand(
            "regulatory",
            from_fn_async_local(regulatory::<C>).with_display_serializable(),
        )
}

#[instrument(skip_all)]
pub async fn regulatory<C: CtrlContext>(_ctx: C) -> Result<WifiRegulatory, Error> {
    let db = tokio::fs::read(REGULATORY_DB).await?;
    Ok(WifiRegulatory {
        countries: regdb_countries(&db)?,
        bands: band_channels(&iw_channels().await?),
    })
}

/// Concatenated `iw phy <phy> channels` output for every radio.
async fn iw_channels() -> Result<String, Error> {
    let mut out = String::new();
    let mut phys = match tokio::fs::read_dir("/sys/class/ieee80211").await {
        Ok(phys) => phys,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    while let Some(phy) = phys.next_entry().await? {
        let channels = tokio::process::Command::new("iw")
            .arg("phy")
            .arg(phy.file_name())
            .arg("channels")
            .output()
            .await?;
        out.push_str(&String::from_utf8_lossy(&channels.stdout));
    }
    Ok(out)
}

/// netifd applies the domain asynchronously. False once 5 s pass without it.
async fn await_regdomain(country: &str) -> bool {
    let wanted = format!("country {country}:");
    for _ in 0..20 {
        if let Ok(out) = tokio::process::Command::new("iw")
            .args(["reg", "get"])
            .output()
            .await
        {
            if String::from_utf8_lossy(&out.stdout).contains(&wanted) {
                return true;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    tracing::warn!("regulatory domain {country} not applied within 5 s");
    false
}

/// Country records follow the 8-byte header until an all-zero one.
fn regdb_countries(db: &[u8]) -> Result<Vec<String>, Error> {
    if db.len() < 8 || &db[..4] != b"RGDB" {
        return Err(Error::new(
            eyre!("{REGULATORY_DB} is not a regulatory database"),
            ErrorKind::Deserialization,
        ));
    }
    Ok(db[8..]
        .chunks_exact(4)
        .take_while(|record| record[2..] != [0, 0])
        .map(|record| String::from_utf8_lossy(&record[..2]).into_owned())
        .filter(|code| code != "00")
        .collect())
}

const WIDTHS: [u32; 4] = [20, 40, 80, 160];

/// Widest channel width a save that changes the country may carry.
const COUNTRY_CHANGE_MAX_WIDTH: u32 = 80;

#[derive(Debug, Default)]
struct IwChannel {
    usable: bool,
    radar: bool,
    widths: Vec<String>,
}

pub(crate) fn frequency_band(mhz: u64) -> Option<&'static str> {
    match mhz {
        2400..=2499 => Some("2g"),
        5000..=5924 => Some("5g"),
        5925..=7199 => Some("6g"),
        _ => None,
    }
}

/// Reads the per-channel entries of `iw phy <phy> channels`, keyed by band.
fn parse_iw_channels(iw: &str) -> BTreeMap<&'static str, BTreeMap<u32, IwChannel>> {
    let mut bands: BTreeMap<&'static str, BTreeMap<u32, IwChannel>> = BTreeMap::new();
    let mut current = None;
    for line in iw.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("* ") {
            current = None;
            let Some((mhz, rest)) = rest.split_once(" MHz [") else {
                continue;
            };
            let Some((channel, flags)) = rest.split_once(']') else {
                continue;
            };
            let mhz = mhz.split_once('.').map_or(mhz, |(whole, _)| whole);
            let (Ok(mhz), Ok(channel)) = (mhz.parse::<u32>(), channel.parse::<u32>()) else {
                continue;
            };
            let Some(band) = frequency_band(u64::from(mhz)) else {
                continue;
            };
            let usable = !flags.contains("disabled");
            bands.entry(band).or_default().insert(
                channel,
                IwChannel {
                    usable,
                    ..Default::default()
                },
            );
            current = usable.then_some((band, channel));
        } else if let Some((band, channel)) = current {
            let Some(entry) = bands.get_mut(band).and_then(|b| b.get_mut(&channel)) else {
                continue;
            };
            match line {
                "No IR" | "Passive scan" => entry.usable = false,
                "Radar detection" => entry.radar = true,
                _ => {
                    if let Some(widths) = line.strip_prefix("Channel widths:") {
                        entry.widths = widths.split_whitespace().map(String::from).collect();
                    }
                }
            }
        }
    }
    bands
}

/// The 20 MHz channels OpenWrt bonds with a primary channel at a width.
fn bonded_channels(band: &str, primary: u32, width: u32) -> Option<Vec<u32>> {
    match (band, width) {
        (_, 20) => Some(vec![primary]),
        ("2g", 40) if primary < 7 => Some(vec![primary, primary + 4]),
        ("2g", 40) => Some(vec![primary.checked_sub(4)?, primary]),
        ("5g", 40 | 80 | 160) => {
            let base = if primary >= 149 { 149 } else { 36 };
            let offset = primary.checked_sub(base)?;
            if offset % 4 != 0 {
                return None;
            }
            let span = width / 20;
            let start = base + offset / 4 / span * span * 4;
            Some((0..span).map(|i| start + i * 4).collect())
        }
        _ => None,
    }
}

/// The bonded channels when every one of them is usable at the width.
fn usable_block(
    channels: &BTreeMap<u32, IwChannel>,
    band: &str,
    primary: u32,
    width: u32,
) -> Option<Vec<u32>> {
    let block = bonded_channels(band, primary, width)?;
    let flag = match width {
        20 => "20MHz",
        40 if block[0] == primary => "HT40+",
        40 => "HT40-",
        80 => "VHT80",
        _ => "VHT160",
    };
    let primary_ok = channels
        .get(&primary)
        .is_some_and(|c| c.widths.iter().any(|w| w == flag));
    let all_ok = block.iter().all(|ch| {
        channels
            .get(ch)
            .is_some_and(|c| c.usable && (width == 40 || c.widths.iter().any(|w| w == flag)))
    });
    (primary_ok && all_ok).then_some(block)
}

fn band_channels(iw: &str) -> BTreeMap<String, BandChannels> {
    parse_iw_channels(iw)
        .into_iter()
        .map(|(band, channels)| {
            let mut result = BandChannels::default();
            for &channel in channels.keys() {
                let widths: Vec<u32> = WIDTHS
                    .into_iter()
                    .filter(|&w| usable_block(&channels, band, channel, w).is_some())
                    .collect();
                if !widths.is_empty() {
                    result.channels.push(ApChannel { channel, widths });
                }
            }
            result.auto_widths = WIDTHS
                .into_iter()
                .filter(|&w| {
                    channels.keys().any(|&ch| {
                        auto_may_pick(band, ch)
                            && usable_block(&channels, band, ch, w)
                                .is_some_and(|block| block.iter().all(|b| !channels[b].radar))
                    })
                })
                .collect();
            (band.to_string(), result)
        })
        .collect()
}

/// Channels automatic selection picks from on a 2.4 or 5 GHz radio without its
/// own list, as nearly every client device supports them. Changing them needs a
/// migration: routers keep the old default as written.
const AUTO_CHANNELS: [(&str, u32, u32); 2] = [("2g", 1, 11), ("5g", 36, 161)];

/// Option names OpenWrt reads as a radio's channel list, the one it uses first.
/// StartWRT writes the last.
const CHANNEL_LIST_OPTIONS: [&str; 3] = ["channel_list", "channels", "chanlist"];

fn auto_may_pick(band: &str, channel: u32) -> bool {
    AUTO_CHANNELS
        .iter()
        .find(|(b, ..)| *b == band)
        .map_or(true, |&(_, first, last)| (first..=last).contains(&channel))
}

/// [`AUTO_CHANNELS`] as channel list entries. One list serves both bands.
pub(crate) fn default_channel_list() -> Vec<String> {
    AUTO_CHANNELS
        .iter()
        .map(|(_, first, last)| format!("{first}-{last}"))
        .collect()
}

/// The channel list OpenWrt uses for a radio, as its option name and values.
pub(crate) fn channel_list<'a>(section: &Section<'a>) -> Option<(&'static str, Vec<Token<'a>>)> {
    CHANNEL_LIST_OPTIONS.into_iter().find_map(|name| {
        let values = crate::config_check::effective(section, name);
        (!values.is_empty()).then_some((name, values))
    })
}

/// Each channel or range those values list.
pub(crate) fn channel_list_entries(values: &[Token]) -> Vec<String> {
    values
        .iter()
        .flat_map(|value| {
            value
                .as_str()
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Fits the default channel list to a radio's band: a 2.4 or 5 GHz radio
/// without a list gets it, and a radio on another band loses it. A list other
/// than the default stays as written. True when it changed the radio.
fn fit_default_channel_list(section: &mut Section, band: &str) -> bool {
    let resolved = channel_list(section);
    if AUTO_CHANNELS.iter().any(|(b, ..)| *b == band) {
        if resolved.is_some() {
            return false;
        }
        let arena = section.arena;
        section.lines.extend(Line::list_from_display(
            "chanlist",
            &default_channel_list(),
            arena,
        ));
        return true;
    }
    match resolved {
        Some(("chanlist", values)) if channel_list_entries(&values) == default_channel_list() => {
            section.lines.retain(|line| {
                !matches!(line, Line::Option { option: name, .. } | Line::List { list: name, .. }
                    if name.as_str() == "chanlist")
            });
            true
        }
        _ => false,
    }
}

/// Fits the default channel list to every radio's band. True when one changed.
pub(crate) fn fit_default_channel_lists(cfgs: &mut Configs) -> bool {
    let mut changed = false;
    for s in &mut cfgs["wireless"].sections {
        if s.ty() != WifiDevice::TY {
            continue;
        }
        let band = s.lines.iter().rev().find_map(|line| match line {
            Line::Option { option, value, .. } if option.as_str() == "band" => {
                Some(value.as_str().into_owned())
            }
            _ => None,
        });
        if let Some(band) = band {
            changed |= fit_default_channel_list(s, &band);
        }
    }
    changed
}

/// Splits an htmode into its PHY prefix and width: `HT40+` is (`HT`, 40).
fn split_htmode(htmode: &str) -> Option<(&str, u32)> {
    let (prefix, width) = htmode.split_at(htmode.find(|c: char| c.is_ascii_digit())?);
    let width = width.trim_end_matches(['+', '-']).parse().ok()?;
    matches!(prefix, "HT" | "VHT" | "HE" | "EHT").then_some((prefix, width))
}

fn device_width(device: &WifiDevice) -> Option<u32> {
    device
        .htmode
        .as_deref()
        .and_then(split_htmode)
        .map(|(_, width)| width)
}

fn max_width(prefix: &str) -> u32 {
    match prefix {
        "HT" => 40,
        "EHT" => 320,
        _ => 160,
    }
}

fn parse_channel(channel: &str) -> WifiChannel {
    channel
        .parse::<u32>()
        .map(WifiChannel::Int)
        .unwrap_or(WifiChannel::Auto)
}

/// The htmode carrying a width in the radio's PHY mode. No width keeps the current one.
fn htmode_for_width(device: &WifiDevice, width: Option<u32>) -> Result<Option<String>, Error> {
    let Some(width) = width else {
        return Ok(device.htmode.clone());
    };
    match device.htmode.as_deref().and_then(split_htmode) {
        Some((_, current)) if current == width => Ok(device.htmode.clone()),
        Some((prefix, _)) if WIDTHS.contains(&width) && width <= max_width(prefix) => {
            Ok(Some(format!("{prefix}{width}")))
        }
        _ => Err(Error::new(
            eyre!("this radio cannot use a channel width of {width} MHz"),
            ErrorKind::InvalidValue,
        )),
    }
}

/// Rejects a width the new country may not serve with automatic channel selection.
fn check_country_change_widths(
    cfgs: &Configs,
    radios: &BTreeMap<String, WifiRadio>,
) -> Result<(), Error> {
    for (name, _, device) in find_relevant(cfgs)? {
        let Some(radio) = radios.get(&name).filter(|r| r.enabled) else {
            continue;
        };
        if radio.width.or(device_width(&device)) > Some(COUNTRY_CHANGE_MAX_WIDTH) {
            return Err(Error::new(
                eyre!(
                    "a country change cannot keep a channel width above \
                     {COUNTRY_CHANGE_MAX_WIDTH} MHz"
                ),
                ErrorKind::InvalidValue,
            ));
        }
    }
    Ok(())
}

/// Widths the band serves on a channel.
fn usable_widths(band: Option<&BandChannels>, channel: WifiChannel) -> Option<&[u32]> {
    let band = band?;
    match channel {
        WifiChannel::Auto => Some(band.auto_widths.as_slice()),
        WifiChannel::Int(ch) => band
            .channels
            .iter()
            .find(|c| c.channel == ch)
            .map(|c| c.widths.as_slice()),
    }
}

/// Rejects a changed or newly enabled radio whose channel is unusable or cannot
/// carry its width.
fn check_channels(
    cfgs: &Configs,
    radios: &BTreeMap<String, WifiRadio>,
    bands: &BTreeMap<String, BandChannels>,
) -> Result<(), Error> {
    for (name, _, device) in find_relevant(cfgs)? {
        let Some(radio) = radios.get(&name).filter(|r| r.enabled) else {
            continue;
        };
        let current = device_width(&device);
        let width = radio.width.or(current);
        let channel = parse_channel(&radio.channel);
        if !device.disabled
            && channel == device.channel
            && width == current
            && radio.band == device.band
        {
            continue;
        }
        let widths = usable_widths(bands.get(&radio.band), channel).unwrap_or_default();
        if width.map_or(widths.is_empty(), |w| !widths.contains(&w)) {
            let what = match channel {
                WifiChannel::Auto => "automatic channel selection".to_string(),
                WifiChannel::Int(ch) => format!("channel {ch}"),
            };
            return Err(Error::new(
                match width {
                    Some(width) => eyre!(
                        "{what} cannot use a channel width of {width} MHz under the current country"
                    ),
                    None => eyre!("{what} is unavailable under the current country"),
                },
                ErrorKind::InvalidValue,
            ));
        }
    }
    Ok(())
}

/// Moves an enabled radio off a channel the current country forbids, narrows
/// its width to the widest its channel carries, and fits the default channel
/// list to each radio's band. A no-op, with no reload, when nothing changes.
pub async fn heal_channels(uci_root: impl AsRef<std::path::Path>) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root.as_ref(), &arena, &["wireless"]).await?;
    let fitted = fit_default_channel_lists(&mut cfgs);
    let mut country = None;
    cfgs["wireless"].try_each(|_, device: WifiDevice| {
        if !device.disabled {
            country = Some(device.country.unwrap_or_else(|| "00".into()));
        }
        Ok::<_, Error>(())
    })?;
    let mut healed = Vec::new();
    if let Some(country) = country {
        if await_regdomain(&country).await {
            let bands = band_channels(&iw_channels().await?);
            healed = heal_unusable_channels(&mut cfgs, &bands)?;
        }
    }
    if healed.is_empty() && !fitted {
        return Ok(());
    }

    dump_all(uci_root.as_ref(), cfgs).await?;
    drop(arena);

    if !healed.is_empty() {
        crate::activity::log(
            "wifi",
            "channel-healed",
            true,
            &format!(
                "Changed a Wi-Fi channel setting the current country does not permit: {}",
                healed.join(", ")
            ),
            None,
        );
    }
    reload_wifi(uci_root, WifiReload::Reload).await
}

/// The config half of [`heal_channels`]. Returns what it changed, as
/// `<radio> channel <n> to auto` or `<radio> channel <n> from <old> MHz to <new> MHz`.
fn heal_unusable_channels(
    cfgs: &mut Configs,
    bands: &BTreeMap<String, BandChannels>,
) -> Result<Vec<String>, Error> {
    let mut healed = Vec::new();
    for s in &mut cfgs["wireless"].sections {
        let Some(mut device) = s.get_typed::<WifiDevice>()? else {
            continue;
        };
        let Some(band) = bands.get(&device.band).filter(|_| !device.disabled) else {
            continue;
        };
        let radio = s.name().as_deref().unwrap_or("radio").to_string();
        let before = healed.len();
        if let WifiChannel::Int(ch) = device.channel {
            if !band.channels.iter().any(|c| c.channel == ch) {
                device.channel = WifiChannel::Auto;
                healed.push(format!("{radio} channel {ch} to auto"));
            }
        }
        let widths = usable_widths(Some(band), device.channel).unwrap_or_default();
        if let (Some(width), Some(&widest)) = (device_width(&device), widths.iter().max()) {
            if !widths.contains(&width) {
                device.htmode = htmode_for_width(&device, Some(widest))?;
                healed.push(format!(
                    "{radio} channel {} from {width} MHz to {widest} MHz",
                    device.channel
                ));
            }
        }
        if healed.len() > before {
            s.set(&device)?;
        }
    }
    Ok(healed)
}

fn generate_password<C: CtrlContext>(_ctx: C) -> Result<String, Error> {
    Ok(crate::generate_password(
        crate::PASSWORD_CHARS_ALNUM.as_bytes(),
        16,
    ))
}

fn wifi_devices(cfgs: &Configs) -> Result<HashMap<String, WifiDevice>, Error> {
    let mut devices = HashMap::new();
    cfgs["wireless"].try_each(|name, device: WifiDevice| {
        devices.insert(
            name.ok_or_else(|| {
                Error::new(
                    eyre!("unnamed wireless device"),
                    ErrorKind::UnnamedWirelessDevice,
                )
            })?
            .to_string(),
            device,
        );
        Ok::<_, Error>(())
    })?;
    Ok(devices)
}

fn has_radio(cfgs: &Configs) -> bool {
    cfgs["wireless"]
        .sections
        .iter()
        .any(|section| section.ty() == WifiDevice::TY)
}

async fn radio_configured(uci_root: &Path) -> Result<bool, Error> {
    let bytes = read_all(uci_root, &["wireless"]).await?;
    let arena = Arena::new();
    Ok(has_radio(&bytes.parse(&arena)?))
}

fn require_radio(configured: bool) -> Result<(), Error> {
    if configured {
        return Ok(());
    }
    crate::activity::log(
        "wifi",
        "updated",
        false,
        "Failed to update WiFi: this router has no Wi-Fi radio",
        Some("InvalidRequest"),
    );
    Err(Error::new(
        eyre!("this router has no Wi-Fi radio"),
        ErrorKind::InvalidRequest,
    ))
}

fn find_relevant_with_radios(
    cfgs: &Configs,
    radios: &BTreeMap<String, WifiRadio>,
) -> Result<Vec<(String, WifiInterface, WifiDevice, WifiRadio)>, Error> {
    let devices = wifi_devices(cfgs)?;
    let mut relevant_interfaces = Vec::<(String, WifiInterface, WifiDevice, WifiRadio)>::new();
    cfgs["wireless"].try_each(|name, iface: WifiInterface| {
        if iface.mode != WifiMode::AP {
            return Ok(());
        }
        let Some(device) = devices.get(&*iface.device) else {
            return Ok(());
        };
        let name = name
            .ok_or_else(|| {
                Error::new(
                    eyre!("unnamed wireless interface"),
                    ErrorKind::UnnamedWirelessInterface,
                )
            })?
            .to_string();
        let radio = match radios.get(&name) {
            None => return Ok(()),
            Some(r) => r.clone(),
        };
        relevant_interfaces.push((name, iface, device.clone(), radio));
        Ok::<_, Error>(())
    })?;
    return Ok(relevant_interfaces);
}

fn find_relevant(cfgs: &Configs) -> Result<Vec<(String, WifiInterface, WifiDevice)>, Error> {
    let devices = wifi_devices(cfgs)?;
    let mut relevant_interfaces = Vec::<(String, WifiInterface, WifiDevice)>::new();
    cfgs["wireless"].try_each(|name, iface: WifiInterface| {
        if iface.mode != WifiMode::AP {
            return Ok(());
        }
        let Some(device) = devices.get(&*iface.device) else {
            return Ok(());
        };
        let name = name
            .ok_or_else(|| {
                Error::new(
                    eyre!("unnamed wireless interface"),
                    ErrorKind::UnnamedWirelessInterface,
                )
            })?
            .to_string();
        relevant_interfaces.push((name, iface, device.clone()));
        Ok::<_, Error>(())
    })?;
    return Ok(relevant_interfaces);
}

#[instrument(skip_all)]
pub async fn get<C: CtrlContext>(ctx: C) -> Result<Wifi, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(
        ctx.uci_root(),
        &arena,
        &["wireless", "startwrt", "network", "firewall"],
    )
    .await?;
    let effectful = ctx.effectful();
    let mut wifi = get_config(ctx, &cfgs)?;
    if effectful {
        let channels = tokio::time::timeout(OPERATING_CHANNELS_TIMEOUT, operating_channels())
            .await
            .unwrap_or_default();
        attach_operating_channels(&mut wifi, &channels);
    }
    Ok(wifi)
}

const OPERATING_CHANNELS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The channel each access point is on, by wifi-iface section.
async fn operating_channels() -> BTreeMap<String, u32> {
    let mut channels = BTreeMap::new();
    for (section, ifname) in created_interfaces(wireless_status().await.unwrap_or_default()) {
        if let Some(channel) = hostapd_status(&ifname)
            .await
            .and_then(|status| status.operating_channel())
        {
            channels.insert(section, channel);
        }
    }
    channels
}

fn attach_operating_channels(wifi: &mut Wifi, channels: &BTreeMap<String, u32>) {
    for (name, radio) in &mut wifi.radios {
        radio.operating_channel = channels.get(name).copied();
    }
}

/// Each interface netifd has created, as its wifi-iface section and ifname.
fn created_interfaces(radios: BTreeMap<String, RadioStatus>) -> Vec<(String, String)> {
    radios
        .into_values()
        .flat_map(|radio| radio.interfaces)
        .filter_map(|iface| Some((iface.section?, iface.ifname?)))
        .collect()
}

/// hostapd's `get_status` for an access point it runs.
#[derive(Debug, Deserialize)]
struct HostapdStatus {
    status: String,
    channel: u32,
}

impl HostapdStatus {
    fn operating_channel(&self) -> Option<u32> {
        (self.status == "ENABLED" && self.channel > 0).then_some(self.channel)
    }
}

/// `None` when hostapd runs no such interface or does not answer within a second.
async fn hostapd_status(ifname: &str) -> Option<HostapdStatus> {
    let out = tokio::process::Command::new("ubus")
        .args([
            "-t",
            "1",
            "call",
            &format!("hostapd.{ifname}"),
            "get_status",
        ])
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

fn get_config(ctx: impl CtrlContext, cfgs: &Configs) -> Result<Wifi, Error> {
    if !has_radio(cfgs) {
        return Ok(Wifi {
            ssid: String::new(),
            broadcast_separately: false,
            country: None,
            radios: BTreeMap::new(),
            passwords: BTreeSet::new(),
        });
    }
    let lookup = profiles::Lookup::parse(ctx.clone(), cfgs)?;
    let relevant_interfaces = find_relevant(cfgs)?;
    let Some(first_interface) = relevant_interfaces.first() else {
        return Err(Error::new(
            eyre!("corrupted WiFi configuration"),
            ErrorKind::CorruptedWifi,
        ));
    };
    let mut passwords = BTreeSet::new();
    cfgs["wireless"].try_each(|_, station: WifiStation| {
        if let Some(iface) = &station.iface {
            if !relevant_interfaces.iter().any(|(n, _, _)| n == iface) {
                return Ok(());
            }
        }
        let profile = station.vid.and_then(|vid| lookup.from_vlan(vid)).cloned();
        let label = station.label.filter(|l| !l.is_empty()).unwrap_or_else(|| {
            profile
                .as_ref()
                .map(|p| p.fullname.clone())
                .unwrap_or_default()
        });
        passwords.insert(Password {
            label,
            profile,
            password: station.key,
        });
        Ok::<_, Error>(())
    })?;
    let mut radios = BTreeMap::new();
    for (name, iface, device) in &relevant_interfaces {
        radios.insert(
            name.clone(),
            WifiRadio {
                band: device.band.clone(),
                channel: device.channel.to_string(),
                width: device_width(device),
                enabled: !device.disabled,
                broadcast: !device.disabled && !iface.hidden,
                operating_channel: None,
            },
        );
        if iface.dynamic_vlan != WifiDynamicVlan::REQUIRED {
            if let Some(key) = &iface.key {
                if !passwords.iter().any(|p| p.profile.is_none()) {
                    passwords.insert(Password {
                        label: "Default".to_string(),
                        profile: None,
                        password: key.clone(),
                    });
                }
            }
        }
    }
    let all_ssids_match = relevant_interfaces
        .iter()
        .all(|(_, iface, _)| iface.ssid == first_interface.1.ssid);
    let broadcast_separately = !all_ssids_match;
    // Use the 2.4GHz radio's SSID as the base name, falling back to first
    let ssid = relevant_interfaces
        .iter()
        .find(|(_, _, dev)| dev.band == "2g")
        .map(|(_, iface, _)| iface.ssid.clone())
        .unwrap_or_else(|| first_interface.1.ssid.clone());

    Ok(Wifi {
        ssid,
        broadcast_separately,
        country: relevant_interfaces
            .iter()
            .find_map(|(_, _, dev)| dev.country.clone()),
        radios,
        passwords,
    })
}

/// If the request introduces the first admin password and every radio in the
/// request is disabled, flip them all to enabled and broadcasting. Setting an
/// admin password unambiguously expresses intent to bring up a discoverable
/// AP; without this, factory `disabled='1'` and `hidden='1'` on the wireless
/// sections would persist (the `restore_wifi_if_needed` boot path leaves them
/// as-is when EEPROM tag 0x2F is unprovisioned, and `wifi.get` then reports
/// `broadcast: false` because of the `disabled` bit, so the form round-trip
/// echoes both values back as false). The password would be written but no
/// SSID would broadcast. Only fires on the first add — once any AP iface has
/// a key, subsequent edits respect explicit radio + broadcast toggles.
fn auto_enable_radios_on_first_admin_password(
    wifi: &mut Wifi,
    cfgs: &Configs,
) -> Result<bool, Error> {
    let new_has_admin = wifi.passwords.iter().any(|p| p.profile.is_none());
    if !new_has_admin {
        return Ok(false);
    }

    let mut prev_has_admin = false;
    cfgs["wireless"].try_each(|_, iface: WifiInterface| {
        if iface.mode == WifiMode::AP && iface.key.is_some() {
            prev_has_admin = true;
        }
        Ok::<_, Error>(())
    })?;
    if prev_has_admin {
        return Ok(false);
    }

    if wifi.radios.is_empty() || wifi.radios.values().any(|r| r.enabled) {
        return Ok(false);
    }

    for r in wifi.radios.values_mut() {
        r.enabled = true;
        r.broadcast = true;
    }
    Ok(true)
}

/// Determines whether a full wifi restart or PSK-only reload is needed.
fn set_config(
    _ctx: &impl CtrlContext,
    cfgs: &mut Configs,
    wifi: &Wifi,
    _lookup: &profiles::Lookup,
) -> Result<WifiRestart, Error> {
    let first_admin_password = wifi.passwords.iter().find(|p| p.profile.is_none());

    let relevant_interfaces = find_relevant_with_radios(cfgs, &wifi.radios)?;
    let mut iface_config_changed = false;
    for s in &mut cfgs["wireless"].sections {
        if let Some(mut device) = s.get_typed::<WifiDevice>()? {
            let name = s.name().ok_or_else(|| {
                Error::new(
                    eyre!("unnamed wireless device"),
                    ErrorKind::UnnamedWirelessDevice,
                )
            })?;
            for (_, rel_iface, _, rel_radio) in &relevant_interfaces {
                if rel_iface.device == name {
                    let new_disabled = !rel_radio.enabled;
                    let new_channel = parse_channel(&rel_radio.channel);
                    let new_htmode = htmode_for_width(&device, rel_radio.width)?;
                    if device.disabled != new_disabled
                        || device.channel != new_channel
                        || device.htmode != new_htmode
                        || device.band != rel_radio.band
                        || device.country != wifi.country
                        || device.acs_exclude_dfs != Some(true)
                    {
                        iface_config_changed = true;
                    }
                    device.disabled = new_disabled;
                    device.band = rel_radio.band.clone();
                    device.channel = new_channel;
                    device.htmode = new_htmode;
                    device.country = wifi.country.clone();
                    device.acs_exclude_dfs = Some(true);
                    s.set(&device)?;
                    if fit_default_channel_list(s, &device.band) {
                        iface_config_changed = true;
                    }
                    break;
                }
            }
        }
        if let Some(mut iface) = s.get_typed::<WifiInterface>()? {
            let name = s.name().ok_or_else(|| {
                Error::new(
                    eyre!("unnamed wireless interface"),
                    ErrorKind::UnnamedWirelessInterface,
                )
            })?;
            for (rel_name, _, rel_device, rel_radio) in &relevant_interfaces {
                if rel_name == &*name {
                    let new_ssid = if wifi.broadcast_separately && rel_device.band == "5g" {
                        format!("{}-5G", wifi.ssid)
                    } else {
                        wifi.ssid.clone()
                    };
                    let new_hidden = !rel_radio.broadcast;
                    let (new_key, new_dynamic_vlan) = if let Some(key) = first_admin_password {
                        (Some(key.password.clone()), WifiDynamicVlan::ALLOWED)
                    } else {
                        (None, WifiDynamicVlan::REQUIRED)
                    };
                    if iface.ssid != new_ssid
                        || iface.hidden != new_hidden
                        || iface.encryption != "psk2"
                        || iface.key != new_key
                        || iface.dynamic_vlan != new_dynamic_vlan
                    {
                        iface_config_changed = true;
                    }
                    iface.encryption = "psk2".into();
                    iface.ssid = new_ssid;
                    iface.key = new_key;
                    iface.dynamic_vlan = new_dynamic_vlan;
                    iface.hidden = new_hidden;
                    s.set(&iface)?;
                    break;
                }
            }
        }
    }

    cfgs["wireless"].sections.retain(|s| {
        if let Ok(station) = s.get::<WifiStation>() {
            if let Some(iface) = &station.iface {
                if !relevant_interfaces.iter().any(|(n, _, _, _)| n == iface) {
                    return true;
                }
            }
            return false;
        }
        // wifi-vlan sections are managed by profiles — don't remove them here
        true
    });

    for psswd in wifi.passwords.iter().filter(|p| p.profile.is_none()) {
        for (niface, _, _, _) in &relevant_interfaces {
            cfgs["wireless"].append(
                &WifiStation {
                    key: psswd.password.clone(),
                    vid: None,
                    iface: Some(niface.clone()),
                    label: Some(psswd.label.clone()),
                },
                None,
            )?;
        }
    }
    for psswd in &wifi.passwords {
        let Some(profile) = &psswd.profile else {
            // admin passwords are handled above
            continue;
        };
        for (niface, _, _, _) in &relevant_interfaces {
            cfgs["wireless"].append(
                &WifiStation {
                    key: psswd.password.clone(),
                    vid: Some(profile.vlan_tag),
                    iface: Some(niface.clone()),
                    label: Some(psswd.label.clone()),
                },
                None,
            )?;
        }
    }

    // Fallback: create missing wifi-vlans (e.g., profile created before this code existed)
    let mut existing_wifi_vlans: BTreeSet<(u16, String)> = cfgs["wireless"]
        .sections
        .iter()
        .filter_map(|s| {
            let vlan = s.get::<WifiVlan>().ok()?;
            Some((vlan.vid, vlan.iface?.clone()))
        })
        .collect();

    let bridge_vlan_tags: BTreeSet<u16> = cfgs["network"]
        .sections
        .iter()
        .filter_map(|s| s.get::<NetworkBridgeVlan>().ok().map(|v| v.vlan))
        .collect();

    let mut vlans_created = false;
    for psswd in &wifi.passwords {
        let Some(profile) = &psswd.profile else {
            continue;
        };
        if !bridge_vlan_tags.contains(&profile.vlan_tag) {
            continue;
        }
        for (niface, _, _, _) in &relevant_interfaces {
            let key = (profile.vlan_tag, niface.clone());
            if existing_wifi_vlans.insert(key) {
                append_profile_vlan(
                    &mut cfgs["wireless"],
                    niface,
                    &profile.interface,
                    profile.vlan_tag,
                )?;
                vlans_created = true;
            }
        }
    }

    if vlans_created || iface_config_changed {
        Ok(WifiRestart::Full)
    } else {
        Ok(WifiRestart::PskOnly)
    }
}

/// Wi-Fi devices on a profile that loses its last password, with the settings
/// they keep for it.
async fn wifi_devices_leaving_profile<C: CtrlContext>(
    ctx: &C,
    wifi: &Wifi<ProfileIdOpt>,
) -> Result<Vec<crate::published_ports::DeviceLeavingProfile>, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(
        ctx.uci_root(),
        &arena,
        &["wireless", "startwrt", "network", "firewall", "dhcp"],
    )
    .await?;
    let old_profiles: HashSet<String> = get_config(ctx.clone(), &cfgs)
        .ok()
        .map(|w| {
            w.passwords
                .iter()
                .filter_map(|p| p.profile.as_ref().map(|pr| pr.fullname.clone()))
                .collect()
        })
        .unwrap_or_default();
    let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs)?;
    let mut new_profiles: HashSet<String> = HashSet::new();
    for p in &wifi.passwords {
        if let Some(pr) = &p.profile {
            new_profiles.insert(lookup.resolve(pr)?.fullname.clone());
        }
    }
    let vacated: HashSet<String> = old_profiles.difference(&new_profiles).cloned().collect();
    if vacated.is_empty() {
        return Ok(Vec::new());
    }
    let devices = crate::devices::list(crate::ServerContext::default())
        .await
        .unwrap_or_default();
    let names: HashMap<String, String> = devices
        .iter()
        .filter_map(|d| Some((d.mac.as_ref()?.to_uppercase(), d.name.clone())))
        .collect();
    let leaving: HashMap<String, String> = devices
        .iter()
        .filter(|d| {
            d.connection
                .as_deref()
                .is_some_and(|c| c.starts_with("Wi-Fi"))
        })
        .filter_map(|d| {
            let profile = d.security_profile.clone().filter(|p| vacated.contains(p))?;
            Some((d.mac.as_ref()?.to_uppercase(), profile))
        })
        .collect();
    Ok(crate::published_ports::devices_leaving_profile(
        &cfgs, &lookup, &leaving, &names,
    ))
}

#[instrument(skip_all)]
pub async fn set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<WifiSetRequest>,
) -> Result<WifiSetResult, Error> {
    let WifiSetRequest { wifi, preview } = req;

    require_radio(radio_configured(&ctx.uci_root()).await?)?;

    if let Some(country) = &wifi.country {
        let known = if ctx.effectful() {
            regdb_countries(&tokio::fs::read(REGULATORY_DB).await?)?.contains(country)
        } else {
            country.len() == 2 && country.bytes().all(|b| b.is_ascii_uppercase())
        };
        if !known {
            crate::activity::log(
                "wifi",
                "updated",
                false,
                "Failed to update WiFi: unknown country code",
                Some("InvalidValue"),
            );
            return Err(Error::new(
                eyre!("unknown regulatory country: {country}"),
                ErrorKind::InvalidValue,
            ));
        }
    }

    let leaving_profile = if preview && ctx.effectful() {
        wifi_devices_leaving_profile(&ctx, &wifi).await?
    } else {
        Vec::new()
    };

    let bands = if ctx.effectful() {
        Some(band_channels(&iw_channels().await?))
    } else {
        None
    };

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall", "dhcp"],
        )
        .await?;
        require_radio(has_radio(&cfgs))?;
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs)?;
        let country_changed = find_relevant(&cfgs)?
            .iter()
            .any(|(_, _, dev)| dev.country != wifi.country);
        let mut wifi = Wifi {
            ssid: wifi.ssid.clone(),
            broadcast_separately: wifi.broadcast_separately,
            country: wifi.country.clone(),
            radios: wifi.radios.clone(),
            passwords: wifi
                .passwords
                .iter()
                .map(|pass| {
                    Ok(Password {
                        label: pass.label.clone(),
                        profile: match &pass.profile {
                            Some(p) => Some(lookup.resolve(p)?.clone()),
                            None => None,
                        },
                        password: pass.password.clone(),
                    })
                })
                .collect::<Result<_, Error>>()?,
        };
        let mut seen_passwords = std::collections::HashSet::new();
        let mut seen_labels = std::collections::HashSet::new();
        for pass in &wifi.passwords {
            if pass.password.len() < MIN_PSK_LEN {
                crate::activity::log(
                    "wifi",
                    "updated",
                    false,
                    "Failed to update WiFi: password too short",
                    Some("InvalidValue"),
                );
                return Err(Error::new(
                    eyre!("WiFi password must be at least {MIN_PSK_LEN} characters"),
                    ErrorKind::InvalidValue,
                ));
            }
            if pass.password.len() > MAX_PSK_LEN {
                crate::activity::log(
                    "wifi",
                    "updated",
                    false,
                    "Failed to update WiFi: password too long",
                    Some("InvalidValue"),
                );
                return Err(Error::new(
                    eyre!("WiFi password must be at most {MAX_PSK_LEN} characters"),
                    ErrorKind::InvalidValue,
                ));
            }
            if !seen_passwords.insert(&pass.password) {
                crate::activity::log(
                    "wifi",
                    "updated",
                    false,
                    "Failed to update WiFi: duplicate password",
                    Some("DuplicatePassword"),
                );
                return Err(Error::new(
                    eyre!("duplicate WiFi password"),
                    ErrorKind::DuplicatePassword,
                ));
            }
            if !pass.label.is_empty() && !seen_labels.insert(&pass.label) {
                crate::activity::log(
                    "wifi",
                    "updated",
                    false,
                    "Failed to update WiFi: duplicate password label",
                    Some("DuplicatePasswordLabel"),
                );
                return Err(Error::new(
                    eyre!("duplicate WiFi password label"),
                    ErrorKind::DuplicatePasswordLabel,
                ));
            }
        }
        let auto_enabled_radios = auto_enable_radios_on_first_admin_password(&mut wifi, &cfgs)?;
        let width_check = if country_changed {
            check_country_change_widths(&cfgs, &wifi.radios)
        } else if let Some(bands) = &bands {
            check_channels(&cfgs, &wifi.radios, bands)
        } else {
            Ok(())
        };
        if let Err(err) = width_check {
            crate::activity::log(
                "wifi",
                "updated",
                false,
                "Failed to update WiFi: channel width unavailable",
                Some("InvalidValue"),
            );
            return Err(err);
        }
        let restart = set_config(&ctx, &mut cfgs, &wifi, &lookup).inspect_err(|err| {
            crate::activity::log(
                "wifi",
                "updated",
                false,
                "Failed to update WiFi settings",
                Some(&err.to_string()),
            );
        })?;
        if preview {
            return Ok(WifiSetResult { leaving_profile });
        }
        let dump_result = dump_all(ctx.uci_root(), cfgs).await;
        drop(arena);
        match dump_result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "wifi",
                    "updated",
                    false,
                    "Failed to write WiFi config",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                if auto_enabled_radios {
                    crate::activity::log(
                        "wifi",
                        "auto-enabled-radios",
                        true,
                        "Auto-enabled radios for first admin password",
                        None,
                    );
                }
                if ctx.effectful() {
                    if country_changed {
                        // Blackouts defer Wi-Fi reloads, not regulatory-domain changes.
                        crate::run_quiet_async(tokio::process::Command::new("iw").args([
                            "reg",
                            "set",
                            wifi.country.as_deref().unwrap_or("00"),
                        ]))
                        .await
                        .map_err(|e| Error::new(eyre!("iw reg set: {e}"), ErrorKind::Network))?;
                    }
                    reload_wifi(
                        ctx.uci_root(),
                        match restart {
                            WifiRestart::Full => WifiReload::Restart,
                            WifiRestart::PskOnly => WifiReload::Reload,
                        },
                    )
                    .await?;
                    if country_changed {
                        await_regdomain(wifi.country.as_deref().unwrap_or("00")).await;
                        if let Err(e) = heal_channels(ctx.uci_root()).await {
                            tracing::error!("WiFi channel repair failed: {e}");
                        }
                    }
                }
                match restart {
                    WifiRestart::Full => {
                        crate::activity::log(
                            "wifi",
                            "updated",
                            true,
                            &format!("Updated WiFi settings (SSID: '{}')", wifi.ssid),
                            None,
                        );
                    }
                    WifiRestart::PskOnly => {
                        crate::activity::log(
                            "wifi",
                            "passwords-updated",
                            true,
                            "Updated WiFi passwords (PSK hot-reload)",
                            None,
                        );
                    }
                }
                return Ok(WifiSetResult::default());
            }
        }
    }
}

#[instrument(skip_all)]
pub async fn edit<C: CtrlContext + Clone>(ctx: C) -> Result<(), Error> {
    let current_wifi = get(ctx.clone()).await?;
    let current_wifi = Wifi {
        ssid: current_wifi.ssid,
        broadcast_separately: current_wifi.broadcast_separately,
        country: current_wifi.country,
        radios: current_wifi.radios.clone(),
        passwords: current_wifi
            .passwords
            .into_iter()
            .map(|pass| Password {
                label: pass.label,
                profile: pass.profile.map(Into::into),
                password: pass.password,
            })
            .collect(),
    };
    let modified_wifi = crate::utils::edit_in_editor(&current_wifi)?;
    set(
        ctx,
        DeserializeStdin(WifiSetRequest {
            wifi: modified_wifi,
            preview: false,
        }),
    )
    .await
    .map(|_| ())
}

const BLACKOUT_TAG: &str = "# start-wrt-wifi-blackout";
const CRONTAB_PATH: &str = "/etc/crontabs/root";

fn crontab_path(ctx: &impl CtrlContext) -> PathBuf {
    if ctx.effectful() {
        PathBuf::from(CRONTAB_PATH)
    } else {
        ctx.uci_root().join("crontab_root")
    }
}

fn parse_hhmm(s: &str) -> Result<(u32, u32), Error> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 2 {
        return Err(Error::new(
            eyre!("invalid time format: {s:?}"),
            ErrorKind::InvalidValue,
        ));
    }
    let h: u32 = parts[0]
        .parse()
        .map_err(|_| Error::new(eyre!("invalid hour: {}", parts[0]), ErrorKind::InvalidValue))?;
    let m: u32 = parts[1].parse().map_err(|_| {
        Error::new(
            eyre!("invalid minute: {}", parts[1]),
            ErrorKind::InvalidValue,
        )
    })?;
    Ok((h, m))
}

/// Render a weekday mask as a cron day-of-week field (e.g. "1,2,3"). 0 = Sunday.
/// Shared by WiFi blackout and profile WAN schedules.
pub(crate) fn days_to_cron(days: &[bool; 7]) -> String {
    days.iter()
        .enumerate()
        .filter(|(_, &on)| on)
        .map(|(i, _)| i.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// Shift each set weekday forward by one. Saturday (6) wraps to Sunday (0) via
/// mod 7. Used for the closing edge of a window that crosses midnight: the
/// unblock event belongs to the day *after* the block event. Shared by WiFi
/// blackout and profile WAN schedules.
pub(crate) fn shift_days_forward(days: &[bool; 7]) -> [bool; 7] {
    let mut out = [false; 7];
    for (i, &on) in days.iter().enumerate() {
        if on {
            out[(i + 1) % 7] = true;
        }
    }
    out
}

/// True if any two scheduled windows occupy overlapping time on the weekly
/// timeline. Each tuple is (start_min, end_min, days[Sun..Sat]); end < start
/// denotes a window crossing midnight into the following day, and end == start
/// denotes a full 24-hour window (start..start+24h). Shared by WiFi blackout and
/// profile WAN schedules.
pub(crate) fn windows_overlap(windows: &[(u32, u32, [bool; 7])]) -> bool {
    const WEEK: i64 = 7 * 24 * 60;
    // Expand every (window, day) into half-open minute segments, splitting any
    // that cross the week boundary so all live in [0, WEEK).
    let mut segs: Vec<(i64, i64)> = Vec::new();
    for &(start, end, days) in windows {
        for (d, &on) in days.iter().enumerate() {
            if !on {
                continue;
            }
            let base = d as i64 * 24 * 60;
            let s = base + start as i64;
            let e = base
                + if end <= start {
                    end as i64 + 24 * 60
                } else {
                    end as i64
                };
            if e <= WEEK {
                segs.push((s, e));
            } else {
                segs.push((s, WEEK));
                segs.push((0, e - WEEK));
            }
        }
    }
    for i in 0..segs.len() {
        for j in (i + 1)..segs.len() {
            let (a1, b1) = segs[i];
            let (a2, b2) = segs[j];
            if a1 < b2 && a2 < b1 {
                return true;
            }
        }
    }
    false
}

/// Project windows into deconflicted "down"/"up" cron edges keyed by minute of
/// day. The down edge fires at `start_min` on the window's weekday mask; the up
/// edge fires at `end_min` on the mask shifted forward one day when
/// `start_min >= end_min` (the window wraps past midnight, or is a full-24h
/// window where start == end). Where a down and an up edge coincide at the SAME
/// minute-of-day AND weekday, both bits are dropped (annihilated) so the
/// resource stays continuously blocked across adjacent/consecutive windows with
/// no same-tick cron race. Callers must reject overlapping windows first
/// (`windows_overlap`), which guarantees at most one down and one up bit per
/// (minute, weekday). All-false masks are omitted from the returned maps.
/// Shared by WiFi blackout and profile WAN schedules.
pub(crate) fn deconflict_edges(
    windows: &[(u32, u32, [bool; 7])],
) -> (BTreeMap<u32, [bool; 7]>, BTreeMap<u32, [bool; 7]>) {
    let mut downs: BTreeMap<u32, [bool; 7]> = BTreeMap::new();
    let mut ups: BTreeMap<u32, [bool; 7]> = BTreeMap::new();

    // Accumulate raw edges, OR-ing weekday bits per minute. (Overlap rejection
    // upstream means two windows can't actually share a weekday bit at the same
    // minute, but OR-ing is the correct merge regardless.)
    for &(start, end, days) in windows {
        if days.iter().any(|&b| b) {
            let e = downs.entry(start).or_insert([false; 7]);
            for d in 0..7 {
                e[d] |= days[d];
            }
        }
        let up_days = if start >= end {
            shift_days_forward(&days)
        } else {
            days
        };
        if up_days.iter().any(|&b| b) {
            let e = ups.entry(end).or_insert([false; 7]);
            for d in 0..7 {
                e[d] |= up_days[d];
            }
        }
    }

    // Annihilate coincident down+up weekday bits per minute-of-day.
    let minutes: Vec<u32> = downs.keys().chain(ups.keys()).copied().collect();
    for m in minutes {
        let dmask = downs.get(&m).copied().unwrap_or([false; 7]);
        let umask = ups.get(&m).copied().unwrap_or([false; 7]);
        let conflict: [bool; 7] = std::array::from_fn(|d| dmask[d] && umask[d]);
        if conflict.iter().any(|&b| b) {
            set_or_remove(
                &mut downs,
                m,
                std::array::from_fn(|d| dmask[d] && !conflict[d]),
            );
            set_or_remove(
                &mut ups,
                m,
                std::array::from_fn(|d| umask[d] && !conflict[d]),
            );
        }
    }
    (downs, ups)
}

fn set_or_remove(map: &mut BTreeMap<u32, [bool; 7]>, m: u32, mask: [bool; 7]) {
    if mask.iter().any(|&b| b) {
        map.insert(m, mask);
    } else {
        map.remove(&m);
    }
}

/// True if the windows tile the entire week with no gap, leaving no cron edges to
/// drive the schedule. Zero surviving edges (after deconfliction) plus at least
/// one active day means full coverage: any genuine gap leaves a covered→uncovered
/// transition, i.e. a surviving edge. Shared by WiFi blackout and profile WAN
/// schedules — rejected up front since an edgeless schedule can't be executed by
/// cron alone. Callers must reject overlaps first.
pub(crate) fn covers_full_week(windows: &[(u32, u32, [bool; 7])]) -> bool {
    let (downs, ups) = deconflict_edges(windows);
    downs.is_empty() && ups.is_empty() && windows.iter().any(|(_, _, d)| d.iter().any(|&b| b))
}

/// Serialize schedule windows to the UCI "start|end|days" list form (days encoded
/// as comma-joined indices 0=Sun..6=Sat). Shared by WiFi blackout and profile WAN
/// schedules.
pub(crate) fn serialize_windows<'a>(
    windows: impl IntoIterator<Item = (&'a str, &'a str, &'a [bool; 7])>,
) -> Vec<String> {
    windows
        .into_iter()
        .map(|(start, end, days)| format!("{}|{}|{}", start, end, days_to_cron(days)))
        .collect()
}

/// Parse the UCI "start|end|days" list form into (start_time, end_time, days)
/// tuples; malformed entries are skipped. Shared by WiFi blackout and profile WAN
/// schedules.
pub(crate) fn parse_windows(raw: &[String]) -> Vec<(String, String, [bool; 7])> {
    raw.iter()
        .filter_map(|s| {
            let parts: Vec<&str> = s.splitn(3, '|').collect();
            if parts.len() != 3 {
                tracing::warn!("schedule: dropping malformed window entry {s:?}");
                return None;
            }
            let mut days = [false; 7];
            if !parts[2].is_empty() {
                for d in parts[2].split(',') {
                    if let Ok(n) = d.parse::<usize>() {
                        if n < 7 {
                            days[n] = true;
                        }
                    }
                }
            }
            Some((parts[0].to_string(), parts[1].to_string(), days))
        })
        .collect()
}

/// Convert parsed ("HH:MM", "HH:MM", days) windows to (start_min, end_min, days)
/// minute tuples for the cron projection, dropping (with a warning) any whose
/// times don't parse. Shared by the WiFi blackout and profile WAN-schedule cron
/// regenerators.
pub(crate) fn windows_to_minutes(
    windows: &[(String, String, [bool; 7])],
) -> Vec<(u32, u32, [bool; 7])> {
    windows
        .iter()
        .filter_map(
            |(start, end, days)| match (parse_hhmm(start), parse_hhmm(end)) {
                (Ok((sh, sm)), Ok((eh, em))) => Some((sh * 60 + sm, eh * 60 + em, *days)),
                _ => {
                    tracing::warn!(
                        "schedule: dropping window with unparseable time(s) {start:?}..{end:?}"
                    );
                    None
                }
            },
        )
        .collect()
}

/// Read the raw "start|end|days" entries from the singleton `wifi_blackout`
/// section in the `startwrt` UCI config (the canonical store).
async fn read_blackout_windows(uci_root: impl AsRef<Path>) -> Result<Vec<String>, Error> {
    let bytes = uciedit::read_all(uci_root, &["startwrt"]).await?;
    let arena = Arena::new();
    let cfgs = bytes.parse(&arena)?;
    let mut raw = Vec::new();
    cfgs["startwrt"].try_each(|name, b: UciWifiBlackout| {
        if name == Some("blackout") {
            raw = b.windows;
        }
        Ok::<_, Error>(())
    })?;
    Ok(raw)
}

#[instrument(skip_all)]
pub async fn blackout_get<C: CtrlContext>(ctx: C) -> Result<Vec<BlackoutWindow>, Error> {
    let raw = read_blackout_windows(ctx.uci_root()).await?;
    Ok(parse_windows(&raw)
        .into_iter()
        .map(|(start_time, end_time, days)| BlackoutWindow {
            start_time,
            end_time,
            days,
        })
        .collect())
}

#[instrument(skip_all)]
pub async fn blackout_set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<BlackoutSetRequest>,
) -> Result<BlackoutSetResult, Error> {
    let BlackoutSetRequest {
        windows: input,
        confirm_immediate_blackout: confirm,
    } = req;

    // Validate before persisting. Equal start/end denotes a full 24-hour window
    // (not an error); overlapping windows and full-week-no-gap coverage are
    // rejected.
    let parsed: Vec<(u32, u32, [bool; 7])> = input
        .windows
        .iter()
        .map(|w| {
            let (sh, sm) = parse_hhmm(&w.start_time)?;
            let (eh, em) = parse_hhmm(&w.end_time)?;
            Ok::<_, Error>((sh * 60 + sm, eh * 60 + em, w.days))
        })
        .collect::<Result<_, _>>()?;
    if windows_overlap(&parsed) {
        return Err(Error::new(
            eyre!("blackout windows overlap"),
            ErrorKind::InvalidValue,
        ));
    }
    if covers_full_week(&parsed) {
        return Err(Error::new(
            eyre!("blackout schedule covers the entire week with no gap; disable WiFi directly instead"),
            ErrorKind::InvalidValue,
        ));
    }

    // Persist windows to UCI (the source of truth); the crontab is regenerated
    // from it below.
    let serialized = serialize_windows(
        input
            .windows
            .iter()
            .map(|w| (w.start_time.as_str(), w.end_time.as_str(), &w.days)),
    );

    if ctx.effectful() && !confirm {
        // Dry run: reports whether saving turns Wi-Fi off now and applies nothing.
        let (day, minute) = crate::profiles::chrono_now().await;
        let radios_up = wireless_status()
            .await
            .map_or(true, |radios| any_radio_on(&radios));
        return Ok(BlackoutSetResult {
            pending_immediate_blackout: radios_up
                && windows_contain_now(&parse_windows(&serialized), day, minute),
        });
    }

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt"]).await?;

        let mut found = false;
        for section in &mut cfgs["startwrt"].sections {
            if section.name().as_deref() == Some("blackout") {
                if section.get_typed::<UciWifiBlackout>()?.is_some() {
                    section.set(&UciWifiBlackout {
                        windows: serialized.clone(),
                    })?;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            cfgs["startwrt"].append(
                &UciWifiBlackout {
                    windows: serialized.clone(),
                },
                Some("blackout"),
            )?;
        }

        match dump_all(ctx.uci_root(), cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "wifi",
                    "blackout-updated",
                    false,
                    "Failed to write blackout schedule",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => break,
        }
    }

    regenerate_blackout_crontab(&ctx).await?;

    if ctx.effectful() {
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/cron").arg("restart"))
            .await
            .map_err(|e| Error::new(eyre!("restarting cron: {e}"), ErrorKind::Filesystem))?;
        apply_blackout(ctx.uci_root()).await?;
    }

    crate::activity::log(
        "wifi",
        "blackout-updated",
        true,
        "Updated WiFi blackout schedule",
        None,
    );
    Ok(BlackoutSetResult::default())
}

/// Cron's entry point at each window boundary.
#[instrument(skip_all)]
pub async fn blackout_apply<C: CtrlContext>(ctx: C) -> Result<(), Error> {
    if ctx.effectful() {
        apply_blackout(ctx.uci_root()).await?;
    }
    Ok(())
}

/// Regenerate the WiFi-blackout crontab lines from the UCI store. Pure projection
/// (UCI → cron): strips old `BLACKOUT_TAG` lines, then emits a `blackout-apply`
/// line at every deconflicted window boundary.
pub(crate) async fn regenerate_blackout_crontab(ctx: &impl CtrlContext) -> Result<(), Error> {
    let path = crontab_path(ctx);
    let content = tokio::fs::read_to_string(&path).await.unwrap_or_default();

    let filtered: Vec<&str> = content
        .lines()
        .filter(|l| !l.contains(BLACKOUT_TAG))
        .collect();
    let mut new_content = filtered.join("\n");
    if !new_content.is_empty() && !new_content.ends_with('\n') {
        new_content.push('\n');
    }

    let raw = read_blackout_windows(ctx.uci_root()).await?;
    let windows = windows_to_minutes(&parse_windows(&raw));

    let (downs, ups) = deconflict_edges(&windows);
    for (&min, mask) in downs.iter().chain(&ups) {
        new_content.push_str(&format!(
            "{} {} * * {} {BLACKOUT_APPLY} {BLACKOUT_TAG}\n",
            min % 60,
            min / 60,
            days_to_cron(mask),
        ));
    }

    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&path, &new_content).await?;
    Ok(())
}

const BLACKOUT_APPLY: &str = "/usr/bin/startwrt-cli wifi blackout-apply";

const RADIO_LOCK_PATH: &str = "/var/lock/startwrt-wifi.lock";

/// Serializes radio commands across the daemon and the CLI cron runs. Never
/// taken while already held.
async fn lock_radios() -> Result<fd_lock_rs::FdLock<std::fs::File>, Error> {
    tokio::task::spawn_blocking(|| {
        if let Some(dir) = Path::new(RADIO_LOCK_PATH).parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(RADIO_LOCK_PATH)?;
        fd_lock_rs::FdLock::lock(file, fd_lock_rs::LockType::Exclusive, true)
            .map_err(std::io::Error::from)
    })
    .await
    .map_err(|e| {
        Error::new(
            eyre!("radio lock task panicked: {e}"),
            ErrorKind::Incoherent,
        )
    })?
    .map_err(|e| {
        Error::new(
            eyre!("locking {RADIO_LOCK_PATH}: {e}"),
            ErrorKind::Filesystem,
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WifiReload {
    /// `wifi`: rebuilds every interface, so clients reassociate.
    Restart,
    /// `wifi reload`.
    Reload,
}

/// Applies wireless config and reconciles blackouts.
/// `wifi up` at the window end applies changes saved during a blackout. A router
/// without a radio skips the reload; an unreadable wireless config does not.
pub(crate) async fn reload_wifi(
    uci_root: impl AsRef<Path>,
    reload: WifiReload,
) -> Result<(), Error> {
    if matches!(radio_configured(uci_root.as_ref()).await, Ok(false)) {
        return Ok(());
    }
    let _lock = lock_radios().await?;
    if inside_window(uci_root.as_ref()).await? {
        apply_blackout_locked(uci_root.as_ref()).await?;
        return Ok(());
    }
    run_wifi_reload(reload).await?;
    apply_blackout_locked(uci_root.as_ref()).await?;
    Ok(())
}

async fn run_wifi_reload(reload: WifiReload) -> Result<(), Error> {
    let mut cmd = tokio::process::Command::new("wifi");
    if reload == WifiReload::Reload {
        cmd.arg("reload");
    }
    let status = crate::run_quiet_async(&mut cmd)
        .await
        .map_err(|e| Error::new(eyre!("wifi: {e}"), ErrorKind::Network))?;
    if !status.success() {
        return Err(Error::new(
            eyre!("wifi exited with {status}"),
            ErrorKind::Network,
        ));
    }
    Ok(())
}

/// Applies config to live netifd without forcing radios up.
pub(crate) async fn reload_wifi_if_netifd_ready() -> Result<(), Error> {
    let _lock = lock_radios().await?;
    if query_wireless_status()
        .await?
        .is_some_and(|radios| !radios.is_empty())
    {
        run_wifi_reload(WifiReload::Reload).await?;
    }
    Ok(())
}

/// Restarts netifd, which brings every radio up a few seconds later, then
/// reapplies the blackout state once that setup has begun.
pub(crate) async fn restart_network() {
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/network").arg("restart"))
            .await;
    let uci_root = Path::new("/etc/config");
    let applied = async {
        let _lock = lock_radios().await?;
        if inside_window(uci_root).await? {
            wait_for_radio_setup().await;
        }
        apply_blackout_locked(uci_root).await
    }
    .await;
    if let Err(e) = applied {
        tracing::warn!("blackout apply after network restart failed: {e}");
    }
}

/// Waits up to 10 s for netifd to start bringing every enabled radio up.
async fn wait_for_radio_setup() {
    for _ in 0..40 {
        if let Some(radios) = wireless_status().await {
            if radios.values().all(|r| !r.enabled() || r.up || r.pending) {
                return;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

async fn inside_window(uci_root: &Path) -> Result<bool, Error> {
    let windows = parse_windows(&read_blackout_windows(uci_root).await?);
    let (day, minute) = crate::profiles::chrono_now().await;
    Ok(windows_contain_now(&windows, day, minute))
}

/// Powers the radios down inside a blackout window and up outside every
/// window. Returns whether the current time is inside one.
pub(crate) async fn apply_blackout(uci_root: impl AsRef<Path>) -> Result<bool, Error> {
    let _lock = lock_radios().await?;
    apply_blackout_locked(uci_root.as_ref()).await
}

/// `wifi up` leaves a radio whose own config disables it down.
async fn apply_blackout_locked(uci_root: &Path) -> Result<bool, Error> {
    let inside = inside_window(uci_root).await?;
    let enabled = if inside {
        BTreeSet::new()
    } else {
        read_enabled_radios(uci_root).await?
    };
    let action = match settled_wireless_status().await {
        Some(radios) => radio_action(&radios, inside, &enabled),
        None => inside.then_some("down"),
    };
    if let Some(action) = action {
        crate::run_quiet_async(tokio::process::Command::new("wifi").arg(action))
            .await
            .map_err(|e| Error::new(eyre!("wifi {action}: {e}"), ErrorKind::Network))?;
    }
    Ok(inside)
}

async fn read_enabled_radios(uci_root: &Path) -> Result<BTreeSet<String>, Error> {
    let bytes = uciedit::read_all(uci_root, &["wireless"]).await?;
    let arena = Arena::new();
    let cfgs = bytes.parse(&arena)?;
    Ok(wifi_devices(&cfgs)?
        .into_iter()
        .filter_map(|(name, device)| (!device.disabled).then_some(name))
        .collect())
}

/// One radio of `ubus call network.wireless status`.
#[derive(Debug, Deserialize)]
struct RadioStatus {
    #[serde(default)]
    up: bool,
    /// Mid setup or teardown.
    #[serde(default)]
    pending: bool,
    /// Not a reliable record of what `wifi up` / `wifi down` last asked for.
    #[serde(default)]
    autostart: bool,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    config: RadioStatusConfig,
    #[serde(default)]
    interfaces: Vec<InterfaceStatus>,
}

#[derive(Debug, Deserialize)]
struct InterfaceStatus {
    /// The wifi-iface section.
    section: Option<String>,
    /// Absent until netifd creates the interface.
    ifname: Option<String>,
}

impl RadioStatus {
    fn enabled(&self) -> bool {
        !self.disabled && !self.config.disabled
    }
}

/// A disabled radio reports `up` while broadcasting nothing.
fn any_radio_on(radios: &BTreeMap<String, RadioStatus>) -> bool {
    radios.values().any(|r| r.enabled() && (r.up || r.pending))
}

#[derive(Debug, Default, Deserialize)]
struct RadioStatusConfig {
    #[serde(default)]
    disabled: bool,
}

/// `None` before netifd registers its wireless object.
async fn query_wireless_status() -> Result<Option<BTreeMap<String, RadioStatus>>, Error> {
    const UBUS_STATUS_NOT_FOUND: i32 = 4;

    let out = tokio::process::Command::new("ubus")
        .args(["call", "network.wireless", "status"])
        .output()
        .await
        .map_err(|e| Error::new(eyre!("wireless status: {e}"), ErrorKind::Network))?;
    match out.status.code() {
        Some(UBUS_STATUS_NOT_FOUND) => Ok(None),
        Some(0) => serde_json::from_slice(&out.stdout)
            .map(Some)
            .map_err(|e| Error::new(eyre!("wireless status: {e}"), ErrorKind::Network)),
        _ => Err(Error::new(
            eyre!("wireless status exited with {}", out.status),
            ErrorKind::Network,
        )),
    }
}

async fn wireless_status() -> Option<BTreeMap<String, RadioStatus>> {
    query_wireless_status().await.ok().flatten()
}

/// Waits up to 5 s for every radio to finish setup or teardown.
async fn settled_wireless_status() -> Option<BTreeMap<String, RadioStatus>> {
    for _ in 0..20 {
        let radios = wireless_status().await?;
        if !radios.values().any(|r| r.pending) {
            return Some(radios);
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    wireless_status().await
}

/// Enablement comes from UCI; blackout saves can leave netifd's config stale.
fn radio_action(
    radios: &BTreeMap<String, RadioStatus>,
    inside: bool,
    enabled: &BTreeSet<String>,
) -> Option<&'static str> {
    if inside {
        radios
            .values()
            .any(|r| r.up || r.pending || (r.autostart && r.enabled()))
            .then_some("down")
    } else {
        enabled
            .iter()
            .any(|name| radios.get(name).map_or(true, |r| !r.up && !r.pending))
            .then_some("up")
    }
}

/// True if `(day, minute)` falls inside any blackout window. Malformed time
/// fields never match.
fn windows_contain_now(windows: &[(String, String, [bool; 7])], day: usize, minute: u32) -> bool {
    windows.iter().any(
        |(start, end, days)| match (parse_hhmm(start), parse_hhmm(end)) {
            (Ok((sh, sm)), Ok((eh, em))) => {
                crate::profiles::window_contains(sh * 60 + sm, eh * 60 + em, days, day, minute)
            }
            _ => false,
        },
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rpc_toolkit::Context;
    use tokio::runtime::Runtime;

    use super::*;

    #[test]
    fn frequency_band_boundaries() {
        assert_eq!(frequency_band(2399), None);
        assert_eq!(frequency_band(2400), Some("2g"));
        assert_eq!(frequency_band(2499), Some("2g"));
        assert_eq!(frequency_band(2500), None);
        assert_eq!(frequency_band(4999), None);
        assert_eq!(frequency_band(5000), Some("5g"));
        assert_eq!(frequency_band(5924), Some("5g"));
        assert_eq!(frequency_band(5925), Some("6g"));
        assert_eq!(frequency_band(7199), Some("6g"));
        assert_eq!(frequency_band(7200), None);
    }

    /// Test shim: the production `set` now takes a `WifiSetRequest` and returns
    /// `WifiSetResult`; these tests predate that and pass a bare `Wifi`. Wrap it
    /// (no published-port confirmation needed — tests run non-effectfully) so the
    /// existing call sites stay unchanged.
    async fn set(ctx: TestContext, w: DeserializeStdin<Wifi<ProfileIdOpt>>) -> Result<(), Error> {
        super::set(
            ctx,
            DeserializeStdin(super::WifiSetRequest {
                wifi: w.0,
                preview: false,
            }),
        )
        .await
        .map(|_| ())
    }

    /// Build a `[bool; 7]` weekday mask from day indices (0=Sun..6=Sat).
    fn mask(days: &[usize]) -> [bool; 7] {
        let mut m = [false; 7];
        for &d in days {
            m[d] = true;
        }
        m
    }

    #[test]
    fn test_windows_contain_now_non_wrap() {
        // 09:00-17:00 on Monday (day 1) only.
        let windows = vec![("09:00".to_string(), "17:00".to_string(), mask(&[1]))];
        assert!(windows_contain_now(&windows, 1, 12 * 60)); // Mon noon: inside
        assert!(!windows_contain_now(&windows, 1, 8 * 60)); // Mon 08:00: before
        assert!(!windows_contain_now(&windows, 1, 17 * 60)); // Mon 17:00: half-open end
        assert!(!windows_contain_now(&windows, 2, 12 * 60)); // Tue: wrong day
    }

    #[test]
    fn test_windows_contain_now_overnight_wrap() {
        // 22:00-06:00 on Saturday (day 6); tail spills into Sunday (day 0).
        let windows = vec![("22:00".to_string(), "06:00".to_string(), mask(&[6]))];
        assert!(windows_contain_now(&windows, 6, 23 * 60)); // Sat 23:00: head, inside
        assert!(!windows_contain_now(&windows, 6, 21 * 60)); // Sat 21:00: before start
        assert!(windows_contain_now(&windows, 0, 2 * 60)); // Sun 02:00: tail, inside
        assert!(!windows_contain_now(&windows, 0, 6 * 60)); // Sun 06:00: half-open end
        assert!(!windows_contain_now(&windows, 0, 23 * 60)); // Sun night: not blocked
    }

    #[test]
    fn test_windows_contain_now_multiple_and_malformed() {
        let windows = vec![
            ("09:00".to_string(), "12:00".to_string(), mask(&[1])),
            ("14:00".to_string(), "18:00".to_string(), mask(&[3])),
            ("bad".to_string(), "18:00".to_string(), mask(&[5])), // skipped
        ];
        assert!(windows_contain_now(&windows, 1, 10 * 60)); // first window
        assert!(windows_contain_now(&windows, 3, 15 * 60)); // second window
        assert!(!windows_contain_now(&windows, 1, 13 * 60)); // gap between windows
        assert!(!windows_contain_now(&windows, 5, 16 * 60)); // malformed entry never matches
    }

    #[test]
    fn test_windows_contain_now_empty() {
        assert!(!windows_contain_now(&[], 3, 12 * 60));
    }

    /// Whether the windows, as stored in UCI, cover the time.
    fn inside_at(raw: &[&str], day: usize, minute: u32) -> bool {
        let raw: Vec<String> = raw.iter().map(|s| s.to_string()).collect();
        windows_contain_now(&parse_windows(&raw), day, minute)
    }

    #[test]
    fn test_blackout_action_over_midnight() {
        // Fri+Sat 22:00-06:00; Sat's tail runs into Sunday morning.
        let raw = ["22:00|06:00|5,6"];
        assert!(!inside_at(&raw, 5, 21 * 60 + 59));
        assert!(inside_at(&raw, 5, 22 * 60));
        assert!(inside_at(&raw, 6, 3 * 60)); // Fri's tail
        assert!(inside_at(&raw, 0, 5 * 60 + 59)); // Sat's tail
        assert!(!inside_at(&raw, 0, 6 * 60));
        assert!(!inside_at(&raw, 5, 3 * 60)); // Thu has no window
    }

    #[test]
    fn test_blackout_action_day_of_week() {
        let raw = ["09:00|17:00|1,3"];
        assert!(inside_at(&raw, 1, 12 * 60));
        assert!(!inside_at(&raw, 2, 12 * 60));
        assert!(inside_at(&raw, 3, 12 * 60));
        assert!(!inside_at(&raw, 0, 12 * 60));
    }

    #[test]
    fn test_blackout_action_adjacent_windows() {
        // 09:00-12:00 then 12:00-15:00 on Monday: down throughout the seam.
        let raw = ["09:00|12:00|1", "12:00|15:00|1"];
        assert!(inside_at(&raw, 1, 11 * 60 + 59));
        assert!(inside_at(&raw, 1, 12 * 60));
        assert!(inside_at(&raw, 1, 14 * 60 + 59));
        assert!(!inside_at(&raw, 1, 15 * 60));
    }

    #[test]
    fn test_blackout_action_after_removing_active_window() {
        let before = ["09:00|17:00|1", "20:00|22:00|1"];
        assert!(inside_at(&before, 1, 12 * 60));
        assert!(!inside_at(&before[1..], 1, 12 * 60));
        assert!(!inside_at(&[], 1, 12 * 60));
    }

    /// One radio of `network.wireless status`, shaped like netifd's output.
    fn radio(up: bool, pending: bool, autostart: bool, disabled: bool) -> String {
        format!(
            r#"{{
                "up": {up}, "pending": {pending}, "autostart": {autostart},
                "disabled": {disabled}, "retry_setup_failed": false,
                "config": {{ "band": "2g", "channel": "auto", "disabled": {disabled} }},
                "interfaces": [{{ "section": "default_radio0", "ifname": "phy0-ap0" }}]
            }}"#
        )
    }

    fn status(radio0: String, radio1: String) -> BTreeMap<String, RadioStatus> {
        serde_json::from_str(&format!(r#"{{"radio0": {radio0}, "radio1": {radio1}}}"#)).unwrap()
    }

    fn user_disabled() -> String {
        radio(false, false, false, true)
    }

    fn enabled_radios(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn test_radio_action_after_wifi_up() {
        let radios = status(
            radio(true, false, true, false),
            radio(true, false, true, false),
        );
        let enabled = enabled_radios(&["radio0", "radio1"]);
        assert_eq!(radio_action(&radios, true, &enabled), Some("down"));
        assert_eq!(radio_action(&radios, false, &enabled), None);
    }

    #[test]
    fn test_radio_action_up_without_autostart() {
        let radios = status(
            radio(true, false, false, false),
            radio(true, false, false, false),
        );
        let enabled = enabled_radios(&["radio0", "radio1"]);
        assert_eq!(radio_action(&radios, true, &enabled), Some("down"));
        assert_eq!(radio_action(&radios, false, &enabled), None);
    }

    #[test]
    fn test_radio_action_after_wifi_down() {
        let radios = status(
            radio(false, false, false, false),
            radio(false, false, false, false),
        );
        let enabled = enabled_radios(&["radio0", "radio1"]);
        assert_eq!(radio_action(&radios, true, &enabled), None);
        assert_eq!(radio_action(&radios, false, &enabled), Some("up"));
    }

    #[test]
    fn test_radio_action_one_radio_up() {
        let radios = status(
            radio(true, false, false, false),
            radio(false, false, false, false),
        );
        let enabled = enabled_radios(&["radio0", "radio1"]);
        assert_eq!(radio_action(&radios, true, &enabled), Some("down"));
        assert_eq!(radio_action(&radios, false, &enabled), Some("up"));
    }

    #[test]
    fn test_radio_action_mid_bring_up() {
        let radios = status(
            radio(false, true, false, false),
            radio(true, false, false, false),
        );
        let enabled = enabled_radios(&["radio0", "radio1"]);
        assert_eq!(radio_action(&radios, true, &enabled), Some("down"));
        assert_eq!(radio_action(&radios, false, &enabled), None);
    }

    #[test]
    fn test_radio_action_down_with_autostart() {
        let radios = status(
            radio(false, false, true, false),
            radio(false, false, true, false),
        );
        let enabled = enabled_radios(&["radio0", "radio1"]);
        assert_eq!(radio_action(&radios, true, &enabled), Some("down"));
        assert_eq!(radio_action(&radios, false, &enabled), Some("up"));
    }

    #[test]
    fn test_radio_action_user_disabled_radio() {
        let enabled = enabled_radios(&["radio0"]);
        let radios = status(radio(true, false, true, false), user_disabled());
        assert_eq!(radio_action(&radios, false, &enabled), None);
        let radios = status(radio(false, false, false, false), user_disabled());
        assert_eq!(radio_action(&radios, true, &enabled), None);
        assert_eq!(radio_action(&radios, false, &enabled), Some("up"));
        // `wifi up` marks a disabled radio for autostart without starting it.
        let disabled_autostart = radio(false, false, true, true);
        let radios = status(radio(false, false, false, false), disabled_autostart);
        assert_eq!(radio_action(&radios, true, &enabled), None);
    }

    #[tokio::test]
    async fn test_radio_action_uses_saved_enablement() {
        let dir = tempfile::tempdir().unwrap();
        let wireless = dir.path().join("wireless");
        tokio::fs::write(
            &wireless,
            "config wifi-device 'radio0'\n option type 'mac80211'\n option band '2g'\n option channel 'auto'\n option disabled '0'\n",
        )
        .await
        .unwrap();
        let enabled = read_enabled_radios(dir.path()).await.unwrap();
        assert_eq!(enabled, enabled_radios(&["radio0"]));
        let radios = status(user_disabled(), user_disabled());
        assert_eq!(radio_action(&radios, true, &enabled), None);
        assert_eq!(radio_action(&radios, false, &enabled), Some("up"));

        tokio::fs::write(
            &wireless,
            "config wifi-device 'radio0'\n option type 'mac80211'\n option band '2g'\n option channel 'auto'\n option disabled '1'\n",
        )
        .await
        .unwrap();
        let enabled = read_enabled_radios(dir.path()).await.unwrap();
        assert!(enabled.is_empty());
        let radios = status(radio(false, false, false, false), user_disabled());
        assert_eq!(radio_action(&radios, false, &enabled), None);
    }

    #[test]
    fn test_radio_action_new_enabled_radio() {
        let enabled = enabled_radios(&["radio0"]);
        assert_eq!(radio_action(&BTreeMap::new(), false, &enabled), Some("up"));
    }

    #[test]
    fn test_any_radio_on_ignores_disabled_radios() {
        let radios = status(
            radio(true, false, false, true),
            radio(true, false, false, true),
        );
        assert!(!any_radio_on(&radios));
        let radios = status(radio(true, false, false, false), user_disabled());
        assert!(any_radio_on(&radios));
        let radios = status(radio(false, true, false, false), user_disabled());
        assert!(any_radio_on(&radios));
        let radios = status(radio(false, false, false, false), user_disabled());
        assert!(!any_radio_on(&radios));
    }

    #[tokio::test]
    async fn test_blackout_crontab_has_no_raw_radio_commands() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        tokio::fs::write(
            dir.path().join("crontab_root"),
            "0 22 * * 6 wifi down # start-wrt-wifi-blackout\n0 3 * * * other\n",
        )
        .await
        .unwrap();

        blackout_set(
            ctx.clone(),
            blackout_request(BlackoutWindows {
                windows: vec![BlackoutWindow {
                    start_time: "09:00".to_string(),
                    end_time: "17:00".to_string(),
                    days: mask(&[1]),
                }],
            }),
        )
        .await
        .unwrap();

        let content = tokio::fs::read_to_string(dir.path().join("crontab_root"))
            .await
            .unwrap();
        assert!(!content.contains("wifi down"), "got: {content}");
        assert!(content.contains("0 3 * * * other"), "got: {content}");
        assert!(
            content.contains("0 9 * * 1 /usr/bin/startwrt-cli wifi blackout-apply"),
            "got: {content}"
        );
        assert!(
            content.contains("0 17 * * 1 /usr/bin/startwrt-cli wifi blackout-apply"),
            "got: {content}"
        );
    }

    fn blackout_request(windows: BlackoutWindows) -> DeserializeStdin<BlackoutSetRequest> {
        DeserializeStdin(BlackoutSetRequest {
            windows,
            confirm_immediate_blackout: false,
        })
    }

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

    fn setup_test_configs(dir: &std::path::Path) {
        // startwrt: two profiles — Admin (lan, vlan 99) and Guest (guest, vlan 101)
        std::fs::write(
            dir.join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '99'
\toption access_to_new_profiles '1'

config profile guest
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
",
        )
        .unwrap();

        // network: bridge device + lan + guest interfaces
        std::fs::write(
            dir.join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config interface 'lan'
\toption device 'br-lan.99'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption netmask '255.255.255.0'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '99'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '101'
",
        )
        .unwrap();

        // firewall: lan + wan zones + forwarding
        std::fs::write(
            dir.join("firewall"),
            "\
config zone
\toption name 'lan'
\tlist network 'lan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone
\toption name 'wan'
\tlist network 'wan'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'

config forwarding
\toption src 'lan'
\toption dest 'wan'
",
        )
        .unwrap();
    }

    fn write_wireless_config(dir: &std::path::Path, stations: &str) {
        std::fs::write(
            dir.join("wireless"),
            format!(
                "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'

config wifi-iface 'default_radio0'
\toption device 'radio0'
\toption mode 'ap'
\toption ssid 'TestNet'
\toption encryption 'psk2'
\toption key 'adminpass1'
\toption dynamic_vlan '1'

{stations}"
            ),
        )
        .unwrap();
    }

    fn make_radios() -> BTreeMap<String, WifiRadio> {
        let mut radios = BTreeMap::new();
        radios.insert(
            "default_radio0".into(),
            WifiRadio {
                band: "2g".into(),
                channel: "1".into(),
                width: None,
                enabled: true,
                broadcast: true,
                operating_channel: None,
            },
        );
        radios
    }

    fn write_wireless_config_dual_radio(
        dir: &std::path::Path,
        ssid_2g: &str,
        ssid_5g: &str,
        stations: &str,
    ) {
        std::fs::write(
            dir.join("wireless"),
            format!(
                "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'

config wifi-device 'radio1'
\toption type 'mac80211'
\toption band '5g'
\toption channel '36'

config wifi-iface 'default_radio0'
\toption device 'radio0'
\toption mode 'ap'
\toption ssid '{ssid_2g}'
\toption encryption 'psk2'
\toption key 'adminpass1'
\toption dynamic_vlan '1'

config wifi-iface 'default_radio1'
\toption device 'radio1'
\toption mode 'ap'
\toption ssid '{ssid_5g}'
\toption encryption 'psk2'
\toption key 'adminpass1'
\toption dynamic_vlan '1'

{stations}"
            ),
        )
        .unwrap();
    }

    fn make_dual_radios() -> BTreeMap<String, WifiRadio> {
        let mut radios = BTreeMap::new();
        radios.insert(
            "default_radio0".into(),
            WifiRadio {
                band: "2g".into(),
                channel: "1".into(),
                width: None,
                enabled: true,
                broadcast: true,
                operating_channel: None,
            },
        );
        radios.insert(
            "default_radio1".into(),
            WifiRadio {
                band: "5g".into(),
                channel: "36".into(),
                width: None,
                enabled: true,
                broadcast: true,
                operating_channel: None,
            },
        );
        radios
    }

    #[tokio::test]
    async fn test_get_reads_label_from_uci() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config(
            dir.path(),
            "\
config wifi-station
\toption key 'guestpass1'
\toption vid '101'
\toption iface 'default_radio0'
\toption label 'My Label'
",
        );

        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let wifi = get_config(ctx, &cfgs).unwrap();

        let labeled = wifi
            .passwords
            .iter()
            .find(|p| p.password == "guestpass1")
            .unwrap();
        assert_eq!(labeled.label, "My Label");
    }

    #[tokio::test]
    async fn test_get_falls_back_to_profile_name_when_no_label() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config(
            dir.path(),
            "\
config wifi-station
\toption key 'guestpass1'
\toption vid '101'
\toption iface 'default_radio0'
",
        );

        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let wifi = get_config(ctx, &cfgs).unwrap();

        let fallback = wifi
            .passwords
            .iter()
            .find(|p| p.password == "guestpass1")
            .unwrap();
        assert_eq!(fallback.label, "Guest");
    }

    #[tokio::test]
    async fn test_set_persists_label() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config(dir.path(), "");

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();

        let guest_id = lookup.from_fullname("Guest").unwrap().clone();
        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Main Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });
        passwords.insert(Password {
            label: "Kids WiFi".into(),
            profile: Some(guest_id.clone()),
            password: "kidspass1".into(),
        });

        let wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: make_radios(),
            passwords,
        };
        set_config(&ctx, &mut cfgs, &wifi, &lookup).unwrap();
        dump_all(ctx.uci_root(), cfgs).await.unwrap();

        // Re-parse and check label was written
        let arena2 = Arena::new();
        let cfgs2 = parse_all(
            ctx.uci_root(),
            &arena2,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();

        let mut found_kids = false;
        cfgs2["wireless"]
            .try_each(|_, station: WifiStation| {
                if station.key == "kidspass1" {
                    assert_eq!(station.label.as_deref(), Some("Kids WiFi"));
                    found_kids = true;
                }
                Ok::<_, Error>(())
            })
            .unwrap();

        assert!(found_kids, "did not find station with key 'kidspass1'");
    }

    #[tokio::test]
    async fn test_set_round_trip_preserves_label() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config(
            dir.path(),
            "\
config wifi-station
\toption key 'guestpass1'
\toption vid '101'
\toption iface 'default_radio0'
\toption label 'Custom Name'
",
        );

        // GET
        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let wifi = get_config(ctx.clone(), &cfgs).unwrap();

        let labeled = wifi
            .passwords
            .iter()
            .find(|p| p.password == "guestpass1")
            .unwrap();
        assert_eq!(labeled.label, "Custom Name");

        // SET (round-trip the same data)
        drop(cfgs);
        drop(arena);

        let arena2 = Arena::new();
        let mut cfgs2 = parse_all(
            ctx.uci_root(),
            &arena2,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup2 = profiles::Lookup::parse(ctx.clone(), &cfgs2).unwrap();
        set_config(&ctx, &mut cfgs2, &wifi, &lookup2).unwrap();
        dump_all(ctx.uci_root(), cfgs2).await.unwrap();

        // GET again
        let arena3 = Arena::new();
        let cfgs3 = parse_all(
            ctx.uci_root(),
            &arena3,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let wifi2 = get_config(ctx, &cfgs3).unwrap();

        let preserved = wifi2
            .passwords
            .iter()
            .find(|p| p.password == "guestpass1")
            .unwrap();
        assert_eq!(preserved.label, "Custom Name");
    }

    #[tokio::test]
    async fn test_set_allows_duplicate_empty_labels() {
        // Two admin passwords both with empty label should not trigger DuplicatePasswordLabel
        let mut seen_passwords = std::collections::HashSet::new();
        let mut seen_labels = std::collections::HashSet::new();
        let passwords = vec![
            Password::<ProfileId> {
                label: "".into(),
                profile: None,
                password: "pass1".into(),
            },
            Password {
                label: "".into(),
                profile: None,
                password: "pass2".into(),
            },
        ];
        for pass in &passwords {
            assert!(seen_passwords.insert(&pass.password));
            // This is the actual validation logic from set()
            if !pass.label.is_empty() && !seen_labels.insert(&pass.label) {
                panic!("should not reject duplicate empty labels");
            }
        }
    }

    #[tokio::test]
    async fn test_set_rejects_duplicate_nonempty_labels() {
        let mut seen_labels = std::collections::HashSet::new();
        let passwords = vec![
            Password::<ProfileId> {
                label: "Same Name".into(),
                profile: None,
                password: "pass1".into(),
            },
            Password {
                label: "Same Name".into(),
                profile: None,
                password: "pass2".into(),
            },
        ];
        let mut found_dup = false;
        for pass in &passwords {
            if !pass.label.is_empty() && !seen_labels.insert(&pass.label) {
                found_dup = true;
            }
        }
        assert!(found_dup, "should reject duplicate non-empty labels");
    }

    #[tokio::test]
    async fn test_dual_radio_broadcast_separately_detected() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_dual_radio(dir.path(), "TestNet", "TestNet-5G", "");

        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let wifi = get_config(ctx, &cfgs).unwrap();

        assert!(wifi.broadcast_separately);
        assert_eq!(wifi.ssid, "TestNet"); // 2.4GHz SSID used as base
    }

    #[tokio::test]
    async fn test_dual_radio_same_ssid_not_broadcast_separately() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_dual_radio(dir.path(), "TestNet", "TestNet", "");

        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let wifi = get_config(ctx, &cfgs).unwrap();

        assert!(!wifi.broadcast_separately);
        assert_eq!(wifi.ssid, "TestNet");
    }

    #[tokio::test]
    async fn test_dual_radio_broadcast_separately_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        // Start with same SSID on both radios
        write_wireless_config_dual_radio(dir.path(), "TestNet", "TestNet", "");

        // SET with broadcast_separately = true
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();

        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Main Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });

        let wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: true,
            country: None,
            radios: make_dual_radios(),
            passwords,
        };
        set_config(&ctx, &mut cfgs, &wifi, &lookup).unwrap();
        dump_all(ctx.uci_root(), cfgs).await.unwrap();

        // GET — verify 5GHz got "-5G" suffix and broadcast_separately is detected
        let arena2 = Arena::new();
        let cfgs2 = parse_all(
            ctx.uci_root(),
            &arena2,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let wifi2 = get_config(ctx.clone(), &cfgs2).unwrap();

        assert!(wifi2.broadcast_separately);
        assert_eq!(wifi2.ssid, "TestNet");

        // SET with broadcast_separately = false — both should get same SSID
        drop(cfgs2);
        drop(arena2);

        let arena3 = Arena::new();
        let mut cfgs3 = parse_all(
            ctx.uci_root(),
            &arena3,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup3 = profiles::Lookup::parse(ctx.clone(), &cfgs3).unwrap();

        let mut passwords3 = BTreeSet::new();
        passwords3.insert(Password {
            label: "Main Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });

        let wifi3 = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: make_dual_radios(),
            passwords: passwords3,
        };
        set_config(&ctx, &mut cfgs3, &wifi3, &lookup3).unwrap();
        dump_all(ctx.uci_root(), cfgs3).await.unwrap();

        // GET — verify both radios have same SSID
        let arena4 = Arena::new();
        let cfgs4 = parse_all(
            ctx.uci_root(),
            &arena4,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let wifi4 = get_config(ctx, &cfgs4).unwrap();

        assert!(!wifi4.broadcast_separately);
        assert_eq!(wifi4.ssid, "TestNet");
    }

    #[tokio::test]
    async fn test_set_config_returns_full_when_ssid_changes() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_dual_radio(dir.path(), "TestNet", "TestNet", "");

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();

        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });

        // Toggle broadcast_separately — changes 5GHz SSID from "TestNet" to "TestNet-5G"
        let wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: true,
            country: None,
            radios: make_dual_radios(),
            passwords,
        };
        let restart = set_config(&ctx, &mut cfgs, &wifi, &lookup).unwrap();
        assert_eq!(
            restart,
            WifiRestart::Full,
            "SSID change should require full restart"
        );
    }

    #[tokio::test]
    async fn test_set_config_returns_psk_only_when_passwords_change() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config(
            dir.path(),
            "\
config wifi-station
\toption key 'guestpass1'
\toption vid '101'
\toption iface 'default_radio0'
\toption label 'Guest'
",
        );

        // First set to establish baseline
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();

        let guest_id = lookup.from_fullname("Guest").unwrap().clone();
        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });
        passwords.insert(Password {
            label: "Guest".into(),
            profile: Some(guest_id.clone()),
            password: "guestpass1".into(),
        });

        let wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: make_radios(),
            passwords,
        };
        set_config(&ctx, &mut cfgs, &wifi, &lookup).unwrap();
        dump_all(ctx.uci_root(), cfgs).await.unwrap();

        // Now change only passwords — should be PskOnly
        let arena2 = Arena::new();
        let mut cfgs2 = parse_all(
            ctx.uci_root(),
            &arena2,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup2 = profiles::Lookup::parse(ctx.clone(), &cfgs2).unwrap();
        let guest_id2 = lookup2.from_fullname("Guest").unwrap().clone();

        let mut passwords2 = BTreeSet::new();
        passwords2.insert(Password {
            label: "Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });
        passwords2.insert(Password {
            label: "Guest".into(),
            profile: Some(guest_id2),
            password: "newguestpass".into(),
        });

        let wifi2 = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: make_radios(),
            passwords: passwords2,
        };
        let restart = set_config(&ctx, &mut cfgs2, &wifi2, &lookup2).unwrap();
        assert_eq!(
            restart,
            WifiRestart::PskOnly,
            "password-only change should use PSK reload"
        );
    }

    /// Wireless config mimicking a fresh device with no admin password and
    /// both radios disabled (factory state on bpi-f3 when EEPROM tag 0x2F is
    /// unprovisioned and `restore_wifi_if_needed` left things untouched).
    fn write_wireless_config_unkeyed(dir: &std::path::Path) {
        std::fs::write(
            dir.join("wireless"),
            "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'
\toption disabled '1'

config wifi-device 'radio1'
\toption type 'mac80211'
\toption band '5g'
\toption channel '36'
\toption disabled '1'

config wifi-iface 'default_radio0'
\toption device 'radio0'
\toption mode 'ap'
\toption ssid 'OpenWrt'
\toption encryption 'none'
\toption hidden '1'

config wifi-iface 'default_radio1'
\toption device 'radio1'
\toption mode 'ap'
\toption ssid 'OpenWrt'
\toption encryption 'none'
\toption hidden '1'
",
        )
        .unwrap();
    }

    fn make_dual_radios_disabled() -> BTreeMap<String, WifiRadio> {
        let mut radios = make_dual_radios();
        for r in radios.values_mut() {
            r.enabled = false;
            r.broadcast = false;
        }
        radios
    }

    #[tokio::test]
    async fn test_auto_enable_radios_on_first_admin_password_flips_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_unkeyed(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();

        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });

        let mut wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: make_dual_radios_disabled(),
            passwords,
        };

        let flipped = auto_enable_radios_on_first_admin_password(&mut wifi, &cfgs).unwrap();
        assert!(flipped, "should auto-enable on first admin password add");
        assert!(
            wifi.radios.values().all(|r| r.enabled),
            "all radios should now be enabled"
        );
        assert!(
            wifi.radios.values().all(|r| r.broadcast),
            "all radios should now be broadcasting (hidden cleared)"
        );
    }

    #[tokio::test]
    async fn test_auto_enable_skipped_when_admin_already_present() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        // write_wireless_config_dual_radio writes both ifaces with key='adminpass1'
        write_wireless_config_dual_radio(dir.path(), "TestNet", "TestNet", "");

        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();

        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });

        let mut wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: make_dual_radios_disabled(),
            passwords,
        };

        let flipped = auto_enable_radios_on_first_admin_password(&mut wifi, &cfgs).unwrap();
        assert!(
            !flipped,
            "should not auto-enable when admin password already present"
        );
        assert!(
            wifi.radios.values().all(|r| !r.enabled),
            "user's explicit disable should be respected on subsequent edits"
        );
        assert!(
            wifi.radios.values().all(|r| !r.broadcast),
            "broadcast should also be untouched on subsequent edits"
        );
    }

    #[tokio::test]
    async fn test_auto_enable_respects_partial_radio_enable() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_unkeyed(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();

        // First-add scenario, but user explicitly enabled only the 2.4 GHz radio
        let mut radios = make_dual_radios_disabled();
        radios.get_mut("default_radio0").unwrap().enabled = true;

        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });

        let mut wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios,
            passwords,
        };

        let flipped = auto_enable_radios_on_first_admin_password(&mut wifi, &cfgs).unwrap();
        assert!(
            !flipped,
            "should not flip when user already enabled at least one radio"
        );
        assert!(wifi.radios["default_radio0"].enabled);
        assert!(!wifi.radios["default_radio1"].enabled);
    }

    #[tokio::test]
    async fn test_auto_enable_skipped_without_admin_password() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_unkeyed(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();
        let guest_id = lookup.from_fullname("Guest").unwrap().clone();

        // Only profile-scoped passwords, no admin
        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Guest".into(),
            profile: Some(guest_id),
            password: "guestpass1".into(),
        });

        let mut wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: make_dual_radios_disabled(),
            passwords,
        };

        let flipped = auto_enable_radios_on_first_admin_password(&mut wifi, &cfgs).unwrap();
        assert!(!flipped, "should not auto-enable without an admin password");
        assert!(wifi.radios.values().all(|r| !r.enabled));
        assert!(wifi.radios.values().all(|r| !r.broadcast));
    }

    #[tokio::test]
    async fn test_set_rejects_short_password() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_unkeyed(dir.path());

        let mut passwords = BTreeSet::<Password<ProfileIdOpt>>::new();
        passwords.insert(Password {
            label: "Admin".into(),
            profile: None,
            password: "short".into(), // 5 chars, < MIN_PSK_LEN
        });

        let wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: make_dual_radios(),
            passwords,
        };

        let err = set(ctx, DeserializeStdin(wifi)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidValue);
    }

    #[tokio::test]
    async fn test_set_rejects_long_password() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_unkeyed(dir.path());

        let mut passwords = BTreeSet::<Password<ProfileIdOpt>>::new();
        passwords.insert(Password {
            label: "Admin".into(),
            profile: None,
            password: "x".repeat(MAX_PSK_LEN + 1), // 64 chars, > MAX_PSK_LEN
        });

        let wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: make_dual_radios(),
            passwords,
        };

        let err = set(ctx, DeserializeStdin(wifi)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidValue);
    }

    #[tokio::test]
    async fn preview_refuses_what_set_refuses_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_with_htmode(dir.path(), "HT20", "NOHT");
        let before = std::fs::read_to_string(dir.path().join("wireless")).unwrap();
        let preview = |passwords: &[&str], radios| {
            super::set(
                ctx.clone(),
                DeserializeStdin(super::WifiSetRequest {
                    wifi: Wifi {
                        ssid: "Renamed".into(),
                        broadcast_separately: false,
                        country: None,
                        radios,
                        passwords: passwords
                            .iter()
                            .enumerate()
                            .map(|(i, password)| Password {
                                label: format!("Password {i}"),
                                profile: None,
                                password: password.to_string(),
                            })
                            .collect(),
                    },
                    preview: true,
                }),
            )
        };

        let err = preview(&["short"], make_dual_radios()).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidValue);
        let err = preview(&["adminpass1", "adminpass1"], make_dual_radios())
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::DuplicatePassword);
        let mut radios = make_dual_radios();
        radios.get_mut("default_radio1").unwrap().width = Some(40);
        let err = preview(&["adminpass1"], radios).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidValue);

        let result = preview(&["adminpass2"], make_dual_radios()).await.unwrap();
        assert!(result.leaving_profile.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("wireless")).unwrap(),
            before
        );
    }

    async fn activity_after(id: i64) -> Vec<crate::activity::ActivityEntry> {
        let params = crate::activity::ActivityListParams {
            offset: None,
            limit: Some(crate::activity::MAX_ENTRIES),
        };
        crate::activity::list(crate::ServerContext::default(), params)
            .await
            .unwrap()
            .entries
            .into_iter()
            .filter(|e| e.id > id)
            .collect()
    }

    #[tokio::test]
    async fn auto_enabled_radios_is_logged_only_for_a_written_save() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_unkeyed(dir.path());
        let first_admin_password = |radios| Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios,
            passwords: BTreeSet::from([Password {
                label: "Admin".into(),
                profile: None,
                password: "adminpass1".into(),
            }]),
        };
        let auto_enabled = |entries: Vec<crate::activity::ActivityEntry>| {
            entries
                .iter()
                .filter(|e| e.action == "auto-enabled-radios")
                .count()
        };
        let start = activity_after(0).await.first().map_or(0, |e| e.id);

        let mut radios = make_dual_radios_disabled();
        radios.get_mut("default_radio1").unwrap().width = Some(40);
        let err = set(ctx.clone(), DeserializeStdin(first_admin_password(radios)))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidValue);
        assert_eq!(auto_enabled(activity_after(start).await), 0);

        set(
            ctx,
            DeserializeStdin(first_admin_password(make_dual_radios_disabled())),
        )
        .await
        .unwrap();
        assert_eq!(auto_enabled(activity_after(start).await), 1);
    }

    #[test]
    fn test_days_to_cron() {
        // [Sun..Sat]; 0 = Sunday.
        assert_eq!(
            days_to_cron(&[false, true, false, false, false, false, false]),
            "1"
        );
        assert_eq!(
            days_to_cron(&[true, false, false, false, false, false, true]),
            "0,6"
        );
        assert_eq!(days_to_cron(&[false; 7]), "");
    }

    #[test]
    fn test_shift_days_forward() {
        let mut mon = [false; 7];
        mon[1] = true;
        let mut tue = [false; 7];
        tue[2] = true;
        assert_eq!(shift_days_forward(&mon), tue);

        // Saturday (6) wraps to Sunday (0) via mod 7 — the "end of week" case.
        let mut sat = [false; 7];
        sat[6] = true;
        let mut sun = [false; 7];
        sun[0] = true;
        assert_eq!(shift_days_forward(&sat), sun);

        // All-7 is the identity.
        assert_eq!(shift_days_forward(&[true; 7]), [true; 7]);
    }

    #[test]
    fn test_windows_overlap() {
        let all = [true; 7];
        let mut mon = [false; 7];
        mon[1] = true;
        let mut tue = [false; 7];
        tue[2] = true;

        // Disjoint times, same day.
        assert!(!windows_overlap(&[
            (9 * 60, 17 * 60, mon),
            (18 * 60, 20 * 60, mon)
        ]));
        // Overlapping times, same day.
        assert!(windows_overlap(&[
            (9 * 60, 17 * 60, mon),
            (16 * 60, 18 * 60, mon)
        ]));
        // Same times, different days: no overlap.
        assert!(!windows_overlap(&[
            (9 * 60, 17 * 60, mon),
            (9 * 60, 17 * 60, tue)
        ]));
        // Daily 22:00-06:00 does not self-overlap (8h nightly gap).
        assert!(!windows_overlap(&[(22 * 60, 6 * 60, all)]));
        // Mon-night wrap (->Tue 06:00) overlaps a Tue 04:00-05:00 window.
        assert!(windows_overlap(&[
            (22 * 60, 6 * 60, mon),
            (4 * 60, 5 * 60, tue)
        ]));

        // The two surviving mock windows must not overlap.
        let mut sun_fri_sat = [false; 7];
        sun_fri_sat[0] = true;
        sun_fri_sat[5] = true;
        sun_fri_sat[6] = true;
        let mut mon_fri = [false; 7];
        for d in 1..=5 {
            mon_fri[d] = true;
        }
        assert!(!windows_overlap(&[
            (6 * 60, 10 * 60, sun_fri_sat),
            (22 * 60, 6 * 60, mon_fri),
        ]));
    }

    #[tokio::test]
    async fn test_blackout_wrap_shifts_up_day() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        // Saturday-night-only blackout that crosses into Sunday morning.
        let mut days = [false; 7];
        days[6] = true; // Saturday
        blackout_set(
            ctx.clone(),
            blackout_request(BlackoutWindows {
                windows: vec![BlackoutWindow {
                    start_time: "22:00".to_string(),
                    end_time: "06:00".to_string(),
                    days,
                }],
            }),
        )
        .await
        .unwrap();

        let content = tokio::fs::read_to_string(dir.path().join("crontab_root"))
            .await
            .unwrap();
        // down fires Saturday (6); up fires the next day, Sunday (0).
        assert!(
            content.contains("0 22 * * 6 /usr/bin/startwrt-cli wifi blackout-apply"),
            "got: {content}"
        );
        assert!(
            content.contains("0 6 * * 0 /usr/bin/startwrt-cli wifi blackout-apply"),
            "got: {content}"
        );
    }

    #[tokio::test]
    async fn test_blackout_rejects_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let result = blackout_set(
            ctx.clone(),
            blackout_request(BlackoutWindows {
                windows: vec![
                    BlackoutWindow {
                        start_time: "09:00".to_string(),
                        end_time: "17:00".to_string(),
                        days: [true; 7],
                    },
                    BlackoutWindow {
                        start_time: "16:00".to_string(),
                        end_time: "18:00".to_string(),
                        days: [true; 7],
                    },
                ],
            }),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_blackout_rejects_full_week() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        // 24h on every day == the whole week with no gap: every cron edge
        // annihilates, leaving nothing to execute, so it's rejected.
        let result = blackout_set(
            ctx.clone(),
            blackout_request(BlackoutWindows {
                windows: vec![BlackoutWindow {
                    start_time: "08:00".to_string(),
                    end_time: "08:00".to_string(),
                    days: [true; 7],
                }],
            }),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_blackout_allows_24h_single_day() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        // A full-24h window on Monday only: down Monday, up the next day (Tuesday).
        let result = blackout_set(
            ctx.clone(),
            blackout_request(BlackoutWindows {
                windows: vec![BlackoutWindow {
                    start_time: "09:00".to_string(),
                    end_time: "09:00".to_string(),
                    days: mask(&[1]),
                }],
            }),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");

        // Round-trips through UCI.
        let windows = blackout_get(ctx.clone()).await.unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].start_time, "09:00");
        assert_eq!(windows[0].end_time, "09:00");
        assert_eq!(windows[0].days, mask(&[1]));

        let content = tokio::fs::read_to_string(dir.path().join("crontab_root"))
            .await
            .unwrap();
        assert!(
            content.contains("0 9 * * 1 /usr/bin/startwrt-cli wifi blackout-apply"),
            "got: {content}"
        );
        assert!(
            content.contains("0 9 * * 2 /usr/bin/startwrt-cli wifi blackout-apply"),
            "got: {content}"
        );
    }

    #[tokio::test]
    async fn test_blackout_deconflicts_consecutive_24h() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        // 24h on Monday AND Tuesday: the Tue 09:00 edge (Mon's "up" meeting Tue's
        // "down") must annihilate, leaving down Mon / up Wed and continuous block.
        blackout_set(
            ctx.clone(),
            blackout_request(BlackoutWindows {
                windows: vec![BlackoutWindow {
                    start_time: "09:00".to_string(),
                    end_time: "09:00".to_string(),
                    days: mask(&[1, 2]),
                }],
            }),
        )
        .await
        .unwrap();

        let content = tokio::fs::read_to_string(dir.path().join("crontab_root"))
            .await
            .unwrap();
        assert!(
            content.contains("0 9 * * 1 /usr/bin/startwrt-cli wifi blackout-apply"),
            "got: {content}"
        );
        assert!(
            content.contains("0 9 * * 3 /usr/bin/startwrt-cli wifi blackout-apply"),
            "got: {content}"
        );
        // Nothing fires at Tue 09:00 — no edge mentions day 2.
        assert!(!content.contains("* * 2 /usr"), "got: {content}");
    }

    #[test]
    fn test_deconflict_non_conflicting() {
        // 09:00-17:00 Monday: a plain window keeps both its edges unchanged.
        let (downs, ups) = deconflict_edges(&[(9 * 60, 17 * 60, mask(&[1]))]);
        assert_eq!(downs.get(&(9 * 60)), Some(&mask(&[1])));
        assert_eq!(ups.get(&(17 * 60)), Some(&mask(&[1])));
    }

    #[test]
    fn test_deconflict_consecutive_24h() {
        // Mon+Tue 09:00==09:00 → down {Mon}@540, up {Wed}@540, Tue annihilated.
        let (downs, ups) = deconflict_edges(&[(9 * 60, 9 * 60, mask(&[1, 2]))]);
        assert_eq!(downs.get(&(9 * 60)), Some(&mask(&[1])));
        assert_eq!(ups.get(&(9 * 60)), Some(&mask(&[3])));
        // Tuesday (day 2) survives in neither edge.
        assert!(!downs[&(9 * 60)][2] && !ups[&(9 * 60)][2]);
    }

    #[test]
    fn test_deconflict_adjacent_windows() {
        // 06:00-22:00 Mon + 22:00-06:00 Mon (wraps to Tue) = continuous Mon 06:00
        // → Tue 06:00. The shared 22:00 Monday edge annihilates entirely.
        let (downs, ups) =
            deconflict_edges(&[(6 * 60, 22 * 60, mask(&[1])), (22 * 60, 6 * 60, mask(&[1]))]);
        assert_eq!(downs.get(&(6 * 60)), Some(&mask(&[1]))); // down Mon 06:00
        assert_eq!(ups.get(&(6 * 60)), Some(&mask(&[2]))); // up Tue 06:00
        assert!(!downs.contains_key(&(22 * 60)));
        assert!(!ups.contains_key(&(22 * 60)));
    }

    #[test]
    fn test_deconflict_and_covers_full_week() {
        // 24h every day: all edges annihilate; covers_full_week flags it.
        let (downs, ups) = deconflict_edges(&[(0, 0, [true; 7])]);
        assert!(downs.is_empty() && ups.is_empty());
        assert!(covers_full_week(&[(0, 0, [true; 7])]));
        // Seven adjacent windows tiling the week also count as full coverage.
        let tiling: Vec<(u32, u32, [bool; 7])> = (0..7).map(|d| (0, 0, mask(&[d]))).collect();
        assert!(covers_full_week(&tiling));
        // A single day's gap is not full coverage.
        assert!(!covers_full_week(&[(9 * 60, 17 * 60, [true; 7])]));
        assert!(!covers_full_week(&[]));
    }

    #[test]
    fn test_parse_windows_drops_malformed() {
        // Two parts (missing the days field) is malformed and dropped; the valid
        // entry is kept.
        let out = parse_windows(&["09:00|17:00".to_string(), "09:00|17:00|1".to_string()]);
        assert_eq!(
            out,
            vec![("09:00".to_string(), "17:00".to_string(), mask(&[1]))]
        );
    }

    #[test]
    fn test_windows_to_minutes_drops_unparseable_times() {
        let good = ("09:00".to_string(), "17:00".to_string(), mask(&[1]));
        let bad = ("9".to_string(), "17:00".to_string(), mask(&[2]));
        assert_eq!(
            windows_to_minutes(&[good, bad]),
            vec![(9 * 60, 17 * 60, mask(&[1]))]
        );
    }

    #[tokio::test]
    async fn test_set_config_writes_and_clears_country() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_dual_radio(dir.path(), "TestNet", "TestNet", "");

        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Main Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });
        let mut wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: Some("US".into()),
            radios: make_dual_radios(),
            passwords,
        };

        async fn apply(ctx: &TestContext, wifi: &Wifi) -> WifiRestart {
            let arena = Arena::new();
            let mut cfgs = parse_all(
                ctx.uci_root(),
                &arena,
                &["wireless", "startwrt", "network", "firewall"],
            )
            .await
            .unwrap();
            let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();
            let restart = set_config(ctx, &mut cfgs, wifi, &lookup).unwrap();
            dump_all(ctx.uci_root(), cfgs).await.unwrap();
            restart
        }

        async fn devices(ctx: &TestContext) -> Vec<(Option<String>, Option<bool>)> {
            let arena = Arena::new();
            let cfgs = parse_all(ctx.uci_root(), &arena, &["wireless"])
                .await
                .unwrap();
            let mut out = Vec::new();
            cfgs["wireless"]
                .try_each(|_, device: WifiDevice| {
                    out.push((device.country, device.acs_exclude_dfs));
                    Ok::<_, Error>(())
                })
                .unwrap();
            out
        }

        assert_eq!(apply(&ctx, &wifi).await, WifiRestart::Full);
        assert_eq!(
            devices(&ctx).await,
            vec![
                (Some("US".into()), Some(true)),
                (Some("US".into()), Some(true))
            ]
        );

        assert_eq!(apply(&ctx, &wifi).await, WifiRestart::PskOnly);

        wifi.country = None;
        assert_eq!(apply(&ctx, &wifi).await, WifiRestart::Full);
        assert_eq!(
            devices(&ctx).await,
            vec![(None, Some(true)), (None, Some(true))]
        );
        assert!(!std::fs::read_to_string(dir.path().join("wireless"))
            .unwrap()
            .contains("country"));
    }

    fn automatic_wifi(country: &str) -> Wifi {
        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Main Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });
        let mut wifi = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: Some(country.into()),
            radios: make_dual_radios(),
            passwords,
        };
        for radio in wifi.radios.values_mut() {
            radio.channel = "auto".into();
        }
        wifi
    }

    async fn apply_wifi(ctx: &TestContext, wifi: &Wifi) -> WifiRestart {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();
        let restart = set_config(ctx, &mut cfgs, wifi, &lookup).unwrap();
        dump_all(ctx.uci_root(), cfgs).await.unwrap();
        restart
    }

    async fn channel_lists(ctx: &TestContext) -> Vec<Vec<String>> {
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["wireless"])
            .await
            .unwrap();
        cfgs["wireless"]
            .sections
            .iter()
            .filter(|s| s.ty() == WifiDevice::TY)
            .map(|s| {
                channel_list(s)
                    .map(|(_, values)| channel_list_entries(&values))
                    .unwrap_or_default()
            })
            .collect()
    }

    #[tokio::test]
    async fn test_set_config_adds_the_default_channel_list() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_with_htmode(dir.path(), "HE20", "HE80");
        let mut wifi = automatic_wifi("CA");
        let default = vec!["1-11", "36-161"];

        assert_eq!(apply_wifi(&ctx, &wifi).await, WifiRestart::Full);
        assert_eq!(
            channel_lists(&ctx).await,
            [default.clone(), default.clone()]
        );
        assert_eq!(apply_wifi(&ctx, &wifi).await, WifiRestart::PskOnly);

        let radio1 = wifi.radios.get_mut("default_radio1").unwrap();
        radio1.width = Some(20);
        apply_wifi(&ctx, &wifi).await;
        assert_eq!(
            channel_lists(&ctx).await,
            [default.clone(), default.clone()]
        );

        let radio1 = wifi.radios.get_mut("default_radio1").unwrap();
        radio1.channel = "149".into();
        apply_wifi(&ctx, &wifi).await;
        assert_eq!(
            channel_lists(&ctx).await,
            [default.clone(), default.clone()]
        );

        let path = dir.path().join("wireless");
        let saved = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            saved
                .lines()
                .filter(|l| !l.contains("list chanlist"))
                .map(|l| format!("{l}\n"))
                .collect::<String>(),
        )
        .unwrap();
        assert_eq!(apply_wifi(&ctx, &wifi).await, WifiRestart::Full);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    }

    #[tokio::test]
    async fn test_set_config_drops_the_default_from_a_radio_moved_to_6ghz() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_with_htmode(dir.path(), "HE20", "HE80");
        let mut wifi = automatic_wifi("CA");
        apply_wifi(&ctx, &wifi).await;

        wifi.radios.get_mut("default_radio1").unwrap().band = "6g".into();
        assert_eq!(apply_wifi(&ctx, &wifi).await, WifiRestart::Full);
        assert_eq!(
            channel_lists(&ctx).await,
            [vec!["1-11", "36-161"], Vec::<&str>::new()]
        );

        let path = dir.path().join("wireless");
        let config = std::fs::read_to_string(&path).unwrap().replace(
            "\toption band '6g'\n",
            "\toption band '6g'\n\tlist chanlist '37-93'\n",
        );
        std::fs::write(&path, config).unwrap();
        apply_wifi(&ctx, &wifi).await;
        assert_eq!(
            channel_lists(&ctx).await,
            [vec!["1-11", "36-161"], vec!["37-93"]]
        );
    }

    #[tokio::test]
    async fn test_default_channel_list_follows_the_band() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wireless");
        let radio = |name: &str, band: &str, lists: &str| {
            format!("config wifi-device '{name}'\n\toption band '{band}'\n\toption channel 'auto'\n{lists}\n")
        };
        let default = "\tlist chanlist '1-11'\n\tlist chanlist '36-161'\n";
        std::fs::write(
            &path,
            [
                radio("radio0", "2g", ""),
                radio("radio1", "6g", default),
                radio("radio2", "6g", "\tlist chanlist '37-93'\n"),
                radio("radio3", "6g", &format!("{default}\tlist channels '5'\n")),
                radio("radio4", "5g", "\tlist channels '36-48'\n"),
            ]
            .concat(),
        )
        .unwrap();
        for changed in [true, false] {
            let arena = Arena::new();
            let mut cfgs = parse_all(dir.path(), &arena, &["wireless"]).await.unwrap();
            assert_eq!(fit_default_channel_lists(&mut cfgs), changed);
            dump_all(dir.path(), cfgs).await.unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            [
                radio("radio0", "2g", default),
                radio("radio1", "6g", ""),
                radio("radio2", "6g", "\tlist chanlist '37-93'\n"),
                radio("radio3", "6g", &format!("{default}\tlist channels '5'\n")),
                radio("radio4", "5g", "\tlist channels '36-48'\n"),
            ]
            .concat()
        );
    }

    #[tokio::test]
    async fn test_set_config_keeps_a_channel_list_set_outside_startwrt() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_with_htmode(dir.path(), "HE20", "HE80");
        let path = dir.path().join("wireless");
        let config = std::fs::read_to_string(&path)
            .unwrap()
            .replace(
                "\toption htmode 'HE20'\n",
                "\toption htmode 'HE20'\n\toption chanlist '1 6 11'\n",
            )
            .replace(
                "\toption htmode 'HE80'\n",
                "\toption htmode 'HE80'\n\tlist channels '36-48'\n\tlist channels '149'\n",
            );
        std::fs::write(&path, config).unwrap();

        apply_wifi(&ctx, &automatic_wifi("CA")).await;
        assert_eq!(
            channel_lists(&ctx).await,
            [vec!["1", "6", "11"], vec!["36-48", "149"]]
        );
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(
            written.contains("\toption chanlist '1 6 11'\n"),
            "{written}"
        );
        assert!(
            written.contains("\tlist channels '36-48'\n\tlist channels '149'\n"),
            "{written}"
        );
    }

    #[test]
    fn test_regdb_countries_skips_world_and_stops_at_terminator() {
        let mut db = b"RGDB\x00\x00\x00\x14".to_vec();
        for (code, ptr) in [(b"00", 0x10u16), (b"CR", 0x18), (b"US", 0x20)] {
            db.extend_from_slice(code);
            db.extend_from_slice(&ptr.to_be_bytes());
        }
        db.extend_from_slice(&[0, 0, 0, 0]);
        db.extend_from_slice(b"ZZ\x00\x09");
        assert_eq!(regdb_countries(&db).unwrap(), ["CR", "US"]);
        assert!(regdb_countries(b"not a db").is_err());
    }

    /// `iw phy <phy> channels` on the K1 bench's MT7916 under US rules, trimmed.
    const IW_CHANNELS_US: &str = "\
Band 1:
\t* 2412 MHz [1] 
\t  Maximum TX power: 17.0 dBm
\t  Channel widths: 20MHz HT40+
\t* 2422 MHz [3] 
\t  Maximum TX power: 17.0 dBm
\t  Channel widths: 20MHz HT40- HT40+
\t* 2432 MHz [5] 
\t  Maximum TX power: 17.0 dBm
\t  Channel widths: 20MHz HT40- HT40+
\t* 2442 MHz [7] 
\t  Maximum TX power: 17.0 dBm
\t  Channel widths: 20MHz HT40- HT40+
\t* 2462 MHz [11] 
\t  Maximum TX power: 17.0 dBm
\t  Channel widths: 20MHz HT40-
\t* 2467 MHz [12] (disabled)
Band 2:
\t* 5180 MHz [36] 
\t  Maximum TX power: 23.0 dBm
\t  Channel widths: 20MHz HT40+ VHT80 VHT160
\t* 5200 MHz [40] 
\t  Maximum TX power: 23.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5220 MHz [44] 
\t  Maximum TX power: 23.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5240 MHz [48] 
\t  Maximum TX power: 23.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5260 MHz [52] 
\t  Maximum TX power: 24.0 dBm
\t  Radar detection
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t  DFS state: usable (for 7304 sec)
\t  DFS CAC time: 60000 ms
\t* 5280 MHz [56] 
\t  Maximum TX power: 24.0 dBm
\t  Radar detection
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t  DFS state: usable (for 7304 sec)
\t  DFS CAC time: 60000 ms
\t* 5300 MHz [60] 
\t  Maximum TX power: 24.0 dBm
\t  Radar detection
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t  DFS state: usable (for 7304 sec)
\t  DFS CAC time: 60000 ms
\t* 5320 MHz [64] 
\t  Maximum TX power: 24.0 dBm
\t  Radar detection
\t  Channel widths: 20MHz HT40- VHT80 VHT160
\t  DFS state: usable (for 7304 sec)
\t  DFS CAC time: 60000 ms
\t* 5745 MHz [149] 
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40+ VHT80 VHT160
\t* 5765 MHz [153] 
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5785 MHz [157] 
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5805 MHz [161] 
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5825 MHz [165] 
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5845 MHz [169] 
\t  Maximum TX power: 27.0 dBm
\t  No IR
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
";

    /// `iw phy <phy> channels` for an MT7916 under US rules with a 6 GHz band,
    /// once mt76 holds it to the AW7916-NPD's FCC grant, trimmed.
    const IW_CHANNELS_US_FCC_GRANT: &str = "\
Band 2:
\t* 5180 MHz [36]
\t  Maximum TX power: 23.0 dBm
\t  Channel widths: 20MHz HT40+ VHT80 VHT160
\t* 5200 MHz [40]
\t  Maximum TX power: 23.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5220 MHz [44]
\t  Maximum TX power: 23.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5240 MHz [48]
\t  Maximum TX power: 23.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5260 MHz [52] (disabled)
\t* 5280 MHz [56] (disabled)
\t* 5300 MHz [60] (disabled)
\t* 5320 MHz [64] (disabled)
\t* 5500 MHz [100] (disabled)
\t* 5720 MHz [144] (disabled)
\t* 5745 MHz [149]
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40+ VHT80 VHT160
\t* 5765 MHz [153]
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5785 MHz [157]
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5805 MHz [161]
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
\t* 5825 MHz [165]
\t  Maximum TX power: 30.0 dBm
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
Band 4:
\t* 5955 MHz [1]
\t  Maximum TX power: 12.0 dBm
\t  No IR
\t  Channel widths: 20MHz HT40+ VHT80 VHT160
\t* 5975 MHz [5]
\t  Maximum TX power: 12.0 dBm
\t  No IR
\t  Channel widths: 20MHz HT40- HT40+ VHT80 VHT160
";

    fn widths_of(band: &BandChannels) -> Vec<(u32, Vec<u32>)> {
        band.channels
            .iter()
            .map(|c| (c.channel, c.widths.clone()))
            .collect()
    }

    #[test]
    fn test_band_channels_follow_the_fcc_grant() {
        let bands = band_channels(IW_CHANNELS_US_FCC_GRANT);
        let five = widths_of(&bands["5g"]);
        assert_eq!(
            five.iter().map(|(ch, _)| *ch).collect::<Vec<_>>(),
            [36, 40, 44, 48, 149, 153, 157, 161, 165]
        );
        assert_eq!(five[0], (36, vec![20, 40, 80]));
        assert_eq!(bands["5g"].auto_widths, [20, 40, 80]);
        assert_eq!(bands["6g"], BandChannels::default());
    }

    #[test]
    fn test_band_channels_require_every_bonded_channel() {
        let bands = band_channels(IW_CHANNELS_US);
        assert_eq!(
            widths_of(&bands["2g"]),
            [
                (1, vec![20, 40]),
                (3, vec![20, 40]),
                (5, vec![20]),
                (7, vec![20, 40]),
                (11, vec![20, 40]),
            ]
        );
        assert_eq!(bands["2g"].auto_widths, [20, 40]);
        let five = widths_of(&bands["5g"]);
        assert_eq!(five[0], (36, vec![20, 40, 80, 160]));
        assert_eq!(five[4], (52, vec![20, 40, 80, 160]));
        assert_eq!(five[8], (149, vec![20, 40, 80]));
        assert_eq!(five[12], (165, vec![20]));
        assert_eq!(five.len(), 13);
        assert_eq!(bands["5g"].auto_widths, [20, 40, 80]);
    }

    /// `iw phy <phy> channels` under CA, trimmed to channels above [`AUTO_CHANNELS`].
    const IW_CHANNELS_CA_UPPER: &str = "\
Band 1:
\t* 2467 MHz [12]
\t  Channel widths: 20MHz
\t* 2472 MHz [13]
\t  Channel widths: 20MHz
Band 2:
\t* 5825 MHz [165]
\t  Channel widths: 20MHz HT40+ VHT80
\t* 5845 MHz [169]
\t  Channel widths: 20MHz HT40- HT40+ VHT80
\t* 5865 MHz [173]
\t  Channel widths: 20MHz HT40- HT40+ VHT80
\t* 5885 MHz [177]
\t  Channel widths: 20MHz HT40- VHT80
";

    #[test]
    fn test_auto_widths_need_a_widely_supported_primary() {
        let bands = band_channels(IW_CHANNELS_CA_UPPER);
        assert_eq!(
            widths_of(&bands["5g"]),
            [
                (165, vec![20, 40, 80]),
                (169, vec![20, 40, 80]),
                (173, vec![20, 40, 80]),
                (177, vec![20, 40, 80]),
            ]
        );
        assert!(bands["5g"].auto_widths.is_empty());
        assert_eq!(widths_of(&bands["2g"]), [(12, vec![20]), (13, vec![20])]);
        assert!(bands["2g"].auto_widths.is_empty());
    }

    #[tokio::test]
    async fn test_operating_channels_key_radios_as_get_does() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_dual_radio(dir.path(), "TestNet", "TestNet", "");
        let status: BTreeMap<String, RadioStatus> = serde_json::from_str(
            r#"{
                "radio0": {
                    "up": true, "pending": false, "autostart": true, "disabled": false,
                    "retry_setup_failed": false, "config": { "band": "2g" },
                    "interfaces": [{
                        "section": "default_radio0", "ifname": "phy0-ap0",
                        "config": { "mode": "ap", "ssid": "TestNet" }, "vlans": [], "stations": []
                    }]
                },
                "radio1": {
                    "up": true, "pending": false, "autostart": true, "disabled": false,
                    "retry_setup_failed": false, "config": { "band": "5g" },
                    "interfaces": [
                        { "section": "default_radio1", "ifname": "phy1-ap0", "config": {} },
                        { "section": "default_radio2", "config": {} }
                    ]
                }
            }"#,
        )
        .unwrap();
        let channels: BTreeMap<String, u32> = created_interfaces(status)
            .into_iter()
            .map(|(section, ifname)| (section, if ifname == "phy0-ap0" { 6 } else { 36 }))
            .collect();
        let mut wifi = get(ctx).await.unwrap();
        attach_operating_channels(&mut wifi, &channels);
        let attached: Vec<_> = wifi
            .radios
            .iter()
            .map(|(name, radio)| (name.as_str(), radio.operating_channel))
            .collect();
        assert_eq!(
            attached,
            [("default_radio0", Some(6)), ("default_radio1", Some(36))]
        );
    }

    #[test]
    fn test_hostapd_status_reports_a_channel_once_enabled() {
        let enabled: HostapdStatus = serde_json::from_str(
            r#"{"driver": "nl80211", "status": "ENABLED", "bssid": "02:00:00:00:00:01",
                "ssid": "StartWRT", "freq": 5845, "channel": 169, "op_class": 128,
                "beacon_interval": 100}"#,
        )
        .unwrap();
        assert_eq!(enabled.operating_channel(), Some(169));
        let scanning: HostapdStatus = serde_json::from_str(
            r#"{"driver": "nl80211", "status": "ACS", "bssid": "02:00:00:00:00:01",
                "ssid": "StartWRT", "freq": 0, "channel": 0, "op_class": 0,
                "beacon_interval": 100}"#,
        )
        .unwrap();
        assert_eq!(scanning.operating_channel(), None);
    }

    #[test]
    fn test_bonded_channels_follow_openwrt_blocks() {
        assert_eq!(bonded_channels("2g", 6, 40), Some(vec![6, 10]));
        assert_eq!(bonded_channels("2g", 7, 40), Some(vec![3, 7]));
        assert_eq!(bonded_channels("5g", 40, 40), Some(vec![36, 40]));
        assert_eq!(bonded_channels("5g", 144, 40), Some(vec![140, 144]));
        assert_eq!(bonded_channels("5g", 44, 80), Some(vec![36, 40, 44, 48]));
        assert_eq!(
            bonded_channels("5g", 157, 80),
            Some(vec![149, 153, 157, 161])
        );
        assert_eq!(
            bonded_channels("5g", 165, 80),
            Some(vec![165, 169, 173, 177])
        );
        assert_eq!(
            bonded_channels("5g", 112, 160),
            Some(vec![100, 104, 108, 112, 116, 120, 124, 128])
        );
        assert_eq!(bonded_channels("5g", 34, 40), None);
        assert_eq!(bonded_channels("2g", 1, 80), None);
    }

    #[test]
    fn test_split_htmode() {
        assert_eq!(split_htmode("HT40+"), Some(("HT", 40)));
        assert_eq!(split_htmode("HE80"), Some(("HE", 80)));
        assert_eq!(split_htmode("VHT160"), Some(("VHT", 160)));
        assert_eq!(split_htmode("NOHT"), None);
        assert_eq!(split_htmode("NONE"), None);
    }

    fn write_wireless_config_with_htmode(dir: &std::path::Path, htmode_2g: &str, htmode_5g: &str) {
        write_wireless_config_dual_radio(dir, "TestNet", "TestNet", "");
        let path = dir.join("wireless");
        let config = std::fs::read_to_string(&path)
            .unwrap()
            .replace(
                "\toption channel '1'\n",
                &format!("\toption channel '1'\n\toption htmode '{htmode_2g}'\n"),
            )
            .replace(
                "\toption channel '36'\n",
                &format!("\toption channel '36'\n\toption htmode '{htmode_5g}'\n"),
            );
        std::fs::write(path, config).unwrap();
    }

    #[tokio::test]
    async fn test_width_round_trips_through_htmode() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_with_htmode(dir.path(), "HT40+", "HE80");

        let wifi = get(ctx.clone()).await.unwrap();
        assert_eq!(wifi.radios["default_radio0"].width, Some(40));
        assert_eq!(wifi.radios["default_radio1"].width, Some(80));

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();
        let mut radios = make_dual_radios();
        radios.get_mut("default_radio0").unwrap().width = Some(40);
        radios.get_mut("default_radio1").unwrap().width = Some(160);
        let wifi = Wifi { radios, ..wifi };
        assert_eq!(
            set_config(&ctx, &mut cfgs, &wifi, &lookup).unwrap(),
            WifiRestart::Full
        );
        dump_all(ctx.uci_root(), cfgs).await.unwrap();

        let written = std::fs::read_to_string(dir.path().join("wireless")).unwrap();
        assert!(written.contains("option htmode 'HT40+'"), "{written}");
        assert!(written.contains("option htmode 'HE160'"), "{written}");
    }

    #[tokio::test]
    async fn test_set_config_rejects_width_beyond_phy_mode() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_with_htmode(dir.path(), "HT20", "NOHT");

        let wifi = get(ctx.clone()).await.unwrap();
        assert_eq!(wifi.radios["default_radio1"].width, None);
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["wireless", "startwrt", "network", "firewall"],
        )
        .await
        .unwrap();
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();
        for (radio, width) in [("default_radio0", 80), ("default_radio1", 40)] {
            let mut radios = make_dual_radios();
            radios.get_mut(radio).unwrap().width = Some(width);
            let wifi = Wifi {
                radios,
                ssid: wifi.ssid.clone(),
                broadcast_separately: false,
                country: None,
                passwords: BTreeSet::new(),
            };
            let err = set_config(&ctx, &mut cfgs, &wifi, &lookup).unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidValue);
        }
    }

    #[tokio::test]
    async fn test_check_channels_rejects_unusable_blocks() {
        let dir = tempfile::tempdir().unwrap();
        setup_test_configs(dir.path());
        write_wireless_config_with_htmode(dir.path(), "HE20", "HE80");
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["wireless"]).await.unwrap();
        let bands = band_channels(IW_CHANNELS_US);

        let with_5g = |channel: &str, width: Option<u32>| {
            let mut radios = make_dual_radios();
            let radio = radios.get_mut("default_radio1").unwrap();
            radio.channel = channel.into();
            radio.width = width;
            radios
        };

        assert!(check_channels(&cfgs, &with_5g("165", None), &bands).is_err());
        assert!(check_channels(&cfgs, &with_5g("165", Some(20)), &bands).is_ok());
        assert!(check_channels(&cfgs, &with_5g("149", Some(160)), &bands).is_err());
        assert!(check_channels(&cfgs, &with_5g("36", Some(160)), &bands).is_ok());
        assert!(check_channels(&cfgs, &with_5g("auto", Some(160)), &bands).is_err());
        assert!(check_channels(&cfgs, &with_5g("auto", Some(80)), &bands).is_ok());
        // An unchanged radio is left alone even when its block is unusable.
        let empty = BTreeMap::new();
        assert!(check_channels(&cfgs, &with_5g("36", Some(80)), &empty).is_ok());
    }

    #[tokio::test]
    async fn test_check_channels_covers_a_radio_being_enabled() {
        let dir = tempfile::tempdir().unwrap();
        setup_test_configs(dir.path());
        write_wireless_config_with_htmode(dir.path(), "HE20", "HE80");
        let path = dir.path().join("wireless");
        let config = std::fs::read_to_string(&path).unwrap().replace(
            "\toption channel '36'\n",
            "\toption channel '165'\n\toption disabled '1'\n",
        );
        std::fs::write(path, config).unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["wireless"]).await.unwrap();
        let bands = band_channels(IW_CHANNELS_US);

        let mut radios = make_dual_radios();
        radios.get_mut("default_radio1").unwrap().channel = "165".into();
        let err = check_channels(&cfgs, &radios, &bands).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidValue);
        radios.get_mut("default_radio1").unwrap().width = Some(20);
        check_channels(&cfgs, &radios, &bands).unwrap();
        let mut radios = make_dual_radios_disabled();
        radios.get_mut("default_radio1").unwrap().channel = "165".into();
        check_channels(&cfgs, &radios, &bands).unwrap();
    }

    #[tokio::test]
    async fn test_check_channels_rejects_what_the_fcc_grant_disables() {
        let dir = tempfile::tempdir().unwrap();
        setup_test_configs(dir.path());
        write_wireless_config_dual_radio(dir.path(), "TestNet", "TestNet", "");
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["wireless"]).await.unwrap();
        let bands = band_channels(IW_CHANNELS_US_FCC_GRANT);

        let with_radio1 = |band: &str, channel: &str, width: Option<u32>| {
            let mut radios = make_dual_radios();
            let radio = radios.get_mut("default_radio1").unwrap();
            radio.band = band.into();
            radio.channel = channel.into();
            radio.width = width;
            radios
        };

        for width in [None, Some(20)] {
            assert!(check_channels(&cfgs, &with_radio1("5g", "52", width), &bands).is_err());
            assert!(check_channels(&cfgs, &with_radio1("5g", "149", width), &bands).is_ok());
            assert!(check_channels(&cfgs, &with_radio1("6g", "auto", width), &bands).is_err());
            assert!(check_channels(&cfgs, &with_radio1("6g", "1", width), &bands).is_err());
        }
        assert!(check_channels(&cfgs, &with_radio1("5g", "36", Some(160)), &bands).is_err());
    }

    #[tokio::test]
    async fn test_heal_unusable_channels() {
        let dir = tempfile::tempdir().unwrap();
        setup_test_configs(dir.path());
        let bands = band_channels(IW_CHANNELS_US);
        let (dir, bands) = (&dir, &bands);
        let narrow = |channel: &str, htmode: &str, disabled: bool| {
            let path = dir.path().join("wireless");
            write_wireless_config_with_htmode(dir.path(), "HE20", htmode);
            let config = std::fs::read_to_string(&path).unwrap().replace(
                "\toption channel '36'\n",
                &format!(
                    "\toption channel '{channel}'\n{}",
                    if disabled {
                        "\toption disabled '1'\n"
                    } else {
                        ""
                    }
                ),
            );
            std::fs::write(path, config).unwrap();
            async move {
                let arena = Arena::new();
                let mut cfgs = parse_all(dir.path(), &arena, &["wireless"]).await.unwrap();
                let narrowed = heal_unusable_channels(&mut cfgs, bands).unwrap();
                let htmode = cfgs["wireless"]
                    .sections
                    .iter()
                    .find(|s| s.name().as_deref() == Some("radio1"))
                    .unwrap()
                    .get::<WifiDevice>()
                    .unwrap()
                    .htmode;
                (narrowed, htmode)
            }
        };

        assert_eq!(
            narrow("165", "HE80", false).await,
            (
                vec!["radio1 channel 165 from 80 MHz to 20 MHz".into()],
                Some("HE20".into())
            )
        );
        assert_eq!(
            narrow("auto", "HE160", false).await,
            (
                vec!["radio1 channel auto from 160 MHz to 80 MHz".into()],
                Some("HE80".into())
            )
        );
        assert_eq!(
            narrow("36", "HE160", false).await,
            (vec![], Some("HE160".into()))
        );
        assert_eq!(
            narrow("165", "HE80", true).await,
            (vec![], Some("HE80".into()))
        );
        assert_eq!(
            narrow("165", "NOHT", false).await,
            (vec![], Some("NOHT".into()))
        );
        assert_eq!(
            narrow("52", "HE80", false).await,
            (vec![], Some("HE80".into()))
        );
        let no_bands = {
            let arena = Arena::new();
            write_wireless_config_with_htmode(dir.path(), "HE20", "HE80");
            let mut cfgs = parse_all(dir.path(), &arena, &["wireless"]).await.unwrap();
            heal_unusable_channels(&mut cfgs, &BTreeMap::new()).unwrap()
        };
        assert!(no_bands.is_empty());

        let path = dir.path().join("wireless");
        write_wireless_config_with_htmode(dir.path(), "HE20", "HE160");
        let config = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\toption channel '36'\n", "\toption channel '52'\n");
        std::fs::write(&path, config).unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["wireless"]).await.unwrap();
        assert_eq!(
            heal_unusable_channels(&mut cfgs, &band_channels(IW_CHANNELS_US_FCC_GRANT)).unwrap(),
            [
                "radio1 channel 52 to auto",
                "radio1 channel auto from 160 MHz to 80 MHz"
            ]
        );
        let radio1 = cfgs["wireless"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("radio1"))
            .unwrap()
            .get::<WifiDevice>()
            .unwrap();
        assert_eq!(
            (radio1.channel, radio1.htmode),
            (WifiChannel::Auto, Some("HE80".into()))
        );
    }

    #[tokio::test]
    async fn test_country_change_caps_width() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        write_wireless_config_with_htmode(dir.path(), "HE40", "HE160");

        let request = |width_5g: Option<u32>| {
            let mut radios = make_dual_radios();
            radios.get_mut("default_radio0").unwrap().width = Some(40);
            radios.get_mut("default_radio1").unwrap().width = width_5g;
            let mut passwords = BTreeSet::<Password<ProfileIdOpt>>::new();
            passwords.insert(Password {
                label: "Admin".into(),
                profile: None,
                password: "adminpass1".into(),
            });
            Wifi {
                ssid: "TestNet".into(),
                broadcast_separately: false,
                country: Some("US".into()),
                radios,
                passwords,
            }
        };

        for width in [None, Some(160)] {
            let err = set(ctx.clone(), DeserializeStdin(request(width)))
                .await
                .unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidValue);
        }
        set(ctx.clone(), DeserializeStdin(request(Some(80))))
            .await
            .unwrap();
        let written = std::fs::read_to_string(dir.path().join("wireless")).unwrap();
        assert!(written.contains("option htmode 'HE40'"), "{written}");
        assert!(written.contains("option htmode 'HE80'"), "{written}");
        assert!(written.contains("option country 'US'"), "{written}");
    }

    async fn repair_admin_wifi(network: &str, wireless: &str) -> (bool, String) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("network"), network).unwrap();
        std::fs::write(dir.path().join("wireless"), wireless).unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "wireless"])
            .await
            .unwrap();
        let repaired = repair_admin_wifi_vlan(&mut cfgs, 1, 10).unwrap();
        (repaired.changed, cfgs["wireless"].dump_str())
    }

    #[tokio::test]
    async fn an_admin_mapping_moves_with_its_passwords_whatever_its_name() {
        for kind in ["option", "list"] {
            let wireless = format!(
                "\
config wifi-vlan
\toption name 'vlan1'
\t{kind} network 'lan'
\toption iface 'main'
\toption vid '1'

config wifi-station
\toption iface 'main'
\toption key 'fixture-password'
\toption vid '1'
"
            );
            let (changed, written) = repair_admin_wifi(
                "config interface 'lan'\n\toption device 'br-lan.10'\n",
                &wireless,
            )
            .await;
            assert!(changed);
            assert_eq!(written, wireless.replace("vid '1'", "vid '10'"));
        }
    }

    #[tokio::test]
    async fn a_mapping_without_an_ap_keeps_admins_wifi_passwords() {
        let wireless = "\
config wifi-vlan
\toption name 'lan'
\toption network 'lan'
\toption vid '1'

config wifi-station
\toption label 'Explicit'
\toption iface 'main'
\toption key 'fixture-password'
\toption vid '1'
";
        let (changed, written) = repair_admin_wifi(
            "config interface 'lan'\n\toption device 'br-lan.10'\n\n\
             config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '10'\n",
            wireless,
        )
        .await;
        assert!(!changed);
        assert_eq!(written, wireless);
    }

    #[tokio::test]
    async fn another_networks_list_mapping_keeps_its_password() {
        let network = "config interface 'lan'\n\toption device 'br-lan.10'\n\n\
                       config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '10'\n";
        for vid in [1, 10] {
            let wireless = format!(
                "\
config wifi-vlan
\toption name 'other'
\tlist network 'other'
\toption iface 'main'
\toption vid '{vid}'

config wifi-station
\toption label 'Explicit'
\toption iface 'main'
\toption key 'fixture-password'
\toption vid '1'
"
            );
            let (changed, written) = repair_admin_wifi(network, &wireless).await;
            assert!(!changed);
            assert_eq!(written, wireless);
        }
    }

    #[tokio::test]
    async fn a_shared_password_keeps_its_admin_mapping() {
        let wireless = "\
config wifi-vlan
\toption name 'lan'
\toption network 'lan'
\toption iface 'main'
\toption vid '1'

config wifi-station
\toption key 'fixture-password'
\toption vid '1'
";
        let (changed, written) = repair_admin_wifi(
            "config interface 'lan'\n\toption device 'br-lan.10'\n",
            wireless,
        )
        .await;
        assert!(!changed);
        assert_eq!(written, wireless);
    }

    #[tokio::test]
    async fn a_router_without_a_radio_has_no_wifi_to_set() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());

        let wifi = get(ctx.clone()).await.unwrap();
        assert!(wifi.radios.is_empty());
        assert!(wifi.passwords.is_empty());

        let mut passwords = BTreeSet::<Password<ProfileIdOpt>>::new();
        passwords.insert(Password {
            label: "Admin".into(),
            profile: None,
            password: "adminpass1".into(),
        });
        let request = Wifi {
            ssid: "TestNet".into(),
            broadcast_separately: false,
            country: None,
            radios: BTreeMap::new(),
            passwords,
        };
        let err = set(ctx.clone(), DeserializeStdin(request))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidRequest);
        assert!(!dir.path().join("wireless").exists());

        reload_wifi(dir.path(), WifiReload::Restart).await.unwrap();
    }

    #[tokio::test]
    async fn an_unnamed_radio_counts_as_configured() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        std::fs::write(
            dir.path().join("wireless"),
            "\
config wifi-device
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'
",
        )
        .unwrap();

        assert!(radio_configured(dir.path()).await.unwrap());
        let err = get(ctx).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::UnnamedWirelessDevice);
    }

    #[tokio::test]
    async fn a_radio_without_an_access_point_stays_unrepresentable() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_test_configs(dir.path());
        std::fs::write(
            dir.path().join("wireless"),
            "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'
",
        )
        .unwrap();

        let err = get(ctx.clone()).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::CorruptedWifi);
    }
}
