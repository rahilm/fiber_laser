//! MSVC 10 CRT `srand`/`rand` linear congruential generator used by `CADModule` ordering.

/// State of MSVCR100 `rand()` (`state = state * 214013 + 2531011; (state >> 16) & 0x7FFF`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsvcRand {
    state: u32,
}

impl MsvcRand {
    /// Seed the generator with a 32-bit unsigned seed.
    pub const fn new(seed: u32) -> Self {
        Self { state: seed }
    }

    /// Return the current internal 32-bit state.
    pub const fn state(&self) -> u32 {
        self.state
    }

    /// Advance the LCG and return the next 15-bit pseudo-random integer in `0..=32767`.
    #[inline]
    pub fn rand(&mut self) -> i32 {
        self.state = self.state.wrapping_mul(214_013).wrapping_add(2_531_011);
        ((self.state >> 16) & 0x7FFF) as i32
    }
}
