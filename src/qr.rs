//! Compact ISO/IEC 18004 QR Code encoder (Byte mode, Error Correction L, Versions 1–5)
//! for rendering crisp Listen-Together Jam invite codes without external crates.

const SPECS: [(usize, usize, usize, Option<usize>); 5] = [
    (21, 19, 7, None),
    (25, 34, 10, Some(18)),
    (29, 55, 15, Some(22)),
    (33, 80, 20, Some(26)),
    (37, 108, 26, Some(30)),
];

pub struct Qr {
    pub size: usize,
    modules: Vec<bool>,
}

impl Qr {
    pub fn encode(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let &(size, data_cw, ec_cw, align) = SPECS.iter().find(|(_, cap, _, _)| 4 + 8 + bytes.len() * 8 <= cap * 8)?;
        let mut bits = Vec::with_capacity(data_cw * 8);
        push_bits(&mut bits, 0b0100, 4);
        push_bits(&mut bits, bytes.len() as u32, 8);
        for &b in bytes {
            push_bits(&mut bits, u32::from(b), 8);
        }
        for _ in 0..4 {
            if bits.len() < data_cw * 8 {
                bits.push(false);
            }
        }
        while bits.len() % 8 != 0 {
            bits.push(false);
        }
        let mut codewords = Vec::with_capacity(data_cw + ec_cw);
        for chunk in bits.as_chunks::<8>().0 {
            let mut val = 0u8;
            for &bit in chunk {
                val = (val << 1) | u8::from(bit);
            }
            codewords.push(val);
        }
        for pad in [0xECu8, 0x11].into_iter().cycle() {
            if codewords.len() >= data_cw {
                break;
            }
            codewords.push(pad);
        }
        let ec = rs_remainder(&codewords, ec_cw);
        codewords.extend_from_slice(&ec);

        let mut all_bits = Vec::with_capacity(codewords.len() * 8 + 7);
        for cw in codewords {
            push_bits(&mut all_bits, u32::from(cw), 8);
        }

        let mut grid = Grid::new(size);
        grid.place_finders();
        if let Some(a) = align {
            grid.place_alignment(a, a);
        }
        grid.place_timing();
        grid.set_fn(size - 8, 8, true);
        grid.reserve_format();
        grid.place_data(&all_bits);

        let mut best: Option<(u32, Vec<bool>)> = None;
        for mask in 0..8u8 {
            let mut candidate = grid.clone();
            candidate.apply_mask(mask);
            candidate.write_format(format_bits_l(mask));
            let score = candidate.penalty();
            if best.as_ref().is_none_or(|(s, _)| score < *s) {
                best = Some((score, candidate.modules));
            }
        }
        Some(Self { size, modules: best?.1 })
    }

    pub fn get(&self, r: usize, c: usize) -> bool {
        self.modules[r * self.size + c]
    }
}

fn push_bits(out: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((val >> i) & 1) != 0);
    }
}

fn gf_tables() -> ([u8; 256], [u8; 256]) {
    let (mut exp, mut log) = ([0u8; 256], [0u8; 256]);
    let mut x = 1u16;
    for (i, slot) in exp.iter_mut().enumerate().take(255) {
        *slot = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x >= 256 {
            x ^= 0x11d;
        }
    }
    (exp, log)
}

fn gf_mul(a: u8, b: u8, exp: &[u8; 256], log: &[u8; 256]) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        exp[(usize::from(log[usize::from(a)]) + usize::from(log[usize::from(b)])) % 255]
    }
}

fn rs_remainder(data: &[u8], ec_len: usize) -> Vec<u8> {
    let (exp, log) = gf_tables();
    let mut poly = vec![1u8];
    for i in 0..ec_len {
        let root = exp[i];
        let mut next = vec![0u8; poly.len() + 1];
        for (j, &c) in poly.iter().enumerate() {
            next[j] ^= c;
            next[j + 1] ^= gf_mul(c, root, &exp, &log);
        }
        poly = next;
    }
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.copy_within(1.., 0);
        rem[ec_len - 1] = 0;
        if factor != 0 {
            for (r, &g) in rem.iter_mut().zip(poly.iter().skip(1)) {
                *r ^= gf_mul(g, factor, &exp, &log);
            }
        }
    }
    rem
}

/// 15-bit BCH(15,5) format string for Error Correction Level L (`01`) and `mask` (0..=7).
pub fn format_bits_l(mask: u8) -> u16 {
    let data = 0b01_000u32 | u32::from(mask & 7);
    let mut v = data << 10;
    for bit in (10..=14).rev() {
        if (v & (1 << bit)) != 0 {
            v ^= 0b101_0011_0111 << (bit - 10);
        }
    }
    (((data << 10) | v) as u16) ^ 0x5412
}

#[derive(Clone)]
struct Grid {
    size: usize,
    modules: Vec<bool>,
    is_fn: Vec<bool>,
}

impl Grid {
    fn new(size: usize) -> Self {
        Self { size, modules: vec![false; size * size], is_fn: vec![false; size * size] }
    }

    fn set_fn(&mut self, r: usize, c: usize, dark: bool) {
        let idx = r * self.size + c;
        self.modules[idx] = dark;
        self.is_fn[idx] = true;
    }

    fn place_finders(&mut self) {
        for (top, left) in [(0usize, 0usize), (0, self.size - 7), (self.size - 7, 0)] {
            for dr in -1isize..=7 {
                for dc in -1isize..=7 {
                    let (r, c) = (top as isize + dr, left as isize + dc);
                    if r < 0 || c < 0 || r >= self.size as isize || c >= self.size as isize {
                        continue;
                    }
                    let ring = (dr - 3).abs().max((dc - 3).abs());
                    let dark = ring == 3 || ring <= 1;
                    self.set_fn(r as usize, c as usize, dark);
                }
            }
        }
    }

    fn place_alignment(&mut self, cr: usize, cc: usize) {
        for dr in -2isize..=2 {
            for dc in -2isize..=2 {
                let dark = dr.abs().max(dc.abs()) != 1;
                self.set_fn((cr as isize + dr) as usize, (cc as isize + dc) as usize, dark);
            }
        }
    }

    fn place_timing(&mut self) {
        for i in 8..self.size - 8 {
            let dark = i % 2 == 0;
            self.set_fn(6, i, dark);
            self.set_fn(i, 6, dark);
        }
    }

    fn reserve_format(&mut self) {
        for i in 0..=8 {
            if i != 6 {
                self.set_fn(8, i, false);
                self.set_fn(i, 8, false);
            }
        }
        for i in 0..8 {
            self.set_fn(8, self.size - 1 - i, false);
            if i < 7 {
                self.set_fn(self.size - 1 - i, 8, false);
            }
        }
    }

    fn write_format(&mut self, fmt: u16) {
        let bit = |k: usize| ((fmt >> k) & 1) != 0;
        let copy1 = [
            (8, 0), (8, 1), (8, 2), (8, 3), (8, 4), (8, 5), (8, 7), (8, 8),
            (7, 8), (5, 8), (4, 8), (3, 8), (2, 8), (1, 8), (0, 8),
        ];
        for (i, &(r, c)) in copy1.iter().enumerate() {
            self.modules[r * self.size + c] = bit(14 - i);
        }
        for i in 0..7 {
            self.modules[(self.size - 1 - i) * self.size + 8] = bit(14 - i);
        }
        for i in 0..8 {
            self.modules[8 * self.size + (self.size - 8 + i)] = bit(7 - i);
        }
    }

    fn place_data(&mut self, bits: &[bool]) {
        let mut bi = 0;
        let mut col = self.size - 1;
        let mut up = true;
        while col > 0 {
            if col == 6 {
                col -= 1;
            }
            for step in 0..self.size {
                let r = if up { self.size - 1 - step } else { step };
                for c in [col, col - 1] {
                    let idx = r * self.size + c;
                    if !self.is_fn[idx] {
                        self.modules[idx] = bits.get(bi).copied().unwrap_or(false);
                        bi += 1;
                    }
                }
            }
            up = !up;
            col = col.saturating_sub(2);
        }
    }

    fn apply_mask(&mut self, mask: u8) {
        for r in 0..self.size {
            for c in 0..self.size {
                let idx = r * self.size + c;
                if self.is_fn[idx] {
                    continue;
                }
                let flip = match mask {
                    0 => (r + c) % 2 == 0,
                    1 => r % 2 == 0,
                    2 => c % 3 == 0,
                    3 => (r + c) % 3 == 0,
                    4 => (r / 2 + c / 3) % 2 == 0,
                    5 => (r * c) % 2 + (r * c) % 3 == 0,
                    6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
                    _ => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
                };
                if flip {
                    self.modules[idx] = !self.modules[idx];
                }
            }
        }
    }

    fn penalty(&self) -> u32 {
        let n = self.size;
        let at = |r: usize, c: usize| self.modules[r * n + c];
        let mut score = 0u32;
        for r in 0..n {
            let (mut run_h, mut prev_h) = (0u32, false);
            let (mut run_v, mut prev_v) = (0u32, false);
            for c in 0..n {
                let cur_h = at(r, c);
                if c > 0 && cur_h == prev_h {
                    run_h += 1;
                    if run_h == 5 { score += 3; } else if run_h > 5 { score += 1; }
                } else {
                    run_h = 1;
                    prev_h = cur_h;
                }
                let cur_v = at(c, r);
                if c > 0 && cur_v == prev_v {
                    run_v += 1;
                    if run_v == 5 { score += 3; } else if run_v > 5 { score += 1; }
                } else {
                    run_v = 1;
                    prev_v = cur_v;
                }
            }
        }
        for r in 0..n - 1 {
            for c in 0..n - 1 {
                let b = at(r, c);
                if b == at(r, c + 1) && b == at(r + 1, c) && b == at(r + 1, c + 1) {
                    score += 3;
                }
            }
        }
        let mut dark = 0u32;
        for &m in &self.modules {
            if m {
                dark += 1;
            }
        }
        let pct = (dark * 100) / (n * n) as u32;
        score += (pct.abs_diff(50) / 5) * 10;
        score
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_info_matches_iso_18004_level_l() {
        let expected = [0x77C4, 0x72F3, 0x7DAA, 0x789D, 0x662F, 0x6318, 0x6C41, 0x6976];
        for (mask, want) in expected.into_iter().enumerate() {
            assert_eq!(format_bits_l(mask as u8), want, "mask {mask}");
        }
    }

    #[test]
    fn encodes_jam_url_into_version_3_with_valid_finders() {
        let qr = Qr::encode("https://grapedjuice.github.io/ytm-rs/jam/?c=ABC234").unwrap();
        assert_eq!(qr.size, 29);
        // Corners of top-left finder pattern are dark.
        assert!(qr.get(0, 0) && qr.get(0, 6) && qr.get(6, 0) && qr.get(6, 6) && qr.get(3, 3));
        // Separator ring is light.
        assert!(!qr.get(1, 1) && !qr.get(7, 0) && !qr.get(0, 7));
        // Dark module above bottom-left format strip.
        assert!(qr.get(qr.size - 8, 8));
        // Alignment center at (22, 22).
        assert!(qr.get(22, 22) && !qr.get(21, 22));
    }
}
