//! Lossless encoding of OS paths in JSON.
//!
//! A path that is valid UTF-8 is written as a plain JSON string. Anything else
//! is written as an object carrying the raw OS representation in lowercase hex:
//! `{"unix_bytes": "…"}` on Unix, `{"windows_wide": "…"}` (UTF-16 code units,
//! little-endian) on Windows. Decoding the other OS's form is an error.

use std::path::{Path, PathBuf};

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Borrowed path wrapper that serializes with the codec.
pub(crate) struct EncodedPath<'a>(pub &'a Path);

/// Owned path wrapper that deserializes with the codec.
pub(crate) struct DecodedPath(pub PathBuf);

#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Repr<'a> {
    Text(std::borrow::Cow<'a, str>),
    Unix { unix_bytes: String },
    Windows { windows_wide: String },
}

impl Serialize for EncodedPath<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(text) = self.0.to_str() {
            return serializer.serialize_str(text);
        }
        native_repr(self.0).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for DecodedPath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Repr::deserialize(deserializer)? {
            Repr::Text(text) => Ok(DecodedPath(PathBuf::from(text.into_owned()))),
            Repr::Unix { unix_bytes } => decode_unix(&unix_bytes)
                .map(DecodedPath)
                .map_err(D::Error::custom),
            Repr::Windows { windows_wide } => decode_windows(&windows_wide)
                .map(DecodedPath)
                .map_err(D::Error::custom),
        }
    }
}

#[cfg(unix)]
fn native_repr(path: &Path) -> Repr<'static> {
    use std::os::unix::ffi::OsStrExt;
    Repr::Unix {
        unix_bytes: hex_encode(path.as_os_str().as_bytes()),
    }
}

#[cfg(windows)]
fn native_repr(path: &Path) -> Repr<'static> {
    use std::os::windows::ffi::OsStrExt;
    let bytes: Vec<u8> = path
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    Repr::Windows {
        windows_wide: hex_encode(&bytes),
    }
}

#[cfg(unix)]
fn decode_unix(hex: &str) -> Result<PathBuf, String> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    Ok(PathBuf::from(OsString::from_vec(hex_decode(hex)?)))
}

#[cfg(not(unix))]
fn decode_unix(_hex: &str) -> Result<PathBuf, String> {
    Err("unix_bytes path cannot be used on this operating system".to_owned())
}

#[cfg(windows)]
fn decode_windows(hex: &str) -> Result<PathBuf, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    let bytes = hex_decode(hex)?;
    let (units, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return Err("windows_wide path has an odd number of bytes".to_owned());
    }
    let wide: Vec<u16> = units.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
    Ok(PathBuf::from(OsString::from_wide(&wide)))
}

#[cfg(not(windows))]
fn decode_windows(_hex: &str) -> Result<PathBuf, String> {
    Err("windows_wide path cannot be used on this operating system".to_owned())
}

#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
fn hex_decode(hex: &str) -> Result<Vec<u8>, String> {
    fn nibble(c: u8) -> Result<u8, String> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err(format!("invalid hex digit {:?}", char::from(c))),
        }
    }
    let (pairs, rest) = hex.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return Err("hex string has odd length".to_owned());
    }
    pairs
        .iter()
        .map(|&[hi, lo]| Ok((nibble(hi)? << 4) | nibble(lo)?))
        .collect()
}

/// A path as a JSON value with the lossless codec (for interfaces building JSON).
pub fn path_to_json(path: &Path) -> serde_json::Value {
    serde_json::to_value(EncodedPath(path)).unwrap_or(serde_json::Value::Null)
}

/// `#[serde(with = "crate::pathcodec::serde_path")]` for `PathBuf` fields.
pub mod serde_path {
    use super::{DecodedPath, EncodedPath};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::path::{Path, PathBuf};

    /// Serialize a path with the lossless codec.
    pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        EncodedPath(path).serialize(serializer)
    }

    /// Deserialize a path written by [`serialize`].
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
        DecodedPath::deserialize(deserializer).map(|p| p.0)
    }
}

/// `#[serde(with = "crate::pathcodec::serde_opt_path")]` for `Option<PathBuf>` fields.
pub mod serde_opt_path {
    use super::{DecodedPath, EncodedPath};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::path::PathBuf;

    /// Serialize an optional path with the lossless codec.
    #[allow(clippy::ref_option)] // signature imposed by `#[serde(with)]`
    pub fn serialize<S: Serializer>(
        path: &Option<PathBuf>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        path.as_deref().map(EncodedPath).serialize(serializer)
    }

    /// Deserialize an optional path written by [`serialize`].
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PathBuf>, D::Error> {
        Ok(Option::<DecodedPath>::deserialize(deserializer)?.map(|p| p.0))
    }
}

/// `#[serde(with = "crate::pathcodec::serde_vec_path")]` for `Vec<PathBuf>` fields.
pub mod serde_vec_path {
    use super::{DecodedPath, EncodedPath};
    use serde::ser::SerializeSeq;
    use serde::{Deserialize, Deserializer, Serializer};
    use std::path::PathBuf;

    /// Serialize a list of paths with the lossless codec.
    pub fn serialize<S: Serializer>(paths: &[PathBuf], serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(paths.len()))?;
        for path in paths {
            seq.serialize_element(&EncodedPath(path))?;
        }
        seq.end()
    }

    /// Deserialize a list of paths written by [`serialize`].
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<PathBuf>, D::Error> {
        Ok(Vec::<DecodedPath>::deserialize(deserializer)?
            .into_iter()
            .map(|p| p.0)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip() {
        let bytes = [0u8, 1, 0x7f, 0x80, 0xff];
        assert_eq!(hex_decode(&hex_encode(&bytes)).unwrap(), bytes);
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());
    }
}
