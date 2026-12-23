//! Writes pictures as PNG: 8-bit RGB, rows filtered against the row above, compressed with the fixed deflate codes.

const MIN_MATCH: usize = 4;
const MAX_MATCH: usize = 258;
const WINDOW: usize = 32 * 1024;
const HASH_BITS: u32 = 15;

const LENGTHS: [(u16, u8); 29] = [
    (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 0), (11, 1), (13, 1), (15, 1), (17, 1), (19, 2), (23, 2), (27, 2),
    (31, 2), (35, 3), (43, 3), (51, 3), (59, 3), (67, 4), (83, 4), (99, 4), (115, 4), (131, 5), (163, 5), (195, 5), (227, 5), (258, 0),
];

#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    pending: u32,
    count: u8,
}

impl Bits {
    fn put(&mut self, value: u32, count: u8) {
        self.pending |= value << self.count;
        self.count += count;
        while self.count >= 8 {
            self.out.push(self.pending as u8);
            self.pending >>= 8;
            self.count -= 8;
        }
    }

    /// Huffman codes are packed starting with their most significant bit.
    fn put_code(&mut self, code: u32, count: u8) {
        self.put(code.reverse_bits() >> (32 - count), count);
    }

    fn symbol(&mut self, symbol: u16) {
        let symbol = u32::from(symbol);
        match symbol {
            0..=143 => self.put_code(0x30 + symbol, 8),
            144..=255 => self.put_code(0x190 + symbol - 144, 9),
            256..=279 => self.put_code(symbol - 256, 7),
            _ => self.put_code(0xc0 + symbol - 280, 8),
        }
    }

    fn copy(&mut self, length: usize, distance: usize) {
        let index = LENGTHS.partition_point(|(base, _)| usize::from(*base) <= length) - 1;
        let (base, extra) = LENGTHS[index];
        self.symbol(257 + index as u16);
        self.put((length - usize::from(base)) as u32, extra);
        let distance = (distance - 1) as u32;
        if distance < 4 {
            self.put_code(distance, 5);
            return;
        }
        let extra = distance.ilog2() - 1;
        self.put_code(2 * extra + (distance >> extra), 5);
        self.put(distance & ((1 << extra) - 1), extra as u8);
    }
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.put(0b011, 3);
    let mut latest = vec![usize::MAX; 1 << HASH_BITS];
    let mut at = 0;
    while at < data.len() {
        let mut length = 0;
        let mut distance = 0;
        if let Some(word) = data[at..].first_chunk::<MIN_MATCH>() {
            let slot = (u32::from_le_bytes(*word).wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS)) as usize;
            let candidate = std::mem::replace(&mut latest[slot], at);
            if candidate != usize::MAX && at - candidate <= WINDOW {
                distance = at - candidate;
                length = data[at..].iter().zip(&data[candidate..]).take(MAX_MATCH).take_while(|(new, old)| new == old).count();
            }
        }
        if length >= MIN_MATCH {
            bits.copy(length, distance);
            at += length;
        } else {
            bits.symbol(data[at].into());
            at += 1;
        }
    }
    bits.symbol(256);
    bits.put(0, 7);
    bits.out
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1, 0);
    for chunk in data.chunks(5552) {
        for byte in chunk {
            a += u32::from(*byte);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

fn crc_table() -> [u32; 256] {
    std::array::from_fn(|index| (0..8).fold(index as u32, |crc, _| if crc & 1 == 1 { 0xedb8_8320 ^ crc >> 1 } else { crc >> 1 }))
}

fn chunk(out: &mut Vec<u8>, table: &[u32; 256], name: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend(name);
    out.extend(data);
    let crc = !out[start..].iter().fold(!0, |crc: u32, byte| table[usize::from(crc as u8 ^ byte)] ^ crc >> 8);
    out.extend(crc.to_be_bytes());
}

/// Encodes tightly packed pixels of four bytes in the order blue, green, red, unused.
pub(crate) fn encode(pixels: &[u8], width: u32) -> Vec<u8> {
    let row_bytes = width as usize * 4;
    let height = pixels.len() / row_bytes;
    let mut filtered = Vec::with_capacity(height * (1 + width as usize * 3));
    for (index, row) in pixels.chunks_exact(row_bytes).enumerate() {
        let above = index.checked_sub(1).map(|above| &pixels[above * row_bytes..][..row_bytes]);
        filtered.push(2);
        for (at, pixel) in row.chunks_exact(4).enumerate() {
            for channel in [2, 1, 0] {
                filtered.push(pixel[channel].wrapping_sub(above.map_or(0, |above| above[at * 4 + channel])));
            }
        }
    }
    let mut header = [width.to_be_bytes(), (height as u32).to_be_bytes()].concat();
    header.extend([8, 2, 0, 0, 0]);
    let mut stream = vec![0x78, 0x01];
    stream.extend(deflate(&filtered));
    stream.extend(adler32(&filtered).to_be_bytes());

    let table = crc_table();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, &table, b"IHDR", &header);
    chunk(&mut out, &table, b"IDAT", &stream);
    chunk(&mut out, &table, b"IEND", &[]);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    struct Reader<'a> {
        data: &'a [u8],
        bit: usize,
    }

    impl Reader<'_> {
        fn bits(&mut self, count: u32) -> u32 {
            (0..count).fold(0, |value, index| {
                let bit = self.data[self.bit / 8] >> (self.bit % 8) & 1;
                self.bit += 1;
                value | u32::from(bit) << index
            })
        }

        fn code(&mut self, count: u32) -> u32 {
            (0..count).fold(0, |value, _| value << 1 | self.bits(1))
        }

        fn symbol(&mut self) -> u32 {
            let short = self.code(7);
            if short < 24 { return 256 + short; }
            let code = short << 1 | self.bits(1);
            match code {
                0x30..=0xbf => code - 0x30,
                0xc0..=0xc7 => code - 0xc0 + 280,
                _ => (code << 1 | self.bits(1)) - 0x190 + 144,
            }
        }
    }

    fn inflate(data: &[u8]) -> Vec<u8> {
        let mut reader = Reader { data, bit: 0 };
        assert_eq!(reader.bits(3), 0b011);
        let mut out = Vec::new();
        loop {
            match reader.symbol() {
                literal @ 0..=255 => out.push(literal as u8),
                256 => return out,
                symbol => {
                    let (base, extra) = LENGTHS[symbol as usize - 257];
                    let length = u32::from(base) + reader.bits(extra.into());
                    let code = reader.code(5);
                    let distance = if code < 4 { code } else {
                        let extra = code / 2 - 1;
                        ((2 + code % 2) << extra) + reader.bits(extra)
                    };
                    for _ in 0..length { out.push(out[out.len() - 1 - distance as usize]); }
                }
            }
        }
    }

    /// The size of a picture this module wrote and its red, green and blue bytes.
    pub(crate) fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let number = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!((&png[..8], &png[12..16], &png[24..29]), (&b"\x89PNG\r\n\x1a\n"[..], &b"IHDR"[..], &[8, 2, 0, 0, 0][..]));
        let (width, height, length) = (number(16), number(20), number(33) as usize);
        let stream = &png[41..41 + length];
        let filtered = inflate(&stream[2..length - 4]);
        assert_eq!(adler32(&filtered).to_be_bytes(), stream[length - 4..]);
        let row_bytes = width as usize * 3;
        let mut rows = vec![0; row_bytes];
        for row in filtered.chunks_exact(1 + row_bytes) {
            assert_eq!(row[0], 2);
            let above = rows.len() - row_bytes;
            for (at, byte) in row[1..].iter().enumerate() { rows.push(byte.wrapping_add(rows[above + at])); }
        }
        assert_eq!(rows.len(), row_bytes * (height as usize + 1));
        (width, height, rows.split_off(row_bytes))
    }

    #[test]
    fn checksums_match_their_published_values() {
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        let mut end = Vec::new();
        chunk(&mut end, &crc_table(), b"IEND", &[]);
        assert_eq!(end[8..], [0xae, 0x42, 0x60, 0x82]);
    }

    #[test]
    fn every_length_and_distance_is_encoded_as_inflate_reads_it() {
        for length in MIN_MATCH..=MAX_MATCH {
            for distance in [1, 2, 3, 4, 5, 8, 9, 255, 256, 257, 1024, 1025, 24577, WINDOW] {
                let mut bits = Bits::default();
                bits.put(0b011, 3);
                let head: Vec<u8> = (0..distance).map(|index| (index * 7 % 251) as u8).collect();
                head.iter().for_each(|byte| bits.symbol((*byte).into()));
                bits.copy(length, distance);
                bits.symbol(256);
                bits.put(0, 7);
                let expected: Vec<u8> = head.iter().copied().cycle().take(distance + length).collect();
                assert!(inflate(&bits.out) == expected, "length {length} distance {distance}");
            }
        }
    }

    #[test]
    fn pictures_come_back_unchanged() {
        let mut seed = 1_u32;
        let mut noise = move || { seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (seed >> 24) as u8 };
        for (width, height) in [(1, 1), (3, 200), (640, 90)] {
            for kind in 0..3 {
                let pixels: Vec<u8> = (0..width * height * 4)
                    .map(|index| match kind { 0 => 0x2e, 1 => (index / 97) as u8, _ => noise() })
                    .collect();
                let png = encode(&pixels, width);
                let colors: Vec<u8> = pixels.chunks_exact(4).flat_map(|pixel| [pixel[2], pixel[1], pixel[0]]).collect();
                assert!(decode(&png) == (width, height, colors), "{width}x{height} kind {kind}");
                assert!(kind > 0 || png.len() < 2048, "a plain picture is small");
            }
        }
    }
}
