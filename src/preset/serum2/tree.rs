//! The settings of a `.SerumPreset` file as a tree: one CBOR map that holds
//! the parts of the synth by name.
//!
//! In the 626 factory presets of builds 2.0.11 to 2.0.15 the map has 174 to
//! 178 keys, and null occurs only among the expression events of a clip's
//! notes. No file holds a byte string, a tag, a key that is no text, a key
//! twice in one map or an integer outside `i64`. The reader refuses all of
//! these: a tree without them would lose data on a rewrite.

use std::collections::HashSet;
use std::fmt;

use ciborium::de::{Error, from_reader_with_recursion_limit};
use serde::de::value::SeqAccessDeserializer;
use serde::de::{
    Deserialize, Deserializer, EnumAccess, Error as _, MapAccess, SeqAccess, Unexpected, Visitor,
};

use super::container::{NEWER_BUILD, SAVE_AGAIN, read_error};
use crate::preset::format::FormatError;

/// How many maps and arrays may sit inside each other. The 626 factory
/// presets nest 8 deep at most.
const MAX_DEPTH: usize = 64;

/// One value of the settings.
///
/// Two floats are equal when their bits are equal, so -0.0 and 0.0 differ.
#[derive(Clone, Debug)]
pub enum Value {
    /// Nothing. The `undefined` of CBOR reads as this too.
    Null,
    /// A flag.
    Bool(bool),
    /// An integer. A whole number that the file holds as a float stays a
    /// [`Value::Float`].
    Int(i64),
    /// A float. The file may hold it in fewer bits, and widening is exact.
    Float(f64),
    /// A text.
    Text(String),
    /// Values in file order.
    Array(Vec<Value>),
    /// Keys and their values in file order. [`read_settings`] gives each key
    /// once.
    Map(Vec<(String, Value)>),
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Array(a), Self::Array(b)) => a == b,
            (Self::Map(a), Self::Map(b)) => a == b,
            _ => false,
        }
    }
}

/// Decodes the unpacked settings, the `cbor` of a
/// [`Container`](super::Container), into a [`Value::Map`].
///
/// # Errors
///
/// A [`FormatError`] when the bytes are not one whole CBOR map or hold
/// something that [`Value`] cannot. When the decoding itself fails, the cause
/// names the byte where the reader stopped.
pub fn read_settings(cbor: &[u8]) -> Result<Value, FormatError> {
    let mut rest = cbor;
    let read = from_reader_with_recursion_limit(&mut rest, MAX_DEPTH);
    let settings = read.map_err(|error| {
        let (cause, fix) = match error {
            Error::Io(_) => ("they end inside a value".to_owned(), SAVE_AGAIN),
            Error::Syntax(_) => ("they are not valid CBOR".to_owned(), SAVE_AGAIN),
            Error::Semantic(_, cause) => (cause, NEWER_BUILD),
            Error::RecursionLimitExceeded => (
                format!("the values nest deeper than {MAX_DEPTH} levels"),
                NEWER_BUILD,
            ),
        };
        let at = cbor.len() - rest.len();
        read_error(
            format!("the unpacked settings do not decode at byte {at}: {cause}"),
            fix,
        )
    })?;
    if !matches!(settings, Value::Map(_)) {
        return Err(read_error("the settings are not a map", NEWER_BUILD));
    }
    if !rest.is_empty() {
        return Err(read_error(
            format!("{} bytes follow the settings map", rest.len()),
            NEWER_BUILD,
        ));
    }
    Ok(settings)
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ValueVisitor)
    }
}

/// Builds a [`Value`]. What it does not take, such as a byte string, `serde`
/// refuses with the text of [`Visitor::expecting`].
struct ValueVisitor;

impl<'de> Visitor<'de> for ValueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("null, a bool, a signed 64-bit integer, a float, a text, an array or a map")
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Int(value))
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Value, E> {
        i64::try_from(value)
            .map(Value::Int)
            .map_err(|_| E::invalid_value(Unexpected::Unsigned(value), &self))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(Value::Float(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::Text(value.to_owned()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Value, A::Error> {
        // `Vec` caps the memory it takes on the word of the length field.
        let mut items = Vec::deserialize(SeqAccessDeserializer::new(seq))?;
        items.shrink_to_fit();
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        // Asked for a `String`, `ciborium` would skip a tag on the key in
        // silence.
        while let Some(key) = map.next_key()? {
            let Value::Text(key) = key else {
                return Err(A::Error::custom("a key is no text"));
            };
            if !seen.insert(key.clone()) {
                return Err(A::Error::custom(format!(
                    "the key {key:?} repeats in one map"
                )));
            }
            entries.push((key, map.next_value()?));
        }
        // A `Vec` takes room for four entries at once. Kept in the tree, it
        // costs a map of two bytes 224 bytes of memory.
        entries.shrink_to_fit();
        Ok(Value::Map(entries))
    }

    /// `ciborium` gives a tag as an enum.
    fn visit_enum<A: EnumAccess<'de>>(self, _: A) -> Result<Value, A::Error> {
        Err(A::Error::invalid_type(Unexpected::Other("tag"), &self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A map with one key, `a`, around the bytes of its value.
    fn under_a(value: &[u8]) -> Vec<u8> {
        [b"\xA1\x61a", value].concat()
    }

    fn a(value: Value) -> Value {
        Value::Map(vec![("a".to_owned(), value)])
    }

    // The bytes follow the encoding of RFC 8949, section 3.
    #[test]
    fn a_tree_comes_back_with_its_order_and_its_number_kinds() {
        let bytes = [
            b"\xA3".as_slice(),
            b"\x61b\xF6",
            b"\x61a\x86\x01\xFB\x3F\xF0\0\0\0\0\0\0\xFA\x3F\xC0\0\0\x38\x63\xF5\xF4",
            b"\x61c\xA1\x64name\x62\xC3\xA9",
        ]
        .concat();
        let expected = Value::Map(vec![
            ("b".to_owned(), Value::Null),
            (
                "a".to_owned(),
                Value::Array(vec![
                    Value::Int(1),
                    Value::Float(1.0),
                    Value::Float(1.5),
                    Value::Int(-100),
                    Value::Bool(true),
                    Value::Bool(false),
                ]),
            ),
            (
                "c".to_owned(),
                Value::Map(vec![("name".to_owned(), Value::Text("é".to_owned()))]),
            ),
        ]);
        assert_eq!(read_settings(&bytes).unwrap(), expected);
    }

    #[test]
    fn negative_zero_is_kept_apart_from_zero() {
        let read = read_settings(&under_a(b"\xFA\x80\0\0\0")).unwrap();
        assert_eq!(read, a(Value::Float(-0.0)));
        assert_ne!(read, a(Value::Float(0.0)));
    }

    #[test]
    fn refused_settings_name_the_place_and_the_cause() {
        let cases = [
            (
                "byte string",
                under_a(b"\x42\0\0"),
                "byte 6: invalid type: byte array",
            ),
            ("tag", under_a(b"\xC1\x01"), "byte 5: invalid type: tag"),
            (
                "tag on a key",
                b"\xA1\xC1\x61a\x01".to_vec(),
                "invalid type: tag",
            ),
            // Tag 2 makes an integer out of a byte string.
            (
                "big number",
                under_a(b"\xC2\x41\x01"),
                "integer `1` as u128",
            ),
            (
                "integer above i64",
                under_a(b"\x1B\x80\0\0\0\0\0\0\0"),
                "`9223372036854775808`",
            ),
            (
                "integer below i64",
                under_a(b"\x3B\x80\0\0\0\0\0\0\0"),
                "`-9223372036854775809`",
            ),
            (
                "key that is no text",
                b"\xA1\x01\x01".to_vec(),
                "byte 2: a key is no text",
            ),
            (
                "repeated key",
                b"\xA2\x61a\x01\x61a\x02".to_vec(),
                "byte 6: the key \"a\" repeats",
            ),
            ("root that is no map", b"\x80".to_vec(), "not a map"),
            (
                "bytes after the root",
                b"\xA0\0\0".to_vec(),
                "2 bytes follow",
            ),
            (
                "cut in a map",
                b"\xA1\x61a".to_vec(),
                "byte 3: they end inside a value",
            ),
            ("nothing", Vec::new(), "byte 0: they end inside a value"),
            (
                "byte that starts no value",
                under_a(b"\x1C"),
                "byte 4: they are not valid CBOR",
            ),
        ];
        for (name, bytes, cause) in cases {
            let error = read_settings(&bytes).expect_err(name);
            assert!(error.cause.contains(cause), "{name}: {error}");
            assert!(!error.fix.is_empty(), "{name}");
        }
    }

    #[test]
    fn deep_nesting_is_an_error_and_no_stack_overflow() {
        let error = read_settings(&under_a(&vec![0x81; 100_000])).unwrap_err();
        assert!(error.cause.contains("64 levels"), "{error}");
    }
}
