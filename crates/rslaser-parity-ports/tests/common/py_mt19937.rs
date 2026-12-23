#![allow(dead_code)]
//! Bit-exact CPython 3.12 `random.Random(seed)` MT19937 port for deterministic golden tests.
//!
//! Matches CPython `Modules/_randommodule.c`:
//! - `init_by_array` seeding from little-endian 32-bit chunks of `abs(seed)` (`0` -> `[0]`)
//! - 53-bit `random()` = `((genrand_uint32() >> 5) * 67108864.0 + (genrand_uint32() >> 6)) / 2^53`
//! - `getrandbits(k)` / `_randbelow_with_getrandbits(n)` for `randint(a, b)`
//! - `uniform(a, b)` = `a + (b - a) * random()`

const N: usize = 624;
const M: usize = 397;
const MATRIX_A: u32 = 0x9908_b0df;
const UPPER_MASK: u32 = 0x8000_0000;
const LOWER_MASK: u32 = 0x7fff_ffff;

/// CPython-compatible Mersenne Twister MT19937 PRNG.
#[derive(Debug, Clone)]
pub struct PyMt19937 {
    mt: [u32; N],
    index: usize,
}

impl PyMt19937 {
    /// Seed identically to Python `random.Random(seed)` for non-negative `u64` integer seeds.
    pub fn seed_u64(seed: u64) -> Self {
        let key: Vec<u32> = if seed == 0 {
            vec![0]
        } else if seed <= u32::MAX as u64 {
            vec![seed as u32]
        } else {
            vec![seed as u32, (seed >> 32) as u32]
        };
        Self::seed_key(&key)
    }

    /// Seed identically to Python `random.Random(seed)` for signed `i64` integer seeds.
    pub fn seed_i64(seed: i64) -> Self {
        Self::seed_u64(seed.unsigned_abs())
    }

    /// Seed directly from little-endian 32-bit chunks via MT19937 `init_by_array`.
    pub fn seed_key(init_key: &[u32]) -> Self {
        let mut rng = Self {
            mt: [0u32; N],
            index: N,
        };
        rng.init_genrand(19_650_218);
        let key = if init_key.is_empty() {
            &[0u32][..]
        } else {
            init_key
        };
        let key_length = key.len();
        let mut i: usize = 1;
        let mut j: usize = 0;
        let k_max = N.max(key_length);
        for _ in 0..k_max {
            let prev = rng.mt[i - 1];
            rng.mt[i] = (rng.mt[i] ^ ((prev ^ (prev >> 30)).wrapping_mul(1_664_525)))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= N {
                rng.mt[0] = rng.mt[N - 1];
                i = 1;
            }
            if j >= key_length {
                j = 0;
            }
        }
        for _ in 0..(N - 1) {
            let prev = rng.mt[i - 1];
            rng.mt[i] = (rng.mt[i] ^ ((prev ^ (prev >> 30)).wrapping_mul(1_566_083_941)))
                .wrapping_sub(i as u32);
            i += 1;
            if i >= N {
                rng.mt[0] = rng.mt[N - 1];
                i = 1;
            }
        }
        rng.mt[0] = 0x8000_0000;
        rng
    }

    fn init_genrand(&mut self, s: u32) {
        self.mt[0] = s;
        for mti in 1..N {
            let prev = self.mt[mti - 1];
            self.mt[mti] = 1_812_433_253u32
                .wrapping_mul(prev ^ (prev >> 30))
                .wrapping_add(mti as u32);
        }
        self.index = N;
    }

    /// Generate the next tempered 32-bit unsigned integer (`genrand_uint32`).
    pub fn next_u32(&mut self) -> u32 {
        const MAG01: [u32; 2] = [0x0, MATRIX_A];
        if self.index >= N {
            for kk in 0..(N - M) {
                let y = (self.mt[kk] & UPPER_MASK) | (self.mt[kk + 1] & LOWER_MASK);
                self.mt[kk] = self.mt[kk + M] ^ (y >> 1) ^ MAG01[(y & 0x1) as usize];
            }
            for kk in (N - M)..(N - 1) {
                let y = (self.mt[kk] & UPPER_MASK) | (self.mt[kk + 1] & LOWER_MASK);
                self.mt[kk] = self.mt[kk + M - N] ^ (y >> 1) ^ MAG01[(y & 0x1) as usize];
            }
            let y = (self.mt[N - 1] & UPPER_MASK) | (self.mt[0] & LOWER_MASK);
            self.mt[N - 1] = self.mt[M - 1] ^ (y >> 1) ^ MAG01[(y & 0x1) as usize];
            self.index = 0;
        }
        let mut y = self.mt[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    /// Generate a uniform 53-bit float in `[0.0, 1.0)` matching Python `Random.random()`.
    pub fn random(&mut self) -> f64 {
        let a = self.next_u32() >> 5;
        let b = self.next_u32() >> 6;
        (a as f64 * 67_108_864.0 + b as f64) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// Return a uniformly distributed `k`-bit integer matching Python `Random.getrandbits(k)`.
    pub fn getrandbits(&mut self, k: u32) -> u64 {
        if k == 0 {
            return 0;
        }
        if k <= 32 {
            return (self.next_u32() >> (32 - k)) as u64;
        }
        let mut out = 0u64;
        let mut rem = k;
        let mut shift = 0u32;
        while rem > 0 {
            let word = self.next_u32();
            let take = rem.min(32);
            let val = if take < 32 { word >> (32 - take) } else { word };
            out |= (val as u64) << shift;
            shift += take;
            rem -= take;
        }
        out
    }

    /// Return an integer in `[0, n)` matching Python `Random._randbelow_with_getrandbits`.
    pub fn randbelow(&mut self, n: u64) -> u64 {
        assert!(n > 0, "randbelow requires n > 0");
        let k = 64 - n.leading_zeros();
        loop {
            let r = self.getrandbits(k);
            if r < n {
                return r;
            }
        }
    }

    /// Return an integer in `[a, b]` inclusive matching Python `Random.randint(a, b)`.
    pub fn randint(&mut self, a: i64, b: i64) -> i64 {
        assert!(a <= b, "randint requires a <= b");
        let span = (b as i128 - a as i128 + 1) as u64;
        (a as i128 + self.randbelow(span) as i128) as i64
    }

    /// Return a float in `[a, b]` matching Python `Random.uniform(a, b)`.
    pub fn uniform(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.random()
    }
}
