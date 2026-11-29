//! Mathematically exact Q6_K `output.weight` argmax via bit-plane splitting
//! and Cauchy-Schwarz branch-and-bound pruning.
//!
//! Every Q6_K weight `q6 in 0..63` is split losslessly into:
//! - Plane A (4-bit MSB `q_hi = q6 >> 2`, 94.2 MB): streamed across all tiles.
//! - Plane B (2-bit LSB `q_lo = q6 & 3`, 41.3 MB): accessed ONLY for tiles whose
//!   exact Cauchy-Schwarz upper bound `approx + ||e4||_2 * ||x_q8||_2 >= best_exact`
//!   (~0.25% of rows!).
//!
//! Algebraic identity: `q6 - 32 = (4 * q_hi - 30.5) + (q_lo - 1.5)`.
//! Because `|true_q6(r) - approx_4bit(r)| <= ||e4_r||_2 * ||x_q8||_2` holds for
//! every row `r` and every activation `x`, the true argmax can NEVER be pruned.
use crate::gguf::{Gguf, Tensor};
use crate::packed::{self, Isa, W};
use crate::pool::Pool;
use crate::quant::{Q8, f16, unpack_q6_block};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

const BLOCKS: usize = 6; // 1536 / 256
const TB_HI: usize = 1168; // 16 (d f16) + 128 (scales i8) + 1024 (4-bit MSB q_hi)
const TB_LO: usize = 512; // 16 * 32 (2-bit LSB q_lo)
const TILE_HI_BYTES: usize = BLOCKS * TB_HI; // 7008 bytes / 8 rows
const TILE_LO_BYTES: usize = BLOCKS * TB_LO; // 3072 bytes / 8 rows
const SLACK: f32 = 1e-2; // FP32 rounding safety margin for Cauchy-Schwarz bound

pub(crate) struct ExactOutputHead {
    n: usize,
    m: usize,
    hi: Vec<u8>,       // (m / 8) * TILE_HI_BYTES (~94.2 MB)
    lo: Vec<u8>,       // (m / 8) * TILE_LO_BYTES (~41.3 MB)
    e4_norm: Vec<f32>, // m (~430 KB, L2-resident exact residual L2 norms)
    hint_tiles: [AtomicUsize; 4],
}

impl ExactOutputHead {
    pub(crate) fn build(pool: &Pool, g: &Gguf, t: &Tensor) -> Option<Self> {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2")
            && t.ty == 14
            && t.dims.len() == 2
            && t.dims[0] == BLOCKS * 256
            && t.dims[1] % W == 0
        {
            let n = t.dims[0];
            let m = t.dims[1];
            let n_tiles = m / W;
            let raw = g.data(t);
            let mut hi = vec![0u8; n_tiles * TILE_HI_BYTES];
            let mut lo = vec![0u8; n_tiles * TILE_LO_BYTES];
            let mut e4_norm = vec![0.0f32; m];

            let hi_addr = hi.as_mut_ptr() as usize;
            let lo_addr = lo.as_mut_ptr() as usize;
            let norm_addr = e4_norm.as_mut_ptr() as usize;
            let nth = pool.num_threads().min(n_tiles).max(1);

            pool.dispatch(nth, |ith, nth| {
                let t_start = ith * n_tiles / nth;
                let t_end = (ith + 1) * n_tiles / nth;
                let hi_ptr = hi_addr as *mut u8;
                let lo_ptr = lo_addr as *mut u8;
                let norm_ptr = norm_addr as *mut f32;
                let mut q_scratch = [0u8; 256];

                for tile in t_start..t_end {
                    let tile_hi = unsafe {
                        std::slice::from_raw_parts_mut(
                            hi_ptr.add(tile * TILE_HI_BYTES),
                            TILE_HI_BYTES,
                        )
                    };
                    let tile_lo = unsafe {
                        std::slice::from_raw_parts_mut(
                            lo_ptr.add(tile * TILE_LO_BYTES),
                            TILE_LO_BYTES,
                        )
                    };
                    let mut sq = [0.0f64; W];
                    for b in 0..BLOCKS {
                        let bh = &mut tile_hi[b * TB_HI..(b + 1) * TB_HI];
                        let bl = &mut tile_lo[b * TB_LO..(b + 1) * TB_LO];
                        for r in 0..W {
                            let row = tile * W + r;
                            let off = (row * BLOCKS + b) * 210;
                            let raw_blk = &raw[off..off + 210];
                            bh[r * 2..r * 2 + 2].copy_from_slice(&raw_blk[208..210]);
                            let d = f16(u16::from_le_bytes([raw_blk[208], raw_blk[209]])) as f64;
                            for g in 0..16 {
                                bh[16 + g * 8 + r] = raw_blk[192 + g];
                            }
                            unpack_q6_block(raw_blk, &mut q_scratch);
                            for g in 0..16 {
                                let sc = d * (raw_blk[192 + g] as i8 as f64);
                                let qg = &q_scratch[g * 16..g * 16 + 16];
                                let gh_base = 144 + g * 64 + r * 4;
                                let gl_base = g * 32 + r * 4;
                                let mut g_sq = 0.0f64;
                                for c in 0..4 {
                                    let v0 = qg[c];
                                    let v1 = qg[4 + c];
                                    let v2 = qg[8 + c];
                                    let v3 = qg[12 + c];
                                    let h0 = v0 >> 2;
                                    let h1 = v1 >> 2;
                                    let h2 = v2 >> 2;
                                    let h3 = v3 >> 2;
                                    let l0 = v0 & 3;
                                    let l1 = v1 & 3;
                                    let l2 = v2 & 3;
                                    let l3 = v3 & 3;
                                    bh[gh_base + c] = h0 | (h1 << 4);
                                    bh[gh_base + 32 + c] = h2 | (h3 << 4);
                                    bl[gl_base + c] = l0 | (l1 << 2) | (l2 << 4) | (l3 << 6);
                                    let e0 = l0 as f64 - 1.5;
                                    let e1 = l1 as f64 - 1.5;
                                    let e2 = l2 as f64 - 1.5;
                                    let e3 = l3 as f64 - 1.5;
                                    g_sq += e0 * e0 + e1 * e1 + e2 * e2 + e3 * e3;
                                }
                                sq[r] += sc * sc * g_sq;
                            }
                        }
                    }
                    for r in 0..W {
                        // Round up slightly so the Cauchy-Schwarz bound is strictly conservative.
                        unsafe {
                            *norm_ptr.add(tile * W + r) = (sq[r].sqrt() * 1.0001) as f32;
                        }
                    }
                }
            });

            return Some(Self {
                n,
                m,
                hi,
                lo,
                e4_norm,
                hint_tiles: [
                    AtomicUsize::new(0),
                    AtomicUsize::new(1),
                    AtomicUsize::new(2),
                    AtomicUsize::new(3),
                ],
            });
        }
        let _ = (pool, g, t);
        None
    }

    /// Mathematically exact argmax over all `m` Q6_K rows.
    /// Returns `None` only if any evaluated logit is non-finite.
    pub(crate) fn exact_argmax(&self, pool: &Pool, x: &[f32]) -> Option<u32> {
        debug_assert_eq!(x.len(), self.n);
        let mut q = [Q8::default(); BLOCKS];
        let mut x_sq = 0.0f64;
        for b in 0..BLOCKS {
            Q8::quantize_into(&x[b * 256..(b + 1) * 256], &mut q[b]);
            let mut q_sq = 0i64;
            for &v in &q[b].q {
                let vi = v as i64;
                q_sq += vi * vi;
            }
            let d = q[b].d as f64;
            x_sq += d * d * (q_sq as f64);
        }
        let xnorm_q8 = (x_sq.sqrt() * 1.0001) as f32;
        let isa = packed::select_isa();
        let n_tiles = self.m / W;
        let nth = pool.decode_threads().min(n_tiles).min(256).max(1);

        // Warm-start global_best from recent winning tiles (exact Q6_K, <2us)
        // so Cauchy-Schwarz pruning is tight from tile 0 across all threads.
        let mut init_scores = [0.0f32; W];
        let mut init_best = f32::NEG_INFINITY;
        for h in &self.hint_tiles {
            let tile = h.load(Ordering::Relaxed) % n_tiles;
            exact_score_1tile(
                isa,
                &self.hi[tile * TILE_HI_BYTES..(tile + 1) * TILE_HI_BYTES],
                &self.lo[tile * TILE_LO_BYTES..(tile + 1) * TILE_LO_BYTES],
                &q,
                &mut init_scores,
            );
            for &s in &init_scores {
                if !s.is_finite() {
                    return None;
                }
                if s > init_best {
                    init_best = s;
                }
            }
        }
        let global_best = AtomicU32::new(init_best.to_bits());
        let non_finite = AtomicBool::new(false);
        let winner_scores: [AtomicU64; 256] =
            std::array::from_fn(|_| AtomicU64::new(f32::NEG_INFINITY.to_bits() as u64));
        let winner_ids: [AtomicU64; 256] =
            std::array::from_fn(|_| AtomicU64::new(u32::MAX as u64));

        pool.dispatch(nth, |ith, nth| {
            let n_pairs = n_tiles / 2;
            let t_start = (ith * n_pairs / nth) * 2;
            let t_end = if ith + 1 == nth {
                n_tiles
            } else {
                ((ith + 1) * n_pairs / nth) * 2
            };
            if t_start >= t_end {
                return;
            }
            let (best_score, best_id, bad) = match isa {
                #[cfg(target_arch = "x86_64")]
                Isa::Avx512Vnni => unsafe {
                    scan_argmax_vnni(
                        &self.hi,
                        &self.lo,
                        &self.e4_norm,
                        &q,
                        xnorm_q8,
                        t_start,
                        t_end,
                        &global_best,
                    )
                },
                #[cfg(target_arch = "x86_64")]
                Isa::AvxVnniFma => unsafe {
                    scan_argmax_avxvnni(
                        &self.hi,
                        &self.lo,
                        &self.e4_norm,
                        &q,
                        xnorm_q8,
                        t_start,
                        t_end,
                        &global_best,
                    )
                },
                #[cfg(target_arch = "x86_64")]
                Isa::Avx2Fma => unsafe {
                    scan_argmax_fma(
                        &self.hi,
                        &self.lo,
                        &self.e4_norm,
                        &q,
                        xnorm_q8,
                        t_start,
                        t_end,
                        &global_best,
                    )
                },
                _ => scan_argmax_fallback(
                    isa,
                    &self.hi,
                    &self.lo,
                    &self.e4_norm,
                    &q,
                    xnorm_q8,
                    t_start,
                    t_end,
                    &global_best,
                ),
            };
            if bad {
                non_finite.store(true, Ordering::Relaxed);
            }
            winner_scores[ith].store(best_score.to_bits() as u64, Ordering::Relaxed);
            winner_ids[ith].store(best_id as u64, Ordering::Relaxed);
        });

        if non_finite.load(Ordering::Relaxed) {
            return None;
        }
        let mut best_score = f32::NEG_INFINITY;
        let mut best_id = u32::MAX;
        for ith in 0..nth {
            let s = f32::from_bits(winner_scores[ith].load(Ordering::Relaxed) as u32);
            let id = winner_ids[ith].load(Ordering::Relaxed) as u32;
            if s > best_score || (s == best_score && id < best_id) {
                best_score = s;
                best_id = id;
            }
        }
        if best_id < self.m as u32 {
            let win_tile = (best_id as usize) / W;
            let prev0 = self.hint_tiles[0].load(Ordering::Relaxed);
            if prev0 != win_tile {
                let prev1 = self.hint_tiles[1].load(Ordering::Relaxed);
                let prev2 = self.hint_tiles[2].load(Ordering::Relaxed);
                self.hint_tiles[3].store(prev2, Ordering::Relaxed);
                self.hint_tiles[2].store(prev1, Ordering::Relaxed);
                self.hint_tiles[1].store(prev0, Ordering::Relaxed);
                self.hint_tiles[0].store(win_tile, Ordering::Relaxed);
            }
            Some(best_id)
        } else {
            None
        }
    }

    /// Compute full exact Q6_K logits for `tokens` inputs (used when `Session::logits()`
    /// is requested or on rare UTF-8 validation fallback).
    pub(crate) fn multiply_full(
        &self,
        pool: &Pool,
        x: &[f32],
        out: &mut [f32],
        tokens: usize,
        q_buf: &mut Vec<Q8>,
    ) {
        let total = tokens * BLOCKS;
        assert_eq!(x.len(), tokens * self.n);
        assert_eq!(out.len(), tokens * self.m);
        if q_buf.len() < total {
            q_buf.resize(total, Q8::default());
        }
        let q_slice = &mut q_buf[..total];
        Q8::quantize_slice(pool, x, q_slice);
        let isa = packed::select_isa();
        let n_tiles = self.m / W;
        let out_addr = out.as_mut_ptr() as usize;
        let q: &[Q8] = q_slice;
        let m = self.m;
        let nth = if tokens == 1 {
            pool.decode_threads()
        } else {
            pool.num_threads()
        }
        .min(n_tiles)
        .max(1);
        pool.dispatch(nth, |ith, nth| {
            let t_start = ith * n_tiles / nth;
            let t_end = (ith + 1) * n_tiles / nth;
            let out_ptr = out_addr as *mut f32;
            let mut tmp = [0.0f32; W];
            for tile in t_start..t_end {
                let th = &self.hi[tile * TILE_HI_BYTES..(tile + 1) * TILE_HI_BYTES];
                let tl = &self.lo[tile * TILE_LO_BYTES..(tile + 1) * TILE_LO_BYTES];
                for tok in 0..tokens {
                    exact_score_1tile(isa, th, tl, &q[tok * BLOCKS..(tok + 1) * BLOCKS], &mut tmp);
                    unsafe {
                        std::ptr::copy_nonoverlapping(tmp.as_ptr(), out_ptr.add(tok * m + tile * W), W);
                    }
                }
            }
        });
    }
}

#[inline(always)]
fn publish_global_best(global_best: &AtomicU32, val: f32) {
    let mut cur = global_best.load(Ordering::Relaxed);
    while val > f32::from_bits(cur) {
        match global_best.compare_exchange_weak(
            cur,
            val.to_bits(),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(next) => cur = next,
        }
    }
}

#[inline]
fn exact_score_1tile(isa: Isa, th: &[u8], tl: &[u8], q: &[Q8], out: &mut [f32; W]) {
    match isa {
        #[cfg(target_arch = "x86_64")]
        Isa::Avx512Vnni => unsafe { exact_1tile_vnni(th, tl, q, out) },
        #[cfg(target_arch = "x86_64")]
        Isa::AvxVnniFma => unsafe { exact_1tile_avxvnni(th, tl, q, out) },
        #[cfg(target_arch = "x86_64")]
        Isa::Avx2Fma => unsafe { exact_1tile_fma(th, tl, q, out) },
        _ => exact_1tile_scalar(th, tl, q, out),
    }
}

fn exact_1tile_scalar(th: &[u8], tl: &[u8], q: &[Q8], out: &mut [f32; W]) {
    let mut acc = [0.0f32; W];
    for b in 0..BLOCKS {
        let bh = &th[b * TB_HI..(b + 1) * TB_HI];
        let bl = &tl[b * TB_LO..(b + 1) * TB_LO];
        let x = &q[b];
        for r in 0..W {
            let d = f16(u16::from_le_bytes([bh[r * 2], bh[r * 2 + 1]]));
            let mut sum = 0i32;
            for g in 0..16 {
                let gh = 144 + g * 64 + r * 4;
                let gl = g * 32 + r * 4;
                let mut dot = x.neg32_sums[g];
                for c in 0..4 {
                    let h01 = bh[gh + c];
                    let h23 = bh[gh + 32 + c];
                    let l0123 = bl[gl + c];
                    let v0 = ((h01 & 0x0F) << 2) | (l0123 & 3);
                    let v1 = ((h01 >> 4) << 2) | ((l0123 >> 2) & 3);
                    let v2 = ((h23 & 0x0F) << 2) | ((l0123 >> 4) & 3);
                    let v3 = ((h23 >> 4) << 2) | ((l0123 >> 6) & 3);
                    let xi = g * 16 + c;
                    dot += v0 as i32 * x.q[xi] as i32
                        + v1 as i32 * x.q[xi + 4] as i32
                        + v2 as i32 * x.q[xi + 8] as i32
                        + v3 as i32 * x.q[xi + 12] as i32;
                }
                sum += dot * (bh[16 + g * 8 + r] as i8 as i32);
            }
            acc[r] += d * x.d * sum as f32;
        }
    }
    *out = acc;
}

fn scan_argmax_fallback(
    isa: Isa,
    hi: &[u8],
    lo: &[u8],
    _e4_norm: &[f32],
    q: &[Q8; BLOCKS],
    _xnorm_q8: f32,
    t_start: usize,
    t_end: usize,
    _global_best: &AtomicU32,
) -> (f32, u32, bool) {
    let mut best_score = f32::NEG_INFINITY;
    let mut best_id = u32::MAX;
    let mut tmp = [0.0f32; W];
    for t in t_start..t_end {
        exact_score_1tile(
            isa,
            &hi[t * TILE_HI_BYTES..(t + 1) * TILE_HI_BYTES],
            &lo[t * TILE_LO_BYTES..(t + 1) * TILE_LO_BYTES],
            q,
            &mut tmp,
        );
        for (r, &s) in tmp.iter().enumerate() {
            if !s.is_finite() {
                return (best_score, best_id, true);
            }
            let id = (t * W + r) as u32;
            if s > best_score || (s == best_score && id < best_id) {
                best_score = s;
                best_id = id;
            }
        }
    }
    (best_score, best_id, false)
}

#[cfg(target_arch = "x86_64")]
macro_rules! def_exact_split_vnni {
    (
        $exact1_fn:ident,
        $scan_fn:ident,
        $features:literal,
        $dpbusd:ident
    ) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $features)]
        unsafe fn $exact1_fn(th: &[u8], tl: &[u8], q: &[Q8], out: &mut [f32; W]) {
            use std::arch::x86_64::*;
            unsafe {
                let mask_hi = _mm256_set1_epi8(0x3C); // (0..15) << 2
                let mask_lo = _mm256_set1_epi8(0x03);
                let mut acc = _mm256_setzero_ps();
                for b in 0..BLOCKS {
                    let bh = th.as_ptr().add(b * TB_HI);
                    let bl = tl.as_ptr().add(b * TB_LO);
                    let x = &q[b];
                    let mut sum = _mm256_setzero_si256();
                    for g in 0..16 {
                        let xp = x.q.as_ptr().add(g * 16);
                        let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                        let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                        let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                        let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));
                        let ph = bh.add(144 + g * 64);
                        let h01 = _mm256_loadu_si256(ph.cast());
                        let h23 = _mm256_loadu_si256(ph.add(32).cast());
                        let l = _mm256_loadu_si256(bl.add(g * 32).cast());
                        let q0 = _mm256_or_si256(
                            _mm256_and_si256(_mm256_slli_epi16::<2>(h01), mask_hi),
                            _mm256_and_si256(l, mask_lo),
                        );
                        let q1 = _mm256_or_si256(
                            _mm256_and_si256(_mm256_srli_epi16::<2>(h01), mask_hi),
                            _mm256_and_si256(_mm256_srli_epi16::<2>(l), mask_lo),
                        );
                        let q2 = _mm256_or_si256(
                            _mm256_and_si256(_mm256_slli_epi16::<2>(h23), mask_hi),
                            _mm256_and_si256(_mm256_srli_epi16::<4>(l), mask_lo),
                        );
                        let q3 = _mm256_or_si256(
                            _mm256_and_si256(_mm256_srli_epi16::<2>(h23), mask_hi),
                            _mm256_and_si256(_mm256_srli_epi16::<6>(l), mask_lo),
                        );
                        let mut d_a = $dpbusd(_mm256_set1_epi32(x.neg32_sums[g]), q0, a0);
                        let mut d_b = $dpbusd(_mm256_setzero_si256(), q1, a1);
                        d_a = $dpbusd(d_a, q2, a2);
                        d_b = $dpbusd(d_b, q3, a3);
                        let dot = _mm256_add_epi32(d_a, d_b);
                        let sc = _mm256_cvtepi8_epi32(_mm_loadl_epi64(bh.add(16 + g * 8).cast()));
                        sum = _mm256_add_epi32(sum, _mm256_mullo_epi32(dot, sc));
                    }
                    let d = _mm256_cvtph_ps(_mm_loadu_si128(bh.cast()));
                    acc = _mm256_fmadd_ps(
                        _mm256_cvtepi32_ps(sum),
                        _mm256_mul_ps(d, _mm256_set1_ps(x.d)),
                        acc,
                    );
                }
                _mm256_storeu_ps(out.as_mut_ptr(), acc);
            }
        }

        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $features)]
        unsafe fn $scan_fn(
            hi: &[u8],
            lo: &[u8],
            e4_norm: &[f32],
            q: &[Q8; BLOCKS],
            xnorm_q8: f32,
            t_start: usize,
            t_end: usize,
            global_best: &AtomicU32,
        ) -> (f32, u32, bool) {
            use std::arch::x86_64::*;
            unsafe {
                let mask4 = _mm256_set1_epi8(0x0F);
                let v_xnorm = _mm256_set1_ps(xnorm_q8);
                let mut best_score = f32::NEG_INFINITY;
                let mut best_id = u32::MAX;
                let mut thresh = f32::from_bits(global_best.load(Ordering::Relaxed)) - SLACK;
                let mut v_thresh = _mm256_set1_ps(thresh);
                let mut exact_tmp = [0.0f32; W];

                let mut verify_tile = |tile: usize, best_score: &mut f32, best_id: &mut u32, thresh: &mut f32, v_thresh: &mut __m256| -> bool {
                    $exact1_fn(
                        &hi[tile * TILE_HI_BYTES..(tile + 1) * TILE_HI_BYTES],
                        &lo[tile * TILE_LO_BYTES..(tile + 1) * TILE_LO_BYTES],
                        q,
                        &mut exact_tmp,
                    );
                    let mut improved = false;
                    for (r, &s) in exact_tmp.iter().enumerate() {
                        if !s.is_finite() {
                            return true;
                        }
                        let id = (tile * W + r) as u32;
                        if s > *best_score || (s == *best_score && id < *best_id) {
                            *best_score = s;
                            *best_id = id;
                            improved = true;
                        }
                    }
                    if improved {
                        publish_global_best(global_best, *best_score);
                        let g = f32::from_bits(global_best.load(Ordering::Relaxed));
                        if g - SLACK > *thresh {
                            *thresh = g - SLACK;
                            *v_thresh = _mm256_set1_ps(*thresh);
                        }
                    }
                    false
                };

                let mut t = t_start;
                let mut refresh = 0usize;
                while t + 1 < t_end {
                    if refresh == 8 {
                        refresh = 0;
                        let g = f32::from_bits(global_best.load(Ordering::Relaxed));
                        if g - SLACK > thresh {
                            thresh = g - SLACK;
                            v_thresh = _mm256_set1_ps(thresh);
                        }
                    }
                    refresh += 1;

                    let h0_base = hi.as_ptr().add(t * TILE_HI_BYTES);
                    let h1_base = hi.as_ptr().add((t + 1) * TILE_HI_BYTES);
                    if t + 3 < t_end {
                        _mm_prefetch::<_MM_HINT_T0>(hi.as_ptr().add((t + 2) * TILE_HI_BYTES).cast());
                        _mm_prefetch::<_MM_HINT_T0>(hi.as_ptr().add((t + 3) * TILE_HI_BYTES).cast());
                    }
                    let mut acc0 = _mm256_setzero_ps();
                    let mut acc1 = _mm256_setzero_ps();
                    let v61 = _mm256_set1_epi32(61);
                    let zero = _mm256_setzero_si256();
                    for b in 0..BLOCKS {
                        let w0 = h0_base.add(b * TB_HI);
                        let w1 = h1_base.add(b * TB_HI);
                        if b + 1 < BLOCKS {
                            _mm_prefetch::<_MM_HINT_T0>(w0.add(TB_HI).cast());
                            _mm_prefetch::<_MM_HINT_T0>(w0.add(TB_HI + 512).cast());
                            _mm_prefetch::<_MM_HINT_T0>(w1.add(TB_HI).cast());
                            _mm_prefetch::<_MM_HINT_T0>(w1.add(TB_HI + 512).cast());
                        } else if t + 3 < t_end {
                            let n0 = hi.as_ptr().add((t + 2) * TILE_HI_BYTES);
                            let n1 = hi.as_ptr().add((t + 3) * TILE_HI_BYTES);
                            _mm_prefetch::<_MM_HINT_T0>(n0.cast());
                            _mm_prefetch::<_MM_HINT_T0>(n0.add(512).cast());
                            _mm_prefetch::<_MM_HINT_T0>(n1.cast());
                            _mm_prefetch::<_MM_HINT_T0>(n1.add(512).cast());
                        }
                        let x = &q[b];
                        let mut sum_d0 = _mm256_setzero_si256();
                        let mut sum_d1 = _mm256_setzero_si256();
                        for g in 0..16 {
                            let xp = x.q.as_ptr().add(g * 16);
                            let p0 = w0.add(144 + g * 64);
                            let p1 = w1.add(144 + g * 64);

                            let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                            let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                            let h01_0 = _mm256_loadu_si256(p0.cast());
                            let mut d0a = $dpbusd(zero, _mm256_and_si256(h01_0, mask4), a0);
                            let mut d0b = $dpbusd(zero, _mm256_and_si256(_mm256_srli_epi16::<4>(h01_0), mask4), a1);
                            let h01_1 = _mm256_loadu_si256(p1.cast());
                            let mut d1a = $dpbusd(zero, _mm256_and_si256(h01_1, mask4), a0);
                            let mut d1b = $dpbusd(zero, _mm256_and_si256(_mm256_srli_epi16::<4>(h01_1), mask4), a1);

                            let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                            let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));
                            let h23_0 = _mm256_loadu_si256(p0.add(32).cast());
                            d0a = $dpbusd(d0a, _mm256_and_si256(h23_0, mask4), a2);
                            d0b = $dpbusd(d0b, _mm256_and_si256(_mm256_srli_epi16::<4>(h23_0), mask4), a3);
                            let h23_1 = _mm256_loadu_si256(p1.add(32).cast());
                            d1a = $dpbusd(d1a, _mm256_and_si256(h23_1, mask4), a2);
                            d1b = $dpbusd(d1b, _mm256_and_si256(_mm256_srli_epi16::<4>(h23_1), mask4), a3);

                            let sc0 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w0.add(16 + g * 8).cast()));
                            let sc1 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w1.add(16 + g * 8).cast()));
                            sum_d0 = _mm256_add_epi32(sum_d0, _mm256_mullo_epi32(_mm256_add_epi32(d0a, d0b), sc0));
                            sum_d1 = _mm256_add_epi32(sum_d1, _mm256_mullo_epi32(_mm256_add_epi32(d1a, d1b), sc1));
                        }
                        // Compute sum_g(sc[g] * x.sums[g]) over L1-hot scale table via 8 vpmaddwd
                        // using vpmovsxbw on interleaved i8 scale pairs (3x fewer instructions).
                        let mut sum_s0 = _mm256_setzero_si256();
                        let mut sum_s1 = _mm256_setzero_si256();
                        for p in 0..8 {
                            let xs_pair = _mm256_set1_epi32(x.sums16_pair[p]);
                            let b0_0 = _mm_loadl_epi64(w0.add(16 + p * 16).cast());
                            let b0_1 = _mm_loadl_epi64(w0.add(16 + p * 16 + 8).cast());
                            let s0_pair = _mm256_cvtepi8_epi16(_mm_unpacklo_epi8(b0_0, b0_1));
                            sum_s0 = _mm256_add_epi32(sum_s0, _mm256_madd_epi16(s0_pair, xs_pair));

                            let b1_0 = _mm_loadl_epi64(w1.add(16 + p * 16).cast());
                            let b1_1 = _mm_loadl_epi64(w1.add(16 + p * 16 + 8).cast());
                            let s1_pair = _mm256_cvtepi8_epi16(_mm_unpacklo_epi8(b1_0, b1_1));
                            sum_s1 = _mm256_add_epi32(sum_s1, _mm256_madd_epi16(s1_pair, xs_pair));
                        }
                        let sum0 = _mm256_sub_epi32(_mm256_slli_epi32::<3>(sum_d0), _mm256_mullo_epi32(sum_s0, v61));
                        let sum1 = _mm256_sub_epi32(_mm256_slli_epi32::<3>(sum_d1), _mm256_mullo_epi32(sum_s1, v61));
                        let half_xd = _mm256_set1_ps(0.5 * x.d);
                        let d0 = _mm256_cvtph_ps(_mm_loadu_si128(w0.cast()));
                        let d1 = _mm256_cvtph_ps(_mm_loadu_si128(w1.cast()));
                        acc0 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(sum0), _mm256_mul_ps(d0, half_xd), acc0);
                        acc1 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(sum1), _mm256_mul_ps(d1, half_xd), acc1);
                    }
                    let e0 = _mm256_loadu_ps(e4_norm.as_ptr().add(t * W));
                    let e1 = _mm256_loadu_ps(e4_norm.as_ptr().add((t + 1) * W));
                    let ub0 = _mm256_fmadd_ps(e0, v_xnorm, acc0);
                    let ub1 = _mm256_fmadd_ps(e1, v_xnorm, acc1);
                    // Use _CMP_NLT_UQ (unordered or >=) so NaN always triggers exact check!
                    if _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_NLT_UQ>(ub0, v_thresh)) != 0 {
                        if verify_tile(t, &mut best_score, &mut best_id, &mut thresh, &mut v_thresh) {
                            return (best_score, best_id, true);
                        }
                    }
                    if _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_NLT_UQ>(ub1, v_thresh)) != 0 {
                        if verify_tile(t + 1, &mut best_score, &mut best_id, &mut thresh, &mut v_thresh) {
                            return (best_score, best_id, true);
                        }
                    }
                    t += 2;
                }
                if t < t_end {
                    if verify_tile(t, &mut best_score, &mut best_id, &mut thresh, &mut v_thresh) {
                        return (best_score, best_id, true);
                    }
                }
                (best_score, best_id, false)
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
def_exact_split_vnni!(
    exact_1tile_avxvnni,
    scan_argmax_avxvnni,
    "avx2,fma,f16c,avxvnni",
    _mm256_dpbusd_avx_epi32
);

#[cfg(target_arch = "x86_64")]
def_exact_split_vnni!(
    exact_1tile_vnni,
    scan_argmax_vnni,
    "avx2,fma,f16c,avx512vnni,avx512vl",
    _mm256_dpbusd_epi32
);

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn exact_1tile_fma(th: &[u8], tl: &[u8], q: &[Q8], out: &mut [f32; W]) {
    use std::arch::x86_64::*;
    unsafe {
        let mask_hi = _mm256_set1_epi8(0x3C);
        let mask_lo = _mm256_set1_epi8(0x03);
        let ones = _mm256_set1_epi16(1);
        let mut acc = _mm256_setzero_ps();
        for b in 0..BLOCKS {
            let bh = th.as_ptr().add(b * TB_HI);
            let bl = tl.as_ptr().add(b * TB_LO);
            let x = &q[b];
            let mut sum = _mm256_setzero_si256();
            for g in 0..16 {
                let xp = x.q.as_ptr().add(g * 16);
                let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));
                let ph = bh.add(144 + g * 64);
                let h01 = _mm256_loadu_si256(ph.cast());
                let h23 = _mm256_loadu_si256(ph.add(32).cast());
                let l = _mm256_loadu_si256(bl.add(g * 32).cast());
                let q0 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_slli_epi16::<2>(h01), mask_hi),
                    _mm256_and_si256(l, mask_lo),
                );
                let q1 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<2>(h01), mask_hi),
                    _mm256_and_si256(_mm256_srli_epi16::<2>(l), mask_lo),
                );
                let q2 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_slli_epi16::<2>(h23), mask_hi),
                    _mm256_and_si256(_mm256_srli_epi16::<4>(l), mask_lo),
                );
                let q3 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<2>(h23), mask_hi),
                    _mm256_and_si256(_mm256_srli_epi16::<6>(l), mask_lo),
                );
                let p01 = _mm256_add_epi16(_mm256_maddubs_epi16(q0, a0), _mm256_maddubs_epi16(q1, a1));
                let p23 = _mm256_add_epi16(_mm256_maddubs_epi16(q2, a2), _mm256_maddubs_epi16(q3, a3));
                let dot = _mm256_add_epi32(
                    _mm256_add_epi32(_mm256_madd_epi16(p01, ones), _mm256_madd_epi16(p23, ones)),
                    _mm256_set1_epi32(x.neg32_sums[g]),
                );
                let sc = _mm256_cvtepi8_epi32(_mm_loadl_epi64(bh.add(16 + g * 8).cast()));
                sum = _mm256_add_epi32(sum, _mm256_mullo_epi32(dot, sc));
            }
            let d = _mm256_cvtph_ps(_mm_loadu_si128(bh.cast()));
            acc = _mm256_fmadd_ps(
                _mm256_cvtepi32_ps(sum),
                _mm256_mul_ps(d, _mm256_set1_ps(x.d)),
                acc,
            );
        }
        _mm256_storeu_ps(out.as_mut_ptr(), acc);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn scan_argmax_fma(
    hi: &[u8],
    lo: &[u8],
    e4_norm: &[f32],
    q: &[Q8; BLOCKS],
    xnorm_q8: f32,
    t_start: usize,
    t_end: usize,
    global_best: &AtomicU32,
) -> (f32, u32, bool) {
    use std::arch::x86_64::*;
    unsafe {
        let mask4 = _mm256_set1_epi8(0x0F);
        let ones = _mm256_set1_epi16(1);
        let v_xnorm = _mm256_set1_ps(xnorm_q8);
        let mut best_score = f32::NEG_INFINITY;
        let mut best_id = u32::MAX;
        let mut thresh = f32::from_bits(global_best.load(Ordering::Relaxed)) - SLACK;
        let mut v_thresh = _mm256_set1_ps(thresh);
        let mut exact_tmp = [0.0f32; W];

        let mut verify_tile = |tile: usize, best_score: &mut f32, best_id: &mut u32, thresh: &mut f32, v_thresh: &mut __m256| -> bool {
            exact_1tile_fma(
                &hi[tile * TILE_HI_BYTES..(tile + 1) * TILE_HI_BYTES],
                &lo[tile * TILE_LO_BYTES..(tile + 1) * TILE_LO_BYTES],
                q,
                &mut exact_tmp,
            );
            let mut improved = false;
            for (r, &s) in exact_tmp.iter().enumerate() {
                if !s.is_finite() {
                    return true;
                }
                let id = (tile * W + r) as u32;
                if s > *best_score || (s == *best_score && id < *best_id) {
                    *best_score = s;
                    *best_id = id;
                    improved = true;
                }
            }
            if improved {
                publish_global_best(global_best, *best_score);
                let g = f32::from_bits(global_best.load(Ordering::Relaxed));
                if g - SLACK > *thresh {
                    *thresh = g - SLACK;
                    *v_thresh = _mm256_set1_ps(*thresh);
                }
            }
            false
        };

        let mut t = t_start;
        let mut refresh = 0usize;
        while t + 1 < t_end {
            if refresh == 8 {
                refresh = 0;
                let g = f32::from_bits(global_best.load(Ordering::Relaxed));
                if g - SLACK > thresh {
                    thresh = g - SLACK;
                    v_thresh = _mm256_set1_ps(thresh);
                }
            }
            refresh += 1;

            let h0_base = hi.as_ptr().add(t * TILE_HI_BYTES);
            let h1_base = hi.as_ptr().add((t + 1) * TILE_HI_BYTES);
            let mut acc0 = _mm256_setzero_ps();
            let mut acc1 = _mm256_setzero_ps();
            for b in 0..BLOCKS {
                let w0 = h0_base.add(b * TB_HI);
                let w1 = h1_base.add(b * TB_HI);
                let x = &q[b];
                let mut sum0 = _mm256_setzero_si256();
                let mut sum1 = _mm256_setzero_si256();
                for g in 0..16 {
                    let xp = x.q.as_ptr().add(g * 16);
                    let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                    let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                    let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                    let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));
                    let n61 = _mm256_set1_epi32(x.neg61_sums[g]);

                    // 4 * maddubs(0..15, -128..127) has max |sum| = 15360 <= 32767 (zero i16 overflow!).
                    let p0 = w0.add(144 + g * 64);
                    let h01_0 = _mm256_loadu_si256(p0.cast());
                    let h23_0 = _mm256_loadu_si256(p0.add(32).cast());
                    let s0 = _mm256_add_epi16(
                        _mm256_add_epi16(
                            _mm256_maddubs_epi16(_mm256_and_si256(h01_0, mask4), a0),
                            _mm256_maddubs_epi16(_mm256_and_si256(_mm256_srli_epi16::<4>(h01_0), mask4), a1),
                        ),
                        _mm256_add_epi16(
                            _mm256_maddubs_epi16(_mm256_and_si256(h23_0, mask4), a2),
                            _mm256_maddubs_epi16(_mm256_and_si256(_mm256_srli_epi16::<4>(h23_0), mask4), a3),
                        ),
                    );
                    let term0 = _mm256_add_epi32(_mm256_slli_epi32::<3>(_mm256_madd_epi16(s0, ones)), n61);
                    let sc0 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w0.add(16 + g * 8).cast()));
                    sum0 = _mm256_add_epi32(sum0, _mm256_mullo_epi32(term0, sc0));

                    let p1 = w1.add(144 + g * 64);
                    let h01_1 = _mm256_loadu_si256(p1.cast());
                    let h23_1 = _mm256_loadu_si256(p1.add(32).cast());
                    let s1 = _mm256_add_epi16(
                        _mm256_add_epi16(
                            _mm256_maddubs_epi16(_mm256_and_si256(h01_1, mask4), a0),
                            _mm256_maddubs_epi16(_mm256_and_si256(_mm256_srli_epi16::<4>(h01_1), mask4), a1),
                        ),
                        _mm256_add_epi16(
                            _mm256_maddubs_epi16(_mm256_and_si256(h23_1, mask4), a2),
                            _mm256_maddubs_epi16(_mm256_and_si256(_mm256_srli_epi16::<4>(h23_1), mask4), a3),
                        ),
                    );
                    let term1 = _mm256_add_epi32(_mm256_slli_epi32::<3>(_mm256_madd_epi16(s1, ones)), n61);
                    let sc1 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w1.add(16 + g * 8).cast()));
                    sum1 = _mm256_add_epi32(sum1, _mm256_mullo_epi32(term1, sc1));
                }
                let half_xd = _mm256_set1_ps(0.5 * x.d);
                let d0 = _mm256_cvtph_ps(_mm_loadu_si128(w0.cast()));
                let d1 = _mm256_cvtph_ps(_mm_loadu_si128(w1.cast()));
                acc0 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(sum0), _mm256_mul_ps(d0, half_xd), acc0);
                acc1 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(sum1), _mm256_mul_ps(d1, half_xd), acc1);
            }
            let e0 = _mm256_loadu_ps(e4_norm.as_ptr().add(t * W));
            let e1 = _mm256_loadu_ps(e4_norm.as_ptr().add((t + 1) * W));
            let ub0 = _mm256_fmadd_ps(e0, v_xnorm, acc0);
            let ub1 = _mm256_fmadd_ps(e1, v_xnorm, acc1);
            if _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_NLT_UQ>(ub0, v_thresh)) != 0 {
                if verify_tile(t, &mut best_score, &mut best_id, &mut thresh, &mut v_thresh) {
                    return (best_score, best_id, true);
                }
            }
            if _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_NLT_UQ>(ub1, v_thresh)) != 0 {
                if verify_tile(t + 1, &mut best_score, &mut best_id, &mut thresh, &mut v_thresh) {
                    return (best_score, best_id, true);
                }
            }
            t += 2;
        }
        if t < t_end {
            if verify_tile(t, &mut best_score, &mut best_id, &mut thresh, &mut v_thresh) {
                return (best_score, best_id, true);
            }
        }
        (best_score, best_id, false)
    }
}
