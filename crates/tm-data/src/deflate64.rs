//! A streaming inflater for Deflate and Deflate64 ("enhanced deflate", zip
//! compression method 9).
//!
//! NCES packs the Common Core of Data membership file with Deflate64, which
//! the `zip` crate reads only through an optional dependency. Deflate64 is
//! Deflate (RFC 1951) with three changes, all handled here:
//!
//! - a 64 KiB window instead of 32 KiB;
//! - distance codes 30 and 31 (base 32,769 and 49,153, 14 extra bits each);
//! - length code 285 means base 3 plus 16 extra bits instead of a fixed 258.
//!
//! The decoder is an altered version of Mark Adler's `puff.c` reference
//! decoder (zlib `contrib/puff`, version 2.3): `Huffman::new` is a port of
//! `construct()` and `Inflater::decode` a port of the bit-at-a-time
//! `decode()`, and the block loop follows `puff()`. It is rewritten in Rust
//! as a streaming reader and extended for Deflate64. It is not the original
//! software. puff's notice, which must stay in this file:
//!
//! ```text
//! puff.h
//! Copyright (C) 2002-2013 Mark Adler, all rights reserved
//! version 2.3, 21 Jan 2013
//!
//! This software is provided 'as-is', without any express or implied
//! warranty.  In no event will the author be held liable for any damages
//! arising from the use of this software.
//!
//! Permission is granted to anyone to use this software for any purpose,
//! including commercial applications, and to alter it and redistribute it
//! freely, subject to the following restrictions:
//!
//! 1. The origin of this software must not be misrepresented; you must not
//!    claim that you wrote the original software. If you use this software
//!    in a product, an acknowledgment in the product documentation would be
//!    appreciated but is not required.
//! 2. Altered source versions must be plainly marked as such, and must not be
//!    misrepresented as being the original software.
//! 3. This notice may not be removed or altered from any source distribution.
//!
//! Mark Adler    madler@alumni.caltech.edu
//! ```
//!
//! The same text is in `licenses/zlib-puff.txt`.
//!
//! [`open_zip_member`] checks each member's CRC-32 and never hands out more
//! bytes than the archive declares for it.

use std::io::{self, BufRead, Read};

const MAX_BITS: usize = 15;
const WINDOW: usize = 1 << 16;
const MASK: usize = WINDOW - 1;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u32; 32] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577, 32769, 49153,
];
const DIST_EXTRA: [u8; 32] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13, 14, 14,
];
/// Order of code-length code lengths in a dynamic block header.
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("deflate stream: {msg}"))
}

/// A canonical Huffman code: how many codes of each length, and the
/// symbols in code order.
#[derive(Clone, Debug, Default)]
struct Huffman {
    count: [u16; MAX_BITS + 1],
    symbol: Vec<u16>,
}

impl Huffman {
    /// Builds the code from symbol code lengths. An over-subscribed set is
    /// an error; an incomplete one is allowed (RFC 1951 permits a single
    /// distance code).
    fn new(lengths: &[u8]) -> io::Result<Self> {
        let mut count = [0u16; MAX_BITS + 1];
        for &l in lengths {
            count[l as usize] += 1;
        }
        let mut left: i32 = 1;
        for &c in &count[1..] {
            left <<= 1;
            left -= c as i32;
            if left < 0 {
                return Err(bad("over-subscribed Huffman code"));
            }
        }
        let mut offs = [0u16; MAX_BITS + 2];
        for len in 1..=MAX_BITS {
            offs[len + 1] = offs[len] + count[len];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbol[offs[l as usize] as usize] = sym as u16;
                offs[l as usize] += 1;
            }
        }
        count[0] = 0;
        Ok(Self { count, symbol })
    }
}

/// Decompresses a raw Deflate or Deflate64 stream from `src`.
pub struct Inflater<R: BufRead> {
    src: R,
    deflate64: bool,
    bitbuf: u64,
    bitcnt: u32,
    window: Vec<u8>,
    wpos: usize,
    /// Bytes written so far, to reject distances reaching before the start.
    total: u64,
    out: Vec<u8>,
    out_pos: usize,
    last_block_done: bool,
    in_block: Option<Block>,
}

enum Block {
    Stored { remaining: usize },
    Coded { lit: Huffman, dist: Huffman },
}

impl<R: BufRead> Inflater<R> {
    /// `deflate64` selects Deflate64 rules; `false` decodes plain Deflate.
    pub fn new(src: R, deflate64: bool) -> Self {
        Self {
            src,
            deflate64,
            bitbuf: 0,
            bitcnt: 0,
            window: vec![0; WINDOW],
            wpos: 0,
            total: 0,
            out: Vec::with_capacity(1 << 17),
            out_pos: 0,
            last_block_done: false,
            in_block: None,
        }
    }

    fn need(&mut self, n: u32) -> io::Result<()> {
        while self.bitcnt < n {
            let byte = {
                let buf = self.src.fill_buf()?;
                if buf.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "deflate stream ended early",
                    ));
                }
                buf[0]
            };
            self.src.consume(1);
            self.bitbuf |= (byte as u64) << self.bitcnt;
            self.bitcnt += 8;
        }
        Ok(())
    }

    fn bits(&mut self, n: u32) -> io::Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let v = (self.bitbuf & ((1u64 << n) - 1)) as u32;
        self.bitbuf >>= n;
        self.bitcnt -= n;
        Ok(v)
    }

    fn decode(&mut self, h: &Huffman) -> io::Result<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..=MAX_BITS {
            code |= self.bits(1)? as i32;
            let count = h.count[len] as i32;
            if code - count < first {
                return Ok(h.symbol[(index + (code - first)) as usize]);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(bad("no Huffman code matches"))
    }

    fn put(&mut self, b: u8) {
        self.window[self.wpos] = b;
        self.wpos = (self.wpos + 1) & MASK;
        self.total += 1;
        self.out.push(b);
    }

    fn fixed_tables(&self) -> io::Result<(Huffman, Huffman)> {
        let mut l = [0u8; 288];
        l[..144].fill(8);
        l[144..256].fill(9);
        l[256..280].fill(7);
        l[280..].fill(8);
        Ok((Huffman::new(&l)?, Huffman::new(&[5u8; 32])?))
    }

    fn dynamic_tables(&mut self) -> io::Result<(Huffman, Huffman)> {
        let nlen = self.bits(5)? as usize + 257;
        let ndist = self.bits(5)? as usize + 1;
        let ncode = self.bits(4)? as usize + 4;
        if nlen > 288 || ndist > 32 {
            return Err(bad("too many length or distance codes"));
        }
        let mut cl = [0u8; 19];
        for &i in CL_ORDER.iter().take(ncode) {
            cl[i] = self.bits(3)? as u8;
        }
        let clh = Huffman::new(&cl)?;
        let mut lengths = vec![0u8; nlen + ndist];
        let mut i = 0;
        while i < nlen + ndist {
            let sym = self.decode(&clh)?;
            if sym < 16 {
                lengths[i] = sym as u8;
                i += 1;
                continue;
            }
            let (val, rep) = match sym {
                16 => {
                    if i == 0 {
                        return Err(bad("repeat with no previous length"));
                    }
                    (lengths[i - 1], 3 + self.bits(2)? as usize)
                }
                17 => (0, 3 + self.bits(3)? as usize),
                _ => (0, 11 + self.bits(7)? as usize),
            };
            if i + rep > nlen + ndist {
                return Err(bad("code lengths run past the end"));
            }
            lengths[i..i + rep].fill(val);
            i += rep;
        }
        if lengths[256] == 0 {
            return Err(bad("no end-of-block code"));
        }
        Ok((
            Huffman::new(&lengths[..nlen])?,
            Huffman::new(&lengths[nlen..])?,
        ))
    }

    /// Decodes until at least `want` bytes are pending or the stream ends.
    fn fill(&mut self, want: usize) -> io::Result<()> {
        while self.out.len() - self.out_pos < want {
            let block = match self.in_block.take() {
                Some(b) => b,
                None => {
                    if self.last_block_done {
                        return Ok(());
                    }
                    let last = self.bits(1)? == 1;
                    let kind = self.bits(2)?;
                    if last {
                        self.last_block_done = true;
                    }
                    match kind {
                        0 => {
                            // Drop to a byte boundary, then LEN and NLEN.
                            let skip = self.bitcnt % 8;
                            self.bits(skip)?;
                            let len = self.bits(16)?;
                            let nlen = self.bits(16)?;
                            if len != !nlen & 0xffff {
                                return Err(bad("stored block length check failed"));
                            }
                            Block::Stored {
                                remaining: len as usize,
                            }
                        }
                        1 => {
                            let (lit, dist) = self.fixed_tables()?;
                            Block::Coded { lit, dist }
                        }
                        2 => {
                            let (lit, dist) = self.dynamic_tables()?;
                            Block::Coded { lit, dist }
                        }
                        _ => return Err(bad("invalid block type 3")),
                    }
                }
            };
            match block {
                Block::Stored { mut remaining } => {
                    while remaining > 0 && self.out.len() - self.out_pos < want {
                        let b = self.bits(8)? as u8;
                        self.put(b);
                        remaining -= 1;
                    }
                    if remaining > 0 {
                        self.in_block = Some(Block::Stored { remaining });
                    }
                }
                Block::Coded { lit, dist } => {
                    let mut ended = false;
                    while self.out.len() - self.out_pos < want {
                        let sym = self.decode(&lit)? as usize;
                        if sym < 256 {
                            self.put(sym as u8);
                            continue;
                        }
                        if sym == 256 {
                            ended = true;
                            break;
                        }
                        let k = sym - 257;
                        if k >= 29 {
                            return Err(bad("invalid length code"));
                        }
                        let len = if k == 28 && self.deflate64 {
                            3 + self.bits(16)? as usize
                        } else {
                            LEN_BASE[k] as usize + self.bits(LEN_EXTRA[k] as u32)? as usize
                        };
                        let dsym = self.decode(&dist)? as usize;
                        if dsym >= 32 || (!self.deflate64 && dsym >= 30) {
                            return Err(bad("invalid distance code"));
                        }
                        let d =
                            DIST_BASE[dsym] as usize + self.bits(DIST_EXTRA[dsym] as u32)? as usize;
                        if d as u64 > self.total || d > WINDOW {
                            return Err(bad("distance reaches before the start of the output"));
                        }
                        for _ in 0..len {
                            let b = self.window[(self.wpos + WINDOW - d) & MASK];
                            self.put(b);
                        }
                    }
                    if !ended {
                        self.in_block = Some(Block::Coded { lit, dist });
                    }
                }
            }
        }
        Ok(())
    }
}

impl<R: BufRead> Read for Inflater<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.out_pos == self.out.len() {
            self.out.clear();
            self.out_pos = 0;
            self.fill(1 << 16)?;
        }
        let n = buf.len().min(self.out.len() - self.out_pos);
        buf[..n].copy_from_slice(&self.out[self.out_pos..self.out_pos + n]);
        self.out_pos += n;
        Ok(n)
    }
}

/// Opens a zip member for reading whether it is stored, Deflate, or
/// Deflate64. The member's CRC-32 and size are checked when the reader
/// reaches its end, and a mismatch is an error. The reader stops with an
/// error as soon as the member holds more bytes than the archive declares,
/// so a damaged or hostile file cannot expand without limit.
pub fn open_zip_member<'a, R: Read + std::io::Seek>(
    zip: &'a mut zip::ZipArchive<R>,
    name: &str,
) -> io::Result<Box<dyn Read + 'a>> {
    let zerr = |e: zip::result::ZipError| io::Error::new(io::ErrorKind::InvalidData, e.to_string());
    // Raw access returns the compressed bytes whatever the method, so it
    // works for Deflate64 although the zip crate is built without it.
    use zip::CompressionMethod as M;
    let method = zip
        .by_name_raw(name.as_bytes())
        .map_err(zerr)?
        .compression();
    let f = zip.by_name_raw(name.as_bytes()).map_err(zerr)?;
    let crc = f.crc32();
    let size = f.size();
    let inner: Box<dyn Read + 'a> = if method == M::STORE {
        Box::new(f)
    } else if method == M::DEFLATE {
        Box::new(Inflater::new(
            io::BufReader::with_capacity(1 << 16, f),
            false,
        ))
    } else if method == M::DEFLATE64 {
        Box::new(Inflater::new(
            io::BufReader::with_capacity(1 << 16, f),
            true,
        ))
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "zip member {name} uses compression {method:?}, which this reader does not support"
            ),
        ));
    };
    Ok(Box::new(CrcCheck {
        inner,
        crc: flate2::Crc::new(),
        seen: 0,
        expect: crc,
        expect_size: size,
        name: name.to_string(),
    }))
}

struct CrcCheck<'a> {
    inner: Box<dyn Read + 'a>,
    crc: flate2::Crc,
    /// Bytes handed out so far; never more than `expect_size`.
    seen: u64,
    expect: u32,
    expect_size: u64,
    name: String,
}

impl Read for CrcCheck<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // Ask for at most one byte past the declared size: enough to see
        // that the member runs long, without handing any excess out.
        let left = self.expect_size - self.seen;
        let ask = usize::try_from(left.saturating_add(1))
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = self.inner.read(&mut buf[..ask])?;
        if n as u64 > left {
            return Err(bad(&format!(
                "zip member {} holds more than the {} bytes the archive declares for it",
                self.name, self.expect_size
            )));
        }
        if n == 0 {
            if self.seen != self.expect_size || self.crc.sum() != self.expect {
                return Err(bad(&format!(
                    "zip member {} decompressed to {} bytes with CRC-32 {:08x}; the archive says {} bytes, {:08x}",
                    self.name,
                    self.seen,
                    self.crc.sum(),
                    self.expect_size,
                    self.expect
                )));
            }
        } else {
            self.crc.update(&buf[..n]);
            self.seen += n as u64;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Repeatable test bytes: a linear congruential generator.
    fn lcg_bytes(n: usize, seed: u32, alphabet: &[u8]) -> Vec<u8> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                alphabet[((x >> 16) as usize) % alphabet.len()]
            })
            .collect()
    }

    fn inflate(data: &[u8], d64: bool) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        Inflater::new(data, d64).read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn plain_deflate_matches_flate2_at_every_level() {
        let mut text = Vec::new();
        for i in 0..4000 {
            text.extend_from_slice(
                format!("NCESSCH,{i:012},Grade {} ,{}\n", i % 13, i * 7).as_bytes(),
            );
        }
        let samples = [
            Vec::new(),
            b"a".to_vec(),
            text.clone(),
            lcg_bytes(70_000, 7, b"ab"),
            lcg_bytes(50_000, 9, &(0..=255).collect::<Vec<u8>>()),
            vec![b'z'; 100_000],
        ];
        for (si, s) in samples.iter().enumerate() {
            for level in [0, 1, 6, 9] {
                let mut e =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(level));
                e.write_all(s).unwrap();
                let z = e.finish().unwrap();
                assert_eq!(&inflate(&z, false).unwrap(), s, "sample {si} level {level}");
            }
        }
    }

    #[test]
    fn rejects_corrupt_streams() {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        e.write_all(&lcg_bytes(10_000, 3, b"abcdef")).unwrap();
        let z = e.finish().unwrap();
        // Truncated.
        assert!(inflate(&z[..z.len() / 2], false).is_err());
        // Block type 3.
        assert!(inflate(&[0x07], false).is_err());
        // Stored block with a bad length check.
        assert!(inflate(&[0x01, 0x05, 0x00, 0x00, 0x00], false).is_err());
    }

    /// A zip made by 7-Zip 26 with `7z a -tzip -mm=Deflate64` from the bytes
    /// [`d64_input`] builds. It uses distance code 30 (a distance of 33,049
    /// bytes, over 32 KiB), which plain Deflate cannot express. It does not
    /// use length code 285 or distance code 31: 7-Zip's encoder never writes
    /// a match longer than 257 bytes. Those two rules are covered by the
    /// hand-built streams in the tests below.
    const D64_ZIP_HEX: &str = include_str!("deflate64_vector.hex");

    /// 33,000 bytes over a two-letter alphabet, a short phrase, the 33,000
    /// bytes again (a match 33,000+ bytes back), then 70,000 `z` bytes.
    pub(crate) fn d64_input() -> Vec<u8> {
        let a = lcg_bytes(33_000, 2026, b"ab");
        let mut v = a.clone();
        v.extend_from_slice(b"-- the same block again, more than 32 KiB back --");
        v.extend_from_slice(&a);
        v.extend(std::iter::repeat_n(b'z', 70_000));
        v
    }

    fn unhex(s: &str) -> Vec<u8> {
        let h: Vec<u8> = s.bytes().filter(|b| b.is_ascii_hexdigit()).collect();
        h.chunks(2)
            .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn deflate64_zip_from_7zip_decodes_and_checks_crc() {
        let z = unhex(D64_ZIP_HEX);
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(z)).unwrap();
        let name = zip.name_for_index(0).unwrap().unwrap().to_string();
        assert_eq!(
            zip.by_name_raw(name.as_bytes()).unwrap().compression(),
            zip::CompressionMethod::DEFLATE64
        );
        let mut out = Vec::new();
        open_zip_member(&mut zip, &name)
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, d64_input());
        // The same stream read as plain Deflate fails or differs, so the
        // vector does exercise the Deflate64 rules.
        let raw_start = {
            let f = zip.by_name_raw(name.as_bytes()).unwrap();
            f.data_start().unwrap() as usize
        };
        let raw = unhex(D64_ZIP_HEX);
        let csize = zip.by_name_raw(name.as_bytes()).unwrap().compressed_size() as usize;
        let as_plain = inflate(&raw[raw_start..raw_start + csize], false);
        assert!(as_plain.map(|v| v != d64_input()).unwrap_or(true));
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut c = flate2::Crc::new();
        c.update(data);
        c.sum()
    }

    /// Appends `len` bytes copied from `dist` bytes back, one at a time, as
    /// a Deflate match does.
    fn copy_match(out: &mut Vec<u8>, len: usize, dist: usize) {
        for _ in 0..len {
            out.push(out[out.len() - dist]);
        }
    }

    /// Writes a Deflate stream bit by bit: values least significant bit
    /// first, Huffman codes most significant bit first (RFC 1951, 3.1.1).
    struct BitWriter {
        out: Vec<u8>,
        acc: u64,
        n: u32,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                acc: 0,
                n: 0,
            }
        }
        fn bits(&mut self, v: u32, n: u32) {
            self.acc |= (v as u64) << self.n;
            self.n += n;
            while self.n >= 8 {
                self.out.push(self.acc as u8);
                self.acc >>= 8;
                self.n -= 8;
            }
        }
        fn code(&mut self, code: u32, len: u32) {
            for i in (0..len).rev() {
                self.bits((code >> i) & 1, 1);
            }
        }
        fn align(&mut self) {
            if self.n > 0 {
                self.bits(0, 8 - self.n);
            }
        }
        fn stored(&mut self, data: &[u8], last: bool) {
            self.bits(last as u32, 1);
            self.bits(0, 2);
            self.align();
            self.bits(data.len() as u32, 16);
            self.bits(!(data.len() as u32) & 0xffff, 16);
            for &b in data {
                self.bits(b as u32, 8);
            }
        }
        /// A literal or length symbol in the fixed Huffman code (RFC 1951, 3.2.6).
        fn fixed(&mut self, sym: u32) {
            match sym {
                0..=143 => self.code(0x30 + sym, 8),
                144..=255 => self.code(0x190 + sym - 144, 9),
                256..=279 => self.code(sym - 256, 7),
                _ => self.code(0xC0 + sym - 280, 8),
            }
        }
        /// A distance in the fixed five-bit code, with Deflate64's codes 30 and 31.
        fn dist(&mut self, d: u32) {
            let c = (0..32).rev().find(|&c| DIST_BASE[c] <= d).unwrap();
            self.code(c as u32, 5);
            self.bits(d - DIST_BASE[c], DIST_EXTRA[c] as u32);
        }
        /// A match written with length symbol 285 and 16 extra bits.
        fn match285(&mut self, len: u32, d: u32) {
            self.fixed(285);
            self.bits(len - 3, 16);
            self.dist(d);
        }
        /// A match of length 10 (symbol 264, no extra bits).
        fn match10(&mut self, d: u32) {
            self.fixed(264);
            self.dist(d);
        }
        fn finish(mut self) -> Vec<u8> {
            self.align();
            self.out
        }
    }

    /// Length code 285 means 3 plus 16 extra bits in Deflate64 and a fixed
    /// 258 in Deflate. Both streams are hand-built with the fixed Huffman
    /// code, and 7-Zip 26 decodes each, wrapped in a zip as method 9, to the
    /// bytes and CRC-32 asserted here (checked 2026-11-15).
    #[test]
    fn deflate64_length_code_285_carries_16_extra_bits() {
        // 'a', then symbol 285 with extra bits 0 (length 3) at distance 1.
        let s1 = unhex("4b1c05000000");
        let mut w = BitWriter::new();
        w.bits(1, 1);
        w.bits(1, 2);
        w.fixed(b'a' as u32);
        w.match285(3, 1);
        w.fixed(256);
        assert_eq!(w.finish(), s1, "the writer reproduces the stored vector");
        assert_eq!(inflate(&s1, true).unwrap(), b"aaaa");
        // The same bits as plain Deflate: symbol 285 is length 258.
        assert_eq!(inflate(&s1, false).unwrap(), vec![b'a'; 259]);

        // 'a', 'b', then lengths 65,538 (the longest), 258, and 259.
        let s2 = unhex("4b4c1afdff87a3ff00601420000100");
        let out = inflate(&s2, true).unwrap();
        let mut want = b"ab".to_vec();
        copy_match(&mut want, 65_538, 2);
        copy_match(&mut want, 258, 1);
        copy_match(&mut want, 259, 3);
        assert_eq!(out.len(), 66_057);
        assert_eq!(crc32(&out), 0xf5aa_6bac, "CRC-32 that 7-Zip confirmed");
        assert_eq!(out, want);
    }

    /// Distance codes 30 and 31 reach back 32,769 to 65,536 bytes, the full
    /// 64 KiB window. 7-Zip 26 decodes this stream to the same 201,437
    /// bytes (CRC-32 ad2d5410, checked 2026-11-15).
    #[test]
    fn deflate64_distance_codes_30_and_31_span_the_64k_window() {
        let hist = lcg_bytes(70_000, 99, &(0..=255).collect::<Vec<u8>>());
        let mut w = BitWriter::new();
        let mut want = hist.clone();
        w.stored(&hist[..65_535], false);
        w.stored(&hist[65_535..], false);
        w.bits(1, 1);
        w.bits(1, 2);
        for d in [65_536u32, 49_153, 32_769, 49_152, 32_768] {
            w.match10(d);
            copy_match(&mut want, 10, d as usize);
        }
        for (len, d) in [(300u32, 65_536u32), (65_538, 65_536), (65_538, 65_535)] {
            w.match285(len, d);
            copy_match(&mut want, len as usize, d as usize);
        }
        w.fixed(b'!' as u32);
        want.push(b'!');
        w.match10(65_536);
        copy_match(&mut want, 10, 65_536);
        w.fixed(256);
        let stream = w.finish();
        let out = inflate(&stream, true).unwrap();
        assert_eq!(out.len(), 201_437);
        assert_eq!(crc32(&out), 0xad2d_5410, "CRC-32 that 7-Zip confirmed");
        assert_eq!(out, want);
        // Reading in small pieces crosses the 64 KiB refill at other places.
        let mut inf = Inflater::new(&stream[..], true);
        let mut pieces = Vec::new();
        let mut buf = [0u8; 7919];
        loop {
            let n = inf.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            pieces.extend_from_slice(&buf[..n]);
        }
        assert_eq!(pieces, want);
        // Plain Deflate has no distance code 30 or 31.
        assert!(inflate(&stream, false).is_err());
        // A distance one byte past what has been written is an error.
        let mut w = BitWriter::new();
        w.stored(&hist[..65_535], false);
        w.bits(1, 1);
        w.bits(1, 2);
        w.match10(65_536);
        w.fixed(256);
        let e = inflate(&w.finish(), true).unwrap_err();
        assert!(e.to_string().contains("before the start"), "{e}");
    }

    /// The 7-Zip vector with one field of its central directory entry
    /// (found by the `PK\x01\x02` signature) replaced.
    fn vector_with(field_offset: usize, value: u32) -> Vec<u8> {
        let mut z = unhex(D64_ZIP_HEX);
        let cd = z
            .windows(4)
            .rposition(|w| w == b"PK\x01\x02")
            .expect("central directory entry");
        z[cd + field_offset..cd + field_offset + 4].copy_from_slice(&value.to_le_bytes());
        z
    }

    /// Reads a member to its end or its first error. Returns the bytes
    /// handed out and the error, if any.
    fn read_member(zip_bytes: Vec<u8>) -> (usize, Option<io::Error>) {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).unwrap();
        let name = zip.name_for_index(0).unwrap().unwrap().to_string();
        let mut r = open_zip_member(&mut zip, &name).unwrap();
        let mut buf = [0u8; 4096];
        let mut total = 0;
        loop {
            match r.read(&mut buf) {
                Ok(0) => return (total, None),
                Ok(n) => total += n,
                Err(e) => return (total, Some(e)),
            }
        }
    }

    #[test]
    fn corrupted_members_are_rejected() {
        let n = d64_input().len();
        // Unchanged: every byte, no error. Offsets 16 and 24 of a central
        // directory entry are the CRC-32 and the uncompressed size.
        let good = unhex(D64_ZIP_HEX);
        let cd = good.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
        let crc = u32::from_le_bytes(good[cd + 16..cd + 20].try_into().unwrap());
        let size = u32::from_le_bytes(good[cd + 24..cd + 28].try_into().unwrap());
        assert_eq!(size as usize, n);
        assert_eq!(crc, crc32(&d64_input()));
        assert!(matches!(read_member(good), (got, None) if got == n));

        // A wrong CRC-32 is an error at the end of the member.
        let (got, e) = read_member(vector_with(16, crc ^ 1));
        let e = e.expect("a CRC-32 mismatch is an error");
        assert_eq!(got, n);
        assert!(e.to_string().contains("CRC-32"), "{e}");

        // A member that inflates to more than the archive declares stops at
        // the declared size: it never hands out the excess, so a small file
        // cannot be made to fill memory.
        let (got, e) = read_member(vector_with(24, size - 1000));
        let e = e.expect("more bytes than declared is an error");
        assert!(
            got <= n - 1000,
            "{got} bytes handed out, {} declared",
            n - 1000
        );
        assert!(e.to_string().contains("more than"), "{e}");

        // A member that ends short of its declared size is an error too.
        let (_, e) = read_member(vector_with(24, size + 1));
        assert!(
            e.expect("a short member is an error")
                .to_string()
                .contains("bytes")
        );

        // Damaged compressed data never reads as a clean member.
        let mut bad = unhex(D64_ZIP_HEX);
        let mid = bad.len() / 2;
        bad[mid] ^= 0x10;
        assert!(read_member(bad).1.is_some());
    }
}
