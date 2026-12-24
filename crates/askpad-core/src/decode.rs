//! Turns the bytes of a response into text.
//!
//! The app does this itself, because reqwest removes the `Content-Encoding`
//! and `Content-Length` headers when it decompresses, and hides them from the user.

use std::io::Read;

use encoding_rs::{Encoding, UTF_8};

/// Sent as `Accept-Encoding`. Must match what [`decompress`] supports.
pub const ACCEPT_ENCODING: &str = "gzip, deflate, br";

#[derive(Debug, PartialEq, Eq)]
pub struct Decompressed {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

/// Undoes `Content-Encoding`. Stops after `limit` bytes, since a small response
/// can decompress to an enormous one.
pub fn decompress(bytes: Vec<u8>, encoding: &str, limit: usize) -> Result<Decompressed, String> {
    let mut result = Decompressed {
        bytes,
        truncated: false,
    };
    // Encodings are listed in the order in which they were applied.
    for name in encoding.split(',').rev() {
        let name = name.trim().to_ascii_lowercase();
        let input = result.bytes.as_slice();
        let (bytes, truncated) = match name.as_str() {
            "" | "identity" => continue,
            "gzip" | "x-gzip" => read(flate2::read::MultiGzDecoder::new(input), limit),
            // Some servers send raw deflate data, others wrap it in zlib.
            "deflate" => read(flate2::read::ZlibDecoder::new(input), limit)
                .or_else(|_| read(flate2::read::DeflateDecoder::new(input), limit)),
            "br" => read(brotli::Decompressor::new(input, 8192), limit),
            _ => return Err(format!("Unsupported content encoding \"{name}\"")),
        }
        .map_err(|error| format!("The {name} data is damaged: {error}"))?;
        result.bytes = bytes;
        result.truncated |= truncated;
    }
    Ok(result)
}

fn read(reader: impl Read, limit: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    Ok((bytes, truncated))
}

/// Decodes text, or returns `None` for binary data. `truncated` allows the last
/// character to be incomplete.
pub fn text(bytes: &[u8], content_type: Option<&str>, truncated: bool) -> Option<String> {
    let content_type = content_type.unwrap_or_default().to_ascii_lowercase();
    let charset = content_type
        .split(';')
        .skip(1)
        .filter_map(|param| param.split_once('='))
        .find(|(name, _)| name.trim() == "charset")
        .and_then(|(_, value)| Encoding::for_label(value.trim().trim_matches('"').as_bytes()));
    if let Some(encoding) = charset
        && encoding != UTF_8
    {
        return Some(encoding.decode(bytes).0.into_owned());
    }

    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text)
            .filter(|text| !text.contains('\0'))
            .map(Into::into),
        Err(error) if truncated && error.error_len().is_none() => {
            let valid = &bytes[..error.valid_up_to()];
            Some(String::from_utf8_lossy(valid).into_owned())
        }
        Err(_) if charset.is_some() || is_text_type(&content_type) => {
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
        Err(_) => None,
    }
}

fn is_text_type(content_type: &str) -> bool {
    let kind = content_type.split(';').next().unwrap_or_default().trim();
    kind.starts_with("text/")
        || ["json", "xml", "javascript", "x-www-form-urlencoded"]
            .iter()
            .any(|suffix| kind.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::{
        Compression,
        write::{DeflateEncoder, GzEncoder, ZlibEncoder},
    };

    use super::*;

    const TEXT: &[u8] = b"hello hello hello";

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn brotli(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        brotli::CompressorWriter::new(&mut out, 4096, 5, 22)
            .write_all(bytes)
            .unwrap();
        out
    }

    #[test]
    fn undoes_every_supported_encoding() {
        let mut zlib = ZlibEncoder::new(Vec::new(), Compression::fast());
        zlib.write_all(TEXT).unwrap();
        let mut raw = DeflateEncoder::new(Vec::new(), Compression::fast());
        raw.write_all(TEXT).unwrap();
        for (encoding, bytes) in [
            ("gzip", gzip(TEXT)),
            ("deflate", zlib.finish().unwrap()),
            ("deflate", raw.finish().unwrap()),
            ("BR", brotli(TEXT)),
            ("gzip, br", brotli(&gzip(TEXT))),
            ("identity", TEXT.to_vec()),
            ("", TEXT.to_vec()),
        ] {
            let result = decompress(bytes, encoding, 100).unwrap();
            assert_eq!(result.bytes, TEXT, "{encoding}");
            assert!(!result.truncated);
        }
    }

    #[test]
    fn stops_at_the_limit() {
        let result = decompress(gzip(&vec![b'a'; 1_000_000]), "gzip", 1000).unwrap();
        assert_eq!(result.bytes.len(), 1000);
        assert!(result.truncated);
    }

    #[test]
    fn reports_damaged_and_unknown_data() {
        assert!(decompress(TEXT.to_vec(), "gzip", 100).is_err());
        let error = decompress(TEXT.to_vec(), "zstd", 100).unwrap_err();
        assert!(error.contains("zstd"));
    }

    #[test]
    fn decodes_text() {
        let latin = Some("text/plain; charset=ISO-8859-1");
        assert_eq!(text(b"caf\xe9", latin, false).unwrap(), "café");
        assert_eq!(text("café".as_bytes(), None, false).unwrap(), "café");
        assert_eq!(text(b"\xef\xbb\xbf{}", None, false).unwrap(), "{}");
        assert_eq!(
            text(b"bad \xff", Some("application/problem+json"), false).unwrap(),
            "bad \u{fffd}"
        );
    }

    #[test]
    fn recognizes_binary_data() {
        assert_eq!(text(b"\x89PNG\r\n\x1a\n", Some("image/png"), false), None);
        assert_eq!(text(b"a\0b", None, false), None);
    }

    #[test]
    fn a_cut_character_at_the_end_is_dropped() {
        let bytes = "aé".as_bytes();
        assert_eq!(text(&bytes[..2], None, true).unwrap(), "a");
        assert_eq!(text(&bytes[..2], None, false), None);
    }
}
