use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::VolumeId;
use crate::prelude::*;

/// A volume directory, as a normalized path relative to its volume root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LayerDir {
    pub(crate) volume_id: VolumeId,
    pub(crate) path: PathBuf,
}

impl LayerDir {
    fn overlaps(&self, other: &Self) -> bool {
        self.volume_id == other.volume_id
            && (self.path.starts_with(&other.path) || other.path.starts_with(&self.path))
    }
}

#[derive(Clone, Debug)]
struct Claim {
    dir: LayerDir,
    writable: bool,
}

/// Volume directories live subcontainers mount as layers.
///
/// A writable layer overlaps no other claimed directory, read-only or writable,
/// including those of its own subcontainer. Read-only layers may overlap each other.
#[derive(Default)]
pub(crate) struct LayerClaims {
    next: u64,
    claims: BTreeMap<u64, Vec<Claim>>,
}

impl LayerClaims {
    /// Claims the layers for one subcontainer, refusing any overlap with a writable layer.
    pub(crate) fn claim(
        registry: &Arc<Mutex<Self>>,
        readonly: Vec<LayerDir>,
        writable: Option<LayerDir>,
    ) -> Result<LayerClaim, Error> {
        let requested = readonly
            .into_iter()
            .map(|dir| Claim {
                dir,
                writable: false,
            })
            .chain(writable.map(|dir| Claim {
                dir,
                writable: true,
            }))
            .collect::<Vec<_>>();
        let mut claims = registry.lock().unwrap();
        for (i, claim) in requested.iter().enumerate() {
            let conflict = claims
                .claims
                .values()
                .flatten()
                .chain(requested[..i].iter())
                .find(|held| (held.writable || claim.writable) && held.dir.overlaps(&claim.dir));
            if let Some(held) = conflict {
                let (writable, other) = if claim.writable {
                    (&claim.dir, &held.dir)
                } else {
                    (&held.dir, &claim.dir)
                };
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
        }
        let id = claims.next;
        claims.next += 1;
        claims.claims.insert(id, requested);
        Ok(LayerClaim {
            registry: registry.clone(),
            id,
        })
    }
}

fn display(path: &Path) -> String {
    Path::new("/").join(path).display().to_string()
}

/// Holds a subcontainer's layer claims until dropped.
pub(crate) struct LayerClaim {
    registry: Arc<Mutex<LayerClaims>>,
    id: u64,
}

impl std::fmt::Debug for LayerClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LayerClaim").field("id", &self.id).finish()
    }
}

impl Drop for LayerClaim {
    fn drop(&mut self) {
        if let Ok(mut claims) = self.registry.lock() {
            claims.claims.remove(&self.id);
        }
    }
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
        registry: &Arc<Mutex<LayerClaims>>,
        readonly: &[(&str, &str)],
        writable: Option<(&str, &str)>,
    ) -> Result<LayerClaim, Error> {
        LayerClaims::claim(
            registry,
            readonly.iter().map(|(v, p)| dir(v, p)).collect(),
            writable.map(|(v, p)| dir(v, p)),
        )
    }

    #[test]
    fn readonly_layers_are_shared() {
        let registry = Arc::default();
        let _a = claim(&registry, &[("main", "drivers")], None).unwrap();
        let _b = claim(&registry, &[("main", "drivers"), ("main", "")], None).unwrap();
    }

    #[test]
    fn writable_layer_refuses_same_ancestor_and_descendant_directories() {
        let registry = Arc::default();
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
        let registry = Arc::default();
        let _held = claim(&registry, &[], Some(("main", "layers/drivers"))).unwrap();
        assert!(claim(&registry, &[("main", "layers")], None).is_err());
        assert!(claim(&registry, &[("main", "layers/drivers/sub")], None).is_err());
        assert!(claim(&registry, &[("main", "layers/tools")], None).is_ok());
    }

    #[test]
    fn one_request_cannot_overlap_its_own_writable_layer() {
        let registry = Arc::default();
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
    fn dropping_a_claim_releases_its_directories() {
        let registry = Arc::default();
        let held = claim(&registry, &[], Some(("main", "layers/drivers"))).unwrap();
        assert!(claim(&registry, &[("main", "layers/drivers")], None).is_err());
        drop(held);
        assert!(claim(&registry, &[("main", "layers/drivers")], None).is_ok());
    }

    #[test]
    fn a_refused_request_claims_nothing() {
        let registry = Arc::default();
        let held = claim(&registry, &[], Some(("main", "a"))).unwrap();
        assert!(claim(&registry, &[("main", "b")], Some(("main", "a"))).is_err());
        drop(held);
        assert!(claim(&registry, &[], Some(("main", "b"))).is_ok());
    }
}
