use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use crate::prelude::*;
use crate::util::sync::SyncMutex;
use crate::{PackageId, VolumeId};

/// A volume directory, as a normalized path relative to its volume root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LayerDir {
    pub(crate) volume_id: VolumeId,
    pub(crate) path: PathBuf,
}

impl LayerDir {
    fn overlap<'a>(
        &'a self,
        mut others: impl Iterator<Item = &'a Self>,
    ) -> Option<(&'a Self, &'a Self)> {
        others
            .find(|other| {
                self.volume_id == other.volume_id
                    && (self.path.starts_with(&other.path) || other.path.starts_with(&self.path))
            })
            .map(|other| (self, other))
    }
}

/// Tracks volume-layer leases by package storage, across ordinary and backup containers.
#[derive(Default)]
pub(crate) struct LayerClaims(SyncMutex<BTreeMap<PackageId, Vec<Weak<LayerClaim>>>>);

impl LayerClaims {
    /// Refuses overlap involving a writable layer, including overlap within the request.
    pub(super) fn claim(
        &self,
        package: &PackageId,
        readonly: &[LayerDir],
        writable: Option<&LayerDir>,
    ) -> Result<Arc<LayerClaim>, Error> {
        self.0.mutate(|packages| {
            packages.retain(|_, leases| {
                leases.retain(|lease| lease.strong_count() != 0);
                !leases.is_empty()
            });
            let leases = packages.entry(package.clone()).or_default();
            let active = leases.iter().filter_map(Weak::upgrade).collect::<Vec<_>>();
            let conflict =
                writable
                    .and_then(|dir| {
                        dir.overlap(readonly.iter().chain(
                            active.iter().flat_map(|lease| {
                                lease.readonly.iter().chain(lease.writable.iter())
                            }),
                        ))
                    })
                    .or_else(|| {
                        active
                            .iter()
                            .filter_map(|lease| lease.writable.as_ref())
                            .find_map(|dir| dir.overlap(readonly.iter()))
                    });
            if let Some((writable, other)) = conflict {
                return Err(Error::new(
                    eyre!(
                        "{}",
                        t!(
                            "service.effects.subcontainer.layer-in-use",
                            volume = writable.volume_id,
                            path = display(&writable.path),
                            other = display(&other.path)
                        )
                    ),
                    ErrorKind::InvalidRequest,
                ));
            }
            let lease = Arc::new(LayerClaim {
                readonly: readonly.to_vec(),
                writable: writable.cloned(),
            });
            leases.push(Arc::downgrade(&lease));
            Ok(lease)
        })
    }
}

fn display(path: &Path) -> String {
    Path::new("/").join(path).display().to_string()
}

#[derive(Debug)]
pub(super) struct LayerClaim {
    readonly: Vec<LayerDir>,
    writable: Option<LayerDir>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(volume: &str, path: &str) -> LayerDir {
        LayerDir {
            volume_id: volume.parse().unwrap(),
            path: path.into(),
        }
    }

    fn claim(
        registry: &LayerClaims,
        readonly: &[(&str, &str)],
        writable: Option<(&str, &str)>,
    ) -> Result<Arc<LayerClaim>, Error> {
        let readonly = readonly.iter().map(|(v, p)| dir(v, p)).collect::<Vec<_>>();
        let writable = writable.map(|(v, p)| dir(v, p));
        registry.claim(&"package".parse().unwrap(), &readonly, writable.as_ref())
    }

    #[test]
    fn readonly_layers_are_shared() {
        let registry = LayerClaims::default();
        let _a = claim(&registry, &[("main", "drivers")], None).unwrap();
        let _b = claim(&registry, &[("main", "drivers"), ("main", "")], None).unwrap();
    }

    #[test]
    fn writable_layer_refuses_same_ancestor_and_descendant_directories() {
        let registry = LayerClaims::default();
        let _held = claim(&registry, &[("main", "layers/drivers")], None).unwrap();
        for path in ["layers/drivers", "layers", "layers/drivers/sub", ""] {
            assert!(
                claim(&registry, &[], Some(("main", path))).is_err(),
                "{path:?} was accepted"
            );
        }
        assert!(claim(&registry, &[], Some(("main", "layers/tools"))).is_ok());
        assert!(claim(&registry, &[], Some(("other", "layers/drivers"))).is_ok());
    }

    #[test]
    fn readonly_layer_refuses_a_held_writable_layer() {
        let registry = LayerClaims::default();
        let _held = claim(&registry, &[], Some(("main", "layers/drivers"))).unwrap();
        assert!(claim(&registry, &[("main", "layers")], None).is_err());
        assert!(claim(&registry, &[("main", "layers/drivers/sub")], None).is_err());
        assert!(claim(&registry, &[("main", "layers/tools")], None).is_ok());
    }

    #[test]
    fn one_request_cannot_overlap_its_own_writable_layer() {
        let registry = LayerClaims::default();
        assert!(
            claim(
                &registry,
                &[("main", "layers")],
                Some(("main", "layers/drivers"))
            )
            .is_err()
        );
        assert!(
            claim(
                &registry,
                &[("main", "base")],
                Some(("main", "layers/drivers"))
            )
            .is_ok()
        );
    }

    #[test]
    fn claims_last_until_every_mount_owner_retires() {
        let registry = LayerClaims::default();
        let held = claim(&registry, &[], Some(("main", "layers/drivers"))).unwrap();
        let attachment = held.clone();
        drop(held);
        assert!(claim(&registry, &[("main", "layers/drivers")], None).is_err());
        drop(attachment);
        assert!(claim(&registry, &[("main", "layers/drivers")], None).is_ok());
    }

    #[test]
    fn different_packages_can_use_the_same_volume_and_path_names() {
        let registry = LayerClaims::default();
        let dir = dir("main", "layers/drivers");
        let package = "package".parse().unwrap();
        let other = "other".parse().unwrap();
        let _held = registry.claim(&package, &[], Some(&dir)).unwrap();
        assert!(registry.claim(&package, &[], Some(&dir)).is_err());
        assert!(registry.claim(&other, &[], Some(&dir)).is_ok());
    }

    #[test]
    fn a_refused_request_claims_nothing() {
        let registry = LayerClaims::default();
        let held = claim(&registry, &[], Some(("main", "a"))).unwrap();
        assert!(claim(&registry, &[("main", "b")], Some(("main", "a"))).is_err());
        drop(held);
        assert!(claim(&registry, &[], Some(("main", "b"))).is_ok());
    }
}
