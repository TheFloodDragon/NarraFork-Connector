//! Bounded reads and atomic native settings writes for Standalone.
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

pub(crate) fn read_file(path: &Path, maximum: u64) -> Result<Option<Vec<u8>>, String> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("hostedStorageUnavailable".into()),
    };
    let metadata = file
        .metadata()
        .map_err(|_| "hostedStorageUnavailable".to_owned())?;
    if !metadata.is_file()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || metadata.len() > maximum
    {
        return Err("hostedSettingsInvalid".into());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(maximum + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "hostedStorageUnavailable".to_owned())?;
    if bytes.len() as u64 > maximum {
        return Err("hostedSettingsInvalid".into());
    }
    Ok(Some(bytes))
}

pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("hostedStorageUnavailable".into());
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("hostedSettingsInvalid".into());
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| "hostedStorageUnavailable".to_owned())?;
    crate::partition::ensure_private_directory(parent).map_err(str::to_owned)?;
    let temporary = parent.join(format!(".nf-hosted-{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| "hostedStorageUnavailable".to_owned())?;
        file.write_all(bytes)
            .map_err(|_| "hostedStorageUnavailable".to_owned())?;
        file.sync_all()
            .map_err(|_| "hostedStorageUnavailable".to_owned())?;
        drop(file);
        fs::rename(&temporary, path).map_err(|_| "hostedStorageUnavailable".to_owned())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
