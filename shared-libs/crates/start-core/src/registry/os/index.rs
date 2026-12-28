use std::collections::{BTreeMap, BTreeSet};

use exver::{Version, VersionRange};
use imbl_value::InternedString;
use serde::{Deserialize, Serialize};

use crate::prelude::*;
use crate::registry::asset::RegistryAsset;
use crate::registry::context::RegistryContext;
use crate::rpc_continuations::Guid;
use crate::s9pk::git_hash::GitHash;
use crate::s9pk::manifest::LocaleString;
use crate::sign::commitment::blake3::Blake3Commitment;

#[derive(Debug, Default, Deserialize, Serialize, HasModel, VisitFields)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct OsIndex {
    pub versions: OsVersionInfoMap,
}

rpc_toolkit::reflect_ts!(OsIndex);
rpc_toolkit::ts_export!(OsIndex, namespaces = [""]);

#[derive(Debug, Default, Deserialize, Serialize, VisitFields)]
pub struct OsVersionInfoMap(pub BTreeMap<Version, OsVersionInfo>);

rpc_toolkit::reflect_ts!(OsVersionInfoMap);
impl Map for OsVersionInfoMap {
    type Key = Version;
    type Value = OsVersionInfo;
    fn key_str(key: &Self::Key) -> Result<impl AsRef<str>, Error> {
        Ok(InternedString::from_display(key))
    }
    fn key_string(key: &Self::Key) -> Result<InternedString, Error> {
        Ok(InternedString::from_display(key))
    }
}

#[derive(Debug, Default, Deserialize, Serialize, HasModel, VisitFields)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct OsVersionInfo {
    pub release_notes: LocaleString,
    pub source_version: VersionRange,
    /// Commit that produced the OS image, if recorded at publication.
    #[serde(default)]
    pub git_hash: Option<GitHash>,
    /// Whether the release includes security fixes.
    #[serde(default)]
    pub security: bool,
    pub authorized: BTreeSet<Guid>,
    pub iso: BTreeMap<InternedString, RegistryAsset<Blake3Commitment>>,
    pub squashfs: BTreeMap<InternedString, RegistryAsset<Blake3Commitment>>,
    pub img: BTreeMap<InternedString, RegistryAsset<Blake3Commitment>>,
}

impl OsVersionInfo {
    pub(crate) fn require_git_hash(&self, expected: &GitHash) -> Result<(), Error> {
        self.require_build(Some(expected))
    }

    pub(super) fn require_build(&self, expected: Option<&GitHash>) -> Result<(), Error> {
        ensure_code!(
            self.git_hash.as_ref() == expected,
            ErrorKind::InvalidRequest,
            "{}",
            t!("registry.os.commit-changed")
        );
        Ok(())
    }

    pub(super) fn update_release_metadata(
        &mut self,
        release_notes: Option<LocaleString>,
        source_version: Option<VersionRange>,
        git_hash: Option<GitHash>,
        expected_git_hash: Option<GitHash>,
        security: Option<bool>,
    ) -> Result<(), Error> {
        if let Some(expected) = expected_git_hash {
            self.require_git_hash(&expected)?;
        }
        if let Some(release_notes) = release_notes {
            self.release_notes = release_notes;
        }
        if let Some(source_version) = source_version {
            self.source_version = source_version;
        }
        if let Some(git_hash) = git_hash {
            self.git_hash = Some(git_hash);
        }
        if let Some(security) = security {
            self.security = security;
        }
        Ok(())
    }
}

/// Provenance required of an indexed image build.
#[derive(Clone, Debug, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct OsVersionBuild {
    /// Null requires an unrecorded commit.
    #[serde(deserialize_with = "Option::deserialize")]
    #[visit(input_wire = "Option<GitHash>", type_attributes(visit::input_wire))]
    pub git_hash: Option<GitHash>,
}

rpc_toolkit::reflect_ts!(OsVersionBuild);

rpc_toolkit::reflect_ts!(OsVersionInfo);
rpc_toolkit::ts_export!(OsVersionInfo, namespaces = [""]);

pub async fn get_os_index(ctx: RegistryContext) -> Result<OsIndex, Error> {
    ctx.db.peek().await.into_index().into_os().de()
}

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;
    use crate::registry::os::version::AddVersionParams;

    #[test]
    fn release_metadata_updates_require_the_expected_image_commit() {
        let expected = "expected-build".parse().unwrap();
        let mut info = OsVersionInfo::default();
        assert!(info.require_git_hash(&expected).is_err());
        info.git_hash = Some("other-build".parse().unwrap());
        assert!(info.require_git_hash(&expected).is_err());
        info.git_hash = Some(expected.clone());
        info.require_git_hash(&expected).unwrap();
    }

    #[test]
    fn legacy_headlines_are_ignored() {
        let mut legacy = to_value(&OsVersionInfo::default()).unwrap();
        legacy["headline"] = "Old headline".into();
        let info: OsVersionInfo = from_value(legacy).unwrap();
        assert!(to_value(&info).unwrap().get("headline").is_none());
        let promotion = AddVersionParams::from_info("0.4.0.5".parse().unwrap(), &info);
        assert!(to_value(&promotion).unwrap().get("headline").is_none());
    }

    #[test]
    fn notes_round_trip_and_promote_without_headlines() {
        for notes in [
            json!("English notes"),
            json!({ "en_US": "English notes", "pl_PL": "Polskie informacje" }),
        ] {
            let wire = json!({
                "releaseNotes": notes,
                "sourceVersion": "*",
                "authorized": [],
                "iso": {},
                "squashfs": {},
                "img": {},
            });
            let info: OsVersionInfo = from_value(wire.clone()).unwrap();
            assert!(info.git_hash.is_none());
            assert!(!info.security);
            let mut expected = wire.clone();
            expected["gitHash"] = Value::Null;
            expected["security"] = false.into();
            assert_eq!(to_value(&info).unwrap(), expected);
            let promotion = AddVersionParams::from_info("0.4.0.5".parse().unwrap(), &info);
            assert_eq!(promotion.release_notes, info.release_notes);
            assert_eq!(
                to_value(&promotion).unwrap()["releaseNotes"],
                wire["releaseNotes"]
            );
        }
    }
}
