#![forbid(unsafe_code)]

//! Validation and reassembly of inbound renderer frames.
//!
//! A `FrameHeader` opens an assembly; numbered `FrameChunk`s fill it; the
//! completed assembly must be exactly `stride * height` bytes with every
//! invariant the header claimed. Nothing is trusted from the sender: geometry,
//! stride, chunk count and ordering are all re-derived here.

use ae_ipc_schema::{
    DamageRect, FrameSeq, MAX_CHUNK_BYTES, MAX_FRAME_BYTES, NavId, PixelFormat, ViewId,
};

use crate::KernelError;

/// One validated frame from a renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundFrame {
    /// View generation the frame answers.
    pub view: ViewId,
    /// Navigation the frame answers.
    pub nav: NavId,
    /// Frame sequence within `(view, nav)`.
    pub frame: FrameSeq,
    /// Device pixel width.
    pub width: u32,
    /// Device pixel height.
    pub height: u32,
    /// Reported damage.
    pub damage: DamageRect,
    /// 1 = fresh layout and paint, 2 = repaint only.
    pub paint_kind: u8,
    /// sRGB RGBA8888 pixels.
    pub pixels: Vec<u8>,
    /// Whether the pixels arrived through a shared-memory ring.
    pub ringed: bool,
}

/// In-progress frame.
#[derive(Debug)]
pub struct Assembly {
    view: ViewId,
    nav: NavId,
    frame: FrameSeq,
    width: u32,
    height: u32,
    stride: u32,
    damage: DamageRect,
    paint_kind: u8,
    chunks: u16,
    next: u16,
    bytes: Vec<u8>,
}

impl Assembly {
    /// Opens an assembly for a header, validating every claimed invariant.
    ///
    /// # Errors
    /// Returns [`KernelError::Inbound`] describing the first broken invariant.
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        view: ViewId,
        nav: NavId,
        frame: FrameSeq,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        total_bytes: u32,
        chunks: u16,
        damage: DamageRect,
        paint_kind: u8,
    ) -> Result<Self, KernelError> {
        if format != PixelFormat::Rgba8 {
            return Err(KernelError::Inbound("frame format is not rgba8"));
        }
        if width == 0 || height == 0 {
            return Err(KernelError::Inbound("frame has a zero extent"));
        }
        let expected_stride = width
            .checked_mul(4)
            .ok_or(KernelError::Inbound("frame width overflows stride"))?;
        if stride != expected_stride {
            return Err(KernelError::Inbound("frame stride is not width * 4"));
        }
        let expected = u64::from(stride) * u64::from(height);
        if expected > MAX_FRAME_BYTES as u64 {
            return Err(KernelError::Inbound("frame exceeds MAX_FRAME_BYTES"));
        }
        if u64::from(total_bytes) != expected {
            return Err(KernelError::Inbound(
                "frame total_bytes disagrees with geometry",
            ));
        }
        let expected_chunks = expected.div_ceil(MAX_CHUNK_BYTES as u64);
        if u64::from(chunks) != expected_chunks {
            return Err(KernelError::Inbound(
                "frame chunk count disagrees with size",
            ));
        }
        if damage.x.saturating_add(damage.width) > width
            || damage.y.saturating_add(damage.height) > height
        {
            return Err(KernelError::Inbound("damage exceeds the frame"));
        }
        Ok(Self {
            view,
            nav,
            frame,
            width,
            height,
            stride,
            damage,
            paint_kind,
            chunks,
            next: 0,
            bytes: Vec::with_capacity(usize::try_from(expected).unwrap_or(0)),
        })
    }

    /// Appends the next chunk, enforcing order and length.
    ///
    /// # Errors
    /// Returns [`KernelError::Inbound`] for an out-of-order index or an
    /// oversized chunk.
    pub fn push(&mut self, frame: FrameSeq, index: u16, bytes: &[u8]) -> Result<(), KernelError> {
        if frame != self.frame {
            return Err(KernelError::Inbound("chunk names another frame"));
        }
        if index != self.next {
            return Err(KernelError::Inbound("chunk arrives out of order"));
        }
        if bytes.len() > MAX_CHUNK_BYTES {
            return Err(KernelError::Inbound("chunk exceeds MAX_CHUNK_BYTES"));
        }
        if self.next >= self.chunks {
            return Err(KernelError::Inbound("more chunks than the header claimed"));
        }
        self.bytes.extend_from_slice(bytes);
        self.next = self.next.saturating_add(1);
        Ok(())
    }

    /// Whether every chunk has arrived.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.next == self.chunks
    }

    /// Closes the assembly, re-checking the total length.
    ///
    /// # Errors
    /// Returns [`KernelError::Inbound`] when chunks are missing or the byte
    /// count disagrees with the geometry.
    pub fn finish(self) -> Result<InboundFrame, KernelError> {
        if !self.complete() {
            return Err(KernelError::Inbound("frame ended with chunks missing"));
        }
        let expected = usize::try_from(u64::from(self.stride) * u64::from(self.height))
            .map_err(|_| KernelError::Inbound("frame size does not fit usize"))?;
        if self.bytes.len() != expected {
            return Err(KernelError::Inbound(
                "frame byte count disagrees with geometry",
            ));
        }
        Ok(InboundFrame {
            view: self.view,
            nav: self.nav,
            frame: self.frame,
            width: self.width,
            height: self.height,
            damage: self.damage,
            paint_kind: self.paint_kind,
            pixels: self.bytes,
            ringed: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> Result<ViewId, KernelError> {
        ViewId::new(1).ok_or(KernelError::Inbound("view"))
    }

    fn seq() -> Result<FrameSeq, KernelError> {
        FrameSeq::new(1).ok_or(KernelError::Inbound("seq"))
    }

    #[test]
    fn assembles_a_single_chunk_frame() -> Result<(), KernelError> {
        let frame = Assembly::begin(
            view()?,
            NavId::new(1),
            seq()?,
            2,
            2,
            8,
            PixelFormat::Rgba8,
            16,
            1,
            DamageRect::full(2, 2),
            1,
        )?;
        let mut frame = frame;
        frame.push(seq()?, 0, &[7; 16])?;
        let done = frame.finish()?;
        assert_eq!(done.pixels.len(), 16);
        Ok(())
    }

    #[test]
    fn assembles_5120x2880_first_frame() -> Result<(), KernelError> {
        let width = 5120u32;
        let height = 2880u32;
        let stride = width * 4;
        let total = stride * height;
        let chunks = u16::try_from(total.div_ceil(u32::try_from(MAX_CHUNK_BYTES).unwrap_or(1)))
            .map_err(|_| KernelError::Inbound("chunk count overflow"))?;
        let mut assembly = Assembly::begin(
            view()?,
            NavId::new(1),
            seq()?,
            width,
            height,
            stride,
            PixelFormat::Rgba8,
            total,
            chunks,
            DamageRect::full(width, height),
            1,
        )?;
        let full_chunk = vec![0x2Au8; MAX_CHUNK_BYTES];
        for index in 0..chunks {
            let sent = usize::from(index) * MAX_CHUNK_BYTES;
            let remaining = (total as usize).saturating_sub(sent);
            let len = remaining.min(MAX_CHUNK_BYTES);
            assembly.push(seq()?, index, &full_chunk[..len])?;
        }
        let done = assembly.finish()?;
        assert_eq!(done.width, width);
        assert_eq!(done.height, height);
        assert_eq!(done.pixels.len(), total as usize);
        Ok(())
    }

    #[test]
    fn rejects_broken_headers_and_ordering() -> Result<(), KernelError> {
        // Stride disagrees with width.
        assert!(
            Assembly::begin(
                view()?,
                NavId::new(1),
                seq()?,
                2,
                2,
                9,
                PixelFormat::Rgba8,
                16,
                1,
                DamageRect::full(2, 2),
                1
            )
            .is_err()
        );
        // Chunk count disagrees with size.
        assert!(
            Assembly::begin(
                view()?,
                NavId::new(1),
                seq()?,
                2,
                2,
                8,
                PixelFormat::Rgba8,
                16,
                2,
                DamageRect::full(2, 2),
                1
            )
            .is_err()
        );
        // Damage outside the frame.
        assert!(
            Assembly::begin(
                view()?,
                NavId::new(1),
                seq()?,
                2,
                2,
                8,
                PixelFormat::Rgba8,
                16,
                1,
                DamageRect::full(3, 2),
                1
            )
            .is_err()
        );
        let mut frame = Assembly::begin(
            view()?,
            NavId::new(1),
            seq()?,
            2,
            2,
            8,
            PixelFormat::Rgba8,
            16,
            1,
            DamageRect::full(2, 2),
            1,
        )?;
        // Skip index 0.
        assert!(frame.push(seq()?, 1, &[0; 8]).is_err());
        Ok(())
    }
}
