use std::collections::HashMap;
use std::fmt;

/// Compact 32-bit interned string identifier for tags, attributes, classes, and CSS identifiers.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Atom(u32);

impl Atom {
    /// Raw 32-bit table index.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

impl fmt::Debug for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Atom({})", self.0)
    }
}

/// Errors produced when interning strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomError {
    /// More than `u32::MAX` unique strings were interned.
    TableFull,
}

impl fmt::Display for AtomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TableFull => f.write_str("atom table exceeded u32::MAX entries"),
        }
    }
}

impl std::error::Error for AtomError {}

/// Arena-backed string interner supporting `O(1)` lookup and deduplication.
#[derive(Debug, Default)]
pub struct AtomTable {
    index_by_str: HashMap<String, Atom>,
    strings: Vec<String>,
}

impl AtomTable {
    /// Creates an empty atom table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Interns `value` and returns its stable [`Atom`].
    ///
    /// # Errors
    /// Returns [`AtomError::TableFull`] if `u32::MAX` distinct atoms already exist.
    pub fn intern(&mut self, value: &str) -> Result<Atom, AtomError> {
        if let Some(&atom) = self.index_by_str.get(value) {
            return Ok(atom);
        }
        let idx = u32::try_from(self.strings.len()).map_err(|_| AtomError::TableFull)?;
        let atom = Atom(idx);
        let owned = value.to_owned();
        self.strings.push(owned.clone());
        self.index_by_str.insert(owned, atom);
        Ok(atom)
    }

    /// Looks up an existing atom without allocating.
    #[must_use]
    pub fn get(&self, value: &str) -> Option<Atom> {
        self.index_by_str.get(value).copied()
    }

    /// Resolves an atom back to its string slice.
    #[must_use]
    pub fn resolve(&self, atom: Atom) -> Option<&str> {
        self.strings.get(atom.0 as usize).map(String::as_str)
    }

    /// Number of unique interned strings.
    #[must_use]
    pub fn len(&self) -> usize {
        self.strings.len()
    }

    /// Returns `true` if no strings are interned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_interned_strings() -> Result<(), AtomError> {
        let mut table = AtomTable::new();
        let div_a = table.intern("div")?;
        let span = table.intern("span")?;
        let div_b = table.intern("div")?;

        assert_eq!(div_a, div_b);
        assert_ne!(div_a, span);
        assert_eq!(table.resolve(div_a), Some("div"));
        assert_eq!(table.get("span"), Some(span));
        assert_eq!(table.get("missing"), None);
        assert_eq!(table.len(), 2);
        Ok(())
    }
}
