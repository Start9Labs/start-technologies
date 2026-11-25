//! DNSCrypt's signed public resolver and relay lists, downloaded and verified on the router.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};

use crate::prelude::*;

pub const DIR: &str = "/etc/startwrt/dnscrypt";
const RESOLVERS: &str = "public-resolvers.md";
const RELAYS: &str = "relays.md";
/// The key that `DNSCrypt/dnscrypt-resolvers` publishes in its `minisign.pub`.
const PUBLIC_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
const SOURCES: [&str; 2] = [
    "https://download.dnscrypt.info/resolvers-list/v3/",
    "https://raw.githubusercontent.com/DNSCrypt/dnscrypt-resolvers/master/v3/",
];
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY: Duration = Duration::from_secs(60 * 60);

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
    /// Unix seconds of the last verified download. Unset before the first.
    pub fetched_at: Option<u64>,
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

fn verify(content: &[u8], signature: &str) -> Result<(), Error> {
    let invalid = |e: minisign_verify::Error| {
        Error::new(
            eyre!("DNSCrypt list signature: {e}"),
            ErrorKind::InvalidRequest,
        )
    };
    let key = PublicKey::from_base64(PUBLIC_KEY).map_err(invalid)?;
    let signature = Signature::decode(signature).map_err(invalid)?;
    // DNSCrypt signs its lists in minisign's legacy, non-prehashed mode.
    key.verify(content, &signature, true).map_err(invalid)
}

async fn download(client: &reqwest::Client, name: &str) -> Result<Vec<u8>, Error> {
    let get = |url: String| async move {
        let response = client
            .get(&url)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| Error::new(eyre!("{url}: {e}"), ErrorKind::Network))?;
        response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| Error::new(eyre!("{url}: {e}"), ErrorKind::Network))
    };
    let mut last = None;
    for source in SOURCES {
        let attempt = async {
            let content = get(format!("{source}{name}")).await?;
            let signature = String::from_utf8_lossy(&get(format!("{source}{name}.minisig")).await?)
                .into_owned();
            verify(&content, &signature)?;
            Ok::<_, Error>(content)
        };
        match attempt.await {
            Ok(content) => return Ok(content),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| Error::new(eyre!("no list source"), ErrorKind::Network)))
}

/// Downloads both lists and keeps each that verifies. Returns whether a kept copy changed.
pub async fn refresh(dir: &Path) -> Result<bool, Error> {
    let client = reqwest::Client::new();
    tokio::fs::create_dir_all(dir).await?;
    let mut changed = false;
    for name in [RESOLVERS, RELAYS] {
        let content = download(&client, name).await?;
        let path = dir.join(name);
        if tokio::fs::read(&path).await.ok().as_deref() != Some(content.as_slice()) {
            let tmp = path.with_extension("md.tmp");
            tokio::fs::write(&tmp, &content).await?;
            tokio::fs::rename(&tmp, &path).await?;
            changed = true;
        } else {
            set_modified_now(&path);
        }
    }
    Ok(changed)
}

fn set_modified_now(path: &Path) {
    if let Ok(file) = std::fs::File::options().append(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn age(path: &Path) -> Option<Duration> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
}

/// The verified lists kept under `dir`, empty before the first download.
pub fn load(dir: &Path) -> DnscryptPresets {
    let read = |name| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    let fetched_at = std::fs::metadata(dir.join(RELAYS))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    DnscryptPresets {
        fetched_at,
        resolvers: parse_resolvers(&read(RESOLVERS)),
        relays: parse_relays(&read(RELAYS)),
    }
}

/// Relay stamps for servers whose relays are automatic.
pub fn automatic_relays(dir: &Path) -> Vec<String> {
    parse_relays(&std::fs::read_to_string(dir.join(RELAYS)).unwrap_or_default())
        .into_iter()
        .map(|r| r.stamp)
        .collect()
}

/// Rewrites the forwarder configs on a thread of its own: UCI parsing is `!Send`.
async fn heal_forwarders() -> Result<(), Error> {
    tokio::task::spawn_blocking(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(crate::dns::heal_forwarders("/etc/config"))
    })
    .await
    .map_err(|e| Error::new(eyre!("{e}"), ErrorKind::Unknown))?
}

/// Keeps the lists under `/etc/startwrt/dnscrypt` no older than a day.
pub async fn run() {
    let dir = PathBuf::from(DIR);
    loop {
        let stale = [RESOLVERS, RELAYS]
            .iter()
            .any(|name| age(&dir.join(name)).is_none_or(|age| age > MAX_AGE));
        if stale {
            match refresh(&dir).await {
                Ok(true) => {
                    if let Err(e) = heal_forwarders().await {
                        tracing::warn!("DNS forwarder update after a DNSCrypt list refresh: {e}");
                    }
                }
                Ok(false) => {}
                Err(e) => tracing::warn!("DNSCrypt list refresh failed: {e}"),
            }
        }
        tokio::time::sleep(RETRY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn load_is_empty_before_the_first_download() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), DnscryptPresets::default());
        assert!(automatic_relays(dir.path()).is_empty());
    }
}
