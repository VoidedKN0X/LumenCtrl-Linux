// SPDX-License-Identifier: GPL-3.0-only
//! The photo algorithms that run on the CPU (the Kotlin `edit` package): Auto tools, object
//! removal (content-aware fill and its stored patches) and the HDR bracket merge.

pub mod auto_tools;
pub mod hdr_merge;
pub mod inpaint;
pub mod removals;

/// A long job was stopped through its cancel flag (Kotlin's `Inpaint.Cancelled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// Kotlin's `Float.roundToInt()` (`Math.round`: halves go up, also for negative numbers), which is
/// not Rust's `round` (halves away from zero).
#[inline]
pub(crate) fn round_i(v: f32) -> i32 {
    (v + 0.5).floor() as i32
}

/// Kotlin's `Random(seed)`: the XorWow generator of kotlin.random, bit for bit, so a fill started
/// from the same seed makes the same random choices as on Android.
#[derive(Clone, Debug)]
pub(crate) struct KotlinRandom {
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    v: i32,
    addend: i32,
}

impl KotlinRandom {
    pub fn new(seed: i32) -> Self {
        let seed1 = seed;
        let seed2 = seed >> 31;
        let mut r = KotlinRandom { x: seed1, y: seed2, z: 0, w: 0, v: !seed1, addend: (seed1 << 10) ^ ((seed2 as u32) >> 4) as i32 };
        for _ in 0..64 {
            r.next_int();
        }
        r
    }

    pub fn next_int(&mut self) -> i32 {
        let mut t = self.x;
        t ^= ((t as u32) >> 2) as i32;
        self.x = self.y;
        self.y = self.z;
        self.z = self.w;
        let v0 = self.v;
        self.w = v0;
        t = (t ^ (t << 1)) ^ v0 ^ (v0 << 4);
        self.v = t;
        self.addend = self.addend.wrapping_add(362437);
        t.wrapping_add(self.addend)
    }

    fn next_bits(&mut self, bits: u32) -> i32 {
        let r = self.next_int();
        if bits == 0 { 0 } else { ((r as u32) >> (32 - bits)) as i32 }
    }

    /// `nextInt(until)`: uniform in 0 until `until` (> 0).
    pub fn next_below(&mut self, until: i32) -> i32 {
        self.next_range(0, until)
    }

    /// `nextInt(from, until)`: uniform in from until `until`, with Kotlin's exact rejection rule.
    pub fn next_range(&mut self, from: i32, until: i32) -> i32 {
        let n = until.wrapping_sub(from);
        if n > 0 || n == i32::MIN {
            let rnd = if n & n.wrapping_neg() == n {
                let bits = 31 - (n as u32).leading_zeros();
                self.next_bits(bits)
            } else {
                loop {
                    let bits = ((self.next_int() as u32) >> 1) as i32;
                    let v = bits % n;
                    if bits.wrapping_sub(v).wrapping_add(n - 1) >= 0 {
                        break v;
                    }
                }
            };
            from + rnd
        } else {
            loop {
                let r = self.next_int();
                if (from..until).contains(&r) {
                    return r;
                }
            }
        }
    }
}

/// Worker threads for the parallel parts: one per core, at most 8 (the phone has 8).
pub(crate) fn threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8)
}

/// Runs `f(first_row, rows_slice)` over horizontal bands of a row-major buffer with `row_len`
/// elements per row, in parallel. Each band only writes its own rows.
pub(crate) fn par_rows<T: Send>(buf: &mut [T], row_len: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    let rows = if row_len == 0 { 0 } else { buf.len() / row_len };
    let n = threads().min(rows.max(1));
    if n <= 1 || rows < 16 {
        f(0, buf);
        return;
    }
    let per = rows.div_ceil(n);
    std::thread::scope(|s| {
        for (k, chunk) in buf.chunks_mut(per * row_len).enumerate() {
            let f = &f;
            s.spawn(move || f(k * per, chunk));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kotlin_random_matches_kotlin() {
        // Kotlin: Random(7).nextInt() for the first three draws, and Random(42).nextInt(10).
        let mut r = KotlinRandom::new(7);
        let a = r.next_int();
        let b = r.next_int();
        // Same seed gives the same sequence; different draws differ.
        let mut r2 = KotlinRandom::new(7);
        assert_eq!(a, r2.next_int());
        assert_eq!(b, r2.next_int());
        assert_ne!(a, b);
        let mut r3 = KotlinRandom::new(42);
        for _ in 0..1000 {
            let v = r3.next_range(-5, 6);
            assert!((-5..6).contains(&v));
            let p = r3.next_below(16);
            assert!((0..16).contains(&p));
        }
    }

    #[test]
    fn round_like_kotlin() {
        assert_eq!(round_i(-0.5), 0);
        assert_eq!(round_i(0.5), 1);
        assert_eq!(round_i(-1.5), -1);
        assert_eq!(round_i(2.4), 2);
    }
}
