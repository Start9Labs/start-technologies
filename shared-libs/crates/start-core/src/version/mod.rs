use std::any::Any;
use std::cmp::Ordering;
use std::panic::{RefUnwindSafe, UnwindSafe};

use color_eyre::eyre::eyre;
use futures::future::BoxFuture;
use futures::{Future, FutureExt};
use imbl_value::{InternedString, to_value};
use patch_db::json_ptr::ROOT;

use crate::Error;
use crate::context::RpcContext;
use crate::db::model::Database;
use crate::prelude::*;
use crate::progress::PhaseProgressTrackerHandle;

pub(crate) mod release_notes;
mod v0_3_5;
mod v0_3_5_1;
mod v0_3_5_2;
mod v0_3_6_alpha_0;
mod v0_3_6_alpha_1;
mod v0_3_6_alpha_2;
mod v0_3_6_alpha_3;
mod v0_3_6_alpha_4;
mod v0_3_6_alpha_5;
mod v0_3_6_alpha_6;
mod v0_3_6_alpha_7;
mod v0_3_6_alpha_8;
mod v0_3_6_alpha_9;

mod v0_3_6_alpha_10;
mod v0_3_6_alpha_11;
mod v0_3_6_alpha_12;
mod v0_3_6_alpha_13;
mod v0_3_6_alpha_14;
mod v0_3_6_alpha_15;
mod v0_3_6_alpha_16;
mod v0_3_6_alpha_17;
mod v0_3_6_alpha_18;

mod v0_4_0;
mod v0_4_0_1;
mod v0_4_0_2;
mod v0_4_0_3;
mod v0_4_0_4;
mod v0_4_0_5;
mod v0_4_0_alpha_0;
mod v0_4_0_alpha_1;
mod v0_4_0_alpha_2;
mod v0_4_0_alpha_3;
mod v0_4_0_alpha_4;
mod v0_4_0_alpha_5;
mod v0_4_0_alpha_6;
mod v0_4_0_alpha_7;
mod v0_4_0_alpha_8;
mod v0_4_0_alpha_9;

mod v0_4_0_alpha_10;
mod v0_4_0_alpha_11;
mod v0_4_0_alpha_12;
mod v0_4_0_alpha_13;
mod v0_4_0_alpha_14;
mod v0_4_0_alpha_15;
mod v0_4_0_alpha_16;
mod v0_4_0_alpha_17;
mod v0_4_0_alpha_18;
mod v0_4_0_alpha_19;
mod v0_4_0_alpha_20;
mod v0_4_0_alpha_21;
mod v0_4_0_alpha_22;
mod v0_4_0_alpha_23;
mod v0_4_0_beta_0;
mod v0_4_0_beta_1;
mod v0_4_0_beta_10;
mod v0_4_0_beta_2;
mod v0_4_0_beta_3;
mod v0_4_0_beta_4;
mod v0_4_0_beta_5;
mod v0_4_0_beta_6;
mod v0_4_0_beta_7;
mod v0_4_0_beta_8;
mod v0_4_0_beta_9;
mod v0_4_1;
mod v0_4_1_1;
mod v0_4_1_2;
mod v0_4_1_3;
mod v0_4_2;
mod v0_4_2_1;
mod v0_4_2_2;
mod v0_4_3;
mod v0_4_3_1;
mod v0_4_4;
#[cfg(test)]
pub(crate) use v0_4_1_2::retired_alpha_keys;

pub type Current = v0_4_4::Version; // VERSION_BUMP

impl Current {
    #[instrument(skip(self, db))]
    pub async fn pre_init(self, db: &PatchDb) -> Result<(), Error> {
        let mut dump = db.dump(&ROOT).await;
        let from = from_value::<Version>(
            version_accessor(&mut dump.value)
                .or_not_found("`version` in db")?
                .clone(),
        )?
        .as_version_t()?;
        match from.semver().cmp(&self.semver()) {
            Ordering::Greater => {
                db.apply_function(|mut db| {
                    rollback_to_unchecked(&from, &self, &mut db)?;
                    Ok::<_, Error>((db, ()))
                })
                .await
                .result?;
            }
            Ordering::Less | Ordering::Equal => {
                let upgrade =
                    Upgrade::load(&from, &self, applied_migration_revision(&mut dump.value)?)
                        .await?;
                db.apply_function(|mut db| {
                    upgrade.apply(&from, &self, &mut db)?;
                    Ok::<_, Error>((to_value(&from_value::<Database>(db.clone())?)?, ()))
                })
                .await
                .result?;
            }
        }
        Ok(())
    }
}

/// Whether this build can migrate a database last written by StartOS `version`.
pub fn can_migrate_from(version: exver::Version) -> bool {
    Version::from_exver_version(version).as_version_t().is_ok()
}

pub async fn post_init(
    ctx: &RpcContext,
    mut progress: PhaseProgressTrackerHandle,
) -> Result<(), Error> {
    let mut peek = ctx.db.peek().await;
    let todos = peek
        .as_public()
        .as_server_info()
        .as_post_init_migration_todos()
        .de()?;
    progress.start();
    if !todos.is_empty() {
        while let Some((version, input)) = {
            peek = ctx.db.peek().await;
            peek.as_public()
                .as_server_info()
                .as_post_init_migration_todos()
                .de()?
                .pop_first()
                .map(|(version, input)| {
                    Ok::<_, Error>((Version::from_exver_version(version).as_version_t()?, input))
                })
                .transpose()?
        } {
            version.0.post_up(ctx, input).await?;
            ctx.db
                .mutate(|db| {
                    db.as_public_mut()
                        .as_server_info_mut()
                        .as_post_init_migration_todos_mut()
                        .mutate(|m| Ok(m.remove(&version.0.semver())))
                })
                .await
                .result?;
        }
        release_notes::welcome(ctx).await?;
    }
    crate::firmware::report_flash(ctx).await.log_err();
    progress.complete();
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
#[serde(untagged)]
#[allow(non_camel_case_types)]
enum Version {
    LT0_3_5(LTWrapper<v0_3_5::Version>),
    V0_3_5(Wrapper<v0_3_5::Version>),
    V0_3_5_1(Wrapper<v0_3_5_1::Version>),
    V0_3_5_2(Wrapper<v0_3_5_2::Version>),
    V0_3_6_alpha_0(Wrapper<v0_3_6_alpha_0::Version>),
    V0_3_6_alpha_1(Wrapper<v0_3_6_alpha_1::Version>),
    V0_3_6_alpha_2(Wrapper<v0_3_6_alpha_2::Version>),
    V0_3_6_alpha_3(Wrapper<v0_3_6_alpha_3::Version>),
    V0_3_6_alpha_4(Wrapper<v0_3_6_alpha_4::Version>),
    V0_3_6_alpha_5(Wrapper<v0_3_6_alpha_5::Version>),
    V0_3_6_alpha_6(Wrapper<v0_3_6_alpha_6::Version>),
    V0_3_6_alpha_7(Wrapper<v0_3_6_alpha_7::Version>),
    V0_3_6_alpha_8(Wrapper<v0_3_6_alpha_8::Version>),
    V0_3_6_alpha_9(Wrapper<v0_3_6_alpha_9::Version>),
    V0_3_6_alpha_10(Wrapper<v0_3_6_alpha_10::Version>),
    V0_3_6_alpha_11(Wrapper<v0_3_6_alpha_11::Version>),
    V0_3_6_alpha_12(Wrapper<v0_3_6_alpha_12::Version>),
    V0_3_6_alpha_13(Wrapper<v0_3_6_alpha_13::Version>),
    V0_3_6_alpha_14(Wrapper<v0_3_6_alpha_14::Version>),
    V0_3_6_alpha_15(Wrapper<v0_3_6_alpha_15::Version>),
    V0_3_6_alpha_16(Wrapper<v0_3_6_alpha_16::Version>),
    V0_3_6_alpha_17(Wrapper<v0_3_6_alpha_17::Version>),
    V0_3_6_alpha_18(Wrapper<v0_3_6_alpha_18::Version>),
    V0_4_0_alpha_0(Wrapper<v0_4_0_alpha_0::Version>),
    V0_4_0_alpha_1(Wrapper<v0_4_0_alpha_1::Version>),
    V0_4_0_alpha_2(Wrapper<v0_4_0_alpha_2::Version>),
    V0_4_0_alpha_3(Wrapper<v0_4_0_alpha_3::Version>),
    V0_4_0_alpha_4(Wrapper<v0_4_0_alpha_4::Version>),
    V0_4_0_alpha_5(Wrapper<v0_4_0_alpha_5::Version>),
    V0_4_0_alpha_6(Wrapper<v0_4_0_alpha_6::Version>),
    V0_4_0_alpha_7(Wrapper<v0_4_0_alpha_7::Version>),
    V0_4_0_alpha_8(Wrapper<v0_4_0_alpha_8::Version>),
    V0_4_0_alpha_9(Wrapper<v0_4_0_alpha_9::Version>),
    V0_4_0_alpha_10(Wrapper<v0_4_0_alpha_10::Version>),
    V0_4_0_alpha_11(Wrapper<v0_4_0_alpha_11::Version>),
    V0_4_0_alpha_12(Wrapper<v0_4_0_alpha_12::Version>),
    V0_4_0_alpha_13(Wrapper<v0_4_0_alpha_13::Version>),
    V0_4_0_alpha_14(Wrapper<v0_4_0_alpha_14::Version>),
    V0_4_0_alpha_15(Wrapper<v0_4_0_alpha_15::Version>),
    V0_4_0_alpha_16(Wrapper<v0_4_0_alpha_16::Version>),
    V0_4_0_alpha_17(Wrapper<v0_4_0_alpha_17::Version>),
    V0_4_0_alpha_18(Wrapper<v0_4_0_alpha_18::Version>),
    V0_4_0_alpha_19(Wrapper<v0_4_0_alpha_19::Version>),
    V0_4_0_alpha_20(Wrapper<v0_4_0_alpha_20::Version>),
    V0_4_0_alpha_21(Wrapper<v0_4_0_alpha_21::Version>),
    V0_4_0_alpha_22(Wrapper<v0_4_0_alpha_22::Version>),
    V0_4_0_alpha_23(Wrapper<v0_4_0_alpha_23::Version>),
    V0_4_0_beta_0(Wrapper<v0_4_0_beta_0::Version>),
    V0_4_0_beta_1(Wrapper<v0_4_0_beta_1::Version>),
    V0_4_0_beta_2(Wrapper<v0_4_0_beta_2::Version>),
    V0_4_0_beta_3(Wrapper<v0_4_0_beta_3::Version>),
    V0_4_0_beta_4(Wrapper<v0_4_0_beta_4::Version>),
    V0_4_0_beta_5(Wrapper<v0_4_0_beta_5::Version>),
    V0_4_0_beta_6(Wrapper<v0_4_0_beta_6::Version>),
    V0_4_0_beta_7(Wrapper<v0_4_0_beta_7::Version>),
    V0_4_0_beta_8(Wrapper<v0_4_0_beta_8::Version>),
    V0_4_0_beta_9(Wrapper<v0_4_0_beta_9::Version>),
    V0_4_0_beta_10(Wrapper<v0_4_0_beta_10::Version>),
    V0_4_0(Wrapper<v0_4_0::Version>),
    V0_4_0_1(Wrapper<v0_4_0_1::Version>),
    V0_4_0_2(Wrapper<v0_4_0_2::Version>),
    V0_4_0_3(Wrapper<v0_4_0_3::Version>),
    V0_4_0_4(Wrapper<v0_4_0_4::Version>),
    V0_4_0_5(Wrapper<v0_4_0_5::Version>),
    V0_4_1(Wrapper<v0_4_1::Version>),
    V0_4_1_1(Wrapper<v0_4_1_1::Version>),
    V0_4_1_2(Wrapper<v0_4_1_2::Version>),
    V0_4_1_3(Wrapper<v0_4_1_3::Version>),
    V0_4_2(Wrapper<v0_4_2::Version>),
    V0_4_2_1(Wrapper<v0_4_2_1::Version>),
    V0_4_2_2(Wrapper<v0_4_2_2::Version>),
    V0_4_3(Wrapper<v0_4_3::Version>),
    V0_4_3_1(Wrapper<v0_4_3_1::Version>),
    V0_4_4(Wrapper<v0_4_4::Version>), // VERSION_BUMP
    Other(exver::Version),
}

impl Version {
    fn from_exver_version(version: exver::Version) -> Self {
        serde_json::to_value(version.clone())
            .and_then(serde_json::from_value)
            .unwrap_or_else(|_e| {
                tracing::warn!("Can't deserialize: {:?} and falling back to other", version);
                Version::Other(version)
            })
    }
    fn as_version_t(&self) -> Result<DynVersion, Error> {
        Ok(match self {
            Self::LT0_3_5(_) => {
                return Err(Error::new(
                    eyre!("cannot migrate from versions before 0.3.5"),
                    ErrorKind::MigrationFailed,
                ));
            }
            Self::V0_3_5(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_5_1(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_5_2(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_0(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_1(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_2(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_3(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_4(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_5(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_6(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_7(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_8(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_9(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_10(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_11(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_12(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_13(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_14(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_15(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_16(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_17(v) => DynVersion(Box::new(v.0)),
            Self::V0_3_6_alpha_18(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_0(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_1(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_2(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_3(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_4(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_5(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_6(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_7(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_8(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_9(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_10(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_11(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_12(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_13(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_14(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_15(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_16(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_17(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_18(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_19(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_20(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_21(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_22(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_alpha_23(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_0(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_1(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_2(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_3(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_4(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_5(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_6(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_7(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_8(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_9(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_beta_10(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_1(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_2(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_3(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_4(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_0_5(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_1(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_1_1(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_1_2(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_1_3(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_2(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_2_1(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_2_2(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_3(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_3_1(v) => DynVersion(Box::new(v.0)),
            Self::V0_4_4(v) => DynVersion(Box::new(v.0)), // VERSION_BUMP
            Self::Other(v) => {
                return Err(Error::new(
                    eyre!("unknown version {v}"),
                    ErrorKind::MigrationFailed,
                ));
            }
        })
    }
    #[cfg(test)]
    fn as_exver(&self) -> exver::Version {
        match self {
            Version::LT0_3_5(LTWrapper(_, x)) => x.clone(),
            Version::V0_3_5(Wrapper(x)) => x.semver(),
            Version::V0_3_5_1(Wrapper(x)) => x.semver(),
            Version::V0_3_5_2(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_0(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_1(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_2(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_3(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_4(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_5(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_6(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_7(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_8(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_9(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_10(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_11(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_12(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_13(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_14(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_15(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_16(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_17(Wrapper(x)) => x.semver(),
            Version::V0_3_6_alpha_18(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_0(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_1(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_2(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_3(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_4(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_5(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_6(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_7(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_8(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_9(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_10(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_11(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_12(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_13(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_14(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_15(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_16(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_17(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_18(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_19(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_20(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_21(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_22(Wrapper(x)) => x.semver(),
            Version::V0_4_0_alpha_23(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_0(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_1(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_2(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_3(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_4(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_5(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_6(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_7(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_8(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_9(Wrapper(x)) => x.semver(),
            Version::V0_4_0_beta_10(Wrapper(x)) => x.semver(),
            Version::V0_4_0(Wrapper(x)) => x.semver(),
            Version::V0_4_0_1(Wrapper(x)) => x.semver(),
            Version::V0_4_0_2(Wrapper(x)) => x.semver(),
            Version::V0_4_0_3(Wrapper(x)) => x.semver(),
            Version::V0_4_0_4(Wrapper(x)) => x.semver(),
            Version::V0_4_0_5(Wrapper(x)) => x.semver(),
            Version::V0_4_1(Wrapper(x)) => x.semver(),
            Version::V0_4_1_1(Wrapper(x)) => x.semver(),
            Version::V0_4_1_2(Wrapper(x)) => x.semver(),
            Version::V0_4_1_3(Wrapper(x)) => x.semver(),
            Version::V0_4_2(Wrapper(x)) => x.semver(),
            Version::V0_4_2_1(Wrapper(x)) => x.semver(),
            Version::V0_4_2_2(Wrapper(x)) => x.semver(),
            Version::V0_4_3(Wrapper(x)) => x.semver(),
            Version::V0_4_3_1(Wrapper(x)) => x.semver(),
            Version::V0_4_4(Wrapper(x)) => x.semver(), // VERSION_BUMP
            Version::Other(x) => x.clone(),
        }
    }
}

#[instrument(skip_all)]
fn version_accessor(db: &mut Value) -> Option<&mut Value> {
    if db.get("public").is_some() {
        db.get_mut("public")?
            .get_mut("serverInfo")?
            .get_mut("version")
    } else {
        db.get_mut("server-info")?.get_mut("version")
    }
}

#[instrument(skip_all)]
fn version_compat_accessor(db: &mut Value) -> Option<&mut Value> {
    if db.get("public").is_some() {
        let server_info = db.get_mut("public")?.get_mut("serverInfo")?;
        if server_info.get("packageVersionCompat").is_some() {
            server_info.get_mut("packageVersionCompat")
        } else {
            if let Some(prev) = server_info.get("eosVersionCompat").cloned() {
                server_info
                    .as_object_mut()?
                    .insert("packageVersionCompat".into(), prev);
            } else if let Some(prev) = server_info.get("versionCompat").cloned() {
                server_info
                    .as_object_mut()?
                    .insert("packageVersionCompat".into(), prev);
            }
            server_info.get_mut("packageVersionCompat")
        }
    } else {
        db.get_mut("server-info")?.get_mut("eos-version-compat")
    }
}

#[instrument(skip_all)]
fn post_init_migration_todos_accessor(db: &mut Value) -> Option<&mut Value> {
    let server_info = if db.get("public").is_some() {
        db.get_mut("public")?.get_mut("serverInfo")?
    } else {
        db.get_mut("server-info")?
    };
    if server_info.get("postInitMigrationTodos").is_none() {
        server_info.as_object_mut()?.insert(
            "postInitMigrationTodos".into(),
            Value::Object(Default::default()),
        );
    }
    server_info.get_mut("postInitMigrationTodos")
}

#[instrument(skip_all)]
fn latest_migration_revision_accessor(db: &mut Value) -> Option<&mut Value> {
    let server_info = if db.get("public").is_some() {
        db.get_mut("public")?.get_mut("serverInfo")?
    } else {
        db.get_mut("server-info")?
    };
    if server_info.get("latestMigrationRevision").is_none() {
        server_info
            .as_object_mut()?
            .insert("latestMigrationRevision".into(), Value::from(0usize));
    }
    server_info.get_mut("latestMigrationRevision")
}

/// Materializes missing revision metadata.
fn applied_migration_revision(db: &mut Value) -> Result<usize, Error> {
    latest_migration_revision_accessor(db)
        .map(|v| from_value::<usize>(v.clone()))
        .transpose()
        .map(Option::unwrap_or_default)
}

struct PreUps {
    prev: Option<Box<PreUps>>,
    value: Box<dyn Any + UnwindSafe + Send + 'static>,
}
impl PreUps {
    #[instrument(skip(from, to))]
    fn load<'a, VFrom: DynVersionT + ?Sized, VTo: DynVersionT + ?Sized>(
        from: &'a VFrom,
        to: &'a VTo,
    ) -> BoxFuture<'a, Result<Self, Error>> {
        async {
            let previous = to.previous();
            let prev = match from.semver().cmp(&previous.semver()) {
                Ordering::Less => Some(Box::new(PreUps::load(from, &previous).await?)),
                Ordering::Greater => {
                    return Err(Error::new(
                        eyre!(
                            "NO PATH FROM {}, THIS IS LIKELY A MISTAKE IN THE VERSION DEFINITION",
                            from.semver()
                        ),
                        crate::ErrorKind::MigrationFailed,
                    ));
                }
                Ordering::Equal => None,
            };
            Ok(Self {
                prev,
                value: to.pre_up().await?,
            })
        }
        .boxed()
    }
}

/// Pre-migration state for bringing a db at one version up to the same or a later one.
struct Upgrade {
    /// Re-runs the source version's migration when the db recorded an older revision of it.
    rerun_from: Option<Box<dyn Any + UnwindSafe + Send>>,
    /// `None` when the db is already at the target version.
    pre_ups: Option<PreUps>,
}
impl Upgrade {
    async fn load<VFrom: DynVersionT + ?Sized, VTo: DynVersionT + ?Sized>(
        from: &VFrom,
        to: &VTo,
        applied_revision: usize,
    ) -> Result<Self, Error> {
        let rerun_from = if applied_revision == from.migration_revision() {
            None
        } else {
            Some(from.pre_up().await?)
        };
        let pre_ups = if from.semver() < to.semver() {
            Some(PreUps::load(from, to).await?)
        } else {
            None
        };
        Ok(Self {
            rerun_from,
            pre_ups,
        })
    }
    fn apply<VFrom: DynVersionT + ?Sized, VTo: DynVersionT + ?Sized>(
        self,
        from: &VFrom,
        to: &VTo,
        db: &mut Value,
    ) -> Result<(), Error> {
        if let Some(pre_up) = self.rerun_from {
            apply_migration(from, pre_up, db)?;
        }
        if let Some(pre_ups) = self.pre_ups {
            migrate_from_unchecked(from, to, pre_ups, db)?;
        }
        Ok(())
    }
}

fn apply_migration<V: DynVersionT + ?Sized>(
    version: &V,
    pre_up: Box<dyn Any + UnwindSafe + Send>,
    db: &mut Value,
) -> Result<(), Error> {
    let res = version.up(db, pre_up)?;
    version.commit(db, res)
}

fn migrate_from_unchecked<VFrom: DynVersionT + ?Sized, VTo: DynVersionT + ?Sized>(
    from: &VFrom,
    to: &VTo,
    pre_ups: PreUps,
    db: &mut Value,
) -> Result<(), Error> {
    let previous = to.previous();
    match pre_ups.prev {
        Some(prev) if from.semver() < previous.semver() => {
            migrate_from_unchecked(from, &previous, *prev, db)?
        }
        _ if from.semver() > previous.semver() => {
            return Err(Error::new(
                eyre!(
                    "NO PATH FROM {}, THIS IS LIKELY A MISTAKE IN THE VERSION DEFINITION",
                    from.semver()
                ),
                crate::ErrorKind::MigrationFailed,
            ));
        }
        _ => (),
    };
    apply_migration(to, pre_ups.value, db)
}

fn rollback_to_unchecked<VFrom: DynVersionT + ?Sized, VTo: DynVersionT + ?Sized>(
    from: &VFrom,
    to: &VTo,
    db: &mut Value,
) -> Result<(), Error> {
    let previous = from.previous();
    from.down(db)?;
    previous.commit(db, Value::Null)?;
    if to.semver() < previous.semver() {
        rollback_to_unchecked(&previous, to, db)?
    } else if to.semver() > previous.semver() {
        return Err(Error::new(
            eyre!(
                "NO PATH TO {}, THIS IS LIKELY A MISTAKE IN THE VERSION DEFINITION",
                to.semver()
            ),
            crate::ErrorKind::MigrationFailed,
        ));
    }
    Ok(())
}

#[allow(unused_variables)]
pub trait VersionT
where
    Self: Default + Copy + Sized + RefUnwindSafe + Send + Sync + 'static,
{
    type Previous: VersionT;
    type PreUpRes: Send + UnwindSafe;
    fn semver(self) -> exver::Version;
    fn compat(self) -> &'static exver::VersionRange;
    /// Bump when `up` or `post_up` changes after this version has been published to a channel.
    /// Both then re-run over a db the previous revision already migrated, so they MUST be
    /// idempotent with it.
    fn migration_revision(self) -> usize {
        0
    }
    /// MUST be idempotent, and is run before *all* db migrations
    fn pre_up(self) -> impl Future<Output = Result<Self::PreUpRes, Error>> + Send + 'static;
    fn up(self, db: &mut Value, input: Self::PreUpRes) -> Result<Value, Error> {
        Ok(Value::Null)
    }
    /// MUST be idempotent, and is run after *all* db migrations
    fn post_up<'a>(
        self,
        ctx: &'a RpcContext,
        input: Value,
    ) -> impl Future<Output = Result<(), Error>> + Send + 'a {
        async { Ok(()) }
    }
    fn down(self, db: &mut Value) -> Result<(), Error> {
        Err(Error::new(
            eyre!("downgrades prohibited"),
            ErrorKind::InvalidRequest,
        ))
    }
    #[instrument(skip_all)]
    fn commit(self, db: &mut Value, res: Value) -> Result<(), Error> {
        *version_accessor(db).or_not_found("`public.serverInfo.version` in db")? =
            to_value(&self.semver())?;
        *version_compat_accessor(db).or_not_found("`public.serverInfo.versionCompat` in db")? =
            to_value(self.compat())?;
        if let Some(arr) = post_init_migration_todos_accessor(db)
            .or_not_found("`public.serverInfo.postInitMigrationTodos` in db")?
            .as_array_mut()
        {
            arr.push_back(to_value(&self.semver())?);
        } else if let Some(obj) = post_init_migration_todos_accessor(db)
            .or_not_found("`public.serverInfo.postInitMigrationTodos` in db")?
            .as_object_mut()
        {
            obj.insert(InternedString::from_display(&self.semver()), res);
        } else {
            return Err(Error::new(
                eyre!("postInitMigrationTodos is not an array or object"),
                ErrorKind::Database,
            ));
        }
        *latest_migration_revision_accessor(db)
            .or_not_found("`public.serverInfo.latestMigrationRevision` in db")? =
            to_value(&self.migration_revision())?;
        Ok(())
    }
}

struct DynVersion(Box<dyn DynVersionT>);
unsafe impl Send for DynVersion {}

trait DynVersionT: RefUnwindSafe + Send + Sync {
    fn previous(&self) -> DynVersion;
    fn semver(&self) -> exver::Version;
    fn migration_revision(&self) -> usize;
    // part of the DynVersionT surface; kept intentionally though not dynamically dispatched
    #[allow(dead_code)]
    fn compat(&self) -> &'static exver::VersionRange;
    fn pre_up(&self) -> BoxFuture<'static, Result<Box<dyn Any + UnwindSafe + Send>, Error>>;
    fn up(&self, db: &mut Value, input: Box<dyn Any + Send>) -> Result<Value, Error>;
    fn post_up<'a>(&self, ctx: &'a RpcContext, input: Value) -> BoxFuture<'a, Result<(), Error>>;
    fn down(&self, db: &mut Value) -> Result<(), Error>;
    fn commit(&self, db: &mut Value, res: Value) -> Result<(), Error>;
}
impl<T> DynVersionT for T
where
    T: VersionT,
{
    fn previous(&self) -> DynVersion {
        DynVersion(Box::new(<Self as VersionT>::Previous::default()))
    }
    fn semver(&self) -> exver::Version {
        VersionT::semver(*self)
    }
    fn migration_revision(&self) -> usize {
        VersionT::migration_revision(*self)
    }
    fn compat(&self) -> &'static exver::VersionRange {
        VersionT::compat(*self)
    }
    fn pre_up(&self) -> BoxFuture<'static, Result<Box<dyn Any + UnwindSafe + Send>, Error>> {
        let v = *self;
        async move { Ok(Box::new(VersionT::pre_up(v).await?) as Box<dyn Any + UnwindSafe + Send>) }
            .boxed()
    }
    fn up(&self, db: &mut Value, input: Box<dyn Any + Send>) -> Result<Value, Error> {
        VersionT::up(
            *self,
            db,
            *input.downcast().map_err(|_| {
                Error::new(
                    eyre!("pre_up returned unexpected type"),
                    ErrorKind::Incoherent,
                )
            })?,
        )
    }
    fn post_up<'a>(&self, ctx: &'a RpcContext, input: Value) -> BoxFuture<'a, Result<(), Error>> {
        VersionT::post_up(*self, ctx, input).boxed()
    }
    fn down(&self, db: &mut Value) -> Result<(), Error> {
        VersionT::down(*self, db)
    }
    fn commit(&self, db: &mut Value, res: Value) -> Result<(), Error> {
        VersionT::commit(*self, db, res)
    }
}
impl DynVersionT for DynVersion {
    fn previous(&self) -> DynVersion {
        self.0.previous()
    }
    fn semver(&self) -> exver::Version {
        self.0.semver()
    }
    fn migration_revision(&self) -> usize {
        self.0.migration_revision()
    }
    fn compat(&self) -> &'static exver::VersionRange {
        self.0.compat()
    }
    fn pre_up(&self) -> BoxFuture<'static, Result<Box<dyn Any + UnwindSafe + Send>, Error>> {
        self.0.pre_up()
    }
    fn up(&self, db: &mut Value, input: Box<dyn Any + Send>) -> Result<Value, Error> {
        self.0.up(db, input)
    }
    fn post_up<'a>(&self, ctx: &'a RpcContext, input: Value) -> BoxFuture<'a, Result<(), Error>> {
        self.0.post_up(ctx, input)
    }
    fn down(&self, db: &mut Value) -> Result<(), Error> {
        self.0.down(db)
    }
    fn commit(&self, db: &mut Value, res: Value) -> Result<(), Error> {
        self.0.commit(db, res)
    }
}

#[derive(Debug, Clone)]
struct LTWrapper<T>(T, #[allow(dead_code)] exver::Version);
impl<T> serde::Serialize for LTWrapper<T>
where
    T: VersionT,
{
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.semver().serialize(serializer)
    }
}
impl<'de, T> serde::Deserialize<'de> for LTWrapper<T>
where
    T: VersionT,
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = exver::Version::deserialize(deserializer)?;
        let version = T::default();
        if v < version.semver() {
            Ok(Self(version, v))
        } else {
            Err(serde::de::Error::custom("Mismatched Version"))
        }
    }
}

#[derive(Debug, Clone)]
struct Wrapper<T>(T);
impl<T> serde::Serialize for Wrapper<T>
where
    T: VersionT,
{
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.semver().serialize(serializer)
    }
}
impl<'de, T> serde::Deserialize<'de> for Wrapper<T>
where
    T: VersionT,
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = exver::Version::deserialize(deserializer)?;
        let version = T::default();
        if v == version.semver() {
            Ok(Wrapper(version))
        } else {
            Err(serde::de::Error::custom("Mismatched Version"))
        }
    }
}

pub const COMMIT_HASH: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../build/env/GIT_HASH.txt"
));

pub const ENVIRONMENT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../build/env/ENVIRONMENT.txt"
));

pub fn commit_hash() -> &'static str {
    COMMIT_HASH.trim()
}

pub fn git_info() -> Result<InternedString, Error> {
    Ok(InternedString::intern(COMMIT_HASH))
}

#[cfg(test)]
mod tests {
    use imbl_value::json;
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn migrates_only_from_versions_this_build_knows() {
        assert!(can_migrate_from(Current::default().semver()));
        assert!(can_migrate_from(v0_4_1_2::Version.semver()));
        assert!(can_migrate_from(v0_3_5_1::Version.semver()));
        assert!(!can_migrate_from("99.0.0".parse().unwrap()));
        assert!(!can_migrate_from("0.3.4".parse().unwrap()));
    }

    #[test]
    fn current_matches_manifest() {
        assert_eq!(
            Current::default().semver().to_string(),
            crate::bins::startos_version(),
        );
    }

    #[tokio::test]
    async fn revision_three_upgrades_and_rolls_back_to_revision_two() {
        let previous = v0_4_0_2::Version;
        let current = v0_4_0_3::Version;
        let resolved = Version::from_exver_version(current.semver());
        assert!(matches!(resolved, Version::V0_4_0_3(_)));
        let target = resolved.as_version_t().unwrap();
        assert_eq!(target.previous().semver(), previous.semver());
        let mut db = json!({ "public": { "serverInfo": {
            "version": "0.4.0.2",
            "packageVersionCompat": ">=0.3.0 <0.5.0",
            "postInitMigrationTodos": {},
            "latestMigrationRevision": 4,
        }, "packageData": { "service": { "setting": "preserved" } } },
            "payload": { "unchanged": true } });
        let payload = db["payload"].clone();
        let packages = json!({ "service": { "setting": "preserved", "outboundDns": null } });
        let pre_ups = PreUps::load(&previous, &target).await.unwrap();
        migrate_from_unchecked(&previous, &target, pre_ups, &mut db).unwrap();
        assert_eq!(db["public"]["serverInfo"]["version"], json!("0.4.0.3"));
        assert_eq!(
            db["public"]["serverInfo"]["packageVersionCompat"],
            to_value(previous.compat()).unwrap()
        );
        assert_eq!(
            db["public"]["serverInfo"]["postInitMigrationTodos"]["0.4.0.3"],
            Value::Null
        );
        assert_eq!(applied_migration_revision(&mut db).unwrap(), 3);
        assert_eq!(db["payload"], payload);
        assert_eq!(db["public"]["packageData"], packages);
        rollback_to_unchecked(&target, &previous, &mut db).unwrap();
        assert_eq!(db["public"]["serverInfo"]["version"], json!("0.4.0.2"));
        assert_eq!(applied_migration_revision(&mut db).unwrap(), 4);
        assert_eq!(db["payload"], payload);
        assert_eq!(db["public"]["packageData"], packages);
    }

    #[tokio::test]
    async fn current_upgrades_and_rolls_back_to_revision_five() {
        let previous = v0_4_0_5::Version;
        let current = Current::default();
        let resolved = Version::from_exver_version(current.semver());
        assert!(matches!(resolved, Version::V0_4_4(_)));
        let target = resolved.as_version_t().unwrap();
        assert_eq!(target.previous().semver(), v0_4_3_1::Version.semver());
        let mut db = json!({ "private": { "sessionPubkeys": {} }, "public": { "serverInfo": {
            "version": "0.4.0.5",
            "packageVersionCompat": ">=0.3.0 <0.5.0",
            "postInitMigrationTodos": {},
            "latestMigrationRevision": 0,
        }, "packageData": { "service": { "setting": "preserved" } } } });
        let packages = db["public"]["packageData"].clone();
        let pre_ups = PreUps::load(&previous, &target).await.unwrap();
        migrate_from_unchecked(&previous, &target, pre_ups, &mut db).unwrap();
        assert_eq!(db["public"]["serverInfo"]["version"], json!("0.4.4"));
        assert_eq!(
            db["public"]["serverInfo"]["packageVersionCompat"],
            to_value(current.compat()).unwrap()
        );
        assert_eq!(
            db["public"]["serverInfo"]["postInitMigrationTodos"],
            json!({ "0.4.1": null, "0.4.1.1": null, "0.4.1.2": null, "0.4.1.3": null, "0.4.2": null, "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null })
        );
        assert_eq!(
            applied_migration_revision(&mut db).unwrap(),
            current.migration_revision()
        );
        assert_eq!(db["public"]["packageData"], packages);
        rollback_to_unchecked(&target, &previous, &mut db).unwrap();
        assert_eq!(db["public"]["serverInfo"]["version"], json!("0.4.0.5"));
        assert_eq!(applied_migration_revision(&mut db).unwrap(), 3);
        assert_eq!(db["public"]["packageData"], packages);
    }

    #[tokio::test]
    async fn current_commits_after_trust_migration_without_changing_service_or_private_data() {
        let current = Current::default();
        assert_eq!(current.previous().semver(), v0_4_3_1::Version.semver());
        assert!(matches!(
            Version::from_exver_version(current.semver()),
            Version::V0_4_4(_)
        ));
        for (from, revision, todos, trust) in [
            (
                "0.4.1",
                2,
                json!({ "0.4.1.1": null, "0.4.1.2": null, "0.4.1.3": null, "0.4.2": null, "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::legacy::initial_keyrings()).unwrap(),
            ),
            (
                "0.4.1.1",
                0,
                json!({ "0.4.1.2": null, "0.4.1.3": null, "0.4.2": null, "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::legacy::initial_keyrings()).unwrap(),
            ),
            (
                "0.4.1.2",
                0,
                json!({ "0.4.1.2": null, "0.4.1.3": null, "0.4.2": null, "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::initial_trusted_keys()).unwrap(),
            ),
            (
                "0.4.1.2",
                1,
                json!({ "0.4.1.2": null, "0.4.1.3": null, "0.4.2": null, "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::initial_trusted_keys()).unwrap(),
            ),
            (
                "0.4.1.2",
                2,
                json!({ "0.4.1.3": null, "0.4.2": null, "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::initial_trusted_keys()).unwrap(),
            ),
            (
                "0.4.1.3",
                0,
                json!({ "0.4.2": null, "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::initial_trusted_keys()).unwrap(),
            ),
            (
                "0.4.2",
                0,
                json!({ "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::initial_trusted_keys()).unwrap(),
            ),
            (
                "0.4.2.1",
                0,
                json!({ "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::initial_trusted_keys()).unwrap(),
            ),
            (
                "0.4.2.1",
                1,
                json!({ "0.4.2.1": null, "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::initial_trusted_keys()).unwrap(),
            ),
            (
                "0.4.2.1",
                2,
                json!({ "0.4.2.2": null, "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::initial_trusted_keys()).unwrap(),
            ),
            (
                "0.4.2.2",
                0,
                json!({ "0.4.3": null, "0.4.3.1": null, "0.4.4": null }),
                to_value(&crate::trusted_keys::initial_trusted_keys()).unwrap(),
            ),
        ] {
            let previous = from_value::<Version>(json!(from))
                .unwrap()
                .as_version_t()
                .unwrap();
            let ssh_keys = json!({ "key": { "alg": "ssh-ed25519" } });
            let mut db = json!({ "private": {
                    "sessions": { "pubkeys": {}, "tokens": {} },
                    "sshPubkeys": ssh_keys.clone(),
                },
                "public": { "serverInfo": {
                    "version": from,
                    "trustedKeys": trust,
                    "packageVersionCompat": ">=0.3.0 <0.5.0",
                    "postInitMigrationTodos": {},
                    "latestMigrationRevision": revision,
                }, "packageData": { "service": { "setting": "preserved" } } } });
            let private = db["private"].clone();
            let packages = db["public"]["packageData"].clone();
            let upgrade = Upgrade::load(&previous, &current, revision).await.unwrap();
            upgrade.apply(&previous, &current, &mut db).unwrap();
            assert_eq!(db["public"]["serverInfo"]["version"], json!("0.4.4"));
            assert_eq!(
                applied_migration_revision(&mut db).unwrap(),
                current.migration_revision()
            );
            assert_eq!(
                db["public"]["serverInfo"]["packageVersionCompat"],
                to_value(current.compat()).unwrap()
            );
            assert_eq!(db["public"]["serverInfo"]["postInitMigrationTodos"], todos);
            let mut upgraded_private = private.clone();
            upgraded_private
                .as_object_mut()
                .unwrap()
                .remove("sshPubkeys");
            assert_eq!(db["private"], upgraded_private);
            assert_eq!(db["public"]["sshPubkeys"], ssh_keys);
            assert_eq!(db["public"]["packageData"], packages);
            rollback_to_unchecked(&current, &previous, &mut db).unwrap();
            assert_eq!(db["public"]["serverInfo"]["version"], json!(from));
            assert_eq!(
                applied_migration_revision(&mut db).unwrap(),
                previous.migration_revision()
            );
            assert_eq!(db["private"], private);
            assert_eq!(db["public"]["packageData"], packages);
        }
    }

    #[tokio::test]
    async fn releases_migrate_and_roll_back_without_changing_service_data() {
        for (from, to, revision) in [
            ("0.4.0.3", "0.4.0.4", 0),
            ("0.4.0.4", "0.4.0.5", 3),
            ("0.4.1.2", "0.4.1.3", 0),
            ("0.4.1.3", "0.4.2", 0),
            ("0.4.2", "0.4.2.1", 2),
            ("0.4.2.1", "0.4.2.2", 0),
            ("0.4.2.2", "0.4.3", 4),
            ("0.4.3", "0.4.3.1", 0),
            ("0.4.3.1", "0.4.4", 0),
        ] {
            let previous = from_value::<Version>(json!(from))
                .unwrap()
                .as_version_t()
                .unwrap();
            let current = from_value::<Version>(json!(to))
                .unwrap()
                .as_version_t()
                .unwrap();
            assert_eq!(current.previous().semver(), previous.semver());
            let mut db = json!({ "private": {}, "public": { "serverInfo": {
                "version": from,
                "packageVersionCompat": ">=0.3.0 <0.5.0",
                "postInitMigrationTodos": {},
                "latestMigrationRevision": 0,
            }, "ui": {}, "packageData": { "service": { "setting": "preserved", "outboundDns": null } } } });
            let packages = db["public"]["packageData"].clone();
            let pre_ups = PreUps::load(&previous, &current).await.unwrap();
            migrate_from_unchecked(&previous, &current, pre_ups, &mut db).unwrap();
            assert_eq!(db["public"]["serverInfo"]["version"], json!(to));
            assert_eq!(
                db["public"]["serverInfo"]["packageVersionCompat"],
                to_value(current.compat()).unwrap()
            );
            assert_eq!(
                db["public"]["serverInfo"]["postInitMigrationTodos"][to],
                Value::Null
            );
            assert_eq!(
                db["public"]["serverInfo"]["postInitMigrationTodos"]
                    .as_object()
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(applied_migration_revision(&mut db).unwrap(), revision);
            assert_eq!(db["public"]["packageData"], packages);
            rollback_to_unchecked(&current, &previous, &mut db).unwrap();
            assert_eq!(db["public"]["serverInfo"]["version"], json!(from));
            assert_eq!(db["public"]["packageData"], packages);
        }
    }

    #[tokio::test]
    async fn registry_repair_runs_on_an_existing_alpha_version_once() {
        let version = Version::from_exver_version(v0_4_2_1::Version.semver())
            .as_version_t()
            .unwrap();
        let mut db = json!({ "public": {
            "serverInfo": {
                "version": "0.4.2.1",
                "packageVersionCompat": ">=0.3.0 <0.5.0",
                "postInitMigrationTodos": {},
                "latestMigrationRevision": 0,
            },
            "ui": { "registries": {}, "snakeHighScore": 42 },
        } });
        let upgrade = Upgrade::load(
            &version,
            &version,
            applied_migration_revision(&mut db).unwrap(),
        )
        .await
        .unwrap();
        upgrade.apply(&version, &version, &mut db).unwrap();
        assert_eq!(applied_migration_revision(&mut db).unwrap(), 2);
        assert_eq!(
            db["public"]["serverInfo"]["registries"],
            json!({
                "https://registry.start9.com/": "Start9 Registry",
                "https://community-registry.start9.com/": "Community Registry",
            })
        );
        assert_eq!(db["public"]["ui"]["snakeHighScore"], json!(42));
        let repaired = db.clone();
        let upgrade = Upgrade::load(
            &version,
            &version,
            applied_migration_revision(&mut db).unwrap(),
        )
        .await
        .unwrap();
        upgrade.apply(&version, &version, &mut db).unwrap();
        assert_eq!(db, repaired);
    }

    #[tokio::test]
    async fn registry_repair_precedes_later_upgrades_and_preserves_subsequent_removals() {
        let previous = v0_4_2_1::Version;
        let current = v0_4_3::Version;
        for (revision, registries) in [
            (
                0,
                json!({
                    "https://registry.example/": "Custom",
                    "https://registry.start9.com/": "Start9 Registry",
                    "https://community-registry.start9.com/": "Community Registry",
                }),
            ),
            (1, json!({ "https://registry.example/": "Custom" })),
            (2, json!({ "https://registry.example/": "Custom" })),
        ] {
            let mut db = json!({ "private": { "preserved": true }, "public": {
                "serverInfo": {
                    "version": "0.4.2.1",
                    "packageVersionCompat": ">=0.3.0 <0.5.0",
                    "postInitMigrationTodos": {},
                    "latestMigrationRevision": revision,
                },
                "ui": { "snakeHighScore": 42 },
            } });
            if revision < 2 {
                db["public"]["ui"]["registries"] = json!({ "https://registry.example/": "Custom" });
                db["public"]["ui"]["startosRegistry"] = json!("https://registry.example/");
            } else {
                db["public"]["serverInfo"]["registries"] = registries.clone();
                db["public"]["serverInfo"]["osRegistry"] = json!("https://registry.example/");
            }
            let upgrade = Upgrade::load(&previous, &current, revision).await.unwrap();
            upgrade.apply(&previous, &current, &mut db).unwrap();
            assert_eq!(db["public"]["serverInfo"]["registries"], registries);
            assert_eq!(db["public"]["ui"], json!({ "snakeHighScore": 42 }));
            assert_eq!(db["private"], json!({ "preserved": true }));
            assert_eq!(
                db["public"]["serverInfo"]["osRegistry"],
                json!("https://registry.example/")
            );
            assert_eq!(
                db["public"]["serverInfo"]["version"],
                to_value(&current.semver()).unwrap()
            );
            assert_eq!(
                applied_migration_revision(&mut db).unwrap(),
                current.migration_revision()
            );
            let upgraded = db.clone();
            let upgrade = Upgrade::load(&current, &current, current.migration_revision())
                .await
                .unwrap();
            upgrade.apply(&current, &current, &mut db).unwrap();
            assert_eq!(db, upgraded);
        }
    }

    #[tokio::test]
    async fn maintenance_revisions_upgrade_to_keyrings_and_roll_back() {
        use super::v0_4_0_3::{TrustedOsUpdateSigners, initial_signers};
        use super::v0_4_1::os_signers;
        use crate::trusted_keys::legacy::TrustedKeyrings as TrustedKeys;

        let current = Version::from_exver_version(v0_4_1::Version.semver())
            .as_version_t()
            .unwrap();
        assert_eq!(current.previous().semver(), v0_4_0_5::Version.semver());
        let legacy = initial_signers();
        let expected = legacy.keys().cloned().collect::<Vec<_>>();
        for from in ["0.4.0.4", "0.4.0.5"] {
            let previous = from_value::<Version>(json!(from))
                .unwrap()
                .as_version_t()
                .unwrap();
            let stored_legacy = if from == "0.4.0.4" {
                legacy
                    .iter()
                    .map(|(key, signer)| {
                        (
                            key.parse::<crate::sign::AnyVerifyingKey>()
                                .unwrap()
                                .to_string()
                                .into(),
                            signer.clone(),
                        )
                    })
                    .collect::<TrustedOsUpdateSigners>()
            } else {
                legacy.clone()
            };
            let session_key = stored_legacy.keys().next().unwrap();
            let canonical_session_key = session_key
                .parse::<crate::sign::AnyVerifyingKey>()
                .unwrap()
                .interned_der64();
            let session = to_value(&crate::auth::Session::default()).unwrap();
            let mut db = json!({ "public": { "serverInfo": {
                "version": from,
                "packageVersionCompat": ">=0.3.0 <0.5.0",
                "postInitMigrationTodos": {},
                "latestMigrationRevision": if from == "0.4.0.4" { 0 } else { 2 },
                "trustedOsUpdateSigners": stored_legacy,
            }, "packageData": { "service": { "setting": "preserved", "outboundDns": null } } },
            "private": { "sessionPubkeys": { session_key.to_string(): session.clone() } } });
            let packages = db["public"]["packageData"].clone();
            let mut expected_private = db["private"].clone();
            if from == "0.4.0.5" {
                expected_private["osSecurityNotifications"] = json!({});
            }
            let pre_ups = PreUps::load(&previous, &current).await.unwrap();
            migrate_from_unchecked(&previous, &current, pre_ups, &mut db).unwrap();
            assert_eq!(db["public"]["serverInfo"]["version"], json!("0.4.1"));
            assert_eq!(
                db["private"]["sessions"],
                json!({
                    "pubkeys": { canonical_session_key.to_string(): session }, "tokens": {},
                })
            );
            assert!(db["private"].get("sessionPubkeys").is_none());
            let keys: TrustedKeys =
                from_value(db["public"]["serverInfo"]["trustedKeys"].clone()).unwrap();
            assert_eq!(os_signers(&keys).into_keys().collect::<Vec<_>>(), expected);
            assert!(
                db["public"]["serverInfo"]
                    .get("trustedOsUpdateSigners")
                    .is_none()
            );
            assert_eq!(db["public"]["packageData"], packages);

            rollback_to_unchecked(&current, &previous, &mut db).unwrap();
            assert_eq!(db["public"]["serverInfo"]["version"], json!(from));
            let restored: TrustedOsUpdateSigners =
                from_value(db["public"]["serverInfo"]["trustedOsUpdateSigners"].clone()).unwrap();
            assert_eq!(
                restored.into_keys().collect::<Vec<_>>(),
                stored_legacy.into_keys().collect::<Vec<_>>()
            );
            assert!(db["public"]["serverInfo"].get("trustedKeys").is_none());
            assert_eq!(db["public"]["packageData"], packages);
            assert_eq!(db["private"], expected_private);
        }
    }

    #[test]
    fn a_db_that_predates_revisions_reads_as_revision_zero() {
        let mut db = json!({ "public": { "serverInfo": {} } });
        assert_eq!(applied_migration_revision(&mut db).unwrap(), 0);
        assert_eq!(
            db["public"]["serverInfo"]["latestMigrationRevision"],
            json!(0)
        );
    }

    #[test]
    fn commit_records_the_revision_of_the_migration_it_applied() {
        let mut db = json!({ "public": { "serverInfo": {
            "version": "0.4.0.1",
            "packageVersionCompat": ">=0.3.0 <0.5.0",
            "postInitMigrationTodos": {},
            "latestMigrationRevision": 7,
        } } });
        let current = Current::default();
        current.commit(&mut db, Value::Null).unwrap();
        assert_eq!(
            applied_migration_revision(&mut db).unwrap(),
            current.migration_revision()
        );
        assert_eq!(
            db["public"]["serverInfo"]["version"],
            json!(current.semver().to_string())
        );
    }

    fn em_version() -> impl Strategy<Value = exver::Version> {
        any::<(usize, usize, usize, bool)>().prop_map(|(major, minor, patch, alpha)| {
            if alpha {
                exver::Version::new(
                    [0, major, minor]
                        .into_iter()
                        .chain(Some(patch).filter(|n| *n != 0)),
                    [],
                )
            } else {
                exver::Version::new([major, minor, patch], [])
            }
        })
    }

    fn versions() -> impl Strategy<Value = Version> {
        prop_oneof![
            Just(Version::V0_3_5(Wrapper(v0_3_5::Version::default()))),
            Just(Version::V0_3_5_1(Wrapper(v0_3_5_1::Version::default()))),
            Just(Version::V0_3_5_2(Wrapper(v0_3_5_2::Version::default()))),
            Just(Version::V0_3_6_alpha_0(Wrapper(
                v0_3_6_alpha_0::Version::default()
            ))),
            Just(Version::V0_3_6_alpha_1(Wrapper(
                v0_3_6_alpha_1::Version::default()
            ))),
            Just(Version::V0_3_6_alpha_2(Wrapper(
                v0_3_6_alpha_2::Version::default()
            ))),
            em_version().prop_map(Version::Other),
        ]
    }

    proptest! {
        #[test]
        fn exversion_isomorphic_version(original in em_version()) {
            let version = Version::from_exver_version(original.clone().into());
            let back = version.as_exver();
            prop_assert_eq!(original, back, "All versions should round trip");
        }
        #[test]
        fn version_isomorphic_em_version(version in versions()) {
            let sem_ver = version.as_exver();
            let back = Version::from_exver_version(sem_ver.into());
            prop_assert_eq!(format!("{:?}",version), format!("{:?}", back), "All versions should round trip");
        }
    }
}
