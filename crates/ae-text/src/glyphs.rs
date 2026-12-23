//! The glyphs of one cluster.

use crate::shape::ShapedGlyph;

/// The glyphs of one [`Cluster`](crate::Cluster), in visual order; reads as a
/// slice.
///
/// Almost every cluster has exactly one, which is held in place: a `Vec` per
/// cluster cost room for four glyphs on the heap for every character of a page.
#[derive(Debug, Clone, Default)]
pub enum ClusterGlyphs {
    /// A newline, or a grapheme whose glyphs a ligature before it absorbed.
    #[default]
    Empty,
    /// The usual case.
    One(ShapedGlyph),
    /// Marks and other clusters with several glyphs.
    Many(Box<[ShapedGlyph]>),
}

impl ClusterGlyphs {
    /// Appends `glyph`.
    pub fn push(&mut self, glyph: ShapedGlyph) {
        *self = match std::mem::take(self) {
            Self::Empty => Self::One(glyph),
            Self::One(first) => Self::Many(Box::new([first, glyph])),
            Self::Many(glyphs) => {
                let mut glyphs = glyphs.into_vec();
                glyphs.push(glyph);
                Self::Many(glyphs.into_boxed_slice())
            }
        };
    }

    /// Removes every glyph.
    pub fn clear(&mut self) {
        *self = Self::Empty;
    }

    /// Bytes held outside the value itself.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Empty | Self::One(_) => 0,
            Self::Many(glyphs) => std::mem::size_of_val::<[ShapedGlyph]>(glyphs),
        }
    }
}

impl std::ops::Deref for ClusterGlyphs {
    type Target = [ShapedGlyph];

    fn deref(&self) -> &[ShapedGlyph] {
        match self {
            Self::Empty => &[],
            Self::One(glyph) => std::slice::from_ref(glyph),
            Self::Many(glyphs) => glyphs,
        }
    }
}

impl PartialEq for ClusterGlyphs {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl FromIterator<ShapedGlyph> for ClusterGlyphs {
    fn from_iter<I: IntoIterator<Item = ShapedGlyph>>(glyphs: I) -> Self {
        let mut held = Self::Empty;
        for glyph in glyphs {
            held.push(glyph);
        }
        held
    }
}

impl<'a> IntoIterator for &'a ClusterGlyphs {
    type Item = &'a ShapedGlyph;
    type IntoIter = std::slice::Iter<'a, ShapedGlyph>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
