use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::store::StoreError;

use super::schema::{MAX_DOCUMENT_BYTES, invalid};

// JSON-encoding the exact downloaded document may expand escaped strings.
pub(super) const MAX_CACHE_BYTES: usize = MAX_DOCUMENT_BYTES * 2 + 16 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cache<T = String> {
    pub version: u32,
    pub url: String,
    pub public_key: String,
    pub document: T,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub checked_ms: i64,
}

pub(super) fn read(path: &Path) -> Result<Option<Cache>, StoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() || metadata.len() > MAX_CACHE_BYTES as u64 => {
            return Err(invalid("benchmark cache is not a bounded regular file"));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(io_error()),
        _ => {}
    }
    let file = match noli_platform::fs::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(io_error()),
    };
    let metadata = file.metadata().map_err(|_| io_error())?;
    if !metadata.is_file() || metadata.len() > MAX_CACHE_BYTES as u64 {
        return Err(invalid("benchmark cache is not a bounded regular file"));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_CACHE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| io_error())?;
    if bytes.len() > MAX_CACHE_BYTES {
        return Err(invalid("benchmark cache exceeds bounds"));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| invalid("benchmark cache has an invalid schema"))
}

/// Publish only after both the new file and its directory entry are durable.
pub(super) fn write<T: Serialize>(path: &Path, cache: &Cache<T>) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec(cache).map_err(|_| invalid("benchmark cache encoding failed"))?;
    if bytes.len() > MAX_CACHE_BYTES {
        return Err(invalid("benchmark cache exceeds bounds"));
    }
    let parent = path.parent().ok_or_else(io_error)?;
    fs::create_dir_all(parent).map_err(|_| io_error())?;
    let temp = parent.join(format!(".benchmark-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = noli_platform::fs::open_options()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|_| io_error())?;
        file.write_all(&bytes).map_err(|_| io_error())?;
        file.sync_all().map_err(|_| io_error())?;
        fs::rename(&temp, path).map_err(|_| io_error())?;
        noli_platform::fs::sync_dir(parent).map_err(|_| io_error())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn io_error() -> StoreError {
    StoreError::Database("benchmark cache I/O failed".into())
}
