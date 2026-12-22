//! QOI-like pixel compression: [QOI](https://qoiformat.org/qoi-specification.pdf) chunks
//! without the header and footer

const OP_INDEX: u8 = 0x00;
const OP_DIFF: u8 = 0x40;
const OP_LUMA: u8 = 0x80;
const OP_RUN: u8 = 0xC0;
const OP_RGB: u8 = 0xFE;
const OP_RGBA: u8 = 0xFF;
const TAG_MASK: u8 = 0xC0;
/// Longest run; the two after it would collide with `OP_RGB` and `OP_RGBA`
const MAX_RUN: usize = 62;

const START: [u8; 4] = [0, 0, 0, 255];

fn hash([r, g, b, a]: [u8; 4]) -> usize {
    (usize::from(r) * 3 + usize::from(g) * 5 + usize::from(b) * 7 + usize::from(a) * 11) % 64
}

/// Compress RGBA pixels, byte for byte as the reference encoder does
pub(crate) fn compress(pixels: &[[u8; 4]]) -> Vec<u8> {
    let mut dest = Vec::with_capacity(pixels.len());
    let mut seen = [[0u8; 4]; 64];
    let mut last = START;

    for group in pixels.chunk_by(|a, b| a == b) {
        let px = group[0];
        let mut run = group.len();

        if px != last {
            run -= 1;

            if seen[hash(px)] == px {
                dest.push(OP_INDEX | hash(px) as u8);
            } else {
                push_literal(&mut dest, px, last);
            }
        }

        while run > 0 {
            let len = run.min(MAX_RUN);
            dest.push(OP_RUN | (len - 1) as u8);
            run -= len;
        }

        seen[hash(px)] = px;
        last = px;
    }

    dest
}

fn push_literal(dest: &mut Vec<u8>, px: [u8; 4], last: [u8; 4]) {
    let [r, g, b, a] = px;

    if a != last[3] {
        dest.extend([OP_RGBA, r, g, b, a]);
        return;
    }

    // The reference leaves out QOI's wraparound, so 255 to 0 is a difference of -255
    let diff = |i: usize| i16::from(px[i]) - i16::from(last[i]);
    let (dr, dg, db) = (diff(0), diff(1), diff(2));

    if [dr, dg, db].iter().all(|d| (-2..2).contains(d)) {
        dest.push(OP_DIFF | ((dr + 2) << 4 | (dg + 2) << 2 | (db + 2)) as u8);
    } else if (-32..32).contains(&dg)
        && (-8..8).contains(&(dr - dg))
        && (-8..8).contains(&(db - dg))
    {
        dest.push(OP_LUMA | (dg + 32) as u8);
        dest.push(((dr - dg + 8) << 4 | (db - dg + 8)) as u8);
    } else {
        dest.extend([OP_RGB, r, g, b]);
    }
}

/// Inverse of [`compress`], or `None` if a chunk is cut short or there are more than
/// `max_pixels` pixels
pub(crate) fn decompress(source: &[u8], max_pixels: usize) -> Option<Vec<[u8; 4]>> {
    let mut dest = Vec::with_capacity(max_pixels);
    let mut seen = [[0u8; 4]; 64];
    let mut last = START;
    let mut bytes = source.iter().copied();

    while let Some(tag) = bytes.next() {
        let payload = tag & !TAG_MASK;
        let [r, g, b, a] = last;
        let mut count = 1;

        last = match (tag, tag & TAG_MASK) {
            (OP_RGB, _) => [bytes.next()?, bytes.next()?, bytes.next()?, a],
            (OP_RGBA, _) => [bytes.next()?, bytes.next()?, bytes.next()?, bytes.next()?],
            (_, OP_INDEX) => seen[usize::from(payload)],
            (_, OP_DIFF) => [
                r.wrapping_add(payload >> 4 & 3).wrapping_sub(2),
                g.wrapping_add(payload >> 2 & 3).wrapping_sub(2),
                b.wrapping_add(payload & 3).wrapping_sub(2),
                a,
            ],
            (_, OP_LUMA) => {
                let rest = bytes.next()?;
                let dg = payload.wrapping_sub(32);

                [
                    r.wrapping_add(dg).wrapping_add(rest >> 4).wrapping_sub(8),
                    g.wrapping_add(dg),
                    b.wrapping_add(dg).wrapping_add(rest & 15).wrapping_sub(8),
                    a,
                ]
            }
            _ => {
                count = usize::from(payload) + 1;
                last
            }
        };

        if count > max_pixels - dest.len() {
            return None;
        }

        seen[hash(last)] = last;
        dest.resize(dest.len() + count, last);
    }

    Some(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(pixels: &[[u8; 4]]) -> Vec<u8> {
        let packed = compress(pixels);

        assert_eq!(decompress(&packed, pixels.len()).as_deref(), Some(pixels));
        packed
    }

    #[test]
    fn each_kind_of_chunk_is_written_and_read() {
        assert_eq!(round_trip(&[START]), [OP_RUN]);
        assert_eq!(round_trip(&[[1, 0, 0, 255]]), [OP_DIFF | 0b11_10_10]);
        assert_eq!(round_trip(&[[12, 10, 8, 255]]), [OP_LUMA | 42, 0xA6]);
        assert_eq!(round_trip(&[[200, 9, 9, 255]]), [OP_RGB, 200, 9, 9]);
        assert_eq!(round_trip(&[[1, 2, 3, 4]]), [OP_RGBA, 1, 2, 3, 4]);

        let px = [200, 9, 9, 255];
        let packed = round_trip(&[px, [0, 90, 0, 255], px]);
        assert_eq!(packed[8..], [OP_INDEX | hash(px) as u8]);
    }

    #[test]
    fn long_runs_are_split_clear_of_the_rgb_tags() {
        assert_eq!(round_trip(&[START; 63]), [0xFD, OP_RUN]);
    }

    #[test]
    fn noise_survives() {
        let mut state: u32 = 7;
        let pixels: Vec<[u8; 4]> = (0..5000)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                // Few enough values that every kind of chunk turns up
                (state >> 8 & 0x0F03_071F | 0xF000_0000).to_be_bytes()
            })
            .collect();

        round_trip(&pixels);
    }

    #[test]
    fn rejects_cut_short_chunks_and_too_many_pixels() {
        for source in [&[OP_RGB, 1, 2][..], &[OP_RGBA, 1, 2, 3], &[OP_LUMA]] {
            assert_eq!(decompress(source, 9), None);
        }

        assert_eq!(decompress(&[OP_RUN | 4], 4), None);
    }
}
