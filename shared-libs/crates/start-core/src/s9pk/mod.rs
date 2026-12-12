pub mod git_hash;
pub mod init;
pub mod merkle_archive;
pub mod rpc;
pub mod v1;
pub mod v2;

use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncSeek};
pub use v2::{S9pk, manifest};

use crate::prelude::*;
use crate::registry::signer::AcceptSigners;
use crate::s9pk::merkle_archive::source::{ArchiveSource, DynFileSource};
use crate::s9pk::v1::reader::S9pkReader;
use crate::s9pk::v2::compat::MAGIC_AND_VERSION;
use crate::sign::{AnyVerifyingKey, SignatureMap};
use crate::util::io::TmpDir;

pub async fn load<S>(source: S) -> Result<S9pk<DynFileSource>, Error>
where
    S: ArchiveSource,
{
    Ok(S9pk::deserialize_local(&Arc::new(source), None)
        .await?
        .into_dyn())
}

/// Verifies request-supplied endorsements without reading an upload's trailer.
pub async fn load_for_sideload<S>(
    source: S,
    signatures: &SignatureMap,
    accepted: Option<AcceptSigners>,
) -> Result<S9pk<DynFileSource>, Error>
where
    S: ArchiveSource,
{
    let s9pk = S9pk::deserialize(&Arc::new(source), None).await?;
    let mut policy = accepted.unwrap_or(AcceptSigners::Accepted);
    policy.process_verified_signer(&AnyVerifyingKey::Ed25519(s9pk.as_archive().signer()));
    let commitment = s9pk.as_archive().commitment().await?;
    for (signer, signature) in signatures {
        policy.process_signature(signer, &commitment, v2::SIG_CONTEXT, signature)?;
    }
    policy.try_accept()?;
    Ok(s9pk.into_dyn())
}

pub(crate) async fn is_v1(source: &impl ArchiveSource) -> Result<bool, Error> {
    let mut magic = [0_u8; MAGIC_AND_VERSION.len()];
    source
        .fetch(0, magic.len() as u64)
        .await?
        .read_exact(&mut magic)
        .await?;
    Ok(magic == MAGIC_AND_VERSION)
}

/// Converts a v1 package, signed by the given key.
///
/// The v1 signature does not authenticate the archive. Callers must not install a converted
/// package unless a 0.3.5 server installed its source.
pub(crate) async fn convert_v1<S>(
    source: S,
    key: ed25519_dalek::SigningKey,
) -> Result<S9pk<DynFileSource>, Error>
where
    S: ArchiveSource,
    S::FetchAllReader: AsyncSeek + Sync,
{
    let tmp_dir = TmpDir::new().await?;
    let reader = S9pkReader::from_reader(source.fetch_all().await?, true).await?;
    Ok(S9pk::from_v1(reader, Arc::new(tmp_dir), key)
        .await?
        .into_dyn())
}

#[cfg(test)]
mod trust_tests;
