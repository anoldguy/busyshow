//! Frame masks, which say which pixels of a frame differ from the one before it

const SHORT_RUN_BITS: u32 = 3;
const LONG_RUN_BITS: u32 = 8;
/// A short run of this length means that a long run follows instead
const LONG_RUN_MARKER: usize = (1 << SHORT_RUN_BITS) - 1;
const LONG_RUN_MAX: usize = (1 << LONG_RUN_BITS) - 1;

const FULLY_BLACK: u8 = 0;
const FULLY_WHITE: u8 = 1;
const RLE_FIRST_BLACK: u8 = 2;
const RLE_FIRST_WHITE: u8 = 3;
const BITMAP: u8 = 4;

/// A mask as a frame record stores it
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EncodedMask {
    pub(crate) encoding: u8,
    /// Length of the mask in bits; `data` pads it to whole bytes
    pub(crate) bits: usize,
    pub(crate) data: Vec<u8>,
}

/// Encode `mask`, true where a pixel changed, as the reference encoder does
pub(crate) fn encode(mask: &[bool]) -> EncodedMask {
    let first = mask.first().copied().unwrap_or(false);

    if mask.iter().all(|&m| m == first) {
        return EncodedMask {
            encoding: if first { FULLY_WHITE } else { FULLY_BLACK },
            bits: 0,
            data: Vec::new(),
        };
    }

    let mut runs = BitWriter::default();

    for run in mask.chunk_by(|a, b| a == b) {
        let mut len = run.len();

        if len < LONG_RUN_MARKER {
            runs.push(len, SHORT_RUN_BITS);
            continue;
        }

        // Runs alternate in color, so an empty one of the other color joins the pieces
        while len >= LONG_RUN_MAX {
            runs.push(LONG_RUN_MARKER, SHORT_RUN_BITS);
            runs.push(LONG_RUN_MAX, LONG_RUN_BITS);
            runs.push(0, SHORT_RUN_BITS);
            len -= LONG_RUN_MAX;
        }

        runs.push(LONG_RUN_MARKER, SHORT_RUN_BITS);
        runs.push(len, LONG_RUN_BITS);
    }

    // The reference prefers a bitmap unless the runs save at least a quarter
    if runs.bits * 4 <= mask.len() * 3 {
        return EncodedMask {
            encoding: if first {
                RLE_FIRST_WHITE
            } else {
                RLE_FIRST_BLACK
            },
            bits: runs.bits,
            data: runs.data,
        };
    }

    let mut bitmap = BitWriter::default();

    for &m in mask {
        bitmap.push(usize::from(m), 1);
    }

    EncodedMask {
        encoding: BITMAP,
        bits: bitmap.bits,
        data: bitmap.data,
    }
}

/// Inverse of [`encode`] for a frame of `pixels` pixels, or `None` for a malformed mask
///
/// Pixels past the end of the mask are unchanged, as they are to the firmware.
pub(crate) fn decode(encoding: u8, data: &[u8], bits: usize, pixels: usize) -> Option<Vec<bool>> {
    let mut mask = Vec::with_capacity(pixels);
    let mut reader = BitReader { data, bits, at: 0 };

    match encoding {
        FULLY_BLACK | FULLY_WHITE if bits != 0 => return None,
        FULLY_BLACK => {}
        FULLY_WHITE => mask.resize(pixels, true),
        RLE_FIRST_BLACK | RLE_FIRST_WHITE => {
            let mut white = encoding == RLE_FIRST_WHITE;

            while !reader.is_empty() {
                let mut len = reader.read(SHORT_RUN_BITS)?;

                if len == LONG_RUN_MARKER {
                    len = reader.read(LONG_RUN_BITS)?;
                }

                if len > pixels - mask.len() {
                    return None;
                }

                mask.resize(mask.len() + len, white);
                white = !white;
            }
        }
        BITMAP if bits > pixels => return None,
        BITMAP => {
            while !reader.is_empty() {
                mask.push(reader.read(1)? == 1);
            }
        }
        _ => return None,
    }

    mask.resize(pixels, false);
    Some(mask)
}

/// Whether `encoding` is one the firmware knows
pub(crate) fn is_known(encoding: u8) -> bool {
    encoding <= BITMAP
}

/// Packs bits into bytes, most significant first
#[derive(Default)]
struct BitWriter {
    data: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    fn push(&mut self, value: usize, count: u32) {
        for shift in (0..count).rev() {
            if self.bits.is_multiple_of(8) {
                self.data.push(0);
            }

            let bit = (value >> shift & 1) as u8;
            self.data[self.bits / 8] |= bit << (7 - self.bits % 8);
            self.bits += 1;
        }
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    bits: usize,
    at: usize,
}

impl BitReader<'_> {
    fn is_empty(&self) -> bool {
        self.at >= self.bits
    }

    fn read(&mut self, count: u32) -> Option<usize> {
        let mut value = 0;

        for _ in 0..count {
            if self.is_empty() {
                return None;
            }

            let byte = *self.data.get(self.at / 8)?;
            value = value << 1 | usize::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }

        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(mask: &[bool]) -> EncodedMask {
        let encoded = encode(mask);
        let decoded = decode(encoded.encoding, &encoded.data, encoded.bits, mask.len());

        assert_eq!(decoded.as_deref(), Some(mask));
        encoded
    }

    #[test]
    fn a_uniform_mask_has_no_data() {
        for (value, encoding) in [(false, FULLY_BLACK), (true, FULLY_WHITE)] {
            let encoded = round_trip(&[value; 300]);

            assert_eq!(encoded.encoding, encoding);
            assert_eq!((encoded.bits, encoded.data.len()), (0, 0));
        }
    }

    #[test]
    fn long_runs_are_marked_and_packed_most_significant_bit_first() {
        let mut mask = [false; 40];
        mask[..2].fill(true);
        let encoded = round_trip(&mask);

        assert_eq!(encoded.encoding, RLE_FIRST_WHITE);
        // 010 for two white, then 111 00100110 for thirty-eight black
        assert_eq!(encoded.bits, 14);
        assert_eq!(encoded.data, [0b0101_1100, 0b1001_1000]);
    }

    #[test]
    fn runs_around_the_longest_length_survive() {
        for len in [6, 7, 254, 255, 256, 509, 510, 511, 1000] {
            let mut mask = vec![false; len];
            mask.extend([true; 20]);

            round_trip(&mask);
        }
    }

    #[test]
    fn a_busy_mask_becomes_a_bitmap() {
        let mask: Vec<bool> = (0..10).map(|i| i % 2 == 0).collect();
        let encoded = round_trip(&mask);

        assert_eq!(encoded.encoding, BITMAP);
        assert_eq!(encoded.bits, 10);
        assert_eq!(encoded.data, [0b1010_1010, 0b1000_0000]);
    }

    #[test]
    fn rejects_malformed_masks() {
        assert_eq!(decode(FULLY_BLACK, &[0], 1, 8), None, "data in a uniform");
        assert_eq!(decode(RLE_FIRST_WHITE, &[0xC0], 3, 5), None, "too long");
        assert_eq!(decode(RLE_FIRST_WHITE, &[0xE0], 3, 9), None, "cut short");
        assert_eq!(decode(BITMAP, &[0xFF, 0xFF], 9, 8), None, "too long");
        assert_eq!(decode(5, &[], 0, 8), None, "unknown");
    }
}
