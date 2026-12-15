//! The MT19937 Mersenne Twister, as NumPy 2.2.6 runs it under `RandomState`.
//!
//! Derived from the reference C code `mt19937ar.c` (2002/1/26) and from
//! NumPy's copy of it in `numpy/random/src/mt19937/mt19937.c` and `mt19937.h`
//! at tag v2.2.6. The original notice follows; the license text is in
//! `licenses/MT19937-BSD-3-Clause.txt` and NumPy's in `licenses/NumPy-BSD-3-Clause.txt`.
//! The 53-bit double construction in [`Mt19937::next_f64`] uses constants by
//! Isaku Wada, credited in NumPy's `numpy/random/src/mt19937/LICENSE.md`
//! (`licenses/NumPy-random-mt19937-notice.txt`), Copyright (c) 2003-2005
//! Jean-Sebastien Roy.
//!
//! ```text
//! A C-program for MT19937, with initialization improved 2002/1/26.
//! Coded by Takuji Nishimura and Makoto Matsumoto.
//!
//! Copyright (C) 1997 - 2002, Makoto Matsumoto and Takuji Nishimura,
//! All rights reserved.
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions
//! are met:
//!
//!   1. Redistributions of source code must retain the above copyright
//!      notice, this list of conditions and the following disclaimer.
//!
//!   2. Redistributions in binary form must reproduce the above copyright
//!      notice, this list of conditions and the following disclaimer in the
//!      documentation and/or other materials provided with the distribution.
//!
//!   3. The names of its contributors may not be used to endorse or promote
//!      products derived from this software without specific prior written
//!      permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
//! "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
//! LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
//! A PARTICULAR PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE COPYRIGHT OWNER OR
//! CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
//! EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
//! PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
//! PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
//! LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
//! NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
//! SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//! ```

/// Number of 32-bit words in the state.
pub const N: usize = 624;
const M: usize = 397;
const MATRIX_A: u32 = 0x9908_b0df;
const UPPER_MASK: u32 = 0x8000_0000;
const LOWER_MASK: u32 = 0x7fff_ffff;

/// MT19937 state: 624 words and the position of the next word to temper.
#[derive(Clone)]
pub struct Mt19937 {
    key: [u32; N],
    pos: usize,
}

impl std::fmt::Debug for Mt19937 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mt19937")
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

impl Mt19937 {
    /// A generator seeded with one integer (`init_genrand`).
    pub fn new(seed: u32) -> Self {
        let mut mt = Mt19937 {
            key: [0; N],
            pos: N,
        };
        mt.init_genrand(seed);
        mt
    }

    /// A generator seeded with an array of integers (`init_by_array`).
    ///
    /// # Panics
    /// If `init_key` is empty. The reference C code reads past the end of an
    /// empty key, and NumPy rejects it with "Seed must be non-empty".
    pub fn from_array(init_key: &[u32]) -> Self {
        let mut mt = Mt19937 {
            key: [0; N],
            pos: N,
        };
        mt.init_by_array(init_key);
        mt
    }

    /// Reseed with one integer. NumPy's `mt19937_seed` (`mt19937.c:4-14`)
    /// writes the same words as the reference `init_genrand`.
    pub fn init_genrand(&mut self, seed: u32) {
        self.key[0] = seed;
        for i in 1..N {
            let prev = self.key[i - 1];
            self.key[i] = 1_812_433_253_u32
                .wrapping_mul(prev ^ (prev >> 30))
                .wrapping_add(i as u32);
        }
        self.pos = N;
    }

    /// Reseed with an array of integers (`mt19937.c:44-81`).
    ///
    /// # Panics
    /// If `init_key` is empty.
    pub fn init_by_array(&mut self, init_key: &[u32]) {
        assert!(!init_key.is_empty(), "Seed must be non-empty");
        let key_length = init_key.len();
        self.init_genrand(19_650_218);
        let mt = &mut self.key;
        let mut i = 1usize;
        let mut j = 0usize;
        let mut k = N.max(key_length);
        while k > 0 {
            let prev = mt[i - 1];
            mt[i] = (mt[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1_664_525))
                .wrapping_add(init_key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= N {
                mt[0] = mt[N - 1];
                i = 1;
            }
            if j >= key_length {
                j = 0;
            }
            k -= 1;
        }
        k = N - 1;
        while k > 0 {
            let prev = mt[i - 1];
            mt[i] =
                (mt[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1_566_083_941)).wrapping_sub(i as u32);
            i += 1;
            if i >= N {
                mt[0] = mt[N - 1];
                i = 1;
            }
            k -= 1;
        }
        mt[0] = 0x8000_0000;
        // init_genrand left pos at N, so the first draw regenerates the block.
        self.pos = N;
    }

    /// Regenerate all 624 words (`mt19937_gen`, `mt19937.c:83-101`).
    fn generate(&mut self) {
        let key = &mut self.key;
        let mag = |y: u32| (y >> 1) ^ ((y & 1).wrapping_neg() & MATRIX_A);
        for i in 0..N - M {
            let y = (key[i] & UPPER_MASK) | (key[i + 1] & LOWER_MASK);
            key[i] = key[i + M] ^ mag(y);
        }
        for i in N - M..N - 1 {
            let y = (key[i] & UPPER_MASK) | (key[i + 1] & LOWER_MASK);
            key[i] = key[i + M - N] ^ mag(y);
        }
        let y = (key[N - 1] & UPPER_MASK) | (key[0] & LOWER_MASK);
        key[N - 1] = key[M - 1] ^ mag(y);
        self.pos = 0;
    }

    /// Next tempered 32-bit output (`genrand_int32`, `mt19937_next` in `mt19937.h:29-44`).
    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        if self.pos == N {
            self.generate();
        }
        let mut y = self.key[self.pos];
        self.pos += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    /// Next double in [0, 1) with 53 random bits (`mt19937_next_double`,
    /// `mt19937.h:56-59`): `((a >> 5) * 2^26 + (b >> 6)) / 2^53`, with `a`
    /// drawn before `b`. Every step is exact in f64, so the result is too.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        let a = f64::from(self.next_u32() >> 5);
        let b = f64::from(self.next_u32() >> 6);
        (a * 67_108_864.0 + b) / 9_007_199_254_740_992.0
    }

    /// Advance the stream by `n` words without tempering them. Equivalent to
    /// calling [`next_u32`](Self::next_u32) `n` times and discarding the results.
    pub fn skip_u32(&mut self, mut n: u64) {
        while n > 0 {
            if self.pos == N {
                self.generate();
            }
            let room = (N - self.pos) as u64;
            let take = room.min(n);
            self.pos += take as usize;
            n -= take;
        }
    }

    /// The 624 state words, in NumPy's `get_state()['state']['key']` order.
    pub fn key(&self) -> &[u32; N] {
        &self.key
    }

    /// Position of the next word, as NumPy's `get_state()['state']['pos']`.
    pub fn pos(&self) -> usize {
        self.pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_seed_10000th_output() {
        // C++11 [rand.predef]: the 10000th output of mt19937 seeded with the
        // default 5489 is 4123659995.
        let mut mt = Mt19937::new(5489);
        let mut last = 0;
        for _ in 0..10_000 {
            last = mt.next_u32();
        }
        assert_eq!(last, 4_123_659_995);
    }

    #[test]
    fn skip_matches_drawing() {
        for n in [0u64, 1, 623, 624, 625, 1247, 1248, 5000] {
            let mut a = Mt19937::new(12345);
            let mut b = Mt19937::new(12345);
            for _ in 0..n {
                a.next_u32();
            }
            b.skip_u32(n);
            assert_eq!(a.next_u32(), b.next_u32(), "skip {n}");
            assert_eq!(a.pos(), b.pos());
        }
    }

    #[test]
    #[should_panic(expected = "Seed must be non-empty")]
    fn empty_array_seed_panics() {
        Mt19937::from_array(&[]);
    }
}
