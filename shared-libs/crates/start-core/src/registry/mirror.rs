use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};

use patch_db::json_ptr::{JsonPointer, ROOT};
use patch_db::{Lineage, ModelExt, PatchDb};
use tokio::sync::{MutexGuard, watch};

use crate::prelude::*;
use crate::registry::device_info::WireCompatibility;
use crate::registry::locales::IndexLocales;
use crate::registry::package::icon::icons_dir;
use crate::registry::package::index::Requester;
use crate::registry::{FullIndex, RegistryDatabase};
use crate::rpc_continuations::Guid;
use crate::sign::AnyVerifyingKey;
use crate::util::future::NonDetachingJoinHandle;

type MirrorMap = BTreeMap<(Option<InternedString>, IndexView), Weak<IndexMirror>>;

#[derive(Default)]
pub struct IndexMirrors {
    mirrors: tokio::sync::Mutex<MirrorMap>,
}

impl IndexMirrors {
    pub async fn lock(&self) -> MutexGuard<'_, MirrorMap> {
        self.mirrors.lock().await
    }

    /// Mirrors some subscriber still holds.
    pub async fn live(&self) -> usize {
        self.lock()
            .await
            .values()
            .filter(|mirror| mirror.strong_count() > 0)
            .count()
    }
}

/// Client-specific presentation of the index; equal views share one mirror.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct IndexView {
    pub wire: WireCompatibility,
    /// Unset keeps every translation.
    language: Option<ViewLanguage>,
    locales: BTreeSet<InternedString>,
}

/// Translation each `LocaleString` in a view resolves to.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ViewLanguage {
    Locale(InternedString),
    /// Each owner's declared default, for a language matching none in the index.
    Default,
}

impl IndexView {
    /// A language matching none of the reader's visible locales shares the default view.
    pub fn localized(
        db: &Model<RegistryDatabase>,
        locales: &IndexLocales,
        key: Option<&AnyVerifyingKey>,
        wire: WireCompatibility,
        language: &str,
    ) -> Result<Self, Error> {
        let requester = Requester::resolve(db, key)?;
        let visible = locales.visible_to(db, requester.as_ref())?;
        let language = match crate::best_locale(language, visible.iter().copied()) {
            Some(locale) => ViewLanguage::Locale(InternedString::intern(locale)),
            None => ViewLanguage::Default,
        };
        Ok(Self {
            wire,
            language: Some(language),
            locales: visible.into_iter().map(InternedString::intern).collect(),
        })
    }

    fn has_current_locales(
        &self,
        root: &Value,
        key: Option<&AnyVerifyingKey>,
    ) -> Result<bool, Error> {
        if self.language.is_none() {
            return Ok(true);
        }
        let db: Model<RegistryDatabase> = root.clone().into();
        let requester = Requester::resolve(&db, key)?;
        let locales = IndexLocales::of(db.as_index())?;
        let visible = locales
            .visible_to(&db, requester.as_ref())?
            .into_iter()
            .map(InternedString::intern)
            .collect::<BTreeSet<_>>();
        Ok(visible == self.locales)
    }

    async fn project(
        &self,
        root: &Value,
        key: Option<&AnyVerifyingKey>,
        icons: &Path,
    ) -> Result<Option<Value>, Error> {
        if !self.has_current_locales(root, key)? {
            return Ok(None);
        }
        projected_root(root, key, self, icons).await.map(Some)
    }
}

impl From<WireCompatibility> for IndexView {
    fn from(wire: WireCompatibility) -> Self {
        Self {
            wire,
            language: None,
            locales: BTreeSet::new(),
        }
    }
}

/// Numbers its revisions with the main database's under a stable view epoch.
/// Public mirrors resume their predecessors' cursors within the retained window.
/// Localized mirrors retire when their visible locale inventory changes.
pub struct IndexMirror {
    pub db: PatchDb,
    epoch: InternedString,
    completion: watch::Receiver<Option<Arc<Error>>>,
    _sync: NonDetachingJoinHandle<()>,
}

/// The running binary's identity; a different build projects under different epochs.
fn binary_identity() -> &'static str {
    static IDENTITY: OnceLock<String> = OnceLock::new();
    IDENTITY.get_or_init(|| {
        let binary = if cfg!(target_os = "linux") {
            std::fs::File::open("/proc/self/exe")
        } else {
            std::env::current_exe().and_then(std::fs::File::open)
        };
        binary
            .and_then(|file| Ok(blake3::Hasher::new().update_reader(file)?.finalize()))
            .map(|hash| hash.to_hex().to_string())
            .unwrap_or_else(|error| {
                tracing::warn!(
                    "Cannot hash the registry binary; cursors will not survive a restart: {error}"
                );
                Guid::new().as_ref().to_owned()
            })
    })
}

fn view_epoch(
    binary: &str,
    lineage: &Lineage,
    key: Option<&AnyVerifyingKey>,
    view: &IndexView,
) -> InternedString {
    let key = key.map(|key| key.interned_der64());
    let identity = format!(
        "{binary}\0{lineage}\0{}\0{:?}\0{:?}",
        key.as_deref().unwrap_or(""),
        view.wire,
        view.language,
    );
    InternedString::intern(&blake3::hash(identity.as_bytes()).to_hex()[..16])
}

impl IndexMirror {
    /// A public mirror retains the latest contiguous projectable suffix of the source window.
    /// A view selected by a reader's grants starts from the current snapshot.
    async fn spawn(
        main: &TypedPatchDb<RegistryDatabase>,
        key: Option<AnyVerifyingKey>,
        view: IndexView,
        datadir: &Path,
        binary: &str,
    ) -> Result<Arc<Self>, Error> {
        let icons = icons_dir(datadir);
        let epoch = view_epoch(binary, &main.lineage().await, key.as_ref(), &view);
        let window = match key {
            None => main.window_and_sub().await,
            Some(_) => None,
        };
        let (base, revisions, mut sub) = match window {
            Some(window) => window,
            None => {
                let (dump, sub) = main.dump_and_sub(JsonPointer::default()).await;
                (dump, Vec::new(), sub)
            }
        };
        let mut root = base.value;
        let mut built: Result<Option<PatchDb>, Error> = Ok(None);
        for (id, revision) in std::iter::once((base.id, None))
            .chain(revisions.into_iter().map(|rev| (rev.id, Some(rev))))
        {
            if let Some(revision) = revision {
                patch_db::json_patch::patch(&mut root, &revision.patch)
                    .map_err(|e| Error::new(eyre!("{e}"), ErrorKind::Database))?;
            }
            built = match (built, view.project(&root, key.as_ref(), &icons).await) {
                (Ok(Some(db)), Ok(Some(visible))) => {
                    db.put_at(&ROOT, &visible, id).await?;
                    Ok(Some(db))
                }
                (_, Ok(Some(visible))) => {
                    Ok(Some(PatchDb::in_memory_at(visible, id, epoch.clone())))
                }
                (_, Ok(None)) => Ok(None),
                (_, Err(error)) => Err(error),
            };
        }
        let db = built?.ok_or_else(|| {
            Error::new(
                eyre!("{}", rust_i18n::t!("error.cancelled")),
                ErrorKind::Cancelled,
            )
        })?;
        let mirror = db.clone();
        let (completed, completion) = watch::channel(None);
        let sync = tokio::spawn(async move {
            while let Some(rev) = sub.recv().await {
                let res = async {
                    patch_db::json_patch::patch(&mut root, &rev.patch)
                        .map_err(|e| Error::new(eyre!("{e}"), ErrorKind::Database))?;
                    let Some(next) = view.project(&root, key.as_ref(), &icons).await? else {
                        return Ok(false);
                    };
                    mirror.put_at(&ROOT, &next, rev.id).await?;
                    Ok::<_, Error>(true)
                }
                .await;
                match res {
                    Ok(true) => (),
                    Ok(false) => break,
                    Err(e) => {
                        tracing::error!("Error mirroring registry index: {e}");
                        tracing::debug!("{e:?}");
                        completed.send_replace(Some(Arc::new(e)));
                        break;
                    }
                }
            }
        });
        Ok(Arc::new(Self {
            db,
            epoch,
            completion,
            _sync: sync.into(),
        }))
    }

    pub fn epoch(&self) -> &InternedString {
        &self.epoch
    }

    pub async fn closed(&self) -> Result<(), Error> {
        let mut completion = self.completion.clone();
        let _ = completion.wait_for(|error| error.is_some()).await;
        match &*completion.borrow() {
            Some(error) => Err(error.clone_output()),
            None => Ok(()),
        }
    }

    fn is_running(&self) -> bool {
        self.completion.borrow().is_none() && self.completion.has_changed().is_ok()
    }
}

/// Public-only readers share the public mirror until they resubscribe.
pub fn mirror_key(
    db: &Model<RegistryDatabase>,
    key: Option<AnyVerifyingKey>,
) -> Result<Option<AnyVerifyingKey>, Error> {
    Ok(match Requester::resolve(db, key.as_ref())? {
        Some(requester)
            if requester.admin
                || db
                    .as_index()
                    .as_package()
                    .grants_private_access(&requester)? =>
        {
            key
        }
        _ => None,
    })
}

pub async fn index_mirror(
    mirrors: &IndexMirrors,
    main: &TypedPatchDb<RegistryDatabase>,
    key: Option<AnyVerifyingKey>,
    view: IndexView,
    datadir: &Path,
) -> Result<Arc<IndexMirror>, Error> {
    let identity = (key.as_ref().map(|key| key.interned_der64()), view.clone());
    let mut map = mirrors.lock().await;
    if let Some(mirror) = map
        .get(&identity)
        .and_then(Weak::upgrade)
        .filter(|m| m.is_running())
    {
        return Ok(mirror);
    }
    let mirror = IndexMirror::spawn(main, key, view, datadir, binary_identity()).await?;
    map.retain(|_, m| m.strong_count() > 0);
    map.insert(identity, Arc::downgrade(&mirror));
    Ok(mirror)
}

async fn projected_root(
    root: &Value,
    key: Option<&AnyVerifyingKey>,
    view: &IndexView,
    icons: &Path,
) -> Result<Value, Error> {
    let mut index = visible_index(root.clone().into(), key)?;
    match &view.language {
        Some(ViewLanguage::Locale(locale)) => index.localize_for(Some(locale))?,
        Some(ViewLanguage::Default) => index.localize_for(None)?,
        None => (),
    }
    let mut visible = imbl_value::json!({ "index": index.into_value() });
    view.wire
        .project(icons, "index", &Value::Null, &mut visible["index"])
        .await?;
    Ok(visible)
}

fn visible_index(
    db: Model<RegistryDatabase>,
    key: Option<&AnyVerifyingKey>,
) -> Result<Model<FullIndex>, Error> {
    let requester = Requester::resolve(&db, key)?;
    let mut index = db.into_index();
    index.retain_visible(requester.as_ref())?;
    Ok(index)
}

#[cfg(test)]
mod tests {
    mod compatibility;

    use imbl_value::json;

    use super::*;
    use crate::registry::db::{DbCursor, subscription_start};
    use crate::rpc_continuations::Guid;

    fn key() -> AnyVerifyingKey {
        crate::sign::AnySigningKey::Ed25519(ed25519_dalek::SigningKey::from_bytes(&[7; 32]))
            .verifying_key()
    }

    fn package(private: bool, reader: &Guid) -> Value {
        let mut asset = json!({ "readers": [reader] });
        if private {
            asset["private"] = json!({
                "key": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                "iv": "AgICAgICAgICAgICAgICAg",
            });
        }
        json!({
            "authorized": {},
            "categories": [],
            "versions": { "1.0.0:0": { "releaseNotes": "notes", "s9pks": [[{}, asset]] } },
        })
    }

    /// The reader key is both a registered signer and a reader-directory entry.
    fn root(private: bool, reader: &Guid, admins: &[&Guid]) -> Value {
        json!({
            "migrations": [],
            "admins": admins,
            "index": {
                "name": null,
                "icon": null,
                "description": null,
                "os": { "versions": {} },
                "signers": {
                    reader.as_ref(): { "name": "reader", "contact": [], "keys": [key()] },
                },
                "readers": {
                    reader.as_ref(): { "label": "reader", "key": key() },
                },
                "package": {
                    "categories": {},
                    "packages": {
                        "public": package(false, reader),
                        "secret": package(private, reader),
                    },
                },
            },
        })
    }

    fn secret_s9pk(root: &mut Value) -> &mut Value {
        &mut root["index"]["package"]["packages"]["secret"]["versions"]["1.0.0:0"]["s9pks"][0][1]
    }

    fn packages(root: &Value) -> Vec<String> {
        root["index"]["package"]["packages"]
            .as_object()
            .unwrap()
            .keys()
            .map(|k| k.to_string())
            .collect()
    }

    async fn visible_root(root: &Value, key: Option<&AnyVerifyingKey>) -> Value {
        projected_root(root, key, &IndexView::default(), Path::new(""))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn visible_root_hides_private_packages_from_everyone_else() {
        let reader = Guid::new();
        let private = root(true, &reader, &[]);
        let visible = visible_root(&private, None).await;
        assert_eq!(packages(&visible), ["public"]);
        assert!(visible.get("admins").is_none());
        let stranger =
            crate::sign::AnySigningKey::Ed25519(ed25519_dalek::SigningKey::from_bytes(&[8; 32]))
                .verifying_key();
        assert_eq!(
            packages(&visible_root(&private, Some(&stranger)).await),
            ["public"]
        );
        assert_eq!(
            packages(&visible_root(&private, Some(&key())).await),
            ["public", "secret"]
        );
        assert_eq!(
            packages(&visible_root(&root(false, &reader, &[]), None).await),
            ["public", "secret"]
        );
    }

    #[test]
    fn only_admins_and_private_readers_get_their_own_mirror() {
        let reader = Guid::new();
        let stranger =
            crate::sign::AnySigningKey::Ed25519(ed25519_dalek::SigningKey::from_bytes(&[8; 32]))
                .verifying_key();
        let mirror_key_in =
            |root: Value, key: Option<AnyVerifyingKey>| mirror_key(&root.into(), key).unwrap();
        assert_eq!(mirror_key_in(root(true, &reader, &[]), None), None);
        assert_eq!(
            mirror_key_in(root(true, &reader, &[]), Some(stranger)),
            None
        );
        assert_eq!(mirror_key_in(root(false, &reader, &[]), Some(key())), None);
        assert_eq!(
            mirror_key_in(root(true, &reader, &[]), Some(key())),
            Some(key())
        );
        assert_eq!(
            mirror_key_in(root(false, &reader, &[&reader]), Some(key())),
            Some(key())
        );
    }

    #[tokio::test]
    async fn mirror_rechecks_grants_admin_status_and_enrolled_keys() {
        let reader = Guid::new();
        let permitted = root(true, &reader, &[]);
        let mut denied = permitted.clone();
        secret_s9pk(&mut denied)["readers"] = json!([]);
        let mut admin = denied.clone();
        admin["admins"] = json!([reader]);
        let mut revoked = permitted.clone();
        revoked["index"]["readers"] = json!({});

        let main = TypedPatchDb::<RegistryDatabase>::load_unchecked(PatchDb::in_memory());
        main.put(&JsonPointer::<&str>::default(), &denied)
            .await
            .unwrap();
        let mirrors = IndexMirrors::default();
        let own = index_mirror(
            &mirrors,
            &main,
            Some(key()),
            IndexView::default(),
            Path::new(""),
        )
        .await
        .unwrap();
        let (dump, mut sub) = own.db.dump_and_sub(JsonPointer::default()).await;
        let mut view = dump.value;
        assert_eq!(packages(&view), ["public"]);

        for (state, private_visible) in [
            (permitted.clone(), true),
            (denied.clone(), false),
            (admin, true),
            (denied, false),
            (permitted, true),
            (revoked, false),
        ] {
            main.put(&JsonPointer::<&str>::default(), &state)
                .await
                .unwrap();
            let revision = tokio::time::timeout(std::time::Duration::from_secs(5), sub.recv())
                .await
                .unwrap()
                .unwrap();
            patch_db::json_patch::patch(&mut view, &revision.patch).unwrap();
            assert_eq!(
                packages(&view).contains(&"secret".to_owned()),
                private_visible
            );
        }
    }

    #[tokio::test]
    async fn localized_mirrors_retire_when_language_matching_changes() {
        for (language, before, after, expected) in [
            (
                "de_DE",
                json!({ "en_US": "English" }),
                json!({ "en_US": "English", "de_DE": "Deutsch" }),
                "Deutsch",
            ),
            (
                "en_GB",
                json!({ "en_US": "US English" }),
                json!({ "en_US": "US English", "en_GB": "GB English" }),
                "GB English",
            ),
            (
                "de_DE",
                json!({ "en_US": "English", "de_DE": "Deutsch" }),
                json!({ "en_US": "English" }),
                "English",
            ),
        ] {
            let main = TypedPatchDb::<RegistryDatabase>::load_unchecked(PatchDb::in_memory());
            main.put(
                &JsonPointer::<&str>::default(),
                &json!({
                    "admins": [],
                    "index": {
                        "description": before,
                        "defaultLocale": "en_US",
                        "package": { "categories": {}, "packages": {} },
                        "os": { "versions": {} },
                    },
                }),
            )
            .await
            .unwrap();
            let snapshot = main.peek().await;
            let view = IndexView::localized(
                &snapshot,
                &IndexLocales::of(snapshot.as_index()).unwrap(),
                None,
                WireCompatibility::default(),
                language,
            )
            .unwrap();
            let mirrors = IndexMirrors::default();
            let localized = index_mirror(&mirrors, &main, None, view.clone(), Path::new(""))
                .await
                .unwrap();
            let canonical =
                index_mirror(&mirrors, &main, None, IndexView::default(), Path::new(""))
                    .await
                    .unwrap();
            let (_, mut canonical_sub) = canonical.db.dump_and_sub("/index".parse().unwrap()).await;
            main.put(
                &"/index/description".parse::<JsonPointer>().unwrap(),
                &after,
            )
            .await
            .unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), localized.closed())
                .await
                .unwrap()
                .unwrap();
            assert!(!localized.is_running());
            tokio::time::timeout(std::time::Duration::from_secs(5), canonical_sub.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(canonical.is_running());

            let stale =
                IndexMirror::spawn(&main, None, view, Path::new(""), binary_identity()).await;
            assert!(matches!(stale, Err(error) if error.kind == ErrorKind::Cancelled));
            let snapshot = main.peek().await;
            let view = IndexView::localized(
                &snapshot,
                &IndexLocales::of(snapshot.as_index()).unwrap(),
                None,
                WireCompatibility::default(),
                language,
            )
            .unwrap();
            let fresh = index_mirror(&mirrors, &main, None, view, Path::new(""))
                .await
                .unwrap();
            assert!(!Arc::ptr_eq(&localized, &fresh));
            assert_eq!(
                fresh
                    .db
                    .dump(&"/index/description".parse::<JsonPointer>().unwrap())
                    .await
                    .value,
                json!(expected)
            );
        }
    }

    /// A registry database whose log was last compacted at `revision`.
    async fn compacted_at(
        path: &Path,
        revision: u64,
        root: &Value,
    ) -> TypedPatchDb<RegistryDatabase> {
        let mut file = Vec::new();
        serde_cbor::into_writer(&revision, &mut file).unwrap();
        serde_cbor::into_writer(root, &mut file).unwrap();
        tokio::fs::write(path, file).await.unwrap();
        TypedPatchDb::load_unchecked(PatchDb::open(path).await.unwrap())
    }

    async fn reopen(path: &Path) -> TypedPatchDb<RegistryDatabase> {
        TypedPatchDb::load_unchecked(PatchDb::open(path).await.unwrap())
    }

    async fn view(main: &TypedPatchDb<RegistryDatabase>, binary: &str) -> Arc<IndexMirror> {
        IndexMirror::spawn(main, None, IndexView::default(), Path::new(""), binary)
            .await
            .unwrap()
    }

    /// A subscriber's cursor and the value it holds there.
    struct Saved {
        ptr: JsonPointer,
        cursor: DbCursor,
        value: Value,
    }

    async fn save(mirror: &IndexMirror, ptr: &JsonPointer) -> Saved {
        let (start, _) = subscription_start(mirror, ptr.clone(), None).await;
        Saved {
            ptr: ptr.clone(),
            cursor: DbCursor {
                epoch: start.epoch,
                id: start.id,
            },
            value: start.value.unwrap(),
        }
    }

    /// Whether the cursor resumed, after checking it reaches what a fresh dump holds. A cursor
    /// inside an array a replayed revision shifted gets a dump.
    async fn resumes(mirror: &IndexMirror, saved: &Saved) -> bool {
        let (start, _) = subscription_start(mirror, saved.ptr.clone(), Some(&saved.cursor)).await;
        let fresh = mirror.db.dump(&saved.ptr).await;
        assert_eq!(start.id, fresh.id);
        let Some(revisions) = start.revisions else {
            assert_eq!(start.value.as_ref(), Some(&fresh.value));
            return false;
        };
        assert_eq!(start.epoch, saved.cursor.epoch);
        let mut value = saved.value.clone();
        for revision in revisions {
            let revision: patch_db::Revision = from_value(revision).unwrap();
            patch_db::json_patch::patch(&mut value, &revision.patch).unwrap();
        }
        assert_eq!(value, fresh.value, "{}", saved.ptr);
        true
    }

    #[tokio::test]
    async fn a_localized_view_resumes_from_its_first_valid_state() {
        let datadir = tempfile::tempdir().unwrap();
        let path = datadir.path().join("registry.db");
        let main = reopen(&path).await;
        assert_eq!(main.window().await, (0, 0));
        main.put(&ROOT, &RegistryDatabase::init()).await.unwrap();
        let ptr = "/index/description".parse::<JsonPointer>().unwrap();
        main.put(&ptr, &json!({ "en_US": "First" })).await.unwrap();

        let snapshot = main.peek().await;
        let localized = IndexView::localized(
            &snapshot,
            &IndexLocales::of(snapshot.as_index()).unwrap(),
            None,
            WireCompatibility::default(),
            "en_US",
        )
        .unwrap();
        let first = IndexMirror::spawn(&main, None, localized.clone(), datadir.path(), "a")
            .await
            .unwrap();
        let saved = save(&first, &"/index".parse().unwrap()).await;
        assert_eq!(saved.value["description"], json!("First"));
        drop(first);
        main.put(&ptr, &json!({ "en_US": "Second" })).await.unwrap();
        drop(main);

        let main = reopen(&path).await;
        let restarted = IndexMirror::spawn(&main, None, localized, datadir.path(), "a")
            .await
            .unwrap();
        assert!(resumes(&restarted, &saved).await);
        assert_eq!(restarted.db.dump(&ptr).await.value, json!("Second"));
    }

    #[tokio::test]
    async fn a_view_selected_by_reader_grants_starts_with_a_snapshot() {
        let datadir = tempfile::tempdir().unwrap();
        let main = reopen(&datadir.path().join("registry.db")).await;
        let admin = Guid::new();
        main.put(&ROOT, &root(false, &admin, &[&admin]))
            .await
            .unwrap();
        let index: JsonPointer = "/index".parse().unwrap();
        let first =
            IndexMirror::spawn(&main, Some(key()), IndexView::default(), Path::new(""), "a")
                .await
                .unwrap();
        let saved = save(&first, &index).await;
        drop(first);
        main.put(&"/index/name".parse::<JsonPointer>().unwrap(), &"renamed")
            .await
            .unwrap();
        let rebuilt =
            IndexMirror::spawn(&main, Some(key()), IndexView::default(), Path::new(""), "a")
                .await
                .unwrap();
        assert!(!resumes(&rebuilt, &saved).await);
        let live = save(&rebuilt, &index).await;
        main.put(&"/index/name".parse::<JsonPointer>().unwrap(), &"again")
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while rebuilt.db.sequence().await < main.sequence().await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(resumes(&rebuilt, &live).await);
    }

    #[tokio::test]
    async fn views_resume_cursors_from_the_last_compaction_across_restarts() {
        let datadir = tempfile::tempdir().unwrap();
        let path = datadir.path().join("registry.db");
        let reader = Guid::new();
        let categories: JsonPointer = "/index/package/packages/public/categories".parse().unwrap();
        let removed = categories.clone().join_end_idx(2);
        let index: JsonPointer = "/index".parse().unwrap();
        let mut initial = root(false, &reader, &[]);
        initial["index"]["package"]["packages"]["public"]["categories"] =
            json!(["first", "second", "third"]);
        let main = compacted_at(&path, 4090, &initial).await;

        let first = view(&main, "a").await;
        let at_base = [save(&first, &index).await, save(&first, &removed).await];
        assert_eq!(at_base[0].cursor.id, 4090);
        assert_eq!(at_base[1].value, json!("third"));
        main.put(&categories, &["first", "second"]).await.unwrap();
        let mid = save(&first, &index).await;
        drop(first);

        main.put(&categories, &["first"]).await.unwrap();
        let rebuilt = view(&main, "a").await;
        for saved in at_base.iter().chain([&mid]) {
            assert_eq!(
                resumes(&rebuilt, saved).await,
                saved.ptr == index,
                "{}",
                saved.ptr
            );
        }
        drop((rebuilt, main));

        for _ in 0..2 {
            let main = reopen(&path).await;
            let restarted = view(&main, "a").await;
            for saved in at_base.iter().chain([&mid]) {
                assert_eq!(
                    resumes(&restarted, saved).await,
                    saved.ptr == index,
                    "{}",
                    saved.ptr
                );
            }
            assert!(!resumes(&*view(&main, "b").await, &mid).await);
        }

        let main = reopen(&path).await;
        for n in 0..4 {
            main.put(&"/index/name".parse::<JsonPointer>().unwrap(), &n)
                .await
                .unwrap();
        }
        assert_eq!(main.sequence().await, 4096);
        let at_compaction = save(&*view(&main, "a").await, &index).await;
        assert_eq!(at_compaction.cursor.id, 4096);
        main.put(&"/index/name".parse::<JsonPointer>().unwrap(), &"after")
            .await
            .unwrap();
        drop(main);
        let main = reopen(&path).await;
        assert_eq!(main.window().await.0, 4096);
        let restarted = view(&main, "a").await;
        assert!(resumes(&restarted, &at_compaction).await);
        assert!(!resumes(&restarted, &at_base[0]).await);
        drop((restarted, main));

        let mut file = tokio::fs::read(&path).await.unwrap();
        file.extend([0xa1, 0x61]);
        tokio::fs::write(&path, file).await.unwrap();
        let main = reopen(&path).await;
        assert!(!resumes(&*view(&main, "a").await, &at_compaction).await);
    }

    #[tokio::test]
    async fn mirror_follows_visibility_changes() {
        let reader = Guid::new();
        let main = TypedPatchDb::<RegistryDatabase>::load_unchecked(PatchDb::in_memory());
        main.put(&JsonPointer::<&str>::default(), &root(true, &reader, &[]))
            .await
            .unwrap();
        let mirrors = IndexMirrors::default();
        let public = index_mirror(&mirrors, &main, None, IndexView::default(), Path::new(""))
            .await
            .unwrap();
        let shared = index_mirror(&mirrors, &main, None, IndexView::default(), Path::new(""))
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&public, &shared));
        let own = index_mirror(
            &mirrors,
            &main,
            Some(key()),
            IndexView::default(),
            Path::new(""),
        )
        .await
        .unwrap();
        let (dump, mut sub) = public.db.dump_and_sub("/index".parse().unwrap()).await;
        assert_eq!(packages(&json!({ "index": dump.value })), ["public"]);
        assert_eq!(
            packages(&own.db.dump(&JsonPointer::<&str>::default()).await.value),
            ["public", "secret"]
        );

        let mut published = root(true, &reader, &[]);
        secret_s9pk(&mut published)
            .as_object_mut()
            .unwrap()
            .remove("private");
        main.put(&JsonPointer::<&str>::default(), &published)
            .await
            .unwrap();
        sub.recv().await.unwrap();
        assert_eq!(
            packages(&public.db.dump(&JsonPointer::<&str>::default()).await.value),
            ["public", "secret"]
        );

        drop((public, shared));
        let fresh = index_mirror(&mirrors, &main, None, IndexView::default(), Path::new(""))
            .await
            .unwrap();
        assert_eq!(mirrors.lock().await.len(), 2);
        drop(fresh);
    }
}
