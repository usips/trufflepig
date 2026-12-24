//! Free disk space, checked before a large copy.
use std::{ffi::CString, io, mem::MaybeUninit, os::unix::ffi::OsStrExt, path::Path};

/// Bytes an unprivileged process may still write to the file system holding `path`.
#[expect(unsafe_code, reason = "query free blocks via POSIX statvfs")]
pub fn available_space(path: &Path) -> io::Result<u64> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stats = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated and `stats` is writable for one `statvfs`.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful call filled every field.
    let stats = unsafe { stats.assume_init() };
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

#[cfg(test)]
mod tests {
    use super::available_space;
    use std::{io::ErrorKind, path::Path};

    #[test]
    fn a_missing_path_is_an_error_and_a_real_one_has_a_size() {
        assert!(available_space(tp_test_support::scratch_dir().path()).is_ok());
        let missing = available_space(Path::new("/nonexistent/trufflepig")).unwrap_err();
        assert_eq!(missing.kind(), ErrorKind::NotFound);
    }
}
