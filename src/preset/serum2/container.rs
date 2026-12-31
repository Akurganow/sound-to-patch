//! The `.SerumPreset` container: metadata as JSON, then the settings as
//! CBOR in one zstd frame.
//!
//! Every number is little-endian:
//!
//! | Bytes | Field |
//! | :-- | :-- |
//! | 9 | `XferJson` and a NUL |
//! | 8 | length of the metadata |
//! | that length | metadata, one JSON object |
//! | 4 | size of the unpacked settings |
//! | 4 | encoding flag, 2 for zstd |
//! | the rest | one zstd frame with the settings |
//!
//! The layout holds for files of builds 2.0.11 to 2.1.4. Each part is found
//! by its length and never by a search: the length of the metadata can hold
//! the byte of a brace.

use serde_json::{Map, Value};

use crate::cast::usize_to_u64;
use crate::preset::format::{FormatError, Header, Status};

/// What every file starts with.
const MAGIC: &[u8] = b"XferJson\0";

/// The encoding flag of a zstd frame, the only one seen.
const ZSTD_FLAG: u32 = 2;

/// The `fileType` of a preset.
const FILE_TYPE: &str = "SerumPreset";

const PASS_A_PRESET: &str = "Pass a .SerumPreset file saved by Serum 2";

pub(super) const SAVE_AGAIN: &str = "The file is cut short or damaged; save it again from Serum 2";

pub(super) const NEWER_BUILD: &str =
    "A newer Serum 2 build may have written it; pass a preset saved by build 2.1.4 or older";

/// A `.SerumPreset` file taken apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Container<'a> {
    /// The metadata, with its keys in file order.
    pub metadata: Map<String, Value>,
    /// The compressed settings as stored.
    pub frame: &'a [u8],
    /// The settings, unpacked: one CBOR item.
    pub cbor: Vec<u8>,
}

impl<'a> Container<'a> {
    /// Takes a file apart and unpacks its settings.
    ///
    /// Bytes after the frame are refused, because a rewrite would lose them.
    ///
    /// # Errors
    ///
    /// A [`FormatError`] naming the part that fails.
    pub fn read(bytes: &'a [u8]) -> Result<Self, FormatError> {
        let (metadata, rest) = split_metadata(bytes)?;
        let (size, rest) = split_u32(rest)?;
        let (flag, frame) = split_u32(rest)?;
        if flag != ZSTD_FLAG {
            return Err(read_error(
                format!(
                    "the settings have the encoding flag {flag}, and only {ZSTD_FLAG} is known"
                ),
                NEWER_BUILD,
            ));
        }
        Ok(Self {
            metadata,
            frame,
            cbor: unpack(frame, size)?,
        })
    }
}

/// Reads the header fields from the metadata alone, so it also reads a file
/// whose settings are damaged.
///
/// # Errors
///
/// A [`FormatError`] when the file is no `.SerumPreset` or its metadata does
/// not decode.
pub fn read_header(bytes: &[u8]) -> Result<Header, FormatError> {
    let (metadata, _) = split_metadata(bytes)?;
    let text = |key: &str| {
        metadata
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let or_none = |text: &str| if text.is_empty() { "(none)" } else { text }.to_owned();
    let mut header = Header::default();
    match text("productVersion") {
        "" => header.push("build", "(missing)", Some(Status::Warn)),
        build => header.push("build", build, None),
    }
    header.push("name", or_none(text("presetName")), None);
    header.push("author", or_none(text("presetAuthor")), None);
    let tags: Vec<&str> = metadata
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    header.push("tags", or_none(&tags.join(", ")), None);
    let version = metadata.get("version").map(Value::to_string);
    header.push(
        "format version",
        or_none(&version.unwrap_or_default()),
        None,
    );
    Ok(header)
}

pub(super) fn read_error(cause: impl Into<String>, fix: &str) -> FormatError {
    FormatError::new("cannot read the .SerumPreset file", cause, fix)
}

/// The metadata and the bytes after it.
fn split_metadata(bytes: &[u8]) -> Result<(Map<String, Value>, &[u8]), FormatError> {
    let rest = bytes
        .strip_prefix(MAGIC)
        .ok_or_else(|| read_error("the file does not start with `XferJson`", PASS_A_PRESET))?;
    let (length, rest) = rest.split_first_chunk().ok_or_else(|| {
        read_error(
            format!("the file ends after {} bytes", bytes.len()),
            SAVE_AGAIN,
        )
    })?;
    let length = u64::from_le_bytes(*length);
    let (json, rest) = usize::try_from(length)
        .ok()
        .and_then(|length| rest.split_at_checked(length))
        .ok_or_else(|| {
            read_error(
                format!(
                    "the metadata takes {length} bytes, and the file has {} left",
                    rest.len()
                ),
                SAVE_AGAIN,
            )
        })?;
    let metadata: Map<String, Value> = serde_json::from_slice(json).map_err(|error| {
        read_error(
            format!("the metadata is not a JSON object: {error}"),
            SAVE_AGAIN,
        )
    })?;
    // Effects, LFO shapes and clips of Serum 2 use the same container.
    if let Some(other) = metadata.get("fileType").filter(|kind| *kind != FILE_TYPE) {
        return Err(read_error(
            format!("the file holds {other}, not a preset"),
            PASS_A_PRESET,
        ));
    }
    Ok((metadata, rest))
}

/// The next number after the metadata and the bytes after it.
fn split_u32(bytes: &[u8]) -> Result<(u32, &[u8]), FormatError> {
    let (number, rest) = bytes
        .split_first_chunk()
        .ok_or_else(|| read_error("the file ends after the metadata", SAVE_AGAIN))?;
    Ok((u32::from_le_bytes(*number), rest))
}

/// Unpacks the one frame that holds the settings, `size` bytes in all.
fn unpack(frame: &[u8], size: u32) -> Result<Vec<u8>, FormatError> {
    let damaged = |cause: &dyn std::fmt::Display| {
        read_error(format!("the settings do not unpack: {cause}"), SAVE_AGAIN)
    };
    let end = zstd::zstd_safe::find_frame_compressed_size(frame)
        .map_err(|code| damaged(&zstd::zstd_safe::get_error_name(code)))?;
    if end < frame.len() {
        return Err(read_error(
            format!("{} bytes follow the settings", frame.len() - end),
            NEWER_BUILD,
        ));
    }
    let check_size = |actual: u64| {
        if actual == u64::from(size) {
            return Ok(());
        }
        Err(damaged(&format!(
            "the file gives their size as {size} bytes, and they have {actual}"
        )))
    };
    // Serum declares the size in the frame too, so a mismatch shows before
    // any memory is taken. Other writers may leave it out.
    if let Ok(Some(declared)) = zstd::zstd_safe::get_frame_content_size(frame) {
        check_size(declared)?;
    }
    let limit = usize::try_from(size).map_err(|error| damaged(&error))?;
    let cbor = zstd::bulk::decompress(frame, limit).map_err(|error| damaged(&error))?;
    check_size(usize_to_u64(cbor.len()))?;
    if cbor.is_empty() {
        return Err(read_error("the settings are empty", SAVE_AGAIN));
    }
    Ok(cbor)
}

#[cfg(test)]
mod tests {
    use super::*;

    const METADATA: &str = r#"{"fileType":"SerumPreset","hash":"","presetAuthor":"Someone","presetDescription":"","presetName":"Glass","product":"Serum2","productVersion":"2.1.4","tags":["Lead","Mono"],"url":"","vendor":"","version":10.0}"#;

    fn settings() -> Vec<u8> {
        (0..=u8::MAX).cycle().take(5000).collect()
    }

    /// A frame as Serum stores it: it declares the size of its content and
    /// carries no checksum.
    fn frame(content: &[u8]) -> Vec<u8> {
        zstd::bulk::compress(content, 3).unwrap()
    }

    fn file(metadata: &str, size: u32, flag: u32, frame: &[u8]) -> Vec<u8> {
        let length = u64::try_from(metadata.len()).unwrap();
        [
            b"XferJson\0",
            length.to_le_bytes().as_slice(),
            metadata.as_bytes(),
            &size.to_le_bytes(),
            &flag.to_le_bytes(),
            frame,
        ]
        .concat()
    }

    #[test]
    fn a_file_comes_apart_into_what_it_was_built_from() {
        // The length of the second text is 123, which is `{` as a byte. A
        // reader that searches for the brace starts at the length then.
        let brace = format!(r#"{{"presetName":"{}"}}"#, "a".repeat(106));
        assert_eq!(brace.len(), usize::from(b'{'));
        let frame = frame(&settings());
        for metadata in [METADATA, &brace] {
            let bytes = file(metadata, 5000, 2, &frame);
            let container = Container::read(&bytes).unwrap();
            assert_eq!(
                serde_json::to_string(&container.metadata).unwrap(),
                metadata
            );
            assert_eq!(container.frame, frame);
            assert_eq!(container.cbor, settings());
        }
    }

    #[test]
    fn a_frame_that_declares_no_size_is_measured() {
        let frame = zstd::stream::encode_all(settings().as_slice(), 3).unwrap();
        let reads = |size| {
            Container::read(&file(METADATA, size, 2, &frame))
                .is_ok_and(|container| container.cbor == settings())
        };
        assert!(reads(5000));
        assert!(!reads(4999));
        assert!(!reads(5001));
    }

    #[test]
    fn a_broken_file_is_refused_with_its_cause() {
        let packed = frame(&settings());
        let whole = file(METADATA, 5000, 2, &packed);
        let with_length = |length: u64| {
            let mut bytes = whole.clone();
            bytes[9..17].copy_from_slice(&length.to_le_bytes());
            bytes
        };
        let cases = [
            (
                "another file type",
                b"{\"synth_version\"".to_vec(),
                "XferJson",
            ),
            ("cut in the length", whole[..12].to_vec(), "12 bytes"),
            ("metadata past the end", with_length(99_999), "99999"),
            (
                "metadata length out of range",
                with_length(u64::MAX),
                "18446744073709551615",
            ),
            (
                "metadata that is no JSON",
                file("{\"presetName\"", 5000, 2, &packed),
                "JSON",
            ),
            (
                "cut after the metadata",
                whole[..17 + METADATA.len()].to_vec(),
                "after the metadata",
            ),
            (
                "another kind of Serum 2 file",
                file(r#"{"fileType":"SerumFX"}"#, 5000, 2, &packed),
                "SerumFX",
            ),
            ("flag 1", file(METADATA, 5000, 1, &packed), "flag 1"),
            ("flag 3", file(METADATA, 5000, 3, &packed), "flag 3"),
            ("size too small", file(METADATA, 4999, 2, &packed), "4999"),
            ("size too large", file(METADATA, 5001, 2, &packed), "5001"),
            ("cut frame", whole[..whole.len() - 1].to_vec(), "unpack"),
            ("no frame", file(METADATA, 5000, 2, &[]), "unpack"),
            ("no settings", file(METADATA, 0, 2, &frame(&[])), "empty"),
            (
                "bytes after the frame",
                [whole.as_slice(), &[0; 7]].concat(),
                "7 bytes",
            ),
        ];
        for (name, bytes, cause) in cases {
            let error = Container::read(&bytes).expect_err(name);
            assert!(error.cause.contains(cause), "{name}: {error}");
            assert!(!error.fix.is_empty(), "{name}");
        }
    }

    fn field<'a>(header: &'a Header, label: &str) -> &'a str {
        let field = header.fields.iter().find(|field| field.label == label);
        &field.unwrap().value
    }

    #[test]
    fn the_header_needs_only_the_metadata() {
        let bytes = file(METADATA, 5000, 2, &[]);
        let header = read_header(&bytes[..17 + METADATA.len()]).unwrap();
        assert_eq!(field(&header, "build"), "2.1.4");
        assert_eq!(field(&header, "name"), "Glass");
        assert_eq!(field(&header, "author"), "Someone");
        assert_eq!(field(&header, "tags"), "Lead, Mono");
        assert_eq!(field(&header, "format version"), "10.0");
    }

    #[test]
    fn a_header_without_a_build_says_so() {
        let header = read_header(&file("{}", 0, 2, &[])).unwrap();
        assert_eq!(header.fields[0].label, "build");
        assert_eq!(header.fields[0].status, Some(Status::Warn));
    }
}
