//! Reversible percent encoding of Unix paths for cache keys, wire fields, and file names.
use crate::kernel_error::{KernelError, Result};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// Percent encoding preserves every Unix filename byte, including literal percent signs.
pub fn encode_path(path: &Path) -> String {
    let bytes = path.as_os_str().as_bytes();
    let mut encoded = String::with_capacity(bytes.len());
    for &byte in bytes {
        if (0x21..=0x7e).contains(&byte) && !matches!(byte, b'%' | b':' | b'@') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX_UPPER[(byte >> 4) as usize]));
            encoded.push(char::from(HEX_UPPER[(byte & 0x0f) as usize]));
        }
    }
    encoded
}

pub fn decode_path(encoded: &str) -> Result<PathBuf> {
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut cursor = 0;
    let input = encoded.as_bytes();
    while cursor < input.len() {
        if input[cursor] == b'%' {
            if cursor + 2 >= input.len() {
                return Err(KernelError::InvalidPercentEncoding);
            }
            let digits = std::str::from_utf8(&input[cursor + 1..cursor + 3])?;
            bytes.push(u8::from_str_radix(digits, 16)?);
            cursor += 3;
        } else {
            bytes.push(input[cursor]);
            cursor += 1;
        }
    }
    if bytes.contains(&0) {
        return Err(KernelError::NulInPath);
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}
