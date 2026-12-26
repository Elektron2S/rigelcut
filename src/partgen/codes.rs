use anyhow::{Result, ensure};

use super::{CodeGenParams, CodeKind, Geometry, Outline, positive, rect};
use crate::geom::P;

const QR_QUIET: usize = 4;
const CODE128_QUIET: usize = 10;

impl CodeGenParams {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(!self.text.is_empty(), "code text must not be empty");
        ensure!(positive(self.size_mm), "code size must be finite and positive");
        match self.kind {
            CodeKind::Qr => {
                QrVersion::for_text(&self.text)?;
            }
            CodeKind::Code128 => {
                ensure!(positive(self.bar_height_mm), "barcode height must be finite and positive");
                validate_code128(&self.text)?;
            }
        }
        Ok(())
    }

    pub(super) fn geometry(&self, tol: f64) -> Result<Geometry> {
        let mut g = Geometry::default();
        let caption = self.caption_height();
        let paths = match self.kind {
            CodeKind::Qr => {
                let qr = qr_matrix(&self.text)?;
                let m = self.size_mm / (qr.size + 2 * QR_QUIET) as f64;
                g.max_fill_interval = Some((m / 3.0).max(0.01));
                qr.dark
                    .chunks_exact(qr.size)
                    .enumerate()
                    .flat_map(|(row, bits)| {
                        bits.iter().enumerate().filter(|&(_, &dark)| dark).map(move |(col, _)| {
                            rect(m * (QR_QUIET + col) as f64, caption + m * (QR_QUIET + qr.size - 1 - row) as f64, m, m)
                        })
                    })
                    .collect()
            }
            CodeKind::Code128 => {
                let words = code128_words(&self.text)?;
                let modules = (words.len() - 1) * 11 + 13 + 2 * CODE128_QUIET;
                let m = self.size_mm / modules as f64;
                let mut pos = CODE128_QUIET;
                let mut bars = Vec::new();
                for word in words {
                    for (i, width) in CODE128_PATTERNS[word as usize].bytes().enumerate() {
                        let width = (width - b'0') as usize;
                        if i % 2 == 0 {
                            bars.push(rect(pos as f64 * m, caption + 1.0, width as f64 * m, self.bar_height_mm));
                        }
                        pos += width;
                    }
                }
                bars
            }
        };
        g.fill.push(Outline { paths, nonzero_fill: true });
        if self.include_text {
            g.label(&self.text, P::new(self.size_mm / 2.0, caption / 2.0), self.size_mm * 0.88, 3.0, tol)?;
        }
        if self.cut_border {
            let (w, h) = self.footprint();
            g.cut(vec![rect(0.0, 0.0, w, h)]);
        }
        Ok(g)
    }
}

const CODE128_PATTERNS: [&str; 107] = [
    "212222", "222122", "222221", "121223", "121322", "131222", "122213", "122312", "132212", "221213", "221312", "231212",
    "112232", "122132", "122231", "113222", "123122", "123221", "223211", "221132", "221231", "213212", "223112", "312131",
    "311222", "321122", "321221", "312212", "322112", "322211", "212123", "212321", "232121", "111323", "131123", "131321",
    "112313", "132113", "132311", "211313", "231113", "231311", "112133", "112331", "132131", "113123", "113321", "133121",
    "313121", "211331", "231131", "213113", "213311", "213131", "311123", "311321", "331121", "312113", "312311", "332111",
    "314111", "221411", "431111", "111224", "111422", "121124", "121421", "141122", "141221", "112214", "112412", "122114",
    "122411", "142112", "142211", "241211", "221114", "413111", "241112", "134111", "111242", "121142", "121241", "114212",
    "124112", "124211", "411212", "421112", "421211", "212141", "214121", "412121", "111143", "111341", "131141", "114113",
    "114311", "411113", "411311", "113141", "114131", "311141", "411131", "211412", "211214", "211232", "2331112",
];

fn validate_code128(text: &str) -> Result<()> {
    ensure!(!text.is_empty(), "code text must not be empty");
    ensure!(text.bytes().all(|b| (32..=126).contains(&b)), "Code 128 requires printable ASCII (space through tilde)");
    Ok(())
}

fn code128_words(text: &str) -> Result<Vec<u8>> {
    validate_code128(text)?;
    let mut words = Vec::with_capacity(text.len() + 3);
    words.push(104);
    let mut checksum = 104;
    for (i, b) in text.bytes().enumerate() {
        let word = b - 32;
        checksum = (checksum + ((i + 1) % 103) * word as usize) % 103;
        words.push(word);
    }
    words.extend([checksum as u8, 106]);
    Ok(words)
}

struct QrVersion {
    number: usize,
    data: usize,
    blocks: usize,
    ecc_per_block: usize,
}

impl QrVersion {
    fn for_text(text: &str) -> Result<Self> {
        // Level M: each of these versions has equal-sized data blocks.
        let versions = [(16, 1, 10), (28, 1, 16), (44, 1, 26), (64, 2, 18), (86, 2, 24), (108, 4, 16)];
        let overhead = 12 + if text.is_ascii() { 0 } else { 12 };
        ensure!(!text.is_empty(), "code text must not be empty");
        ensure!(text.len() <= 106, "text is too long for a level M QR code (versions 1 through 6)");
        versions
            .into_iter()
            .enumerate()
            .find_map(|(i, (data, blocks, ecc_per_block))| {
                (overhead + text.len() * 8 <= data * 8).then_some(Self { number: i + 1, data, blocks, ecc_per_block })
            })
            .ok_or_else(|| anyhow::anyhow!("text is too long for a level M QR code (versions 1 through 6)"))
    }

    fn codewords(&self, text: &str) -> Vec<u8> {
        let cap = 8 * self.data;
        let mut bits = Vec::with_capacity(cap);
        let mut put = |value: usize, n: usize| bits.extend((0..n).rev().map(|i| ((value >> i) & 1) as u8));
        if !text.is_ascii() {
            put(0b0111, 4); // ECI, UTF-8 assignment number
            put(26, 8);
        }
        put(0b0100, 4); // Byte mode
        put(text.len(), 8);
        for b in text.bytes() {
            put(b as usize, 8);
        }
        let v = (bits.len() + 4).min(cap).div_ceil(8);
        bits.resize(v * 8, 0);
        let mut data: Vec<u8> =
            bits.as_chunks::<8>().0.iter().map(|byte| byte.iter().fold(0, |n, b| (n << 1) | b)).collect();
        for i in 0..self.data - v {
            data.push(if i % 2 == 0 { 0xec } else { 0x11 });
        }

        let per_block = self.data / self.blocks;
        let generator = rs_generator(self.ecc_per_block);
        let ecc: Vec<_> = data.chunks_exact(per_block).map(|block| rs_remainder(block, &generator)).collect();
        let mut out = Vec::with_capacity(self.data + self.blocks * self.ecc_per_block);
        for i in 0..per_block {
            out.extend(data.chunks_exact(per_block).map(|block| block[i]));
        }
        for i in 0..self.ecc_per_block {
            out.extend(ecc.iter().map(|block| block[i]));
        }
        out
    }
}

fn gf_mul(mut x: u8, mut y: u8) -> u8 {
    let mut out = 0;
    while y != 0 {
        if y & 1 != 0 {
            out ^= x;
        }
        x = (x << 1) ^ if x & 0x80 != 0 { 0x1d } else { 0 };
        y >>= 1;
    }
    out
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![1];
    let mut root = 1;
    for _ in 0..degree {
        poly.push(0);
        for i in (1..poly.len()).rev() {
            poly[i] ^= gf_mul(poly[i - 1], root);
        }
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], generator: &[u8]) -> Vec<u8> {
    let mut remainder = vec![0; generator.len() - 1];
    for &word in data {
        let factor = word ^ remainder[0];
        remainder.rotate_left(1);
        *remainder.last_mut().unwrap() = 0;
        for (r, &g) in remainder.iter_mut().zip(&generator[1..]) {
            *r ^= gf_mul(g, factor);
        }
    }
    remainder
}

#[derive(Clone)]
struct QrMatrix {
    size: usize,
    dark: Vec<bool>,
    function: Vec<bool>,
}

impl QrMatrix {
    fn new(version: usize) -> Self {
        let size = 17 + 4 * version;
        let mut qr = Self { size, dark: vec![false; size * size], function: vec![false; size * size] };
        for i in 0..size {
            qr.function(i, 6, i % 2 == 0);
            qr.function(6, i, i % 2 == 0);
        }
        for (cx, cy) in [(3, 3), (size - 4, 3), (3, size - 4)] {
            for dy in -4..=4_isize {
                for dx in -4..=4_isize {
                    let x = cx as isize + dx;
                    let y = cy as isize + dy;
                    if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
                        let d = dx.abs().max(dy.abs());
                        qr.function(x as usize, y as usize, d != 2 && d != 4);
                    }
                }
            }
        }
        // For versions 2–6 only this alignment pattern does not coincide with a finder.
        if version > 1 {
            for dy in 0..5_usize {
                for dx in 0..5_usize {
                    qr.function(size - 9 + dx, size - 9 + dy, dx.abs_diff(2).max(dy.abs_diff(2)) != 1);
                }
            }
        }
        qr.format(0);
        qr
    }

    fn function(&mut self, x: usize, y: usize, dark: bool) {
        let i = y * self.size + x;
        self.dark[i] = dark;
        self.function[i] = true;
    }

    fn format(&mut self, mask: usize) {
        // M has EC-format bits 00; compute the 10-bit BCH check and apply the format mask.
        let mut remainder = mask;
        for _ in 0..10 {
            remainder = (remainder << 1) ^ if remainder & 0x200 != 0 { 0x537 } else { 0 };
        }
        let format = ((mask << 10) | remainder) ^ 0x5412;
        let bit = |i: usize| format & (1 << i) != 0;
        for i in 0..6 {
            self.function(8, i, bit(i));
        }
        self.function(8, 7, bit(6));
        self.function(8, 8, bit(7));
        self.function(7, 8, bit(8));
        for i in 9..15 {
            self.function(14 - i, 8, bit(i));
        }
        for i in 0..8 {
            self.function(self.size - 1 - i, 8, bit(i));
        }
        for i in 8..15 {
            self.function(8, self.size - 15 + i, bit(i));
        }
        self.function(8, self.size - 8, true);
    }

    fn write_data(&mut self, words: &[u8]) {
        let mut bit = 0;
        let mut right = self.size - 1;
        let mut upward = true;
        while right > 0 {
            if right == 6 {
                right -= 1;
            }
            for row in 0..self.size {
                let y = if upward { self.size - 1 - row } else { row };
                for x in [right, right - 1] {
                    let i = y * self.size + x;
                    if !self.function[i] && bit < 8 * words.len() {
                        self.dark[i] = words[bit / 8] & (1 << (7 - bit % 8)) != 0;
                        bit += 1;
                    }
                }
            }
            upward = !upward;
            right = right.saturating_sub(2);
        }
        debug_assert_eq!(bit, words.len() * 8);
    }

    fn mask(&mut self, pattern: usize) {
        for (i, dark) in self.dark.iter_mut().enumerate() {
            let (x, y) = (i % self.size, i / self.size);
            if !self.function[i] && mask_at(pattern, x, y) {
                *dark = !*dark;
            }
        }
        self.format(pattern);
    }

    fn penalty(&self) -> usize {
        let mut score = 0;
        let at = |x, y| self.dark[y * self.size + x];
        for i in 0..self.size {
            score += line_penalty((0..self.size).map(|x| at(x, i)), self.size);
            score += line_penalty((0..self.size).map(|y| at(i, y)), self.size);
            for x in 0..self.size - 1 {
                if i > 0 && at(x, i) == at(x + 1, i) && at(x, i) == at(x, i - 1) && at(x, i) == at(x + 1, i - 1) {
                    score += 3;
                }
            }
        }
        let dark = self.dark.iter().filter(|&&b| b).count();
        let total = self.size * self.size;
        score + 10 * (20 * dark).abs_diff(10 * total).div_ceil(total).saturating_sub(1)
    }
}

fn line_penalty(line: impl Iterator<Item = bool>, size: usize) -> usize {
    let mut score = 0;
    let (mut previous, mut run) = (false, 0);
    let mut history = [0; 7];
    let finder = |[after, a, b, c, d, e, before]: [usize; 7]| {
        if a > 0 && a == b && 3 * a == c && a == d && a == e {
            40 * (usize::from(after >= 4 * a && before >= a) + usize::from(before >= 4 * a && after >= a))
        } else {
            0
        }
    };
    for dark in line {
        if previous != dark {
            history.rotate_right(1);
            history[0] = run + if history[1] == 0 { size } else { 0 };
            if !previous {
                score += finder(history);
            }
            run = 0;
            previous = dark;
        }
        run += 1;
        score += match run {
            5 => 3,
            6.. => 1,
            _ => 0,
        };
    }
    if previous {
        history.rotate_right(1);
        history[0] = run;
        run = 0;
    }
    history.rotate_right(1);
    history[0] = run + size;
    score + finder(history)
}

fn mask_at(pattern: usize, x: usize, y: usize) -> bool {
    match pattern {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => (y / 2 + x / 3).is_multiple_of(2),
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
        7 => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
        _ => unreachable!(),
    }
}

fn qr_matrix(text: &str) -> Result<QrMatrix> {
    let version = QrVersion::for_text(text)?;
    let mut base = QrMatrix::new(version.number);
    base.write_data(&version.codewords(text));
    Ok((0..8)
        .map(|mask| {
            let mut qr = base.clone();
            qr.mask(mask);
            qr
        })
        .min_by_key(QrMatrix::penalty)
        .unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_versions_finders_and_masks_match_reference() {
        // FNV-1a over the eight level M matrices from Python qrcode 8.3.1, forced to byte mode.
        for (n, size, expected) in [
            (1, 21, 0x0df5d4870703d685_u64),
            (15, 25, 0x9513166ffee51bca),
            (27, 29, 0x0222ce02adeaf806),
            (43, 33, 0xd864043d0151529f),
            (63, 37, 0x8c0bb588bbd0f83a),
            (85, 41, 0xcf59b8dc929c1c5a),
        ] {
            let text = "a".repeat(n);
            let qr = qr_matrix(&text).unwrap();
            assert_eq!(qr.size, size);
            for (x, y) in [(0, 0), (size - 7, 0), (0, size - 7)] {
                for dy in 0..7_usize {
                    for dx in 0..7_usize {
                        assert_eq!(qr.dark[(y + dy) * size + x + dx], dx.abs_diff(3).max(dy.abs_diff(3)) != 2);
                    }
                }
            }

            let version = QrVersion::for_text(&text).unwrap();
            let mut base = QrMatrix::new(version.number);
            base.write_data(&version.codewords(&text));
            let mut hash = 0xcbf29ce484222325_u64;
            for mask in 0..8 {
                let mut candidate = base.clone();
                candidate.mask(mask);
                assert!(qr.penalty() <= candidate.penalty());
                for dark in candidate.dark {
                    hash = (hash ^ u64::from(dark)).wrapping_mul(0x100000001b3);
                }
            }
            assert_eq!(hash, expected, "version {}", version.number);
        }
    }

    #[test]
    fn qr_payload_limits_include_eci_for_non_ascii() {
        assert_eq!(QrVersion::for_text(&"a".repeat(106)).unwrap().number, 6);
        assert!(QrVersion::for_text(&"a".repeat(107)).is_err());
        assert!(QrVersion::for_text("").is_err());
        let text = "é";
        let words = QrVersion::for_text(text).unwrap().codewords(text);
        assert_eq!(&words[..5], &[0x71, 0xa4, 0x02, 0xc3, 0xa9]);
    }

    #[test]
    fn code128_b_start_data_checksum_and_stop() {
        let words = code128_words("ABC").unwrap();
        assert_eq!(words, [104, 33, 34, 35, 1, 106]);
        let patterns: Vec<_> = words.iter().map(|w| CODE128_PATTERNS[*w as usize]).collect();
        assert_eq!(patterns, ["211214", "111323", "131123", "131321", "222122", "2331112"]);
        assert_eq!(&code128_words(" ~").unwrap()[1..3], &[0, 94]);
        assert!(code128_words("ä").is_err());
        assert!(code128_words("\t").is_err());
    }
}
