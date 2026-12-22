//! Compact immutable text for property keys and binding names.
//!
//! Spec: ECMA-262 §6.1.7 (property keys) and §9.1.1 (environment records).
//!
//! Scripts look up, define, and copy short names constantly, so a name of up
//! to [`INLINE_BYTES`] bytes lives in the key itself and costs no allocation to
//! make, copy, or drop. Longer names share one allocation between their copies.

use std::borrow::Borrow;
use std::collections::HashSet;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

/// Longest name stored in place. With the length and the variant tag this
/// makes [`Name`] exactly as large as a `String`.
const INLINE_BYTES: usize = 22;

/// Two equal texts always have equal representations: the text's length alone
/// picks the variant, and unused inline bytes are zero. The derived comparison
/// is therefore text equality, and for short names it compares whole fixed-size
/// values without a call.
#[derive(Clone, PartialEq, Eq)]
enum Repr {
    /// The first `len` bytes of `bytes` are valid UTF-8; the rest are zero.
    Inline {
        len: u8,
        bytes: [u8; INLINE_BYTES],
    },
    Shared(Arc<str>),
}

/// Text of a property key or binding name.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Name(Repr);

impl Name {
    /// The name as text.
    pub(crate) fn as_str(&self) -> &str {
        match &self.0 {
            // Only `From<&str>` builds this variant and it copies a whole
            // string, so the bytes always decode.
            Repr::Inline { .. } => std::str::from_utf8(self.as_bytes()).unwrap_or_default(),
            Repr::Shared(text) => text,
        }
    }

    /// The name's UTF-8 bytes. Comparisons use these to skip decoding.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            Repr::Inline { len, bytes } => bytes.get(..usize::from(*len)).unwrap_or_default(),
            Repr::Shared(text) => text.as_bytes(),
        }
    }
}

impl From<&str> for Name {
    fn from(text: &str) -> Self {
        let mut bytes = [0; INLINE_BYTES];
        match (u8::try_from(text.len()), bytes.get_mut(..text.len())) {
            (Ok(len), Some(slot)) => {
                slot.copy_from_slice(text.as_bytes());
                Self(Repr::Inline { len, bytes })
            }
            _ => Self(Repr::Shared(Arc::from(text))),
        }
    }
}

impl From<String> for Name {
    fn from(text: String) -> Self {
        Self::from(text.as_str())
    }
}

impl From<&String> for Name {
    fn from(text: &String) -> Self {
        Self::from(text.as_str())
    }
}

impl From<Name> for String {
    fn from(name: Name) -> Self {
        name.as_str().to_owned()
    }
}

impl Default for Name {
    fn default() -> Self {
        Self::from("")
    }
}

impl Deref for Name {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Name {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// Maps keyed by name are searched by UTF-8 bytes, so a lookup never decodes.
impl Borrow<[u8]> for Name {
    fn borrow(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl PartialEq<str> for Name {
    fn eq(&self, other: &str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<&str> for Name {
    fn eq(&self, other: &&str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<String> for Name {
    fn eq(&self, other: &String) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

/// Agrees with `[u8]`, as [`Borrow`] requires for map lookups by text.
impl Hash for Name {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_bytes().hash(state);
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), formatter)
    }
}

impl fmt::Display for Name {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), formatter)
    }
}

/// Names in first-seen order without repeats, as own-key collection needs
/// (ECMA-262 §10.1.11.1 and §14.7.5.9).
#[derive(Default)]
pub(crate) struct UniqueNames {
    names: Vec<Name>,
    /// Every entry of `names`, once there are too many to scan each time.
    index: HashSet<Name>,
}

impl UniqueNames {
    /// Scanning this many short names is cheaper than hashing one.
    const SCAN_LIMIT: usize = 16;

    /// Adds `name` unless it is already present. Returns whether it was added.
    pub(crate) fn insert(&mut self, name: Name) -> bool {
        if self.names.len() < Self::SCAN_LIMIT {
            if self.names.contains(&name) {
                return false;
            }
        } else {
            if self.index.is_empty() {
                self.index.extend(self.names.iter().cloned());
            }
            if !self.index.insert(name.clone()) {
                return false;
            }
        }
        self.names.push(name);
        true
    }

    /// The names in the order they were added.
    pub(crate) fn into_names(self) -> Vec<Name> {
        self.names
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{INLINE_BYTES, Name, Repr, UniqueNames};

    #[test]
    fn text_round_trips_on_both_sides_of_the_inline_limit() {
        for length in 0..=INLINE_BYTES + 4 {
            let text = "abcdefghijklmnopqrstuvwxyz"
                .get(..length)
                .unwrap_or_default();
            let name = Name::from(text);
            assert_eq!(name.as_str(), text);
            assert_eq!(name.clone(), name);
            assert_eq!(name, *text);
            assert_eq!(
                matches!(name.0, Repr::Inline { .. }),
                length <= INLINE_BYTES
            );
        }
        // Multi-byte text is measured in bytes and never split.
        for text in ["é", "ééééééééééé", "éééééééééééé", "\u{1f600}", "\0a\0"]
        {
            assert_eq!(Name::from(text).as_str(), text);
        }
    }

    #[test]
    fn a_trailing_nul_is_part_of_the_name() {
        assert_ne!(Name::from("a"), Name::from("a\0"));
        assert_ne!(Name::from(""), Name::from("\0"));
    }

    #[test]
    fn maps_keyed_by_name_find_plain_bytes() {
        let long = "a property name longer than the inline limit";
        let map: HashMap<Name, u32> = [(Name::from("x"), 1), (Name::from(long), 2)].into();
        assert_eq!(map.get("x".as_bytes()), Some(&1));
        assert_eq!(map.get(long.as_bytes()), Some(&2));
        assert_eq!(map.get("y".as_bytes()), None);
    }

    #[test]
    fn unique_names_keep_first_seen_order_past_the_scan_limit() {
        let mut names = UniqueNames::default();
        for round in 0..3 {
            for index in 0..100 {
                assert_eq!(names.insert(index.to_string().into()), round == 0);
            }
        }
        let expected: Vec<Name> = (0..100).map(|index| index.to_string().into()).collect();
        assert_eq!(names.into_names(), expected);
    }

    #[test]
    fn a_name_is_no_larger_than_a_string() {
        assert_eq!(size_of::<Name>(), size_of::<String>());
        assert_eq!(size_of::<Option<Name>>(), size_of::<String>());
    }
}
