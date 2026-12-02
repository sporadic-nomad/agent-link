//! One immutable file per ID. The journal owns the corresponding .pending file too.
#[cfg(windows)]
mod windows;
use super::*;
#[cfg(not(windows))]
use std::fs::DirBuilder;
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

pub(super) struct Plaintext(pub PathBuf);
fn io_error(error: io::Error) -> SecretError {
    if error.kind() == ErrorKind::NotFound {
        SecretError::Missing
    } else {
        SecretError::Unavailable
    }
}
fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and other reparse points.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}
fn safe_directory(meta: &Metadata, private: bool) -> bool {
    if linked(meta) || !meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: reads only the process's effective user ID.
        let uid = unsafe { libc::geteuid() };
        if private {
            meta.uid() == uid && meta.mode() & 0o777 == 0o700
        } else {
            [0, uid].contains(&meta.uid())
                && (meta.mode() & 0o022 == 0 || meta.mode() & 0o1000 != 0)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = private;
        true
    }
}
fn safe_file(meta: &Metadata) -> bool {
    if linked(meta) || !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: reads only the process's effective user ID.
        meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & 0o777 == 0o600
            && meta.nlink() == 1
    }
    #[cfg(not(unix))]
    {
        true
    }
}
fn sync_dir(path: &Path) -> Result<(), SecretError> {
    #[cfg(unix)]
    {
        fs::File::open(path)
            .and_then(|f| f.sync_all())
            .map_err(io_error)?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
impl Plaintext {
    fn directory(&self, create: bool) -> Result<PathBuf, SecretError> {
        // Components strip a trailing slash or /., which could otherwise hide a symlink.
        let dir: PathBuf = self.0.components().collect();
        if !dir.is_absolute()
            || dir.parent().is_none()
            || dir.components().any(|c| c == Component::ParentDir)
        {
            return Err(SecretError::Unavailable);
        }
        let ancestors: Vec<_> = dir.ancestors().collect();
        for path in ancestors.into_iter().rev() {
            let meta = match fs::symlink_metadata(path) {
                Err(e) if create && e.kind() == ErrorKind::NotFound => {
                    #[cfg(windows)]
                    let created = windows::create_dir(path);
                    #[cfg(not(windows))]
                    let created = {
                        let mut builder = DirBuilder::new();
                        #[cfg(unix)]
                        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
                        builder.create(path)
                    };
                    match created {
                        Ok(()) => sync_dir(path.parent().ok_or(SecretError::Unavailable)?)?,
                        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(io_error(e)),
                    }
                    fs::symlink_metadata(path).map_err(io_error)?
                }
                result => result.map_err(io_error)?,
            };
            if !safe_directory(&meta, path == dir) {
                return Err(SecretError::Unavailable);
            }
        }
        #[cfg(windows)]
        windows::inspect_path(&dir).map_err(io_error)?;
        Ok(dir)
    }
}
fn paths(dir: &Path, id: &SecretId) -> [PathBuf; 2] {
    ["plaintext", "pending"].map(|ext| dir.join(format!("secret-{}.{ext}", id.as_str())))
}
fn inspect(path: &Path) -> Result<bool, SecretError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if safe_file(&meta) => {
            #[cfg(windows)]
            windows::inspect_path(path).map_err(io_error)?;
            Ok(true)
        }
        Ok(_) => Err(SecretError::Unavailable),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(e)),
    }
}
impl SecretStore for Plaintext {
    fn put(&self, id: &SecretId, value: &SecretValue) -> Result<(), SecretError> {
        let dir = self.directory(true)?;
        let [dest, tmp] = paths(&dir, id);
        if inspect(&dest)? {
            return Err(SecretError::Unavailable);
        }
        #[cfg(windows)]
        let mut f = windows::create_file(&tmp).map_err(io_error)?;
        #[cfg(not(windows))]
        let mut f = {
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(&tmp).map_err(io_error)?
        };
        #[cfg(windows)]
        windows::inspect_handle(&f).map_err(io_error)?;
        if !safe_file(&f.metadata().map_err(io_error)?) {
            return Err(SecretError::Unavailable);
        }
        f.write_all(value.expose().as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(io_error)?;
        drop(f);
        #[cfg(windows)]
        windows::publish(&tmp, &dest).map_err(io_error)?;
        #[cfg(not(windows))]
        fs::rename(tmp, dest).map_err(io_error)?;
        sync_dir(&dir)
    }
    fn get(&self, id: &SecretId) -> Result<SecretValue, SecretError> {
        let [path, _] = paths(&self.directory(false)?, id);
        if !inspect(&path)? {
            return Err(SecretError::Missing);
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            libc::O_NOFOLLOW | libc::O_NONBLOCK,
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        let f = options.open(path).map_err(io_error)?;
        #[cfg(windows)]
        windows::inspect_handle(&f).map_err(io_error)?;
        if !safe_file(&f.metadata().map_err(io_error)?) {
            return Err(SecretError::Unavailable);
        }
        let mut text = String::new();
        f.take(crate::MAX_VALUE_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .map_err(io_error)?;
        if text.len() > crate::MAX_VALUE_BYTES {
            return Err(SecretError::Unavailable);
        }
        Ok(SecretValue::new(text))
    }
    fn delete(&self, id: &SecretId) -> Result<SecretDeletion, SecretError> {
        let dir = match self.directory(false) {
            Err(SecretError::Missing) => return Ok(SecretDeletion::Absent),
            result => result?,
        };
        let mut found = SecretDeletion::Absent;
        for path in paths(&dir, id) {
            // Unlink only this name in the checked private directory. Restores can change
            // a regular file's access rules or link count without changing journal ownership.
            match fs::symlink_metadata(&path) {
                Ok(meta) if !linked(&meta) && meta.is_file() => match fs::remove_file(path) {
                    // If another process removed it first, it was still here.
                    Ok(()) => found = SecretDeletion::Removed,
                    Err(e) if e.kind() == ErrorKind::NotFound => found = SecretDeletion::Removed,
                    Err(e) => return Err(io_error(e)),
                },
                Ok(_) => return Err(SecretError::Unavailable),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(io_error(e)),
            }
        }
        sync_dir(&dir)?;
        Ok(found)
    }
}
