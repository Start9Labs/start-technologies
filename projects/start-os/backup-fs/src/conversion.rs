use std::io::Read;
use std::path::Path;

use backup_fs_protocol::FormatStatus;
use confined_fs::Dir;

use crate::error::BkfsResult;
use crate::superblock;

pub(crate) const PENDING_HINT: &str = "conversion.pending";

#[cfg(test)]
mod tests;

/// Reports unauthenticated discovery hints without opening or changing the store.
pub fn inspect(data: &Path) -> BkfsResult<FormatStatus> {
    let data = match Dir::open(data) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FormatStatus::Unknown)
        }
        Err(error) => return Err(error.into()),
    };
    if data.try_exists(PENDING_HINT)? {
        return Ok(FormatStatus::Interrupted);
    }
    let mut format = None;
    for path in superblock::replica_paths() {
        let file = match data.open_file(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let mut prefix = Vec::new();
        file.take(superblock::ENVELOPE_LEN as u64)
            .read_to_end(&mut prefix)?;
        if let Ok(version) = superblock::envelope_format(&prefix) {
            format = Some(format.unwrap_or(0).max(version));
        }
    }
    Ok(match format {
        Some(1) => FormatStatus::Legacy,
        Some(superblock::FORMAT_VERSION) => FormatStatus::Current,
        _ => FormatStatus::Unknown,
    })
}
