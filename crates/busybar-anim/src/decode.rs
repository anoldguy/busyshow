//! Decoder for `.anim` files

use crate::anim::{
    DEFAULT_SECTION, EncodeError, FRAME_HEADER_LEN, Frame, HEADER_LEN, PIXELS_QOI, PIXELS_RAW,
    PIXELS_RLE, SECTION_FIXED_LEN, SIGNATURE, encode,
};
use crate::layout::{PixelLayout, Target};
use crate::{mask, qoi, rle};

const OLD_SIGNATURE: &[u8] = b"bicycle0";

/// Why a file could not be decoded
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// The file does not start with `bicycle1`
    #[error("not a .anim file: the signature is missing")]
    MissingSignature,

    /// The file is in the `bicycle0` format that firmware before 1.3 played
    #[error("the file is in the old bicycle0 format, which firmware 1.3 and later cannot play")]
    OldFormat,

    /// The file length disagrees with the header
    #[error("the file is {actual} bytes but its header describes {expected}")]
    Length {
        /// Bytes the header describes
        expected: u64,
        /// Bytes in the file
        actual: usize,
    },

    /// The header's color byte is not a known layout
    #[error("unknown pixel layout {id}")]
    UnknownLayout {
        /// Color byte found
        id: u8,
    },

    /// The header describes a target no frame can have
    #[error(
        "the header describes {width}x{height} in {layout}, which is not a shape a frame can have"
    )]
    InvalidTarget {
        /// Width the header declares
        width: u8,
        /// Height the header declares
        height: u8,
        /// Layout the header declares
        layout: PixelLayout,
    },

    /// The header's fps byte is zero
    #[error("the header declares 0 fps")]
    ZeroFps,

    /// The header sets a flag the firmware does not know
    #[error("the header sets unknown flags {flags:#04x}")]
    UnknownFlags {
        /// Flags byte found
        flags: u8,
    },

    /// The header declares no sections, but the `default` section is mandatory
    #[error("the header declares no sections, but a default section is mandatory")]
    NoSections,

    /// The sections chunk cannot hold even one section
    #[error("the sections chunk is {len} bytes, too short for the default section")]
    SectionsTooShort {
        /// Bytes in the sections chunk
        len: u32,
    },

    /// The sections chunk does not end with the NUL that terminates its last name
    #[error("the sections chunk does not end with a NUL")]
    SectionsUnterminated,

    /// The sections chunk holds more sections than the header declares
    #[error("the sections chunk holds more than the {declared} sections the header declares")]
    SectionCount {
        /// Sections the header declares
        declared: u32,
    },

    /// The first section is not a `default` section covering every display frame
    #[error(
        "the first section is {name:?} over display frames {start}..={end} at offset {frame_offs}, \
         but the default section must cover 0..={last} at offset {expected_offs}"
    )]
    DefaultSection {
        /// Name of the first section
        name: String,
        /// First display frame it declares
        start: u32,
        /// Last display frame it declares
        end: u32,
        /// File offset of its first record
        frame_offs: u32,
        /// Last display frame of the animation
        last: u32,
        /// Where the frames chunk starts
        expected_offs: u32,
    },

    /// A frame's encoded pixels are longer than the header's maximum
    #[error("frame {index} has {len} bytes of pixels, but the header allows at most {max}")]
    FrameTooLong {
        /// Index of the frame
        index: usize,
        /// Bytes of encoded pixels
        len: u16,
        /// Bytes the header allows
        max: u16,
    },

    /// A frame's mask is longer than the header's maximum
    #[error("frame {index} has a mask of {bits} bits, but the header allows at most {max}")]
    MaskTooLong {
        /// Index of the frame
        index: usize,
        /// Bits in the mask
        bits: u16,
        /// Bits the header allows
        max: u16,
    },

    /// A frame record's mask or pixels use an encoding the firmware does not know
    #[error("frame {index} uses unknown encoding {encoding:#04x}")]
    UnknownEncoding {
        /// Index of the frame
        index: usize,
        /// Encoding byte found: the mask's in the high nibble, the pixels' in the low
        encoding: u8,
    },

    /// A frame's mask does not unpack
    #[error("frame {index} has a malformed mask")]
    BadMask {
        /// Index of the frame
        index: usize,
    },

    /// A frame record extends past the frames chunk
    #[error("frame {index} runs past the end of the frames chunk")]
    Truncated {
        /// Index of the frame
        index: usize,
    },

    /// A run-length encoded record does not unpack
    #[error("frame {index} is run-length encoded but does not unpack cleanly")]
    BadRle {
        /// Index of the frame
        index: usize,
    },

    /// A QOI-like record does not unpack
    #[error("frame {index} is QOI encoded but does not unpack cleanly")]
    BadQoi {
        /// Index of the frame
        index: usize,
    },

    /// A frame does not have one pixel for each that its mask says changed
    #[error("frame {index} unpacks to {actual} bytes, but its mask needs {expected}")]
    FrameLength {
        /// Index of the frame
        index: usize,
        /// Bytes the changed pixels need
        expected: usize,
        /// Bytes the frame unpacked to
        actual: usize,
    },

    /// The header's frame count disagrees with the records found
    #[error("the frames chunk holds {found} records, the header declares {declared}")]
    FrameCount {
        /// Records the header declares
        declared: u32,
        /// Records found
        found: u32,
    },
}

/// Decoded `.anim` file
///
/// The mandatory `default` section is checked and any other sections are skipped, so
/// [`Animation::encode`] writes back only the `default` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Animation {
    target: Target,
    fps: u8,
    frames: Vec<Frame>,
}

impl Animation {
    /// Size and pixel layout of every frame
    pub fn target(&self) -> Target {
        self.target
    }

    /// Display frames per second
    pub fn fps(&self) -> u8 {
        self.fps
    }

    /// Frames in play order, with records that change nothing folded into the frame they hold
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    /// The frames in play order, giving up the animation
    pub fn into_frames(self) -> Vec<Frame> {
        self.frames
    }

    /// Total display frames
    pub fn display_frames(&self) -> u64 {
        self.frames.iter().map(|f| u64::from(f.repeats())).sum()
    }

    /// Write the animation back out as a `.anim` file
    pub fn encode(&self) -> Result<Vec<u8>, EncodeError> {
        encode(self.target, self.fps, &self.frames)
    }
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().expect("four bytes"))
}

/// Decode a `.anim` file
pub fn decode(data: &[u8]) -> Result<Animation, DecodeError> {
    if data.starts_with(OLD_SIGNATURE) {
        return Err(DecodeError::OldFormat);
    }

    if data.len() < HEADER_LEN {
        return Err(DecodeError::Length {
            expected: HEADER_LEN as u64,
            actual: data.len(),
        });
    }

    if &data[..SIGNATURE.len()] != SIGNATURE {
        return Err(DecodeError::MissingSignature);
    }

    let flags = data[8];

    if flags != 0 {
        return Err(DecodeError::UnknownFlags { flags });
    }

    let width = data[9];
    let height = data[10];
    let layout =
        PixelLayout::from_id(data[11]).ok_or(DecodeError::UnknownLayout { id: data[11] })?;
    let fps = data[16];

    if fps == 0 {
        return Err(DecodeError::ZeroFps);
    }

    let max_mask_bits = u16_at(data, 12);
    let max_pixels_len = u16_at(data, 14);
    let sections_len = u32_at(data, 18);
    let frames_chunk_len = u32_at(data, 22);
    let section_count = u32_at(data, 26);
    let frame_count = u32_at(data, 30);

    let expected = HEADER_LEN as u64 + u64::from(sections_len) + u64::from(frames_chunk_len);

    if data.len() as u64 != expected {
        return Err(DecodeError::Length {
            expected,
            actual: data.len(),
        });
    }

    let target = Target::new(width, height, layout).ok_or(DecodeError::InvalidTarget {
        width,
        height,
        layout,
    })?;
    let (sections, mut chunk) = data[HEADER_LEN..].split_at(sections_len as usize);

    check_sections(sections, section_count, frame_count)?;

    let mut frames: Vec<Frame> = Vec::new();
    let mut canvas = vec![[0u8; 4]; target.pixels()];
    let mut index = 0;

    while !chunk.is_empty() {
        let truncated = DecodeError::Truncated { index };
        let Some((header, rest)) = chunk.split_at_checked(FRAME_HEADER_LEN) else {
            return Err(truncated);
        };
        let encoding = header[0];
        let (mask_encoding, pixel_encoding) = (encoding >> 4, encoding & 0xF);
        let mask_bits = u16_at(header, 1);
        let len = u16_at(header, 3);

        if !mask::is_known(mask_encoding) || pixel_encoding > PIXELS_QOI {
            return Err(DecodeError::UnknownEncoding { index, encoding });
        }

        // The player sizes its mask buffer by the header's maximum
        if mask_bits > max_mask_bits {
            return Err(DecodeError::MaskTooLong {
                index,
                bits: mask_bits,
                max: max_mask_bits,
            });
        }

        // It lets raw pixels exceed theirs
        if pixel_encoding != PIXELS_RAW && len > max_pixels_len {
            return Err(DecodeError::FrameTooLong {
                index,
                len,
                max: max_pixels_len,
            });
        }

        let Some((mask, rest)) = rest.split_at_checked(usize::from(mask_bits).div_ceil(8)) else {
            return Err(truncated);
        };
        let Some((record, rest)) = rest.split_at_checked(usize::from(len)) else {
            return Err(truncated);
        };

        let mask = mask::decode(mask_encoding, mask, usize::from(mask_bits), canvas.len())
            .ok_or(DecodeError::BadMask { index })?;
        let changed = mask.iter().filter(|&&changed| changed).count();
        let pixels = unpack_changed(layout, pixel_encoding, record, changed, index)?;
        let places = canvas
            .iter_mut()
            .zip(&mask)
            .filter(|(_, changed)| **changed);

        for ((place, _), px) in places.zip(pixels) {
            *place = px;
        }

        match frames.last_mut() {
            Some(last) if changed == 0 => *last = last.clone().with_repeats(last.repeats() + 1),
            _ => frames.push(Frame::new(layout.pack_rgba(canvas.as_flattened()))),
        }

        chunk = rest;
        index += 1;
    }

    let found = u32::try_from(index).unwrap_or(u32::MAX);

    if found != frame_count {
        return Err(DecodeError::FrameCount {
            declared: frame_count,
            found,
        });
    }

    Ok(Animation {
        target,
        fps,
        frames,
    })
}

/// Unpack a record of `changed` pixels to RGBA; `Gray4` may add one of padding
fn unpack_changed(
    layout: PixelLayout,
    encoding: u8,
    record: &[u8],
    changed: usize,
    index: usize,
) -> Result<Vec<[u8; 4]>, DecodeError> {
    let expected = layout.packed_len(changed);
    let check = |actual| {
        if actual == expected {
            Ok(())
        } else {
            Err(DecodeError::FrameLength {
                index,
                expected,
                actual,
            })
        }
    };

    if encoding == PIXELS_QOI {
        let pixels = qoi::decompress(record, changed).ok_or(DecodeError::BadQoi { index })?;
        check(layout.packed_len(pixels.len()))?;
        return Ok(pixels);
    }

    let packed = match encoding {
        PIXELS_RLE => {
            rle::decompress(record, layout.block_size()).ok_or(DecodeError::BadRle { index })?
        }
        _ => record.to_vec(),
    };
    check(packed.len())?;

    Ok(layout.unpack_rgba(&packed))
}

/// The checks the firmware makes on the sections chunk before it plays a file
///
/// Only the first section is examined in full: it must be the `default` section covering
/// every frame from the start of the frames chunk. The rest are counted and skipped.
fn check_sections(sections: &[u8], declared: u32, frame_count: u32) -> Result<(), DecodeError> {
    if declared == 0 {
        return Err(DecodeError::NoSections);
    }

    if sections.len() <= SECTION_FIXED_LEN {
        return Err(DecodeError::SectionsTooShort {
            len: sections.len() as u32,
        });
    }

    if sections.last() != Some(&0) {
        return Err(DecodeError::SectionsUnterminated);
    }

    let name = |at: usize| -> &[u8] {
        let rest = &sections[at + SECTION_FIXED_LEN..];
        let end = rest
            .iter()
            .position(|&b| b == 0)
            .expect("chunk ends in NUL");
        &rest[..end]
    };

    let start = u32_at(sections, 0);
    let end = u32_at(sections, 4);
    let frame_offs = u32_at(sections, 8);
    let last = frame_count.wrapping_sub(1);
    let expected_offs = (HEADER_LEN + sections.len()) as u32;

    if name(0) != DEFAULT_SECTION.as_bytes()
        || start != 0
        || end != last
        || frame_offs != expected_offs
    {
        return Err(DecodeError::DefaultSection {
            name: String::from_utf8_lossy(name(0)).into_owned(),
            start,
            end,
            frame_offs,
            last,
            expected_offs,
        });
    }

    // Like the firmware, count sections while a whole one could still fit
    let mut found: u32 = 0;
    let mut at = 0;

    while sections.len() - at > SECTION_FIXED_LEN {
        if found == declared {
            return Err(DecodeError::SectionCount { declared });
        }

        at += SECTION_FIXED_LEN + name(at).len() + 1;
        found += 1;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::SECTION_LEN;

    const FIRST: usize = HEADER_LEN + SECTION_LEN;
    const SECOND: usize = FIRST + FRAME_HEADER_LEN + 9;

    fn target(width: u8, height: u8, layout: PixelLayout) -> Target {
        Target::new(width, height, layout).unwrap()
    }

    fn sample() -> Vec<u8> {
        let t = target(3, 1, PixelLayout::Bgr888);
        let frames = [
            Frame::new([1, 2, 3, 4, 5, 6, 7, 8, 9]),
            Frame::repeated([9, 90, 200, 9, 90, 200, 9, 90, 200], 3),
        ];

        encode(t, 30, &frames).unwrap()
    }

    fn corrupt(at: usize, byte: u8) -> DecodeError {
        let mut data = sample();
        data[at] = byte;

        decode(&data).unwrap_err()
    }

    #[test]
    fn reads_back_what_encode_wrote() {
        let anim = decode(&sample()).unwrap();

        assert_eq!(anim.target(), target(3, 1, PixelLayout::Bgr888));
        assert_eq!(anim.fps(), 30);
        assert_eq!(anim.display_frames(), 4);

        assert_eq!(anim.frames()[0], Frame::new([1, 2, 3, 4, 5, 6, 7, 8, 9]));
        assert_eq!(
            anim.frames()[1],
            Frame::repeated([9, 90, 200, 9, 90, 200, 9, 90, 200], 3)
        );
        assert_eq!(anim.encode().unwrap(), sample());
    }

    #[test]
    fn merged_runs_come_back_as_one_frame() {
        let t = target(1, 2, PixelLayout::Gray4);
        let a = [0x12];
        let b = [0x56];
        let runs = [
            Frame::repeated(a, 300),
            Frame::repeated(a, 100),
            Frame::repeated(b, 2),
            Frame::new(a),
        ];
        let anim = decode(&encode(t, 10, &runs).unwrap()).unwrap();

        assert_eq!(
            anim.frames(),
            [
                Frame::repeated(a, 400),
                Frame::repeated(b, 2),
                Frame::new(a)
            ]
        );
        assert_eq!(anim.display_frames(), 403);
    }

    #[test]
    fn rejects_a_bad_signature() {
        assert!(matches!(corrupt(0, b'B'), DecodeError::MissingSignature));
    }

    #[test]
    fn names_the_old_format() {
        assert!(matches!(corrupt(7, b'0'), DecodeError::OldFormat));
    }

    #[test]
    fn rejects_input_too_short_for_a_header() {
        assert!(matches!(
            decode(b"bicycle"),
            Err(DecodeError::Length {
                expected: 34,
                actual: 7
            })
        ));
    }

    #[test]
    fn rejects_a_length_that_disagrees_with_the_header() {
        let mut data = sample();
        data.push(0);

        assert!(matches!(
            decode(&data),
            Err(DecodeError::Length { expected, actual }) if actual as u64 == expected + 1
        ));

        data.truncate(data.len() - 2);

        assert!(matches!(
            decode(&data),
            Err(DecodeError::Length { expected, actual }) if actual as u64 + 1 == expected
        ));
    }

    #[test]
    fn rejects_an_unknown_layout() {
        assert!(matches!(
            corrupt(11, 3),
            DecodeError::UnknownLayout { id: 3 }
        ));
    }

    #[test]
    fn rejects_a_header_whose_target_no_frame_can_have() {
        assert!(matches!(
            corrupt(9, 0),
            DecodeError::InvalidTarget {
                width: 0,
                height: 1,
                layout: PixelLayout::Bgr888
            }
        ));
        assert_eq!(
            corrupt(11, 1).to_string(),
            "the header describes 3x1 in l4, which is not a shape a frame can have"
        );
    }

    #[test]
    fn rejects_zero_fps() {
        assert!(matches!(corrupt(16, 0), DecodeError::ZeroFps));
    }

    #[test]
    fn rejects_an_unknown_frame_encoding() {
        for encoding in [0x13, 0x50] {
            assert!(matches!(
                corrupt(FIRST, encoding),
                DecodeError::UnknownEncoding { index: 0, encoding: e } if e == encoding
            ));
        }
    }

    #[test]
    fn rejects_a_mask_with_the_wrong_length() {
        assert!(matches!(
            corrupt(FIRST + 1, 1),
            DecodeError::MaskTooLong {
                index: 0,
                bits: 1,
                max: 0
            }
        ));

        let mut data = sample();
        data[12] = 1;
        data[FIRST + 1] = 1;

        assert!(matches!(
            decode(&data),
            Err(DecodeError::BadMask { index: 0 })
        ));
    }

    #[test]
    fn rejects_a_record_whose_length_runs_past_the_chunk() {
        let mut data = sample();
        // Lengthen the header's maximum too, so only the chunk end is in the way
        data[14] = 200;
        data[SECOND + 3] = 200;

        assert!(matches!(
            decode(&data),
            Err(DecodeError::Truncated { index: 1 })
        ));
    }

    #[test]
    fn rejects_a_zero_count_rle_opcode() {
        assert_eq!(sample()[SECOND], 0x10 | PIXELS_RLE);
        assert!(matches!(
            corrupt(SECOND + FRAME_HEADER_LEN, 0),
            DecodeError::BadRle { index: 1 }
        ));
    }

    #[test]
    fn rejects_a_frame_which_unpacks_to_the_wrong_length() {
        assert!(matches!(
            corrupt(SECOND + FRAME_HEADER_LEN, 4),
            DecodeError::FrameLength {
                index: 1,
                expected: 9,
                actual: 12
            }
        ));
    }

    #[test]
    fn rejects_flags_the_firmware_does_not_know() {
        assert!(matches!(
            corrupt(8, 1),
            DecodeError::UnknownFlags { flags: 1 }
        ));
    }

    #[test]
    fn rejects_a_frame_longer_than_the_header_allows() {
        // The first record is 9 raw bytes, which the firmware does not hold to the maximum,
        // and the second packs down to 4
        assert_eq!(&sample()[14..16], &9u16.to_le_bytes());
        assert!(matches!(
            corrupt(14, 3),
            DecodeError::FrameTooLong {
                index: 1,
                len: 4,
                max: 3
            }
        ));
    }

    #[test]
    fn accepts_a_max_encoded_length_larger_than_any_frame_as_the_firmware_does() {
        let mut data = sample();
        data[14..16].copy_from_slice(&200u16.to_le_bytes());

        assert_eq!(decode(&data).unwrap(), decode(&sample()).unwrap());
    }

    #[test]
    fn rejects_a_zero_section_count() {
        assert!(matches!(corrupt(26, 0), DecodeError::NoSections));
    }

    #[test]
    fn rejects_a_sections_chunk_too_short_for_a_section() {
        let sample = sample();
        let mut data = sample[..HEADER_LEN].to_vec();
        data[18..22].copy_from_slice(&1u32.to_le_bytes());
        data.push(0);
        data.extend_from_slice(&sample[FIRST..]);

        assert!(matches!(
            decode(&data),
            Err(DecodeError::SectionsTooShort { len: 1 })
        ));
    }

    #[test]
    fn rejects_a_sections_chunk_that_does_not_end_in_nul() {
        assert!(matches!(
            corrupt(FIRST - 1, b'x'),
            DecodeError::SectionsUnterminated
        ));
    }

    #[test]
    fn rejects_a_first_section_that_is_not_the_default_one() {
        let name = HEADER_LEN + 12;
        let error = corrupt(name, b'D');

        assert!(matches!(&error, DecodeError::DefaultSection { name, .. } if name == "Default"));
        assert_eq!(
            error.to_string(),
            "the first section is \"Default\" over display frames 0..=3 at offset 54, \
             but the default section must cover 0..=3 at offset 54"
        );
    }

    #[test]
    fn rejects_a_default_section_with_the_wrong_range_or_offset() {
        assert!(matches!(
            corrupt(HEADER_LEN, 1),
            DecodeError::DefaultSection { start: 1, .. }
        ));
        assert!(matches!(
            corrupt(HEADER_LEN + 4, 9),
            DecodeError::DefaultSection { end: 9, .. }
        ));
        assert!(matches!(
            corrupt(HEADER_LEN + 8, 0),
            DecodeError::DefaultSection { frame_offs: 0, .. }
        ));
    }

    /// The sample with a second section named `extra` and the header's section count set
    fn with_extra_section(count: u32) -> Vec<u8> {
        let sample = sample();
        let extra_len = SECTION_FIXED_LEN + b"extra\0".len();
        let mut extra = Vec::with_capacity(extra_len);
        extra.extend(0u32.to_le_bytes());
        extra.extend(3u32.to_le_bytes());
        extra.extend(((FIRST + extra_len) as u32).to_le_bytes());
        extra.extend_from_slice(b"extra\0");

        let mut data = sample[..FIRST].to_vec();
        data.extend_from_slice(&extra);
        data.extend_from_slice(&sample[FIRST..]);
        data[18..22].copy_from_slice(&((SECTION_LEN + extra.len()) as u32).to_le_bytes());
        data[26..30].copy_from_slice(&count.to_le_bytes());
        // The default section's frame offset moves with the longer chunk
        data[HEADER_LEN + 8..HEADER_LEN + 12]
            .copy_from_slice(&((FIRST + extra.len()) as u32).to_le_bytes());

        data
    }

    #[test]
    fn rejects_more_sections_than_the_header_declares() {
        assert!(matches!(
            decode(&with_extra_section(1)),
            Err(DecodeError::SectionCount { declared: 1 })
        ));
    }

    #[test]
    fn skips_extra_sections_and_does_not_write_them_back() {
        let anim = decode(&with_extra_section(2)).unwrap();

        assert_eq!(anim, decode(&sample()).unwrap());
        assert_eq!(anim.encode().unwrap(), sample());
    }

    #[test]
    fn rejects_a_frame_count_that_disagrees_with_the_records() {
        let mut data = sample();
        // Move the default section's end with it, so only the records disagree
        data[30] = 5;
        data[HEADER_LEN + 4] = 4;

        assert!(matches!(
            decode(&data),
            Err(DecodeError::FrameCount {
                declared: 5,
                found: 4
            })
        ));
    }
}
