//! DNSCrypt's signed public resolver and relay lists, shipped with the firmware.

use std::io::Read;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

/// Snapshots from `build/gen-dnscrypt-lists.sh`.
static RESOLVERS_GZ: &[u8] = include_bytes!("../assets/dnscrypt/public-resolvers.md.gz");
static RELAYS_GZ: &[u8] = include_bytes!("../assets/dnscrypt/relays.md.gz");

/// One resolver or relay from a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct DnscryptPreset {
    pub name: String,
    /// The first line of the list's description.
    pub description: String,
    /// `address:port`.
    pub address: String,
    /// The name that a server's certificate is published under, such as `2.dnscrypt-cert.quad9.net`.
    pub provider_name: Option<String>,
    pub stamp: String,
}
rpc_toolkit::reflect_ts!(DnscryptPreset);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct DnscryptPresets {
    pub resolvers: Vec<DnscryptPreset>,
    pub relays: Vec<DnscryptPreset>,
}
rpc_toolkit::reflect_ts!(DnscryptPresets);

/// Parses a list: `## name`, description lines, then `sdns://` stamps, one preset per stamp
/// that `parse` accepts.
fn parse_list(
    text: &str,
    parse: impl Fn(&str) -> Option<(String, Option<String>)>,
) -> Vec<DnscryptPreset> {
    let mut presets = Vec::new();
    for entry in text.split("\n## ").skip(1) {
        let mut lines = entry.lines();
        let Some(name) = lines.next().map(str::trim) else {
            continue;
        };
        let mut description = None;
        let mut found = Vec::new();
        for line in lines.map(str::trim) {
            if line.starts_with("sdns://") {
                found.extend(parse(line).map(|parsed| (parsed, line.to_owned())));
            } else if description.is_none() && !line.is_empty() {
                description = Some(line.to_owned());
            }
        }
        for ((address, provider_name), stamp) in found {
            presets.push(DnscryptPreset {
                name: name.to_owned(),
                description: description.clone().unwrap_or_default(),
                address,
                provider_name,
                stamp,
            });
        }
    }
    presets
}

pub fn parse_resolvers(text: &str) -> Vec<DnscryptPreset> {
    parse_list(text, |stamp| {
        dnscrypt::Resolver::from_stamp(stamp)
            .ok()
            .map(|r| (r.addr.to_string(), Some(r.provider_name.into_owned())))
    })
}

pub fn parse_relays(text: &str) -> Vec<DnscryptPreset> {
    parse_list(text, |stamp| {
        dnscrypt::Relay::from_stamp(stamp)
            .ok()
            .map(|r| (r.addr.to_string(), None))
    })
}

fn gunzip(bytes: &[u8]) -> String {
    let mut text = String::new();
    if let Err(e) = flate2::read::GzDecoder::new(bytes).read_to_string(&mut text) {
        tracing::error!("embedded DNSCrypt list failed to load: {e}");
    }
    text
}

static PRESETS: LazyLock<DnscryptPresets> = LazyLock::new(|| DnscryptPresets {
    resolvers: parse_resolvers(&gunzip(RESOLVERS_GZ)),
    relays: parse_relays(&gunzip(RELAYS_GZ)),
});

pub fn presets() -> &'static DnscryptPresets {
    &PRESETS
}

/// Relay stamps for servers whose relays are automatic.
pub fn automatic_relays() -> Vec<String> {
    PRESETS.relays.iter().map(|r| r.stamp.clone()).collect()
}

#[cfg(test)]
mod tests {
    use minisign_verify::{PublicKey, Signature};

    use super::*;

    /// The key that `DNSCrypt/dnscrypt-resolvers` publishes in its `minisign.pub`.
    const PUBLIC_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";

    fn verify(content: &[u8], signature: &str) -> Result<(), minisign_verify::Error> {
        let key = PublicKey::from_base64(PUBLIC_KEY)?;
        // DNSCrypt signs its lists in minisign's legacy, non-prehashed mode.
        key.verify(content, &Signature::decode(signature)?, true)
    }

    const QUAD9: &str = "sdns://AQMAAAAAAAAADDkuOS45Ljk6ODQ0MyBnyEe4yHWM0SAkVUO-dWdG3zTfHYTAC4xHA2jfgh2GPhkyLmRuc2NyeXB0LWNlcnQucXVhZDkubmV0";
    const QUAD9_SECOND: &str = "sdns://AQMAAAAAAAAAFDE0OS4xMTIuMTEyLjExMjo4NDQzIGfIR7jIdYzRICRVQ751Z0bfNN8dhMALjEcDaN-CHYY-GTIuZG5zY3J5cHQtY2VydC5xdWFkOS5uZXQ";
    const RELAY: &str = "sdns://gRAxOTguNy41OC4yMjc6NDQz";
    const DOH: &str = "sdns://AgcAAAAAAAAABzEuMC4wLjEAEmRucy5jbG91ZGZsYXJlLmNvbQovZG5zLXF1ZXJ5";

    #[test]
    fn parses_resolvers_and_skips_other_protocols() {
        let text = format!(
            "# public-resolvers\n\nIntro text.\n\n## example-dnscrypt\n\nAn example resolver.\nMore text.\n\n{QUAD9}\n{QUAD9_SECOND}\n\n## example-doh\n\nA DoH resolver.\n\n{DOH}\n"
        );
        let resolvers = parse_resolvers(&text);
        let preset = |address: &str, stamp: &str| DnscryptPreset {
            name: "example-dnscrypt".into(),
            description: "An example resolver.".into(),
            address: address.into(),
            provider_name: Some("2.dnscrypt-cert.quad9.net".into()),
            stamp: stamp.into(),
        };
        assert_eq!(
            resolvers,
            [
                preset("9.9.9.9:8443", QUAD9),
                preset("149.112.112.112:8443", QUAD9_SECOND)
            ]
        );
    }

    #[test]
    fn parses_relays() {
        let text = format!("# relays\n\n## example-relay\n\nA relay.\n\n{RELAY}\n");
        let relays = parse_relays(&text);
        assert_eq!(relays.len(), 1);
        assert_eq!(relays[0].address, "198.7.58.227:443");
        assert!(parse_resolvers(&text).is_empty());
    }

    #[test]
    fn refuses_content_that_does_not_match_its_signature() {
        let signature = "untrusted comment: x\nRWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3\ntrusted comment: x\nx\n";
        assert!(verify(b"anything", signature).is_err());
    }

    #[test]
    fn shipped_lists_match_their_signatures() {
        verify(
            gunzip(RESOLVERS_GZ).as_bytes(),
            include_str!("../assets/dnscrypt/public-resolvers.md.minisig"),
        )
        .unwrap();
        verify(
            gunzip(RELAYS_GZ).as_bytes(),
            include_str!("../assets/dnscrypt/relays.md.minisig"),
        )
        .unwrap();
    }

    #[test]
    fn shipped_lists_have_resolvers_and_relays() {
        assert!(!presets().resolvers.is_empty());
        assert!(!automatic_relays().is_empty());
    }
}
