use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::PathBuf;

use crate::prelude::*;

pub(super) fn path(args: VecDeque<OsString>) -> Result<PathBuf, Error> {
    paths(args).map(|[path]| path)
}

pub(super) fn paths<const N: usize>(mut args: VecDeque<OsString>) -> Result<[PathBuf; N], Error> {
    args.pop_front();
    args.into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| {
            Error::new(
                eyre!(t!("error.invalid-request")),
                ErrorKind::InvalidRequest,
            )
        })
}

pub(super) fn runtime() -> Result<tokio::runtime::Runtime, Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .with_kind(ErrorKind::Unknown)
}

pub(super) fn finish(result: Result<(), Error>) {
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
