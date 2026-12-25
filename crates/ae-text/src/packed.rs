//! Shaping results as a cache keeps them.
//!
//! A [`ShapedText`] costs well over a hundred bytes a character. Almost every
//! cluster is one glyph at no offset, and shares its face, level, metrics and
//! script with its neighbours, so [`PackedShape`] keeps nine bytes for such a
//! cluster and the shared parts once. A cluster of any other shape is kept
//! whole. [`PackedShape::unpack`] returns a value equal to the one packed.

use std::collections::HashMap;

use crate::glyphs::ClusterGlyphs;
use crate::shape::{Cluster, ScriptTag, ShapedGlyph, ShapedText};

/// Glyph table index of a cluster that has no glyph.
const NO_GLYPH: u32 = u32::MAX;

/// What neighbouring clusters share.
#[derive(Debug, Clone)]
struct Head {
    /// Index of the first cluster it covers.
    first: usize,
    level: u8,
    face_index: usize,
    size_scale: f64,
    ascent: f64,
    descent: f64,
    line_gap: f64,
    script: Option<ScriptTag>,
}

impl Head {
    fn of(first: usize, cluster: &Cluster) -> Self {
        Self {
            first,
            level: cluster.level,
            face_index: cluster.face_index,
            size_scale: cluster.size_scale,
            ascent: cluster.ascent,
            descent: cluster.descent,
            line_gap: cluster.line_gap,
            script: cluster.script,
        }
    }

    fn covers(&self, cluster: &Cluster) -> bool {
        self.level == cluster.level
            && self.face_index == cluster.face_index
            && self.size_scale.to_bits() == cluster.size_scale.to_bits()
            && self.ascent.to_bits() == cluster.ascent.to_bits()
            && self.descent.to_bits() == cluster.descent.to_bits()
            && self.line_gap.to_bits() == cluster.line_gap.to_bits()
            && self.script == cluster.script
    }
}

/// One distinct glyph of the paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Glyph {
    id: u32,
    advance_bits: u64,
    missing: bool,
    mark: bool,
}

/// A [`ShapedText`] in a few bytes a character.
#[derive(Debug, Clone)]
pub struct PackedShape {
    text: Box<str>,
    size_px: f64,
    heads: Box<[Head]>,
    glyph_table: Box<[Glyph]>,
    /// First byte of each cluster; it ends where the next begins.
    starts: Box<[u32]>,
    /// Index into `glyph_table`, or [`NO_GLYPH`].
    glyphs: Box<[u32]>,
    flags: Box<[u8]>,
    /// Clusters the columns above cannot hold, by ascending index.
    whole: Box<[(usize, Cluster)]>,
}

impl PackedShape {
    /// Packs `shaped`.
    #[must_use]
    pub fn pack(shaped: &ShapedText) -> Self {
        let count = shaped.clusters.len();
        let mut heads: Vec<Head> = Vec::new();
        let mut table = Vec::new();
        let mut known: HashMap<Glyph, u32> = HashMap::new();
        let mut starts = Vec::with_capacity(count);
        let mut glyphs = Vec::with_capacity(count);
        let mut flags = Vec::with_capacity(count);
        let mut whole = Vec::new();
        for (index, cluster) in shaped.clusters.iter().enumerate() {
            if !heads.last().is_some_and(|head| head.covers(cluster)) {
                heads.push(Head::of(index, cluster));
            }
            let next = shaped
                .clusters
                .get(index + 1)
                .map_or(shaped.text.len(), |next| next.start);
            let start = u32::try_from(cluster.start).unwrap_or(u32::MAX);
            starts.push(start);
            flags.push(pack_flags(cluster));
            glyphs.push(match Columns::of(cluster, next) {
                Columns::NoGlyph => NO_GLYPH,
                Columns::Glyph(glyph) => *known.entry(glyph).or_insert_with(|| {
                    table.push(glyph);
                    u32::try_from(table.len() - 1).unwrap_or(NO_GLYPH)
                }),
                Columns::Whole => {
                    whole.push((index, cluster.clone()));
                    NO_GLYPH
                }
            });
        }
        Self {
            text: shaped.text.as_str().into(),
            size_px: shaped.size_px,
            heads: heads.into(),
            glyph_table: table.into(),
            starts: starts.into(),
            glyphs: glyphs.into(),
            flags: flags.into(),
            whole: whole.into(),
        }
    }

    /// The paragraph that was shaped.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The value that was packed.
    #[must_use]
    pub fn unpack(&self) -> ShapedText {
        let mut clusters = Vec::with_capacity(self.starts.len());
        let mut heads = self.heads.iter().peekable();
        let mut head = None;
        let mut whole = self.whole.iter().peekable();
        for (index, (&glyph, &flags)) in self.glyphs.iter().zip(&self.flags).enumerate() {
            if let Some(next) = heads.next_if(|next| next.first <= index) {
                head = Some(next);
            }
            if let Some((_, cluster)) = whole.next_if(|(at, _)| *at == index) {
                clusters.push(cluster.clone());
                continue;
            }
            let Some(head) = head else { continue };
            let start = self.starts[index] as usize;
            let end = self
                .starts
                .get(index + 1)
                .map_or(self.text.len(), |next| *next as usize);
            clusters.push(self.plain_cluster(head, start..end, glyph, flags));
        }
        ShapedText {
            text: self.text.to_string(),
            size_px: self.size_px,
            clusters,
        }
    }

    fn plain_cluster(
        &self,
        head: &Head,
        bytes: std::ops::Range<usize>,
        glyph: u32,
        flags: u8,
    ) -> Cluster {
        let glyph = self
            .glyph_table
            .get(glyph as usize)
            .map(|glyph| ShapedGlyph {
                glyph_id: glyph.id,
                cluster: u32::try_from(bytes.start).unwrap_or(u32::MAX),
                advance: f64::from_bits(glyph.advance_bits),
                x_offset: 0.0,
                y_offset: 0.0,
                missing: glyph.missing,
                mark: glyph.mark,
            });
        let bit = |at: u8| flags & (1 << at) != 0;
        Cluster {
            start: bytes.start,
            end: bytes.end,
            level: head.level,
            face_index: head.face_index,
            advance: glyph.as_ref().map_or(0.0, |glyph| glyph.advance),
            size_scale: head.size_scale,
            mark_count: usize::from(glyph.as_ref().is_some_and(|glyph| glyph.mark)),
            glyphs: glyph.map_or(ClusterGlyphs::Empty, ClusterGlyphs::One),
            ascent: head.ascent,
            descent: head.descent,
            line_gap: head.line_gap,
            break_before: bit(0),
            mandatory_break: bit(1),
            is_space: bit(2),
            missing: bit(3),
            is_newline: bit(4),
            ligature_start: bit(5),
            ligature_continuation: bit(6),
            emoji_sequence: bit(7),
            script: head.script,
        }
    }

    /// Bytes held outside the value itself.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        let whole_glyphs: usize = self
            .whole
            .iter()
            .map(|(_, cluster)| cluster.glyphs.heap_bytes())
            .sum();
        self.text.len()
            + std::mem::size_of_val(&*self.heads)
            + std::mem::size_of_val(&*self.glyph_table)
            + std::mem::size_of_val(&*self.starts)
            + std::mem::size_of_val(&*self.glyphs)
            + std::mem::size_of_val(&*self.flags)
            + std::mem::size_of_val(&*self.whole)
            + whole_glyphs
    }
}

fn pack_flags(cluster: &Cluster) -> u8 {
    [
        cluster.break_before,
        cluster.mandatory_break,
        cluster.is_space,
        cluster.missing,
        cluster.is_newline,
        cluster.ligature_start,
        cluster.ligature_continuation,
        cluster.emoji_sequence,
    ]
    .iter()
    .enumerate()
    .fold(0, |bits, (at, &set)| bits | (u8::from(set) << at))
}

/// How the columns hold a cluster.
enum Columns {
    /// With no glyph.
    NoGlyph,
    /// With this entry of the glyph table.
    Glyph(Glyph),
    /// Not at all: it is kept whole.
    Whole,
}

impl Columns {
    /// `next` is the byte the following cluster starts at. The pattern names
    /// every field, so a new one cannot be left out unnoticed.
    fn of(cluster: &Cluster, next: usize) -> Self {
        let Cluster {
            start,
            end,
            level: _,
            face_index: _,
            glyphs,
            advance,
            size_scale: _,
            ascent: _,
            descent: _,
            line_gap: _,
            break_before: _,
            mandatory_break: _,
            is_space: _,
            missing: _,
            is_newline: _,
            mark_count,
            ligature_start: _,
            ligature_continuation: _,
            emoji_sequence: _,
            script: _,
        } = cluster;
        if *end != next || u32::try_from(*end).is_err() {
            return Self::Whole;
        }
        match &**glyphs {
            [] if advance.to_bits() == 0 && *mark_count == 0 => Self::NoGlyph,
            [glyph]
                if glyph.cluster as usize == *start
                    && glyph.x_offset.to_bits() == 0
                    && glyph.y_offset.to_bits() == 0
                    && glyph.advance.to_bits() == advance.to_bits()
                    && *mark_count == usize::from(glyph.mark) =>
            {
                Self::Glyph(Glyph {
                    id: glyph.glyph_id,
                    advance_bits: glyph.advance.to_bits(),
                    missing: glyph.missing,
                    mark: glyph.mark,
                })
            }
            _ => Self::Whole,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::face::{FontQuery, FontSet, builtin_face};
    use crate::shape::shape_text;

    fn shaped(text: &str) -> Result<ShapedText, crate::TextError> {
        let fonts = FontSet::new(vec![builtin_face()?]);
        shape_text(text, &FontQuery::default(), &fonts)
    }

    #[test]
    fn unpacking_returns_what_was_packed() -> Result<(), crate::TextError> {
        for text in [
            "",
            "plain words and  two spaces",
            "line\none\r\ntwo\u{2028}three",
            "e\u{301}a\u{300}\u{301} marks",
            "soft\u{ad}hyphen zero\u{200b}width\u{200d}join",
            "abc \u{5d0}\u{5d1}\u{5d2} def \u{627}\u{644}",
            "\u{1f469}\u{200d}\u{1f4bb} flag \u{1f1ee}\u{1f1f9} missing \u{4e00}",
        ] {
            let shaped = shaped(text)?;
            assert_eq!(PackedShape::pack(&shaped).unpack(), shaped, "{text:?}");
        }
        Ok(())
    }

    /// Whatever a cluster holds that the columns cannot, it comes back.
    #[test]
    fn an_unusual_cluster_is_kept_whole() -> Result<(), crate::TextError> {
        let mut shaped = shaped("abcdefghij")?;
        let glyph = shaped.clusters[0].glyphs[0].clone();
        shaped.clusters[1].glyphs.push(glyph);
        shaped.clusters[2].advance += 0.5;
        if let ClusterGlyphs::One(glyph) = &mut shaped.clusters[3].glyphs {
            glyph.x_offset = 1.25;
        }
        if let ClusterGlyphs::One(glyph) = &mut shaped.clusters[4].glyphs {
            glyph.y_offset = -0.0;
        }
        if let ClusterGlyphs::One(glyph) = &mut shaped.clusters[5].glyphs {
            glyph.cluster = 0;
        }
        shaped.clusters[6].mark_count = 3;
        shaped.clusters[7].end = 7;
        shaped.clusters[8].glyphs.clear();
        let packed = PackedShape::pack(&shaped);
        assert_eq!(packed.unpack(), shaped);
        assert_eq!(packed.whole.len(), 8);
        Ok(())
    }

    #[test]
    fn ordinary_text_packs_into_a_few_bytes_a_character() -> Result<(), crate::TextError> {
        let text = (0..2000)
            .map(|n| format!("w{:x}", n * 48_271))
            .collect::<Vec<_>>()
            .join(" ");
        let packed = PackedShape::pack(&shaped(&text)?);
        assert!(
            packed.heap_bytes() <= text.len() * 12,
            "{} bytes for {} characters",
            packed.heap_bytes(),
            text.len()
        );
        Ok(())
    }
}
