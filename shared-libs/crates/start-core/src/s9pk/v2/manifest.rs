use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use clap::builder::ValueParserFactory;
use color_eyre::eyre::eyre;
use exver::{Version, VersionRange};
use imbl_value::{InOMap, InternedString};
use serde::{Deserialize, Serialize};

pub use crate::PackageId;
use crate::dependencies::Dependencies;
use crate::prelude::*;
use crate::registry::package::index::PackageMetadata;
use crate::s9pk::merkle_archive::directory_contents::DirectoryContents;
use crate::s9pk::merkle_archive::expected::{Expected, Filter};
use crate::s9pk::v2::pack::ImageConfig;
use crate::util::lshw::{LshwDevice, LshwDisplay, LshwProcessor};
use crate::util::serde::Regex;
use crate::util::{FromStrParser, VersionString, mime};
use crate::version::{Current, VersionT};
use crate::{ImageId, VolumeId};

pub(crate) fn current_version() -> Version {
    Current::default().semver()
}

#[derive(Clone, Debug, Deserialize, Serialize, HasModel, VisitFields)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct Manifest {
    pub id: PackageId,
    pub version: VersionString,
    pub can_migrate_to: VersionRange,
    pub can_migrate_from: VersionRange,
    #[serde(flatten)]
    pub metadata: PackageMetadata,
    pub images: BTreeMap<ImageId, ImageConfig>,
    pub volumes: BTreeSet<VolumeId>,
    /// Enables user-managed grants to shared volumes; grants default to none.
    #[serde(default)]
    pub shared_volumes: bool,
    #[serde(default)]
    pub dependencies: Dependencies,
    #[serde(default)]
    pub hardware_requirements: HardwareRequirements,
}

rpc_toolkit::reflect_ts!(Manifest);
rpc_toolkit::ts_export!(Manifest, namespaces = [""]);
impl Manifest {
    /// Fails unless this manifest declares exactly the requested package and version.
    /// A trusted signature establishes neither.
    pub fn ensure_identity(&self, id: &PackageId, version: &VersionString) -> Result<(), Error> {
        if &self.id == id && &self.version == version {
            return Ok(());
        }
        Err(Error::new(
            eyre!(
                "{}",
                t!(
                    "s9pk.manifest.identity-mismatch",
                    id = id,
                    version = version,
                    actual_id = self.id,
                    actual_version = self.version
                )
            ),
            ErrorKind::ValidateS9pk,
        ))
    }

    pub fn validate_for<'a, T: Clone>(
        &self,
        arch: Option<&str>,
        archive: &'a DirectoryContents<T>,
    ) -> Result<Filter, Error> {
        self.metadata.description.validate()?;

        let mut expected = Expected::new(archive);
        expected.check_file("manifest.json")?;
        expected.check_stem("icon", |ext| {
            ext.and_then(|e| e.to_str())
                .and_then(mime)
                .map_or(false, |mime| mime.starts_with("image/"))
        })?;
        expected.check_file("LICENSE.md")?;
        if let Err(e) = expected.check_file("instructions.md") {
            // backwards compatibility for s9pks built before instructions.md became required
            tracing::warn!("{e}");
            tracing::debug!("{e:?}");
        }
        // README.md is optional, but it has to be checked to be kept: this filter drops
        // every entry no check claims, so an unchecked README would be packed and then
        // immediately stripped.
        if let Err(e) = expected.check_file("README.md") {
            tracing::debug!("{e:?}");
        }
        expected.check_file("javascript.squashfs")?;
        for (dependency, _) in &self.dependencies.0 {
            let dep_path = Path::new("dependencies").join(dependency);
            let _ = expected.check_file(dep_path.join("metadata.json"));
            let _ = expected.check_stem(dep_path.join("icon"), |ext| {
                ext.and_then(|e| e.to_str())
                    .and_then(mime)
                    .map_or(false, |mime| mime.starts_with("image/"))
            });
        }
        if let Err(e) = expected.check_file(Path::new("assets.squashfs")) {
            // backwards compatibility for alpha s9pks - remove eventually
            if expected.check_dir("assets").is_err() {
                tracing::warn!("{e}");
                tracing::debug!("{e:?}");
                // return Err(e);
            }
        }
        for (image_id, config) in &self.images {
            let mut check_arch = |requested: &str| {
                let arch = config
                    .resolve_arch(requested, image_id, archive)
                    .unwrap_or(requested);
                expected.check_file(
                    Path::new("images")
                        .join(arch)
                        .join(image_id)
                        .with_extension("squashfs"),
                )?;
                expected.check_file(
                    Path::new("images")
                        .join(arch)
                        .join(image_id)
                        .with_extension("json"),
                )?;
                expected.check_file(
                    Path::new("images")
                        .join(arch)
                        .join(image_id)
                        .with_extension("env"),
                )?;
                Ok::<(), Error>(())
            };
            if let Some(arch) = arch {
                check_arch(arch)?;
            } else if let Some(arches) = &self.hardware_requirements.arch {
                for arch in arches {
                    check_arch(arch)?;
                }
            } else if config.emulate_missing && !config.arch.is_empty() {
                for arch in &config.arch {
                    check_arch(arch)?;
                }
            } else {
                return Err(Error::new(
                    eyre!(
                        "`emulateMissing` required for all images if no `arch` specified in `hardwareRequirements`"
                    ),
                    ErrorKind::ParseS9pk,
                ));
            }
        }
        Ok(expected.into_filter())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, VisitFields, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HardwareRequirements {
    #[serde(default)]
    pub device: Vec<DeviceFilter>,
    pub ram: Option<u64>,
    pub arch: Option<BTreeSet<InternedString>>,
}

rpc_toolkit::reflect_ts!(HardwareRequirements);
rpc_toolkit::ts_export!(HardwareRequirements, namespaces = [""]);
impl HardwareRequirements {
    /// Returns true if this s9pk's hardware requirements are satisfied by the given hardware.
    pub fn is_compatible(&self, hw: &crate::registry::device_info::HardwareInfo) -> bool {
        if let Some(arch) = &self.arch {
            if !arch.contains(&hw.arch) {
                return false;
            }
        }
        if let Some(ram) = self.ram {
            if hw.ram < ram {
                return false;
            }
        }
        if let Some(devices) = &hw.devices {
            for device_filter in &self.device {
                if !devices
                    .iter()
                    .filter(|d| d.class() == &*device_filter.class)
                    .any(|d| device_filter.matches(d))
                {
                    return false;
                }
            }
        }
        true
    }

    /// returns a value that can be used as a sort key to get most specific requirements first
    pub fn specificity_desc(&self) -> (u32, u32, u64) {
        (
            u32::MAX - self.device.len() as u32, // more device requirements = more specific
            self.arch.as_ref().map_or(u32::MAX, |a| a.len() as u32), // more arches = less specific
            self.ram.map_or(0, |r| r),           // more ram = more specific
        )
    }
}

#[derive(Clone, Debug, PartialEq, VisitVariants)]
#[visit(ts(type = "z.union([z.string(), z.record(z.string(), z.string())])"))]
pub enum LocaleString {
    Translated(String),
    LanguageMap(InOMap<InternedString, String>),
}

rpc_toolkit::reflect_ts!(LocaleString);
impl Default for LocaleString {
    fn default() -> Self {
        Self::Translated(String::new())
    }
}
impl std::str::FromStr for LocaleString {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Ok(parsed) = serde_json::from_str::<LocaleString>(s) {
            return Ok(parsed);
        }
        Ok(LocaleString::Translated(s.to_owned()))
    }
}
impl LocaleString {
    /// Resolves to the requested locale's exact or same-language translation, else the
    /// owner's declared default, else the alphabetically first locale's.
    ///
    /// Ties resolve alphabetically, never by stored key order; `localizeFor` in the shared
    /// web library applies the same rule.
    pub fn localize_for(&mut self, locale: Option<&str>, default: Option<&str>) {
        if let Self::LanguageMap(map) = self {
            let requested = locale
                .and_then(|locale| crate::best_locale(locale, map.keys().map(|l| &**l)))
                .map(InternedString::intern);
            let translated = requested
                .and_then(|l| map.remove(&l))
                .or_else(|| default.and_then(|default| map.remove(default)))
                .or_else(|| {
                    map.iter()
                        .min_by(|a, b| a.0.cmp(&b.0))
                        .map(|(_, v)| v.clone())
                })
                .unwrap_or_default();
            *self = Self::Translated(translated);
        }
    }
    /// Locales of a language map; none for a plain string.
    pub fn languages(&self) -> impl Iterator<Item = &InternedString> {
        match self {
            Self::LanguageMap(map) => Some(map.keys()),
            Self::Translated(_) => None,
        }
        .into_iter()
        .flatten()
    }
    pub fn localized_for(mut self, locale: Option<&str>, default: Option<&str>) -> String {
        self.localize_for(locale, default);
        if let Self::Translated(s) = self {
            s
        } else {
            unreachable!()
        }
    }
    pub fn localize(&mut self, default: Option<&str>) {
        self.localize_for(Some(&*rust_i18n::locale()), default);
    }
    pub fn localized(self, default: Option<&str>) -> String {
        self.localized_for(Some(&*rust_i18n::locale()), default)
    }
}
impl<'de> Deserialize<'de> for LocaleString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct LocaleStringVisitor;

        impl<'de> serde::de::Visitor<'de> for LocaleStringVisitor {
            type Value = LocaleString;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a string or a map of language codes to strings")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LocaleString::Translated(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(LocaleString::Translated(value))
            }

            fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
            where
                M: serde::de::MapAccess<'de>,
            {
                let language_map =
                    InOMap::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(LocaleString::LanguageMap(language_map))
            }
        }

        deserializer.deserialize_any(LocaleStringVisitor)
    }
}
impl Serialize for LocaleString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            LocaleString::Translated(s) => serializer.serialize_str(s),
            LocaleString::LanguageMap(map) => map.serialize(serializer),
        }
    }
}
impl ValueParserFactory for LocaleString {
    type Parser = FromStrParser<Self>;
    fn value_parser() -> Self::Parser {
        FromStrParser::new()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct DeviceFilter {
    pub description: String,
    #[visit(ts(type = "z.enum([\"processor\", \"display\"])"))]
    pub class: InternedString,
    pub product: Option<Regex>,
    pub vendor: Option<Regex>,

    pub capabilities: Option<BTreeSet<InternedString>>,

    pub driver: Option<InternedString>,
}

rpc_toolkit::reflect_ts!(DeviceFilter);
rpc_toolkit::ts_export!(DeviceFilter, namespaces = [""]);
// Omit description
impl PartialEq for DeviceFilter {
    fn eq(&self, other: &Self) -> bool {
        self.class == other.class
            && self.product == other.product
            && self.vendor == other.vendor
            && self.capabilities == other.capabilities
            && self.driver == other.driver
    }
}
impl DeviceFilter {
    pub fn matches(&self, device: &LshwDevice) -> bool {
        if &*self.class != device.class() {
            return false;
        }
        match device {
            LshwDevice::Processor(LshwProcessor {
                product,
                vendor,
                capabilities,
            }) => {
                if let Some(match_product) = &self.product {
                    if !product
                        .as_deref()
                        .map_or(false, |p| match_product.as_ref().is_match(p))
                    {
                        return false;
                    }
                }
                if let Some(match_vendor) = &self.vendor {
                    if !vendor
                        .as_deref()
                        .map_or(false, |v| match_vendor.as_ref().is_match(v))
                    {
                        return false;
                    }
                }
                if !self
                    .capabilities
                    .as_ref()
                    .map_or(true, |c| c.is_subset(capabilities))
                {
                    return false;
                }
                true
            }
            LshwDevice::Display(LshwDisplay {
                product,
                vendor,
                capabilities,
                driver,
            }) => {
                if let Some(match_product) = &self.product {
                    if !product
                        .as_deref()
                        .map_or(false, |p| match_product.as_ref().is_match(p))
                    {
                        return false;
                    }
                }
                if let Some(match_vendor) = &self.vendor {
                    if !vendor
                        .as_deref()
                        .map_or(false, |v| match_vendor.as_ref().is_match(v))
                    {
                        return false;
                    }
                }
                if !self
                    .capabilities
                    .as_ref()
                    .map_or(true, |c| c.is_subset(capabilities))
                {
                    return false;
                }
                if !self
                    .driver
                    .as_ref()
                    .map_or(true, |d| Some(d) == driver.as_ref())
                {
                    return false;
                }
                true
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, VisitFields, PartialEq)]
pub struct Description {
    pub short: LocaleString,
    pub long: LocaleString,
}

rpc_toolkit::reflect_ts!(Description);
rpc_toolkit::ts_export!(Description, namespaces = [""]);
impl Description {
    /// The marketplace tile clamps `short` to two lines and hides the rest —
    /// about 80 characters; the headroom is for locales that need more words
    /// to say the same thing. `long` is rendered unclamped.
    const SHORT_LIMIT: usize = 120;
    const LONG_LIMIT: usize = 2000;

    pub fn validate(&self) -> Result<(), Error> {
        let too_long = |value: &LocaleString, limit: usize| match value {
            LocaleString::Translated(s) => s.len() > limit,
            LocaleString::LanguageMap(map) => map.values().any(|s| s.len() > limit),
        };

        if too_long(&self.short, Self::SHORT_LIMIT) {
            return Err(Error::new(
                eyre!(
                    "Short description must be {} characters or less.",
                    Self::SHORT_LIMIT,
                ),
                crate::ErrorKind::ValidateS9pk,
            ));
        }
        if too_long(&self.long, Self::LONG_LIMIT) {
            return Err(Error::new(
                eyre!(
                    "Long description must be {} characters or less.",
                    Self::LONG_LIMIT,
                ),
                crate::ErrorKind::ValidateS9pk,
            ));
        }
        Ok(())
    }
}

#[test]
fn locale_resolution_prefers_requested_then_declared_default() {
    let text = || -> LocaleString {
        serde_json::from_str(r#"{"en_US":"English","de_DE":"Deutsch","pl_PL":"Polski"}"#).unwrap()
    };
    for (locale, default, expected) in [
        (Some("pl_PL"), Some("de_DE"), "Polski"),
        (Some("en_GB"), Some("de_DE"), "English"),
        (Some("zz_ZZ"), Some("de_DE"), "Deutsch"),
        (Some(""), Some("de_DE"), "Deutsch"),
        (None, Some("pl_PL"), "Polski"),
        (None, Some("de_DE"), "Deutsch"),
    ] {
        assert_eq!(text().localized_for(locale, default), expected);
    }
    for locale in [Some("zz_ZZ"), Some(""), None] {
        for default in [None, Some("ja_JP")] {
            assert_eq!(text().localized_for(locale, default), "Deutsch");
        }
    }
    let regional = || -> LocaleString {
        serde_json::from_str(r#"{"fr_FR":"France","en_US":"US","fr_BE":"Belgique","en_GB":"UK"}"#)
            .unwrap()
    };
    assert_eq!(regional().localized_for(Some("en_AU"), None), "UK");
    assert_eq!(regional().localized_for(Some("fr_CA"), None), "Belgique");
    assert_eq!(regional().localized_for(Some("ja_JP"), None), "UK");
    assert_eq!(
        LocaleString::LanguageMap(InOMap::default()).localized_for(Some(""), None),
        ""
    );
    assert_eq!(
        LocaleString::Translated("Plain".into()).localized_for(Some("pl_PL"), Some("de_DE")),
        "Plain"
    );
}

#[cfg(test)]
fn cross_arch_manifest() -> Manifest {
    serde_json::from_value(serde_json::json!({
        "id": "test",
        "version": "1.0.0:0",
        "canMigrateTo": "*",
        "canMigrateFrom": "*",
        "title": "Test",
        "description": { "short": "Test", "long": "Test" },
        "releaseNotes": "Test",
        "gitHash": null,
        "license": "MIT",
        "packageRepo": "https://example.com",
        "upstreamRepo": "https://example.com",
        "marketingUrl": null,
        "donationUrl": null,
        "osVersion": "0.4.0",
        "sdkVersion": "2.0.9",
        "hardwareAcceleration": false,
        "userspaceFilesystems": false,
        "virtualNetworking": false,
        "hardwareVirtualization": false,
        "plugins": [],
        "satisfies": [],
        "images": {
            "main": {
                "source": "packed",
                "arch": ["aarch64"],
                "emulateMissingAs": "x86_64",
                "nvidiaContainer": false
            }
        },
        "volumes": [],
        "dependencies": {},
        "hardwareRequirements": {
            "device": [],
            "ram": null,
            "arch": ["aarch64"]
        }
    }))
    .unwrap()
}

#[test]
fn identity_requires_the_requested_id_and_version() {
    let manifest = cross_arch_manifest();
    let id: PackageId = "test".parse().unwrap();
    let version: VersionString = "1.0.0:0".parse().unwrap();
    manifest.ensure_identity(&id, &version).unwrap();

    let other_id: PackageId = "other".parse().unwrap();
    for (id, version) in [
        (&other_id, version.clone()),
        (&id, "1.0.1:0".parse().unwrap()),
        (&id, "1.0.0:1".parse().unwrap()),
        (&id, "#knots:1.0.0:0".parse().unwrap()),
    ] {
        let err = manifest.ensure_identity(id, &version).unwrap_err();
        assert!(
            matches!(err.kind, ErrorKind::ValidateS9pk),
            "{id} {version}"
        );
    }
}

#[test]
fn legacy_emulation_uses_the_image_kept_in_a_cross_arch_backup() {
    let manifest = cross_arch_manifest();
    let image = manifest.images.values().next().unwrap();
    assert!(image.emulate_missing);
    let serialized = serde_json::to_value(image).unwrap();
    assert_eq!(serialized["emulateMissing"], true);
    assert_eq!(serialized["emulateMissingAs"], "x86_64");

    let mut archive = DirectoryContents::new();
    for path in [
        "manifest.json",
        "icon.png",
        "LICENSE.md",
        "instructions.md",
        "javascript.squashfs",
        "assets.squashfs",
        "images/aarch64/main.squashfs",
        "images/aarch64/main.json",
        "images/aarch64/main.env",
    ] {
        archive
            .insert_path(path, crate::s9pk::merkle_archive::Entry::file(()))
            .unwrap();
    }

    manifest.validate_for(Some("x86_64"), &archive).unwrap();
}

#[test]
fn current_emulation_flag_uses_only_the_boolean_field() {
    let image: ImageConfig = serde_json::from_value(serde_json::json!({
        "source": "packed",
        "arch": ["x86_64"],
        "emulateMissing": true,
        "nvidiaContainer": false
    }))
    .unwrap();

    assert!(image.emulate_missing);
    let serialized = serde_json::to_value(image).unwrap();
    assert_eq!(serialized["emulateMissing"], true);
    assert!(serialized.get("emulateMissingAs").is_none());
}

#[test]
fn legacy_null_emulation_fallback_migrates_to_false() {
    let image: ImageConfig = serde_json::from_value(serde_json::json!({
        "source": "packed",
        "arch": ["x86_64"],
        "emulateMissingAs": null,
        "nvidiaContainer": false
    }))
    .unwrap();

    assert!(!image.emulate_missing);
    let serialized = serde_json::to_value(image).unwrap();
    assert_eq!(serialized["emulateMissing"], false);
    assert!(serialized.get("emulateMissingAs").is_none());
}
