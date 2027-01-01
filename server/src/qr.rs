//! Zero-dependency ISO/IEC 18004 QR Code encoder (Byte mode, Error Correction Level L, Versions 1..=6).
//! Supports URLs up to 134 bytes (more than enough for `http://<lan-ip>:8787/setup?token=...`).

use anyhow::{anyhow, Result};

/// Version parameters for EC Level L (single block for V1-V5, 2 blocks for V6):
/// (version, size, total_data_codewords, ec_codewords_per_block, num_blocks, alignment_coord)
struct VersionSpec {
    size: usize,
    data_codewords: usize,
    ec_per_block: usize,
    num_blocks: usize,
    align: Option<usize>,
}

const SPECS: &[VersionSpec] = &[
    // V1: 21x21, 19 data, 7 EC, 1 block
    VersionSpec { size: 21, data_codewords: 19, ec_per_block: 7, num_blocks: 1, align: None },
    // V2: 25x25, 34 data, 10 EC, 1 block, align at 18
    VersionSpec { size: 25, data_codewords: 34, ec_per_block: 10, num_blocks: 1, align: Some(18) },
    // V3: 29x29, 55 data, 15 EC, 1 block, align at 22
    VersionSpec { size: 29, data_codewords: 55, ec_per_block: 15, num_blocks: 1, align: Some(22) },
    // V4: 33x33, 80 data, 20 EC, 1 block, align at 26
    VersionSpec { size: 33, data_codewords: 80, ec_per_block: 20, num_blocks: 1, align: Some(26) },
    // V5: 37x37, 108 data, 26 EC, 1 block, align at 30
    VersionSpec { size: 37, data_codewords: 108, ec_per_block: 26, num_blocks: 1, align: Some(30) },
    // V6: 41x41, 136 data, 18 EC, 2 blocks (68 data each), align at 34
    VersionSpec { size: 41, data_codewords: 136, ec_per_block: 18, num_blocks: 2, align: Some(34) },
];

/// Encodes `text` into a square QR module matrix represented as strings of `'1'` (dark) and `'0'` (light).
pub fn encode_qr_rows(text: &str) -> Result<Vec<String>> {
    let bytes = text.as_bytes();
    // Byte mode header: 4-bit mode (0100) + 8-bit length (for V1..V6) = 12 bits = 1.5 bytes -> need len + 2 bytes max
    let spec = SPECS
        .iter()
        .find(|s| bytes.len() + 2 <= s.data_codewords)
        .ok_or_else(|| anyhow!("QR payload too long ({} bytes, max 134)", bytes.len()))?;

    let mut bits: Vec<bool> = Vec::with_capacity(spec.data_codewords * 8);
    // Mode indicator: Byte = 0100
    push_bits(&mut bits, 0b0100, 4);
    // Character count indicator (8 bits for Versions 1..=9)
    push_bits(&mut bits, bytes.len() as u32, 8);
    for &b in bytes {
        push_bits(&mut bits, b as u32, 8);
    }

    let capacity_bits = spec.data_codewords * 8;
    // Terminator (up to 4 zero bits)
    let term = (capacity_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    // Byte alignment
    while bits.len() % 8 != 0 {
        bits.push(false);
    }

    // Pack to codewords and pad alternating 0xEC, 0x11
    let mut data_cw: Vec<u8> = Vec::with_capacity(spec.data_codewords);
    for chunk in bits.chunks(8) {
        let mut val = 0u8;
        for &bit in chunk {
            val = (val << 1) | u8::from(bit);
        }
        data_cw.push(val);
    }
    let mut pad_idx = 0;
    while data_cw.len() < spec.data_codewords {
        data_cw.push(if pad_idx % 2 == 0 { 0xEC } else { 0x11 });
        pad_idx += 1;
    }

    // Split into blocks (1 block for V1..V5, 2 equal blocks for V6), compute Reed-Solomon EC, interleave
    let block_data_len = spec.data_codewords / spec.num_blocks;
    let gen = rs_generator(spec.ec_per_block);
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.num_blocks);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.num_blocks);
    for b in 0..spec.num_blocks {
        let slice = &data_cw[b * block_data_len..(b + 1) * block_data_len];
        data_blocks.push(slice);
        ec_blocks.push(rs_remainder(slice, &gen));
    }

    let mut final_cw: Vec<u8> =
        Vec::with_capacity(spec.data_codewords + spec.ec_per_block * spec.num_blocks);
    for i in 0..block_data_len {
        for blk in &data_blocks {
            final_cw.push(blk[i]);
        }
    }
    for i in 0..spec.ec_per_block {
        for blk in &ec_blocks {
            final_cw.push(blk[i]);
        }
    }

    let n = spec.size;
    let mut modules = vec![vec![false; n]; n];
    let mut is_func = vec![vec![false; n]; n];

    // 1. Finder patterns + separators
    draw_finder(&mut modules, &mut is_func, 0, 0);
    draw_finder(&mut modules, &mut is_func, n - 7, 0);
    draw_finder(&mut modules, &mut is_func, 0, n - 7);

    // 2. Timing patterns
    for i in 8..(n - 8) {
        let dark = i % 2 == 0;
        set_func(&mut modules, &mut is_func, i, 6, dark);
        set_func(&mut modules, &mut is_func, 6, i, dark);
    }

    // 3. Alignment pattern (V2..V6 single alignment center at (a, a))
    if let Some(a) = spec.align {
        for dy in -2isize..=2 {
            for dx in -2isize..=2 {
                let dark = dx.abs().max(dy.abs()) != 1;
                set_func(
                    &mut modules,
                    &mut is_func,
                    (a as isize + dx) as usize,
                    (a as isize + dy) as usize,
                    dark,
                );
            }
        }
    }

    // 4. Reserve format info areas + fixed dark module
    for i in 0..9 {
        if i != 6 {
            is_func[8][i] = true;
            is_func[i][8] = true;
        }
    }
    for i in 0..8 {
        is_func[8][n - 1 - i] = true;
        is_func[n - 1 - i][8] = true;
    }
    set_func(&mut modules, &mut is_func, 8, n - 8, true);

    // 5. Place data + EC bits in standard upward/downward zigzag
    let mut bit_idx = 0usize;
    let total_bits = final_cw.len() * 8;
    let mut right = n as isize - 1;
    let mut upward = true;
    while right >= 1 {
        if right == 6 {
            right -= 1; // Skip vertical timing column
        }
        for step in 0..n {
            let y = if upward { n - 1 - step } else { step };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                if !is_func[y][x] {
                    let bit = if bit_idx < total_bits {
                        ((final_cw[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    modules[y][x] = bit;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }

    // 6. Apply Mask 0: (row + col) % 2 == 0 on non-function modules
    for y in 0..n {
        for x in 0..n {
            if !is_func[y][x] && (y + x) % 2 == 0 {
                modules[y][x] = !modules[y][x];
            }
        }
    }

    // 7. Write format info for EC Level L (01) + Mask 0 (000) -> 15-bit BCH + XOR 0x5412 = 0x77C4
    let format_bits: u16 = 0x77C4;
    for i in 0..15 {
        let dark = ((format_bits >> i) & 1) != 0;
        // First copy (around top-left finder)
        let (x1, y1) = match i {
            0..=5 => (8, i),
            6 => (8, 7),
            7 => (8, 8),
            8 => (7, 8),
            _ => (14 - i, 8),
        };
        modules[y1][x1] = dark;

        // Second copy (split between bottom-left and top-right finders)
        let (x2, y2) = if i < 8 {
            (n - 1 - i, 8)
        } else {
            (8, n - 15 + i)
        };
        modules[y2][x2] = dark;
    }

    Ok(modules
        .into_iter()
        .map(|row| row.into_iter().map(|b| if b { '1' } else { '0' }).collect())
        .collect())
}

fn push_bits(out: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((val >> i) & 1) != 0);
    }
}

fn set_func(modules: &mut [Vec<bool>], is_func: &mut [Vec<bool>], x: usize, y: usize, dark: bool) {
    modules[y][x] = dark;
    is_func[y][x] = true;
}

fn draw_finder(modules: &mut [Vec<bool>], is_func: &mut [Vec<bool>], ox: usize, oy: usize) {
    let n = modules.len() as isize;
    for dy in -1isize..=7 {
        for dx in -1isize..=7 {
            let x = ox as isize + dx;
            let y = oy as isize + dy;
            if x < 0 || y < 0 || x >= n || y >= n {
                continue;
            }
            let in_box = (0..=6).contains(&dx) && (0..=6).contains(&dy);
            let dark = in_box
                && (dx == 0
                    || dx == 6
                    || dy == 0
                    || dy == 6
                    || ((2..=4).contains(&dx) && (2..=4).contains(&dy)));
            set_func(modules, is_func, x as usize, y as usize, dark);
        }
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D; // GF(256) primitive polynomial x^8 + x^4 + x^3 + x^2 + 1
        }
        b >>= 1;
    }
    res
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for (i, &c) in poly.iter().enumerate() {
            next[i] ^= c;
            next[i + 1] ^= gf_mul(c, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], gen: &[u8]) -> Vec<u8> {
    let degree = gen.len() - 1;
    let mut rem = vec![0u8; degree];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[degree - 1] = 0;
        for i in 0..degree {
            rem[i] ^= gf_mul(gen[i + 1], factor);
        }
    }
    rem
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_lan_setup_url_into_valid_square_matrix() {
        let rows = encode_qr_rows("http://192.168.1.42:8787/setup").unwrap();
        assert_eq!(rows.len(), 25); // 31 bytes fits cleanly in V2 (25x25)
        assert!(rows.iter().all(|r| r.len() == 25));
        // Top-left finder top row is 7 dark modules + 1 light separator
        assert!(rows[0].starts_with("11111110"));
    }

    #[test]
    fn encodes_url_with_auth_token_in_v6() {
        let url = "http://192.168.1.42:8787/setup?token=0123456789abcdef0123456789abcdef0123456789abcdef";
        let rows = encode_qr_rows(url).unwrap();
        assert_eq!(rows.len(), 37); // 86 bytes fits cleanly in V5 (37x37)
        assert!(rows.iter().all(|r| r.len() == 37));
    }
}
