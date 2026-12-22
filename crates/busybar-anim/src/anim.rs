//! The `.anim` container as written by the firmware's `seq2anim.py`

use crate::layout::{PixelLayout, Target};
use crate::{mask, qoi, rle};

/// Played by firmware 1.3 and later; the `bicycle0` before it is a different format
pub(crate) const SIGNATURE: &[u8; 8] = b"bicycle1";
pub(crate) const HEADER_LEN: usize = 34;
pub(crate) const DEFAULT_SECTION: &str = "default";
/// The fields before a section's NUL-terminated name
pub(crate) const SECTION_FIXED_LEN: usize = 4 + 4 + 4;
pub(crate) const SECTION_LEN: usize = SECTION_FIXED_LEN + DEFAULT_SECTION.len() + 1;
pub(crate) const FRAME_HEADER_LEN: usize = 5;
pub(crate) const PIXELS_RAW: u8 = 0;
pub(crate) const PIXELS_RLE: u8 = 1;
pub(crate) const PIXELS_QOI: u8 = 2;
/// Record of a frame with no changed pixels, which holds the previous one
const HOLD_RECORD: [u8; FRAME_HEADER_LEN] = [0; FRAME_HEADER_LEN];

/// One packed frame and the number of display frames it is held for
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pixels: Vec<u8>,
    repeats: u32,
}

impl Frame {
    /// Frame held for one display frame
    pub fn new(pixels: impl Into<Vec<u8>>) -> Self {
        Self::repeated(pixels, 1)
    }

    /// Frame held for `repeats` display frames, but zero drops the frame
    pub fn repeated(pixels: impl Into<Vec<u8>>, repeats: u32) -> Self {
        Self {
            pixels: pixels.into(),
            repeats,
        }
    }

    /// This frame held for `repeats` display frames instead, but zero drops the frame
    pub fn with_repeats(self, repeats: u32) -> Self {
        Self { repeats, ..self }
    }

    /// Pixels packed in the target's layout
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Display frames it is held for
    pub fn repeats(&self) -> u32 {
        self.repeats
    }
}

/// Why frames could not be encoded
#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    /// No frame had a non-zero repeat count
    #[error("an animation needs at least one frame")]
    NoFrames,

    /// A frame's pixels do not match the target's frame length
    #[error("frame {index} is {actual} bytes, but the target needs {expected}")]
    FrameLength {
        /// Index of the frame
        index: usize,
        /// Bytes the target needs
        expected: usize,
        /// Bytes given
        actual: usize,
    },

    /// RGB pixels do not fill the target
    #[error("{width}x{height} needs {expected} bytes of RGB, but {actual} were given")]
    RgbLength {
        /// Width of the target
        width: u8,
        /// Height of the target
        height: u8,
        /// Bytes the target's pixels need
        expected: usize,
        /// Bytes given
        actual: usize,
    },

    /// A frame's pixels do not fit their 16-bit length field
    #[error("an encoded frame is {len} bytes, the format allows at most 65535")]
    FrameTooLong {
        /// Bytes the pixels need
        len: usize,
    },

    /// The frames chunk does not fit its 32-bit length field
    #[error(
        "the frames chunk is {len} bytes, the format allows at most {}",
        u32::MAX
    )]
    FramesChunkTooLong {
        /// Bytes the chunk needs
        len: usize,
    },

    /// The frame rate is zero
    #[error("fps must be at least 1; the player's frame period is 1000 / fps")]
    ZeroFps,

    /// The repeat counts overflow the header's 32-bit display frame count
    #[error(
        "the animation is {count} display frames long, the format allows at most {}",
        u32::MAX
    )]
    TooManyFrames {
        /// Display frames given
        count: u64,
    },
}

// Target methods that produce encoding types live here so that layout.rs, which
// anim.rs and decode.rs both build on, never depends back on anim.rs
impl Target {
    /// Pack `rgb` in this display's layout as a frame held for one display frame,
    /// or `Err` when it is not exactly `pixels()` three-byte pixels
    ///
    /// Pixels run row by row from the top left, `width()` pixels per row.
    pub fn frame_from_rgb(self, rgb: &[u8]) -> Result<Frame, EncodeError> {
        let expected = self.pixels() * 3;

        if rgb.len() != expected {
            return Err(EncodeError::RgbLength {
                width: self.width(),
                height: self.height(),
                expected,
                actual: rgb.len(),
            });
        }

        Ok(Frame::new(self.layout().pack_rgb(rgb)))
    }
}

/// Encode `frames` already packed in `target`'s pixel layout into the bytes of a `.anim`
/// file that plays at `fps` display frames per second
pub fn encode(target: Target, fps: u8, frames: &[Frame]) -> Result<Vec<u8>, EncodeError> {
    if fps == 0 {
        return Err(EncodeError::ZeroFps);
    }

    let display_frames: u64 = frames.iter().map(|f| u64::from(f.repeats)).sum();

    if display_frames == 0 {
        return Err(EncodeError::NoFrames);
    }

    let display_frames = u32::try_from(display_frames).map_err(|_| EncodeError::TooManyFrames {
        count: display_frames,
    })?;

    // Every display frame takes a record, so a hopelessly long hold is caught before it is
    // written out
    let shortest_chunk = u64::from(display_frames) * FRAME_HEADER_LEN as u64;

    if shortest_chunk > u64::from(u32::MAX) {
        return Err(EncodeError::FramesChunkTooLong {
            len: usize::try_from(shortest_chunk).unwrap_or(usize::MAX),
        });
    }

    let expected = target.frame_len();

    // The header and section need counts from the loop, so leave room for them and fill the
    // gap in once the records are written
    let mut out = vec![0u8; HEADER_LEN + SECTION_LEN];

    let mut max_mask_bits: u16 = 0;
    let mut max_pixels_len: u16 = 0;
    let mut last: Option<Vec<[u8; 4]>> = None;

    for (index, frame) in frames.iter().enumerate() {
        if frame.pixels.len() != expected {
            return Err(EncodeError::FrameLength {
                index,
                expected,
                actual: frame.pixels.len(),
            });
        }

        // Treat the frame as if it were never listed: the next one builds on `last`, and
        // there is no length bookkeeping for a frame that never reaches the file
        if frame.repeats == 0 {
            continue;
        }

        let pixels = target.layout().unpack_rgba(&frame.pixels);
        let (changed, mask) = changes(&pixels, last.as_deref());
        let mask = mask::encode(&mask);
        let mask_bits = u16::try_from(mask.bits).expect("255x255 pixels fit in 16 bits");
        let (encoding, data) = pack_changed(target.layout(), &changed, last.is_some());
        let len =
            u16::try_from(data.len()).map_err(|_| EncodeError::FrameTooLong { len: data.len() })?;

        max_mask_bits = max_mask_bits.max(mask_bits);
        max_pixels_len = max_pixels_len.max(len);

        out.push(mask.encoding << 4 | encoding);
        out.extend(mask_bits.to_le_bytes());
        out.extend(len.to_le_bytes());
        out.extend(mask.data);
        out.extend(data);

        for _ in 1..frame.repeats {
            out.extend(HOLD_RECORD);
        }

        last = Some(pixels);
    }

    let frames_chunk_len = out.len() - HEADER_LEN - SECTION_LEN;
    let frames_chunk_len =
        u32::try_from(frames_chunk_len).map_err(|_| EncodeError::FramesChunkTooLong {
            len: frames_chunk_len,
        })?;

    let mut head = Vec::with_capacity(HEADER_LEN + SECTION_LEN);
    head.extend_from_slice(SIGNATURE);
    head.push(0);
    head.push(target.width());
    head.push(target.height());
    head.push(target.layout().id());
    head.extend(max_mask_bits.to_le_bytes());
    head.extend(max_pixels_len.to_le_bytes());
    head.push(fps);
    head.push(0);
    head.extend((SECTION_LEN as u32).to_le_bytes());
    head.extend(frames_chunk_len.to_le_bytes());
    head.extend(1u32.to_le_bytes());
    head.extend(display_frames.to_le_bytes());
    debug_assert_eq!(head.len(), HEADER_LEN);

    head.extend(0u32.to_le_bytes());
    head.extend((display_frames - 1).to_le_bytes());
    head.extend(((HEADER_LEN + SECTION_LEN) as u32).to_le_bytes());
    head.extend_from_slice(DEFAULT_SECTION.as_bytes());
    head.push(0);
    debug_assert_eq!(head.len(), HEADER_LEN + SECTION_LEN);

    out[..head.len()].copy_from_slice(&head);

    Ok(out)
}

/// The pixels that differ from `last` and a mask of where they are, or every pixel when
/// there is no frame to build on
fn changes(pixels: &[[u8; 4]], last: Option<&[[u8; 4]]>) -> (Vec<[u8; 4]>, Vec<bool>) {
    let Some(last) = last else {
        return (pixels.to_vec(), vec![true; pixels.len()]);
    };
    let mask: Vec<bool> = pixels
        .iter()
        .zip(last)
        .map(|(new, old)| new != old)
        .collect();
    let changed = pixels
        .iter()
        .zip(&mask)
        .filter_map(|(&px, &changed)| changed.then_some(px))
        .collect();

    (changed, mask)
}

/// Pack pixels in the smallest encoding, the earliest on a tie
///
/// The firmware can read QOI anywhere, but the reference encoder keeps it out of the first
/// frame and of `Gray4`.
fn pack_changed(layout: PixelLayout, changed: &[[u8; 4]], has_last: bool) -> (u8, Vec<u8>) {
    let raw = layout.pack_rgba(changed.as_flattened());
    let rle = rle::compress(&raw, layout.block_size());
    let qoi = (has_last && layout != PixelLayout::Gray4).then(|| qoi::compress(changed));

    [(PIXELS_RAW, raw), (PIXELS_RLE, rle)]
        .into_iter()
        .chain(qoi.map(|data| (PIXELS_QOI, data)))
        .min_by_key(|(_, data)| data.len())
        .expect("raw is always there")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::PixelLayout;

    fn target(width: u8, height: u8, layout: PixelLayout) -> Target {
        Target::new(width, height, layout).unwrap()
    }

    #[test]
    fn rejects_empty_input() {
        assert!(matches!(
            encode(Target::FRONT, 1, &[]),
            Err(EncodeError::NoFrames)
        ));
    }

    #[test]
    fn rejects_input_whose_repeats_are_all_zero() {
        let frame = Frame::repeated([0; 3], 0);

        assert!(matches!(
            encode(target(1, 1, PixelLayout::Bgr888), 1, &[frame]),
            Err(EncodeError::NoFrames)
        ));
    }

    #[test]
    fn frame_from_rgb_rejects_too_few_bytes() {
        let rgb = vec![0; Target::FRONT.pixels() * 3 - 3];
        let error = Target::FRONT.frame_from_rgb(&rgb).unwrap_err();

        assert!(matches!(
            error,
            EncodeError::RgbLength {
                width: 72,
                height: 16,
                expected: 3456,
                actual: 3453
            }
        ));
        assert_eq!(
            error.to_string(),
            "72x16 needs 3456 bytes of RGB, but 3453 were given"
        );
    }

    #[test]
    fn frame_from_rgb_rejects_too_many_bytes() {
        let rgb = vec![0; Target::FRONT.pixels() * 3 + 3];

        assert!(matches!(
            Target::FRONT.frame_from_rgb(&rgb),
            Err(EncodeError::RgbLength {
                expected: 3456,
                actual: 3459,
                ..
            })
        ));
    }

    #[test]
    fn frame_from_rgb_rejects_a_ragged_length() {
        let rgb = vec![0; Target::FRONT.pixels() * 3 + 1];

        assert!(matches!(
            Target::FRONT.frame_from_rgb(&rgb),
            Err(EncodeError::RgbLength {
                expected: 3456,
                actual: 3457,
                ..
            })
        ));
    }

    #[test]
    fn frame_from_rgb_packs_one_display_frame() {
        let t = target(2, 1, PixelLayout::Bgr888);
        let rgb = [0x11, 0x22, 0x33, 0xAA, 0xBB, 0xCC];
        let frame = t.frame_from_rgb(&rgb).unwrap();

        assert_eq!(frame.pixels(), PixelLayout::Bgr888.pack_rgb(&rgb));
        assert_eq!(frame.repeats(), 1);
    }

    #[test]
    fn frame_from_rgb_needs_three_bytes_per_pixel_whatever_the_layout() {
        let t = target(4, 2, PixelLayout::Gray4);
        let rgb = [
            0xA0, 0, 0, 0xB0, 0, 0, 0xC0, 0, 0, 0xD0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let frame = t.frame_from_rgb(&rgb).unwrap();

        assert_eq!(frame.pixels(), [0xAB, 0xCD, 0x00, 0x00]);
        assert!(matches!(
            t.frame_from_rgb(&rgb[..t.frame_len()]),
            Err(EncodeError::RgbLength {
                width: 4,
                height: 2,
                expected: 24,
                actual: 4
            })
        ));
    }

    #[test]
    fn with_repeats_keeps_the_pixels_and_replaces_the_hold() {
        let frame = Frame::new([1, 2, 3]).with_repeats(30);

        assert_eq!(frame, Frame::repeated([1, 2, 3], 30));
        assert_eq!(frame.with_repeats(0).repeats(), 0);
    }

    #[test]
    fn rejects_frames_of_the_wrong_length() {
        let t = target(2, 2, PixelLayout::Bgr888);
        let frames = [Frame::new([0; 12]), Frame::new([0; 11])];

        assert!(matches!(
            encode(t, 1, &frames),
            Err(EncodeError::FrameLength {
                index: 1,
                expected: 12,
                actual: 11
            })
        ));
    }

    #[test]
    fn rejects_noise_whose_encoded_bytes_exceed_u16() {
        let mut state: u32 = 7;
        let pixels: Vec<u8> = (0..255 * 255 * 4)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        let t = target(255, 255, PixelLayout::Bgra8888);

        assert!(matches!(
            encode(t, 1, &[Frame::new(pixels)]),
            Err(EncodeError::FrameTooLong { .. })
        ));
    }

    #[test]
    fn rejects_zero_fps() {
        let t = target(1, 1, PixelLayout::Bgr888);

        assert!(matches!(
            encode(t, 0, &[Frame::new([0; 3])]),
            Err(EncodeError::ZeroFps)
        ));
    }

    #[test]
    fn rejects_more_display_frames_than_the_header_can_count() {
        let t = target(1, 1, PixelLayout::Bgr888);
        let frames = [
            Frame::repeated([0; 3], u32::MAX),
            Frame::repeated([0; 3], 1),
        ];

        assert!(matches!(
            encode(t, 1, &frames),
            Err(EncodeError::TooManyFrames { .. })
        ));
    }

    #[test]
    fn a_held_frame_repeats_as_empty_records() {
        let t = target(1, 2, PixelLayout::Gray4);
        let out = encode(t, 10, &[Frame::repeated([0x10], 300)]).unwrap();
        let records = &out[HEADER_LEN + SECTION_LEN..];

        assert_eq!(&out[30..34], &300u32.to_le_bytes(), "frame count");
        // Every pixel changes in the first frame, and none after it
        assert_eq!(records[..6], [0x10, 0, 0, 1, 0, 0x10]);
        assert_eq!(records[6..], [0; 299 * FRAME_HEADER_LEN]);
    }

    #[test]
    fn a_frame_stores_only_the_pixels_that_changed() {
        let t = target(40, 1, PixelLayout::Bgr888);
        let first = [7; 120];
        let mut second = first;
        second[..3].copy_from_slice(&[100, 150, 200]);
        let out = encode(t, 10, &[Frame::new(first), Frame::new(second)]).unwrap();

        // One white pixel then 39 black: 001, 111 00100111. The pixel itself is raw
        assert_eq!(
            out[out.len() - 10..],
            [0x30, 14, 0, 3, 0, 0b0011_1100, 0b1001_1100, 100, 150, 200]
        );
        assert_eq!(&out[12..14], &[14, 0], "max mask bits");
    }

    #[test]
    fn rejects_a_hold_too_long_for_the_frames_chunk() {
        let t = target(1, 1, PixelLayout::Bgr888);

        assert!(matches!(
            encode(t, 1, &[Frame::repeated([0; 3], u32::MAX)]),
            Err(EncodeError::FramesChunkTooLong { .. })
        ));
    }

    #[test]
    fn runs_merge_across_frames_like_repeated_frames() {
        let t = target(1, 2, PixelLayout::Gray4);
        let a = [0x12];
        let b = [0x56];
        let runs = [
            Frame::repeated(a, 200),
            Frame::repeated(a, 100),
            Frame::repeated(b, 2),
            Frame::repeated(a, 1),
        ];
        let expanded: Vec<Frame> = runs
            .iter()
            .flat_map(|f| std::iter::repeat_n(Frame::new(f.pixels.clone()), f.repeats as usize))
            .collect();

        assert_eq!(
            encode(t, 10, &runs).unwrap(),
            encode(t, 10, &expanded).unwrap()
        );
    }

    #[test]
    fn writes_the_header_the_firmware_expects() {
        let t = target(2, 1, PixelLayout::Bgr888);
        let out = encode(t, 30, &[Frame::new([1, 2, 3, 4, 5, 6])]).unwrap();

        assert_eq!(&out[..8], b"bicycle1");
        assert_eq!(out[8], 0, "flags");
        assert_eq!(&out[9..11], &[2, 1], "width, height");
        assert_eq!(out[11], 0, "bgr888");
        assert_eq!(&out[12..14], &[0, 0], "max mask bits");
        assert_eq!(&out[14..16], &[6, 0], "max pixels len");
        assert_eq!(out[16], 30, "fps");
        assert_eq!(out[17], 0, "unused");
        assert_eq!(&out[18..22], &(SECTION_LEN as u32).to_le_bytes());
        assert_eq!(&out[22..26], &11u32.to_le_bytes(), "frames chunk len");
        assert_eq!(&out[26..30], &1u32.to_le_bytes(), "section count");
        assert_eq!(&out[30..34], &1u32.to_le_bytes(), "frame count");
        assert_eq!(
            &out[HEADER_LEN + SECTION_LEN..],
            &[0x10, 0, 0, 6, 0, 1, 2, 3, 4, 5, 6]
        );
    }

    #[test]
    fn a_zero_repeat_frame_does_not_interrupt_a_run() {
        let t = target(1, 2, PixelLayout::Gray4);
        let a = [0x12];
        let b = [0x56];
        let out = encode(
            t,
            10,
            &[Frame::new(a), Frame::repeated(b, 0), Frame::new(a)],
        )
        .unwrap();

        assert_eq!(out, encode(t, 10, &[Frame::repeated(a, 2)]).unwrap());
    }

    #[test]
    fn a_zero_repeat_frame_is_not_encoded_into_the_header() {
        let t = target(1, 8, PixelLayout::Gray4);
        let flat = [0, 0, 0, 0];
        let noisy = [1, 2, 3, 4];
        let alone = encode(t, 10, &[Frame::new(flat)]).unwrap();
        let with_dropped = encode(t, 10, &[Frame::new(flat), Frame::repeated(noisy, 0)]).unwrap();

        assert_eq!(alone, with_dropped);
    }

    #[test]
    fn a_zero_repeat_frame_is_never_too_long_to_encode() {
        let mut state: u32 = 7;
        let noise: Vec<u8> = (0..255 * 255 * 4)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        let flat = vec![0u8; 255 * 255 * 4];
        let t = target(255, 255, PixelLayout::Bgra8888);

        encode(t, 1, &[Frame::new(flat), Frame::repeated(noise, 0)]).unwrap();
    }

    #[test]
    fn a_zero_repeat_frame_of_the_wrong_length_is_still_rejected() {
        let t = target(2, 2, PixelLayout::Bgr888);

        assert!(matches!(
            encode(t, 1, &[Frame::new([0; 12]), Frame::repeated([0; 11], 0)]),
            Err(EncodeError::FrameLength { index: 1, .. })
        ));
    }

    #[test]
    fn equal_neighbors_come_back_as_one_held_frame() {
        let t = target(1, 2, PixelLayout::Gray4);
        let a = [0x12];
        let frames = [Frame::repeated(a, 300), Frame::repeated(a, 500)];
        let anim = crate::decode::decode(&encode(t, 10, &frames).unwrap()).unwrap();

        assert_eq!(anim.frames(), [Frame::repeated(a, 800)]);
    }

    #[test]
    fn packs_a_compressible_animation_into_run_opcodes() {
        let frames: Vec<Frame> = (0..100u8)
            .map(|v| {
                Frame::new(vec![
                    if v % 2 == 0 { 0x11 } else { 0x22 };
                    Target::BACK.frame_len()
                ])
            })
            .collect();
        let out = encode(Target::BACK, 10, &frames).unwrap();

        // Every frame packs down to two-byte run opcodes
        let record = FRAME_HEADER_LEN + 2 * Target::BACK.frame_len().div_ceil(127);

        assert_eq!(out.len(), HEADER_LEN + SECTION_LEN + 100 * record);
    }
}
