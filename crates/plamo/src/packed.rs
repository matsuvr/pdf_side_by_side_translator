//! Model-specialized runtime packing and SIMD GEMV/GEMM kernels for official
//! Q4_K (type 12) and Q6_K (type 14) GGUF weights.
//!
//! All weights keep their exact official GGUF quantized values and bit widths
//! with ZERO storage bloat vs the raw GGUF file:
//! - Q4_K: 8-row superblock tiles, 1152 B/tile (144 B/row = 18 cache lines).
//! - Q6_K: 8-row compact 6-bit tiles, 1680 B/tile (210 B/row).
//!
//! Dispatches across the unified P-core pinned spin-barrier `Pool` using
//! AVX-512 VNNI (256-bit), AVX-VNNI + FMA + F16C, AVX2 + FMA + F16C, AVX2, or scalar.
use crate::gguf::{Gguf, Tensor};
use crate::pool::Pool;
use crate::quant::{Q8, f16, sm, unpack_q6_block};

pub(crate) const W: usize = 8;
pub(crate) const TB4: usize = 1152; // 16 (d f16) + 16 (dmin f16) + 96 (packed 6-bit s/m) + 1024 (qs)
pub(crate) const TB6: usize = 1680; // 16 (d f16) + 128 (scales i8) + 16 * 96 (ql01, ql23, qh)

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Isa {
    #[cfg(target_arch = "x86_64")]
    Avx512Vnni,
    #[cfg(target_arch = "x86_64")]
    AvxVnniFma,
    #[cfg(target_arch = "x86_64")]
    Avx2Fma,
    #[cfg(target_arch = "x86_64")]
    Avx2,
    Scalar,
}

#[inline]
pub(crate) fn select_isa() -> Isa {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            let fma_f16c =
                std::is_x86_feature_detected!("fma") && std::is_x86_feature_detected!("f16c");
            if !cfg!(feature = "force-avx2")
                && fma_f16c
                && std::is_x86_feature_detected!("avx512vnni")
                && std::is_x86_feature_detected!("avx512vl")
            {
                return Isa::Avx512Vnni;
            }
            if !cfg!(feature = "force-avx2") && fma_f16c && std::is_x86_feature_detected!("avxvnni")
            {
                return Isa::AvxVnniFma;
            }
            if fma_f16c {
                return Isa::Avx2Fma;
            }
            return Isa::Avx2;
        }
    }
    Isa::Scalar
}

pub struct PackedMatrix {
    pub(crate) n: usize,
    pub(crate) m: usize,
    pub(crate) data: Vec<u8>,
    pub(crate) ty: u32,
}

#[inline(always)]
pub(crate) fn pack_q4_row_into_tile(raw_blk: &[u8], tile_blk: &mut [u8], r: usize) {
    // Copy raw f16 d and dmin directly (zero f16 decoding at startup).
    tile_blk[r * 2..r * 2 + 2].copy_from_slice(&raw_blk[0..2]);
    tile_blk[16 + r * 2..16 + r * 2 + 2].copy_from_slice(&raw_blk[2..4]);
    // Transpose the 12 raw packed 6-bit scale/min bytes across the 8 rows.
    let sc = &raw_blk[4..16];
    for j in 0..12 {
        tile_blk[32 + j * 8 + r] = sc[j];
    }
    // Transpose 128 qs bytes in 4-byte quads across the 8 rows.
    let qs = &raw_blk[16..144];
    for k in 0..32 {
        let dst_off = 128 + k * 32 + r * 4;
        tile_blk[dst_off..dst_off + 4].copy_from_slice(&qs[k * 4..k * 4 + 4]);
    }
}

#[inline(always)]
pub(crate) fn pack_q6_row_into_tile(
    raw_blk: &[u8],
    tile_blk: &mut [u8],
    r: usize,
    q_scratch: &mut [u8; 256],
) -> f32 {
    // Copy raw f16 d directly.
    tile_blk[r * 2..r * 2 + 2].copy_from_slice(&raw_blk[208..210]);
    for g in 0..16 {
        tile_blk[16 + g * 8 + r] = raw_blk[192 + g];
    }
    unpack_q6_block(raw_blk, q_scratch);
    for g in 0..16 {
        let g_base = 144 + g * 96 + r * 4;
        let qg = &q_scratch[g * 16..g * 16 + 16];
        for c in 0..4 {
            let v0 = qg[c];
            let v1 = qg[4 + c];
            let v2 = qg[8 + c];
            let v3 = qg[12 + c];
            tile_blk[g_base + c] = (v0 & 0x0F) | ((v1 & 0x0F) << 4);
            tile_blk[g_base + 32 + c] = (v2 & 0x0F) | ((v3 & 0x0F) << 4);
            tile_blk[g_base + 64 + c] =
                ((v0 >> 4) << 4) | ((v1 >> 4) << 6) | ((v2 >> 4) << 2) | (v3 >> 4);
        }
    }
    f16(u16::from_le_bytes([raw_blk[208], raw_blk[209]]))
}

impl PackedMatrix {
    pub(crate) fn build(pool: &Pool, g: &Gguf, t: &Tensor) -> Option<Self> {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2")
            && [12, 14].contains(&t.ty)
            && t.dims.len() == 2
            && t.dims[1] % W == 0
        {
            let n = t.dims[0];
            let m = t.dims[1];
            let bs = n / 256;
            let n_tiles = m / W;
            let tb = if t.ty == 12 { TB4 } else { TB6 };
            let raw_bs = if t.ty == 12 { 144 } else { 210 };
            let tile_bytes = bs * tb;
            let raw = g.data(t);
            let mut packed = vec![0u8; n_tiles * tile_bytes];
            let dst_addr = packed.as_mut_ptr() as usize;
            let nth = pool.num_threads().min(n_tiles).max(1);
            let ty = t.ty;

            pool.dispatch(nth, |ith, nth| {
                let t_start = ith * n_tiles / nth;
                let t_end = (ith + 1) * n_tiles / nth;
                let dst_ptr = dst_addr as *mut u8;
                let mut q_scratch = [0u8; 256];
                for tile in t_start..t_end {
                    let tile_dst = unsafe {
                        std::slice::from_raw_parts_mut(dst_ptr.add(tile * tile_bytes), tile_bytes)
                    };
                    for block in 0..bs {
                        let d = &mut tile_dst[block * tb..(block + 1) * tb];
                        for r in 0..W {
                            let off = ((tile * W + r) * bs + block) * raw_bs;
                            let b = &raw[off..off + raw_bs];
                            if ty == 12 {
                                pack_q4_row_into_tile(b, d, r);
                            } else {
                                pack_q6_row_into_tile(b, d, r, &mut q_scratch);
                            }
                        }
                    }
                }
            });

            return Some(Self {
                n,
                m,
                data: packed,
                ty,
            });
        }
        let _ = (pool, g, t);
        None
    }

    pub(crate) fn multiply(
        &self,
        pool: &Pool,
        x: &[f32],
        out: &mut [f32],
        tokens: usize,
        q_buf: &mut Vec<Q8>,
    ) {
        let blocks = self.n / 256;
        let total_blocks = tokens * blocks;
        assert_eq!(x.len(), tokens * self.n);
        assert_eq!(out.len(), tokens * self.m);

        if q_buf.len() < total_blocks {
            q_buf.resize(total_blocks, Q8::default());
        }
        let q_slice = &mut q_buf[..total_blocks];
        Q8::quantize_slice(pool, x, q_slice);

        let isa = select_isa();
        let n_tiles = self.m / W;
        let tb = if self.ty == 12 { TB4 } else { TB6 };
        let tile_bytes = blocks * tb;
        let data = &self.data;
        let out_addr = out.as_mut_ptr() as usize;
        let q: &[Q8] = q_slice;
        let ty = self.ty;
        let m = self.m;

        if tokens == 1 {
            let nth = pool.decode_threads().min(n_tiles).max(1);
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
                let out_ptr = out_addr as *mut f32;
                if ty == 12 {
                    match isa {
                        #[cfg(target_arch = "x86_64")]
                        Isa::Avx512Vnni => unsafe {
                            q4_decode_range_vnni(data, q, blocks, tile_bytes, t_start, t_end, out_ptr);
                        },
                        #[cfg(target_arch = "x86_64")]
                        Isa::AvxVnniFma => unsafe {
                            q4_decode_range_avxvnni(data, q, blocks, tile_bytes, t_start, t_end, out_ptr);
                        },
                        #[cfg(target_arch = "x86_64")]
                        Isa::Avx2Fma => unsafe {
                            q4_decode_range_fma(data, q, blocks, tile_bytes, t_start, t_end, out_ptr);
                        },
                        #[cfg(target_arch = "x86_64")]
                        Isa::Avx2 => unsafe {
                            q4_decode_range_avx2(data, q, blocks, tile_bytes, t_start, t_end, out_ptr);
                        },
                        Isa::Scalar => {
                            q4_scalar_range(data, q, blocks, tile_bytes, t_start, t_end, out_ptr, m, 1);
                        }
                    }
                } else {
                    match isa {
                        #[cfg(target_arch = "x86_64")]
                        Isa::Avx512Vnni => unsafe {
                            q6_decode_range_vnni(data, q, blocks, tile_bytes, t_start, t_end, out_ptr);
                        },
                        #[cfg(target_arch = "x86_64")]
                        Isa::AvxVnniFma => unsafe {
                            q6_decode_range_avxvnni(data, q, blocks, tile_bytes, t_start, t_end, out_ptr);
                        },
                        #[cfg(target_arch = "x86_64")]
                        Isa::Avx2Fma => unsafe {
                            q6_decode_range_fma(data, q, blocks, tile_bytes, t_start, t_end, out_ptr);
                        },
                        #[cfg(target_arch = "x86_64")]
                        Isa::Avx2 => unsafe {
                            q6_decode_range_avx2(data, q, blocks, tile_bytes, t_start, t_end, out_ptr);
                        },
                        Isa::Scalar => {
                            q6_scalar_range(data, q, blocks, tile_bytes, t_start, t_end, out_ptr, m, 1);
                        }
                    }
                }
            });
            return;
        }

        let nth = pool.num_threads().min(n_tiles).max(1);
        pool.dispatch(nth, |ith, nth| {
            let t_start = ith * n_tiles / nth;
            let t_end = (ith + 1) * n_tiles / nth;
            if t_start >= t_end {
                return;
            }
            let out_ptr = out_addr as *mut f32;
            if ty == 12 {
                match isa {
                    #[cfg(target_arch = "x86_64")]
                    Isa::Avx512Vnni => unsafe {
                        for t in t_start..t_end {
                            let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
                            q4_many_vnni(tile, q, blocks, out_ptr.add(t * W), m, tokens);
                        }
                    },
                    #[cfg(target_arch = "x86_64")]
                    Isa::AvxVnniFma => unsafe {
                        for t in t_start..t_end {
                            let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
                            q4_many_avxvnni(tile, q, blocks, out_ptr.add(t * W), m, tokens);
                        }
                    },
                    #[cfg(target_arch = "x86_64")]
                    Isa::Avx2Fma => unsafe {
                        for t in t_start..t_end {
                            let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
                            q4_many_fma(tile, q, blocks, out_ptr.add(t * W), m, tokens);
                        }
                    },
                    #[cfg(target_arch = "x86_64")]
                    Isa::Avx2 => unsafe {
                        for t in t_start..t_end {
                            let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
                            q4_many_avx2(tile, q, blocks, out_ptr.add(t * W), m, tokens);
                        }
                    },
                    Isa::Scalar => {
                        q4_scalar_range(data, q, blocks, tile_bytes, t_start, t_end, out_ptr, m, tokens);
                    }
                }
            } else {
                match isa {
                    #[cfg(target_arch = "x86_64")]
                    Isa::Avx512Vnni => unsafe {
                        for t in t_start..t_end {
                            let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
                            q6_many_vnni(tile, q, blocks, out_ptr.add(t * W), m, tokens);
                        }
                    },
                    #[cfg(target_arch = "x86_64")]
                    Isa::AvxVnniFma => unsafe {
                        for t in t_start..t_end {
                            let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
                            q6_many_avxvnni(tile, q, blocks, out_ptr.add(t * W), m, tokens);
                        }
                    },
                    #[cfg(target_arch = "x86_64")]
                    Isa::Avx2Fma => unsafe {
                        for t in t_start..t_end {
                            let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
                            q6_many_fma(tile, q, blocks, out_ptr.add(t * W), m, tokens);
                        }
                    },
                    #[cfg(target_arch = "x86_64")]
                    Isa::Avx2 => unsafe {
                        for t in t_start..t_end {
                            let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
                            q6_many_avx2(tile, q, blocks, out_ptr.add(t * W), m, tokens);
                        }
                    },
                    Isa::Scalar => {
                        q6_scalar_range(data, q, blocks, tile_bytes, t_start, t_end, out_ptr, m, tokens);
                    }
                }
            }
        });
    }
}

// ============================================================================
// Scalar fallbacks
// ============================================================================

fn q4_scalar_range(
    data: &[u8],
    q: &[Q8],
    blocks: usize,
    tile_bytes: usize,
    t_start: usize,
    t_end: usize,
    out_ptr: *mut f32,
    m: usize,
    tokens: usize,
) {
    for t in t_start..t_end {
        let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
        for tok in 0..tokens {
            let mut acc = [0.0f32; W];
            for (b, w) in tile.chunks_exact(TB4).enumerate() {
                let x = &q[tok * blocks + b];
                for r in 0..W {
                    let d = f16(u16::from_le_bytes([w[r * 2], w[r * 2 + 1]]));
                    let dmin = f16(u16::from_le_bytes([w[16 + r * 2], w[16 + r * 2 + 1]]));
                    let mut raw_sc = [0u8; 12];
                    for j in 0..12 {
                        raw_sc[j] = w[32 + j * 8 + r];
                    }
                    let mut sum = 0i32;
                    let mut mins = 0i32;
                    for pair in 0..4 {
                        let mut lo = 0i32;
                        let mut hi = 0i32;
                        for k in 0..8 {
                            let off = 128 + (pair * 8 + k) * 32 + r * 4;
                            let xi = pair * 64 + k * 4;
                            for c in 0..4 {
                                let v = w[off + c];
                                lo += (v & 15) as i32 * x.q[xi + c] as i32;
                                hi += (v >> 4) as i32 * x.q[xi + 32 + c] as i32;
                            }
                        }
                        let (s0, m0) = sm(&raw_sc, pair * 2);
                        let (s1, m1) = sm(&raw_sc, pair * 2 + 1);
                        sum += lo * s0 + hi * s1;
                        mins += m0 * x.sums32[pair * 2] + m1 * x.sums32[pair * 2 + 1];
                    }
                    acc[r] += x.d * (d * sum as f32 - dmin * mins as f32);
                }
            }
            unsafe {
                std::ptr::copy_nonoverlapping(acc.as_ptr(), out_ptr.add(tok * m + t * W), W);
            }
        }
    }
}

fn q6_score_tile_scalar(tile: &[u8], q: &[Q8], blocks: usize, out: &mut [f32; W]) {
    let mut acc = [0.0f32; W];
    for (b, w) in tile.chunks_exact(TB6).enumerate().take(blocks) {
        let x = &q[b];
        for r in 0..W {
            let d = f16(u16::from_le_bytes([w[r * 2], w[r * 2 + 1]]));
            let mut sum = 0i32;
            for g in 0..16 {
                let g_base = 144 + g * 96 + r * 4;
                let mut dot = x.neg32_sums[g];
                for c in 0..4 {
                    let ql01 = w[g_base + c];
                    let ql23 = w[g_base + 32 + c];
                    let qh = w[g_base + 64 + c];
                    let v0 = (ql01 & 0x0F) | (qh & 0x30);
                    let v1 = (ql01 >> 4) | ((qh >> 2) & 0x30);
                    let v2 = (ql23 & 0x0F) | ((qh << 2) & 0x30);
                    let v3 = (ql23 >> 4) | ((qh << 4) & 0x30);
                    let xi = g * 16 + c;
                    dot += v0 as i32 * x.q[xi] as i32
                        + v1 as i32 * x.q[xi + 4] as i32
                        + v2 as i32 * x.q[xi + 8] as i32
                        + v3 as i32 * x.q[xi + 12] as i32;
                }
                sum += dot * (w[16 + g * 8 + r] as i8 as i32);
            }
            acc[r] += d * x.d * sum as f32;
        }
    }
    *out = acc;
}

fn q6_scalar_range(
    data: &[u8],
    q: &[Q8],
    blocks: usize,
    tile_bytes: usize,
    t_start: usize,
    t_end: usize,
    out_ptr: *mut f32,
    m: usize,
    tokens: usize,
) {
    let mut tmp = [0.0f32; W];
    for t in t_start..t_end {
        let tile = &data[t * tile_bytes..(t + 1) * tile_bytes];
        for tok in 0..tokens {
            q6_score_tile_scalar(tile, &q[tok * blocks..], blocks, &mut tmp);
            unsafe {
                std::ptr::copy_nonoverlapping(tmp.as_ptr(), out_ptr.add(tok * m + t * W), W);
            }
        }
    }
}

// ============================================================================
// Helpers for Q4_K packed 6-bit scale/min unpacking and madd_epi16 min dots
// ============================================================================

/// Unpack scales `s[0..8]` as 8 i32 vectors from the 96-byte transposed scale table at `w + 32`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn load_q4_scale(w: *const u8, g: usize) -> std::arch::x86_64::__m256i {
    use std::arch::x86_64::*;
    unsafe {
        if g < 4 {
            let b = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + g * 8).cast()));
            _mm256_and_si256(b, _mm256_set1_epi32(63))
        } else {
            let k = g - 4;
            let lo = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + (8 + k) * 8).cast()));
            let hi = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + k * 8).cast()));
            _mm256_or_si256(
                _mm256_and_si256(lo, _mm256_set1_epi32(15)),
                _mm256_and_si256(_mm256_srli_epi32::<2>(hi), _mm256_set1_epi32(0x30)),
            )
        }
    }
}

/// Unpack the 8 6-bit `m` values into 4 packed i16-pair vectors `[m[2p], m[2p+1]]`
/// so `sum_{g=0..7} m[g] * x.sums32[g]` is just 4 `vpmaddwd` instructions!
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn load_q4_min_pairs(w: *const u8) -> [std::arch::x86_64::__m256i; 4] {
    use std::arch::x86_64::*;
    unsafe {
        let mask63 = _mm256_set1_epi32(63);
        let mask30 = _mm256_set1_epi32(0x30);
        let b4 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + 4 * 8).cast()));
        let b5 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + 5 * 8).cast()));
        let b6 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + 6 * 8).cast()));
        let b7 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + 7 * 8).cast()));
        let b8 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + 8 * 8).cast()));
        let b9 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + 9 * 8).cast()));
        let b10 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + 10 * 8).cast()));
        let b11 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(w.add(32 + 11 * 8).cast()));

        let m0 = _mm256_and_si256(b4, mask63);
        let m1 = _mm256_and_si256(b5, mask63);
        let m2 = _mm256_and_si256(b6, mask63);
        let m3 = _mm256_and_si256(b7, mask63);
        let m4 = _mm256_or_si256(
            _mm256_srli_epi32::<4>(b8),
            _mm256_and_si256(_mm256_srli_epi32::<2>(b4), mask30),
        );
        let m5 = _mm256_or_si256(
            _mm256_srli_epi32::<4>(b9),
            _mm256_and_si256(_mm256_srli_epi32::<2>(b5), mask30),
        );
        let m6 = _mm256_or_si256(
            _mm256_srli_epi32::<4>(b10),
            _mm256_and_si256(_mm256_srli_epi32::<2>(b6), mask30),
        );
        let m7 = _mm256_or_si256(
            _mm256_srli_epi32::<4>(b11),
            _mm256_and_si256(_mm256_srli_epi32::<2>(b7), mask30),
        );

        [
            _mm256_or_si256(m0, _mm256_slli_epi32::<16>(m1)),
            _mm256_or_si256(m2, _mm256_slli_epi32::<16>(m3)),
            _mm256_or_si256(m4, _mm256_slli_epi32::<16>(m5)),
            _mm256_or_si256(m6, _mm256_slli_epi32::<16>(m7)),
        ]
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn eval_q4_mins(
    mp: &[std::arch::x86_64::__m256i; 4],
    x: &Q8,
) -> std::arch::x86_64::__m256i {
    use std::arch::x86_64::*;
    _mm256_add_epi32(
        _mm256_add_epi32(
            _mm256_madd_epi16(mp[0], _mm256_set1_epi32(x.sums32_pair[0])),
            _mm256_madd_epi16(mp[1], _mm256_set1_epi32(x.sums32_pair[1])),
        ),
        _mm256_add_epi32(
            _mm256_madd_epi16(mp[2], _mm256_set1_epi32(x.sums32_pair[2])),
            _mm256_madd_epi16(mp[3], _mm256_set1_epi32(x.sums32_pair[3])),
        ),
    )
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn load_f16x8_fallback(ptr: *const u8) -> std::arch::x86_64::__m256 {
    use std::arch::x86_64::*;
    unsafe {
        let mut tmp = [0.0f32; 8];
        for r in 0..8 {
            tmp[r] = f16(u16::from_le_bytes([*ptr.add(r * 2), *ptr.add(r * 2 + 1)]));
        }
        _mm256_loadu_ps(tmp.as_ptr())
    }
}

// ============================================================================
// x86_64 SIMD kernels: Q4_K (Decode 2-tile unrolled & Prefill 8/4/1-token)
// ============================================================================

#[cfg(target_arch = "x86_64")]
macro_rules! def_q4_vnni_kernels {
    (
        $decode_fn:ident,
        $many_fn:ident,
        $features:literal,
        $dpbusd:ident
    ) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $features)]
        unsafe fn $decode_fn(
            data: &[u8],
            q: &[Q8],
            blocks: usize,
            tile_bytes: usize,
            t_start: usize,
            t_end: usize,
            out_ptr: *mut f32,
        ) {
            use std::arch::x86_64::*;
            unsafe {
                let mask = _mm256_set1_epi8(15);
                let mut t = t_start;
                while t + 1 < t_end {
                    let w0_base = data.as_ptr().add(t * tile_bytes);
                    let w1_base = data.as_ptr().add((t + 1) * tile_bytes);
                    let mut acc0 = _mm256_setzero_ps();
                    let mut acc1 = _mm256_setzero_ps();
                    for b in 0..blocks {
                        let w0 = w0_base.add(b * TB4);
                        let w1 = w1_base.add(b * TB4);
                        if b + 1 < blocks {
                            _mm_prefetch::<_MM_HINT_T0>(w0.add(TB4).cast());
                            _mm_prefetch::<_MM_HINT_T0>(w0.add(TB4 + 512).cast());
                            _mm_prefetch::<_MM_HINT_T0>(w1.add(TB4).cast());
                            _mm_prefetch::<_MM_HINT_T0>(w1.add(TB4 + 512).cast());
                        } else if t + 3 < t_end {
                            let n0 = data.as_ptr().add((t + 2) * tile_bytes);
                            let n1 = data.as_ptr().add((t + 3) * tile_bytes);
                            _mm_prefetch::<_MM_HINT_T0>(n0.cast());
                            _mm_prefetch::<_MM_HINT_T0>(n0.add(512).cast());
                            _mm_prefetch::<_MM_HINT_T0>(n1.cast());
                            _mm_prefetch::<_MM_HINT_T0>(n1.add(512).cast());
                        }
                        let x = &q[b];
                        let mut sum0 = _mm256_setzero_si256();
                        let mut sum1 = _mm256_setzero_si256();
                        for pair in 0..4 {
                            let mut lo0a = _mm256_setzero_si256();
                            let mut hi0a = _mm256_setzero_si256();
                            let mut lo1a = _mm256_setzero_si256();
                            let mut hi1a = _mm256_setzero_si256();
                            let mut lo0b = _mm256_setzero_si256();
                            let mut hi0b = _mm256_setzero_si256();
                            let mut lo1b = _mm256_setzero_si256();
                            let mut hi1b = _mm256_setzero_si256();
                            let q0_p = w0.add(128 + pair * 256);
                            let q1_p = w1.add(128 + pair * 256);
                            let xp = x.q.as_ptr().add(pair * 64);
                            for k in (0..8).step_by(2) {
                                let al0 = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    xp.add(k * 4).cast::<i32>(),
                                ));
                                let ah0 = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    xp.add(32 + k * 4).cast::<i32>(),
                                ));
                                let p0_0 = _mm256_loadu_si256(q0_p.add(k * 32).cast());
                                lo0a = $dpbusd(lo0a, _mm256_and_si256(p0_0, mask), al0);
                                hi0a = $dpbusd(hi0a, _mm256_and_si256(_mm256_srli_epi16::<4>(p0_0), mask), ah0);
                                let p1_0 = _mm256_loadu_si256(q1_p.add(k * 32).cast());
                                lo1a = $dpbusd(lo1a, _mm256_and_si256(p1_0, mask), al0);
                                hi1a = $dpbusd(hi1a, _mm256_and_si256(_mm256_srli_epi16::<4>(p1_0), mask), ah0);

                                let al1 = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    xp.add((k + 1) * 4).cast::<i32>(),
                                ));
                                let ah1 = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    xp.add(32 + (k + 1) * 4).cast::<i32>(),
                                ));
                                let p0_1 = _mm256_loadu_si256(q0_p.add((k + 1) * 32).cast());
                                lo0b = $dpbusd(lo0b, _mm256_and_si256(p0_1, mask), al1);
                                hi0b = $dpbusd(hi0b, _mm256_and_si256(_mm256_srli_epi16::<4>(p0_1), mask), ah1);
                                let p1_1 = _mm256_loadu_si256(q1_p.add((k + 1) * 32).cast());
                                lo1b = $dpbusd(lo1b, _mm256_and_si256(p1_1, mask), al1);
                                hi1b = $dpbusd(hi1b, _mm256_and_si256(_mm256_srli_epi16::<4>(p1_1), mask), ah1);
                            }
                            let lo0 = _mm256_add_epi32(lo0a, lo0b);
                            let hi0 = _mm256_add_epi32(hi0a, hi0b);
                            let lo1 = _mm256_add_epi32(lo1a, lo1b);
                            let hi1 = _mm256_add_epi32(hi1a, hi1b);
                            let g0 = pair * 2;
                            let g1 = g0 + 1;
                            let sc0_l = load_q4_scale(w0, g0);
                            let sc0_h = load_q4_scale(w0, g1);
                            sum0 = _mm256_add_epi32(
                                sum0,
                                _mm256_add_epi32(_mm256_mullo_epi32(lo0, sc0_l), _mm256_mullo_epi32(hi0, sc0_h)),
                            );
                            let sc1_l = load_q4_scale(w1, g0);
                            let sc1_h = load_q4_scale(w1, g1);
                            sum1 = _mm256_add_epi32(
                                sum1,
                                _mm256_add_epi32(_mm256_mullo_epi32(lo1, sc1_l), _mm256_mullo_epi32(hi1, sc1_h)),
                            );
                        }
                        let min0 = eval_q4_mins(&load_q4_min_pairs(w0), x);
                        let min1 = eval_q4_mins(&load_q4_min_pairs(w1), x);
                        let xd = _mm256_set1_ps(x.d);
                        let d0 = _mm256_cvtph_ps(_mm_loadu_si128(w0.cast()));
                        let m0 = _mm256_cvtph_ps(_mm_loadu_si128(w0.add(16).cast()));
                        let v0 = _mm256_fnmadd_ps(
                            m0,
                            _mm256_cvtepi32_ps(min0),
                            _mm256_mul_ps(d0, _mm256_cvtepi32_ps(sum0)),
                        );
                        acc0 = _mm256_fmadd_ps(v0, xd, acc0);
                        let d1 = _mm256_cvtph_ps(_mm_loadu_si128(w1.cast()));
                        let m1 = _mm256_cvtph_ps(_mm_loadu_si128(w1.add(16).cast()));
                        let v1 = _mm256_fnmadd_ps(
                            m1,
                            _mm256_cvtepi32_ps(min1),
                            _mm256_mul_ps(d1, _mm256_cvtepi32_ps(sum1)),
                        );
                        acc1 = _mm256_fmadd_ps(v1, xd, acc1);
                    }
                    _mm256_storeu_ps(out_ptr.add(t * W), acc0);
                    _mm256_storeu_ps(out_ptr.add((t + 1) * W), acc1);
                    t += 2;
                }
                if t < t_end {
                    let w0_base = data.as_ptr().add(t * tile_bytes);
                    let mut acc0 = _mm256_setzero_ps();
                    for b in 0..blocks {
                        let w0 = w0_base.add(b * TB4);
                        let x = &q[b];
                        let mut sum0 = _mm256_setzero_si256();
                        for pair in 0..4 {
                            let mut lo0a = _mm256_setzero_si256();
                            let mut hi0a = _mm256_setzero_si256();
                            let mut lo0b = _mm256_setzero_si256();
                            let mut hi0b = _mm256_setzero_si256();
                            let q0_p = w0.add(128 + pair * 256);
                            let xp = x.q.as_ptr().add(pair * 64);
                            for k in (0..8).step_by(2) {
                                let al0 = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    xp.add(k * 4).cast::<i32>(),
                                ));
                                let ah0 = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    xp.add(32 + k * 4).cast::<i32>(),
                                ));
                                let p0_0 = _mm256_loadu_si256(q0_p.add(k * 32).cast());
                                lo0a = $dpbusd(lo0a, _mm256_and_si256(p0_0, mask), al0);
                                hi0a = $dpbusd(hi0a, _mm256_and_si256(_mm256_srli_epi16::<4>(p0_0), mask), ah0);

                                let al1 = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    xp.add((k + 1) * 4).cast::<i32>(),
                                ));
                                let ah1 = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    xp.add(32 + (k + 1) * 4).cast::<i32>(),
                                ));
                                let p0_1 = _mm256_loadu_si256(q0_p.add((k + 1) * 32).cast());
                                lo0b = $dpbusd(lo0b, _mm256_and_si256(p0_1, mask), al1);
                                hi0b = $dpbusd(hi0b, _mm256_and_si256(_mm256_srli_epi16::<4>(p0_1), mask), ah1);
                            }
                            let g0 = pair * 2;
                            let g1 = g0 + 1;
                            let sc0_l = load_q4_scale(w0, g0);
                            let sc0_h = load_q4_scale(w0, g1);
                            sum0 = _mm256_add_epi32(
                                sum0,
                                _mm256_add_epi32(
                                    _mm256_mullo_epi32(_mm256_add_epi32(lo0a, lo0b), sc0_l),
                                    _mm256_mullo_epi32(_mm256_add_epi32(hi0a, hi0b), sc0_h),
                                ),
                            );
                        }
                        let min0 = eval_q4_mins(&load_q4_min_pairs(w0), x);
                        let d0 = _mm256_cvtph_ps(_mm_loadu_si128(w0.cast()));
                        let m0 = _mm256_cvtph_ps(_mm_loadu_si128(w0.add(16).cast()));
                        let v0 = _mm256_fnmadd_ps(
                            m0,
                            _mm256_cvtepi32_ps(min0),
                            _mm256_mul_ps(d0, _mm256_cvtepi32_ps(sum0)),
                        );
                        acc0 = _mm256_fmadd_ps(v0, _mm256_set1_ps(x.d), acc0);
                    }
                    _mm256_storeu_ps(out_ptr.add(t * W), acc0);
                }
            }
        }

        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $features)]
        unsafe fn $many_fn(
            tile: &[u8],
            q: &[Q8],
            blocks: usize,
            out_col: *mut f32,
            out_stride: usize,
            count: usize,
        ) {
            use std::arch::x86_64::*;
            unsafe {
                let mask = _mm256_set1_epi8(15);
                let mut base = 0;

                while base + 8 <= count {
                    let mut acc = [_mm256_setzero_ps(); 8];
                    for (b, w_slice) in tile.chunks_exact(TB4).enumerate() {
                        let w = w_slice.as_ptr();
                        if b + 1 < blocks {
                            _mm_prefetch::<_MM_HINT_T0>(w.add(TB4).cast());
                            _mm_prefetch::<_MM_HINT_T0>(w.add(TB4 + 512).cast());
                        }
                        let x: [&Q8; 8] = std::array::from_fn(|j| &q[(base + j) * blocks + b]);
                        let mut sum = [_mm256_setzero_si256(); 8];
                        for pair in 0..4 {
                            let qp = w.add(128 + pair * 256);
                            let mut lo = [_mm256_setzero_si256(); 8];
                            for k in 0..8 {
                                let wl = _mm256_and_si256(_mm256_loadu_si256(qp.add(k * 32).cast()), mask);
                                let off = pair * 64 + k * 4;
                                for j in 0..8 {
                                    let al = _mm256_set1_epi32(std::ptr::read_unaligned(
                                        x[j].q.as_ptr().add(off).cast::<i32>(),
                                    ));
                                    lo[j] = $dpbusd(lo[j], wl, al);
                                }
                            }
                            let g0 = pair * 2;
                            let sc0 = load_q4_scale(w, g0);
                            for j in 0..8 {
                                sum[j] = _mm256_add_epi32(sum[j], _mm256_mullo_epi32(lo[j], sc0));
                            }
                            let mut hi = [_mm256_setzero_si256(); 8];
                            for k in 0..8 {
                                let wh = _mm256_and_si256(
                                    _mm256_srli_epi16::<4>(_mm256_loadu_si256(qp.add(k * 32).cast())),
                                    mask,
                                );
                                let off = pair * 64 + 32 + k * 4;
                                for j in 0..8 {
                                    let ah = _mm256_set1_epi32(std::ptr::read_unaligned(
                                        x[j].q.as_ptr().add(off).cast::<i32>(),
                                    ));
                                    hi[j] = $dpbusd(hi[j], wh, ah);
                                }
                            }
                            let g1 = g0 + 1;
                            let sc1 = load_q4_scale(w, g1);
                            for j in 0..8 {
                                sum[j] = _mm256_add_epi32(sum[j], _mm256_mullo_epi32(hi[j], sc1));
                            }
                        }
                        let mp = load_q4_min_pairs(w);
                        let d = _mm256_cvtph_ps(_mm_loadu_si128(w.cast()));
                        let m = _mm256_cvtph_ps(_mm_loadu_si128(w.add(16).cast()));
                        for j in 0..8 {
                            let mins = eval_q4_mins(&mp, x[j]);
                            let v = _mm256_fnmadd_ps(
                                m,
                                _mm256_cvtepi32_ps(mins),
                                _mm256_mul_ps(d, _mm256_cvtepi32_ps(sum[j])),
                            );
                            acc[j] = _mm256_fmadd_ps(v, _mm256_set1_ps(x[j].d), acc[j]);
                        }
                    }
                    for j in 0..8 {
                        _mm256_storeu_ps(out_col.add((base + j) * out_stride), acc[j]);
                    }
                    base += 8;
                }

                while base + 4 <= count {
                    let mut acc = [_mm256_setzero_ps(); 4];
                    for (b, w_slice) in tile.chunks_exact(TB4).enumerate() {
                        let w = w_slice.as_ptr();
                        let x: [&Q8; 4] = std::array::from_fn(|j| &q[(base + j) * blocks + b]);
                        let mut sum = [_mm256_setzero_si256(); 4];
                        for pair in 0..4 {
                            let qp = w.add(128 + pair * 256);
                            let mut lo = [_mm256_setzero_si256(); 4];
                            let mut hi = [_mm256_setzero_si256(); 4];
                            for k in 0..8 {
                                let p = _mm256_loadu_si256(qp.add(k * 32).cast());
                                let wl = _mm256_and_si256(p, mask);
                                let wh = _mm256_and_si256(_mm256_srli_epi16::<4>(p), mask);
                                let off = pair * 64 + k * 4;
                                for j in 0..4 {
                                    let al = _mm256_set1_epi32(std::ptr::read_unaligned(
                                        x[j].q.as_ptr().add(off).cast::<i32>(),
                                    ));
                                    let ah = _mm256_set1_epi32(std::ptr::read_unaligned(
                                        x[j].q.as_ptr().add(off + 32).cast::<i32>(),
                                    ));
                                    lo[j] = $dpbusd(lo[j], wl, al);
                                    hi[j] = $dpbusd(hi[j], wh, ah);
                                }
                            }
                            let g0 = pair * 2;
                            let g1 = g0 + 1;
                            let sc0 = load_q4_scale(w, g0);
                            let sc1 = load_q4_scale(w, g1);
                            for j in 0..4 {
                                sum[j] = _mm256_add_epi32(
                                    sum[j],
                                    _mm256_add_epi32(_mm256_mullo_epi32(lo[j], sc0), _mm256_mullo_epi32(hi[j], sc1)),
                                );
                            }
                        }
                        let mp = load_q4_min_pairs(w);
                        let d = _mm256_cvtph_ps(_mm_loadu_si128(w.cast()));
                        let m = _mm256_cvtph_ps(_mm_loadu_si128(w.add(16).cast()));
                        for j in 0..4 {
                            let mins = eval_q4_mins(&mp, x[j]);
                            let v = _mm256_fnmadd_ps(
                                m,
                                _mm256_cvtepi32_ps(mins),
                                _mm256_mul_ps(d, _mm256_cvtepi32_ps(sum[j])),
                            );
                            acc[j] = _mm256_fmadd_ps(v, _mm256_set1_ps(x[j].d), acc[j]);
                        }
                    }
                    for j in 0..4 {
                        _mm256_storeu_ps(out_col.add((base + j) * out_stride), acc[j]);
                    }
                    base += 4;
                }

                while base < count {
                    let mut acc = _mm256_setzero_ps();
                    for (b, w_slice) in tile.chunks_exact(TB4).enumerate() {
                        let w = w_slice.as_ptr();
                        let x = &q[base * blocks + b];
                        let mut sum = _mm256_setzero_si256();
                        for pair in 0..4 {
                            let qp = w.add(128 + pair * 256);
                            let mut lo = _mm256_setzero_si256();
                            let mut hi = _mm256_setzero_si256();
                            for k in 0..8 {
                                let p = _mm256_loadu_si256(qp.add(k * 32).cast());
                                let off = pair * 64 + k * 4;
                                let al = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    x.q.as_ptr().add(off).cast::<i32>(),
                                ));
                                let ah = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    x.q.as_ptr().add(off + 32).cast::<i32>(),
                                ));
                                lo = $dpbusd(lo, _mm256_and_si256(p, mask), al);
                                hi = $dpbusd(hi, _mm256_and_si256(_mm256_srli_epi16::<4>(p), mask), ah);
                            }
                            let g0 = pair * 2;
                            let g1 = g0 + 1;
                            let sc0 = load_q4_scale(w, g0);
                            let sc1 = load_q4_scale(w, g1);
                            sum = _mm256_add_epi32(
                                sum,
                                _mm256_add_epi32(_mm256_mullo_epi32(lo, sc0), _mm256_mullo_epi32(hi, sc1)),
                            );
                        }
                        let mins = eval_q4_mins(&load_q4_min_pairs(w), x);
                        let d = _mm256_cvtph_ps(_mm_loadu_si128(w.cast()));
                        let m = _mm256_cvtph_ps(_mm_loadu_si128(w.add(16).cast()));
                        let v = _mm256_fnmadd_ps(
                            m,
                            _mm256_cvtepi32_ps(mins),
                            _mm256_mul_ps(d, _mm256_cvtepi32_ps(sum)),
                        );
                        acc = _mm256_fmadd_ps(v, _mm256_set1_ps(x.d), acc);
                    }
                    _mm256_storeu_ps(out_col.add(base * out_stride), acc);
                    base += 1;
                }
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
def_q4_vnni_kernels!(
    q4_decode_range_avxvnni,
    q4_many_avxvnni,
    "avx2,fma,f16c,avxvnni",
    _mm256_dpbusd_avx_epi32
);

#[cfg(target_arch = "x86_64")]
def_q4_vnni_kernels!(
    q4_decode_range_vnni,
    q4_many_vnni,
    "avx2,fma,f16c,avx512vnni,avx512vl",
    _mm256_dpbusd_epi32
);

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn q4_decode_range_fma(
    data: &[u8],
    q: &[Q8],
    blocks: usize,
    tile_bytes: usize,
    t_start: usize,
    t_end: usize,
    out_ptr: *mut f32,
) {
    use std::arch::x86_64::*;
    unsafe {
        let mask = _mm256_set1_epi8(15);
        let ones = _mm256_set1_epi16(1);
        let mut t = t_start;
        while t + 1 < t_end {
            let w0_base = data.as_ptr().add(t * tile_bytes);
            let w1_base = data.as_ptr().add((t + 1) * tile_bytes);
            let mut acc0 = _mm256_setzero_ps();
            let mut acc1 = _mm256_setzero_ps();
            for b in 0..blocks {
                let w0 = w0_base.add(b * TB4);
                let w1 = w1_base.add(b * TB4);
                if b + 1 < blocks {
                    _mm_prefetch::<_MM_HINT_T0>(w0.add(TB4).cast());
                    _mm_prefetch::<_MM_HINT_T0>(w0.add(TB4 + 512).cast());
                    _mm_prefetch::<_MM_HINT_T0>(w1.add(TB4).cast());
                    _mm_prefetch::<_MM_HINT_T0>(w1.add(TB4 + 512).cast());
                }
                let x = &q[b];
                let mut sum0 = _mm256_setzero_si256();
                let mut sum1 = _mm256_setzero_si256();
                for pair in 0..4 {
                    let mut pl0 = _mm256_setzero_si256();
                    let mut ph0 = _mm256_setzero_si256();
                    let mut pl1 = _mm256_setzero_si256();
                    let mut ph1 = _mm256_setzero_si256();
                    let q0_p = w0.add(128 + pair * 256);
                    let q1_p = w1.add(128 + pair * 256);
                    let xp = x.q.as_ptr().add(pair * 64);
                    for k in 0..8 {
                        let al = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(k * 4).cast::<i32>()));
                        let ah = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(32 + k * 4).cast::<i32>()));
                        let p0 = _mm256_loadu_si256(q0_p.add(k * 32).cast());
                        pl0 = _mm256_add_epi16(pl0, _mm256_maddubs_epi16(_mm256_and_si256(p0, mask), al));
                        ph0 = _mm256_add_epi16(
                            ph0,
                            _mm256_maddubs_epi16(_mm256_and_si256(_mm256_srli_epi16::<4>(p0), mask), ah),
                        );
                        let p1 = _mm256_loadu_si256(q1_p.add(k * 32).cast());
                        pl1 = _mm256_add_epi16(pl1, _mm256_maddubs_epi16(_mm256_and_si256(p1, mask), al));
                        ph1 = _mm256_add_epi16(
                            ph1,
                            _mm256_maddubs_epi16(_mm256_and_si256(_mm256_srli_epi16::<4>(p1), mask), ah),
                        );
                    }
                    let lo0 = _mm256_madd_epi16(pl0, ones);
                    let hi0 = _mm256_madd_epi16(ph0, ones);
                    let lo1 = _mm256_madd_epi16(pl1, ones);
                    let hi1 = _mm256_madd_epi16(ph1, ones);
                    let g0 = pair * 2;
                    let g1 = g0 + 1;
                    sum0 = _mm256_add_epi32(
                        sum0,
                        _mm256_add_epi32(
                            _mm256_mullo_epi32(lo0, load_q4_scale(w0, g0)),
                            _mm256_mullo_epi32(hi0, load_q4_scale(w0, g1)),
                        ),
                    );
                    sum1 = _mm256_add_epi32(
                        sum1,
                        _mm256_add_epi32(
                            _mm256_mullo_epi32(lo1, load_q4_scale(w1, g0)),
                            _mm256_mullo_epi32(hi1, load_q4_scale(w1, g1)),
                        ),
                    );
                }
                let min0 = eval_q4_mins(&load_q4_min_pairs(w0), x);
                let min1 = eval_q4_mins(&load_q4_min_pairs(w1), x);
                let xd = _mm256_set1_ps(x.d);
                let v0 = _mm256_fnmadd_ps(
                    _mm256_cvtph_ps(_mm_loadu_si128(w0.add(16).cast())),
                    _mm256_cvtepi32_ps(min0),
                    _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(w0.cast())), _mm256_cvtepi32_ps(sum0)),
                );
                acc0 = _mm256_fmadd_ps(v0, xd, acc0);
                let v1 = _mm256_fnmadd_ps(
                    _mm256_cvtph_ps(_mm_loadu_si128(w1.add(16).cast())),
                    _mm256_cvtepi32_ps(min1),
                    _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(w1.cast())), _mm256_cvtepi32_ps(sum1)),
                );
                acc1 = _mm256_fmadd_ps(v1, xd, acc1);
            }
            _mm256_storeu_ps(out_ptr.add(t * W), acc0);
            _mm256_storeu_ps(out_ptr.add((t + 1) * W), acc1);
            t += 2;
        }
        if t < t_end {
            q4_many_fma(
                &data[t * tile_bytes..(t + 1) * tile_bytes],
                q,
                blocks,
                out_ptr.add(t * W),
                W,
                1,
            );
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn q4_decode_range_avx2(
    data: &[u8],
    q: &[Q8],
    blocks: usize,
    tile_bytes: usize,
    t_start: usize,
    t_end: usize,
    out_ptr: *mut f32,
) {
    unsafe {
        for t in t_start..t_end {
            q4_many_avx2(
                &data[t * tile_bytes..(t + 1) * tile_bytes],
                q,
                blocks,
                out_ptr.add(t * W),
                W,
                1,
            );
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn q4_many_fma(
    tile: &[u8],
    q: &[Q8],
    blocks: usize,
    out_col: *mut f32,
    out_stride: usize,
    count: usize,
) {
    use std::arch::x86_64::*;
    unsafe {
        let mask = _mm256_set1_epi8(15);
        let ones = _mm256_set1_epi16(1);
        let mut base = 0;
        while base + 4 <= count {
            let mut acc = [_mm256_setzero_ps(); 4];
            for (b, w_slice) in tile.chunks_exact(TB4).enumerate() {
                let w = w_slice.as_ptr();
                if b + 1 < blocks {
                    _mm_prefetch::<_MM_HINT_T0>(w.add(TB4).cast());
                    _mm_prefetch::<_MM_HINT_T0>(w.add(TB4 + 512).cast());
                }
                let x: [&Q8; 4] = std::array::from_fn(|j| &q[(base + j) * blocks + b]);
                let mut sum = [_mm256_setzero_si256(); 4];
                for pair in 0..4 {
                    let qp = w.add(128 + pair * 256);
                    let mut pl = [_mm256_setzero_si256(); 4];
                    let mut ph = [_mm256_setzero_si256(); 4];
                    for k in 0..8 {
                        let p = _mm256_loadu_si256(qp.add(k * 32).cast());
                        let wl = _mm256_and_si256(p, mask);
                        let wh = _mm256_and_si256(_mm256_srli_epi16::<4>(p), mask);
                        let off = pair * 64 + k * 4;
                        for j in 0..4 {
                            let al = _mm256_set1_epi32(std::ptr::read_unaligned(
                                x[j].q.as_ptr().add(off).cast::<i32>(),
                            ));
                            let ah = _mm256_set1_epi32(std::ptr::read_unaligned(
                                x[j].q.as_ptr().add(off + 32).cast::<i32>(),
                            ));
                            pl[j] = _mm256_add_epi16(pl[j], _mm256_maddubs_epi16(wl, al));
                            ph[j] = _mm256_add_epi16(ph[j], _mm256_maddubs_epi16(wh, ah));
                        }
                    }
                    let g0 = pair * 2;
                    let g1 = g0 + 1;
                    let sc0 = load_q4_scale(w, g0);
                    let sc1 = load_q4_scale(w, g1);
                    for j in 0..4 {
                        let lo = _mm256_madd_epi16(pl[j], ones);
                        let hi = _mm256_madd_epi16(ph[j], ones);
                        sum[j] = _mm256_add_epi32(
                            sum[j],
                            _mm256_add_epi32(_mm256_mullo_epi32(lo, sc0), _mm256_mullo_epi32(hi, sc1)),
                        );
                    }
                }
                let mp = load_q4_min_pairs(w);
                let d = _mm256_cvtph_ps(_mm_loadu_si128(w.cast()));
                let m = _mm256_cvtph_ps(_mm_loadu_si128(w.add(16).cast()));
                for j in 0..4 {
                    let mins = eval_q4_mins(&mp, x[j]);
                    let v = _mm256_fnmadd_ps(
                        m,
                        _mm256_cvtepi32_ps(mins),
                        _mm256_mul_ps(d, _mm256_cvtepi32_ps(sum[j])),
                    );
                    acc[j] = _mm256_fmadd_ps(v, _mm256_set1_ps(x[j].d), acc[j]);
                }
            }
            for j in 0..4 {
                _mm256_storeu_ps(out_col.add((base + j) * out_stride), acc[j]);
            }
            base += 4;
        }
        while base < count {
            let mut acc = _mm256_setzero_ps();
            for (b, w_slice) in tile.chunks_exact(TB4).enumerate() {
                let w = w_slice.as_ptr();
                let x = &q[base * blocks + b];
                let mut sum = _mm256_setzero_si256();
                for pair in 0..4 {
                    let qp = w.add(128 + pair * 256);
                    let mut pl = _mm256_setzero_si256();
                    let mut ph = _mm256_setzero_si256();
                    for k in 0..8 {
                        let p = _mm256_loadu_si256(qp.add(k * 32).cast());
                        let off = pair * 64 + k * 4;
                        let al = _mm256_set1_epi32(std::ptr::read_unaligned(
                            x.q.as_ptr().add(off).cast::<i32>(),
                        ));
                        let ah = _mm256_set1_epi32(std::ptr::read_unaligned(
                            x.q.as_ptr().add(off + 32).cast::<i32>(),
                        ));
                        pl = _mm256_add_epi16(pl, _mm256_maddubs_epi16(_mm256_and_si256(p, mask), al));
                        ph = _mm256_add_epi16(
                            ph,
                            _mm256_maddubs_epi16(_mm256_and_si256(_mm256_srli_epi16::<4>(p), mask), ah),
                        );
                    }
                    let lo = _mm256_madd_epi16(pl, ones);
                    let hi = _mm256_madd_epi16(ph, ones);
                    let g0 = pair * 2;
                    let g1 = g0 + 1;
                    sum = _mm256_add_epi32(
                        sum,
                        _mm256_add_epi32(
                            _mm256_mullo_epi32(lo, load_q4_scale(w, g0)),
                            _mm256_mullo_epi32(hi, load_q4_scale(w, g1)),
                        ),
                    );
                }
                let mins = eval_q4_mins(&load_q4_min_pairs(w), x);
                let d = _mm256_cvtph_ps(_mm_loadu_si128(w.cast()));
                let m = _mm256_cvtph_ps(_mm_loadu_si128(w.add(16).cast()));
                let v = _mm256_fnmadd_ps(
                    m,
                    _mm256_cvtepi32_ps(mins),
                    _mm256_mul_ps(d, _mm256_cvtepi32_ps(sum)),
                );
                acc = _mm256_fmadd_ps(v, _mm256_set1_ps(x.d), acc);
            }
            _mm256_storeu_ps(out_col.add(base * out_stride), acc);
            base += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn q4_many_avx2(
    tile: &[u8],
    q: &[Q8],
    blocks: usize,
    out_col: *mut f32,
    out_stride: usize,
    count: usize,
) {
    use std::arch::x86_64::*;
    unsafe {
        let mask = _mm256_set1_epi8(15);
        let ones = _mm256_set1_epi16(1);
        for base in 0..count {
            let mut acc = _mm256_setzero_ps();
            for (b, w_slice) in tile.chunks_exact(TB4).enumerate() {
                let w = w_slice.as_ptr();
                let x = &q[base * blocks + b];
                let mut sum = _mm256_setzero_si256();
                for pair in 0..4 {
                    let qp = w.add(128 + pair * 256);
                    let mut pl = _mm256_setzero_si256();
                    let mut ph = _mm256_setzero_si256();
                    for k in 0..8 {
                        let p = _mm256_loadu_si256(qp.add(k * 32).cast());
                        let off = pair * 64 + k * 4;
                        let al = _mm256_set1_epi32(std::ptr::read_unaligned(
                            x.q.as_ptr().add(off).cast::<i32>(),
                        ));
                        let ah = _mm256_set1_epi32(std::ptr::read_unaligned(
                            x.q.as_ptr().add(off + 32).cast::<i32>(),
                        ));
                        pl = _mm256_add_epi16(pl, _mm256_maddubs_epi16(_mm256_and_si256(p, mask), al));
                        ph = _mm256_add_epi16(
                            ph,
                            _mm256_maddubs_epi16(_mm256_and_si256(_mm256_srli_epi16::<4>(p), mask), ah),
                        );
                    }
                    let lo = _mm256_madd_epi16(pl, ones);
                    let hi = _mm256_madd_epi16(ph, ones);
                    let g0 = pair * 2;
                    let g1 = g0 + 1;
                    sum = _mm256_add_epi32(
                        sum,
                        _mm256_add_epi32(
                            _mm256_mullo_epi32(lo, load_q4_scale(w, g0)),
                            _mm256_mullo_epi32(hi, load_q4_scale(w, g1)),
                        ),
                    );
                }
                let mins = eval_q4_mins(&load_q4_min_pairs(w), x);
                let d = load_f16x8_fallback(w);
                let m = load_f16x8_fallback(w.add(16));
                let v = _mm256_sub_ps(
                    _mm256_mul_ps(d, _mm256_cvtepi32_ps(sum)),
                    _mm256_mul_ps(m, _mm256_cvtepi32_ps(mins)),
                );
                acc = _mm256_add_ps(acc, _mm256_mul_ps(v, _mm256_set1_ps(x.d)));
            }
            _mm256_storeu_ps(out_col.add(base * out_stride), acc);
        }
    }
}

// ============================================================================
// x86_64 SIMD kernels: Q6_K compact 6-bit (Decode 2-tile, Readout, Prefill 8/4/1)
// ============================================================================

#[cfg(target_arch = "x86_64")]
macro_rules! def_q6_vnni_kernels {
    (
        $score2_fn:ident,
        $score1_fn:ident,
        $decode_fn:ident,
        $many_fn:ident,
        $features:literal,
        $dpbusd:ident
    ) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $features)]
        unsafe fn $score2_fn(
            t0: &[u8],
            t1: &[u8],
            q: &[Q8],
            blocks: usize,
            out0: &mut [f32; 8],
            out1: &mut [f32; 8],
        ) {
            use std::arch::x86_64::*;
            unsafe {
                let mask4 = _mm256_set1_epi8(0x0F);
                let mask2 = _mm256_set1_epi8(0x30);
                let zero = _mm256_setzero_si256();
                let w0_base = t0.as_ptr();
                let w1_base = t1.as_ptr();
                let mut acc0 = _mm256_setzero_ps();
                let mut acc1 = _mm256_setzero_ps();
                for b in 0..blocks {
                    let w0 = w0_base.add(b * TB6);
                    let w1 = w1_base.add(b * TB6);
                    if b + 1 < blocks {
                        _mm_prefetch::<_MM_HINT_T0>(w0.add(TB6).cast());
                        _mm_prefetch::<_MM_HINT_T0>(w0.add(TB6 + 512).cast());
                        _mm_prefetch::<_MM_HINT_T0>(w0.add(TB6 + 1024).cast());
                        _mm_prefetch::<_MM_HINT_T0>(w1.add(TB6).cast());
                        _mm_prefetch::<_MM_HINT_T0>(w1.add(TB6 + 512).cast());
                        _mm_prefetch::<_MM_HINT_T0>(w1.add(TB6 + 1024).cast());
                    }
                    let x = &q[b];
                    let mut sum0 = _mm256_setzero_si256();
                    let mut sum1 = _mm256_setzero_si256();
                    for g in 0..16 {
                        let xp = x.q.as_ptr().add(g * 16);
                        let bias = _mm256_set1_epi32(x.neg32_sums[g]);
                        let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                        let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                        let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                        let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));

                        // Tile 0: 2 parallel VNNI chains, peak 14 YMMs (zero register spills)
                        let p0 = w0.add(144 + g * 96);
                        let ql01_0 = _mm256_loadu_si256(p0.cast());
                        let qh_0 = _mm256_loadu_si256(p0.add(64).cast());
                        let mut d0a = $dpbusd(
                            bias,
                            _mm256_or_si256(_mm256_and_si256(ql01_0, mask4), _mm256_and_si256(qh_0, mask2)),
                            a0,
                        );
                        let mut d0b = $dpbusd(
                            zero,
                            _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql01_0), mask4),
                                _mm256_and_si256(_mm256_srli_epi16::<2>(qh_0), mask2),
                            ),
                            a1,
                        );
                        let ql23_0 = _mm256_loadu_si256(p0.add(32).cast());
                        d0a = $dpbusd(
                            d0a,
                            _mm256_or_si256(
                                _mm256_and_si256(ql23_0, mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<2>(qh_0), mask2),
                            ),
                            a2,
                        );
                        d0b = $dpbusd(
                            d0b,
                            _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql23_0), mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<4>(qh_0), mask2),
                            ),
                            a3,
                        );
                        let sc0 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w0.add(16 + g * 8).cast()));
                        sum0 = _mm256_add_epi32(sum0, _mm256_mullo_epi32(_mm256_add_epi32(d0a, d0b), sc0));

                        // Tile 1: 2 parallel VNNI chains, reuses a0..a3 + bias
                        let p1 = w1.add(144 + g * 96);
                        let ql01_1 = _mm256_loadu_si256(p1.cast());
                        let qh_1 = _mm256_loadu_si256(p1.add(64).cast());
                        let mut d1a = $dpbusd(
                            bias,
                            _mm256_or_si256(_mm256_and_si256(ql01_1, mask4), _mm256_and_si256(qh_1, mask2)),
                            a0,
                        );
                        let mut d1b = $dpbusd(
                            zero,
                            _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql01_1), mask4),
                                _mm256_and_si256(_mm256_srli_epi16::<2>(qh_1), mask2),
                            ),
                            a1,
                        );
                        let ql23_1 = _mm256_loadu_si256(p1.add(32).cast());
                        d1a = $dpbusd(
                            d1a,
                            _mm256_or_si256(
                                _mm256_and_si256(ql23_1, mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<2>(qh_1), mask2),
                            ),
                            a2,
                        );
                        d1b = $dpbusd(
                            d1b,
                            _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql23_1), mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<4>(qh_1), mask2),
                            ),
                            a3,
                        );
                        let sc1 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w1.add(16 + g * 8).cast()));
                        sum1 = _mm256_add_epi32(sum1, _mm256_mullo_epi32(_mm256_add_epi32(d1a, d1b), sc1));
                    }
                    let xd = _mm256_set1_ps(x.d);
                    let d0 = _mm256_cvtph_ps(_mm_loadu_si128(w0.cast()));
                    let d1 = _mm256_cvtph_ps(_mm_loadu_si128(w1.cast()));
                    acc0 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(sum0), _mm256_mul_ps(d0, xd), acc0);
                    acc1 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(sum1), _mm256_mul_ps(d1, xd), acc1);
                }
                _mm256_storeu_ps(out0.as_mut_ptr(), acc0);
                _mm256_storeu_ps(out1.as_mut_ptr(), acc1);
            }
        }

        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $features)]
        unsafe fn $score1_fn(t0: &[u8], q: &[Q8], blocks: usize, out0: &mut [f32; 8]) {
            use std::arch::x86_64::*;
            unsafe {
                let mask4 = _mm256_set1_epi8(0x0F);
                let mask2 = _mm256_set1_epi8(0x30);
                let zero = _mm256_setzero_si256();
                let w0_base = t0.as_ptr();
                let mut acc0 = _mm256_setzero_ps();
                for b in 0..blocks {
                    let w0 = w0_base.add(b * TB6);
                    let x = &q[b];
                    let mut sum0 = _mm256_setzero_si256();
                    for g in 0..16 {
                        let xp = x.q.as_ptr().add(g * 16);
                        let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                        let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                        let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                        let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));
                        let p0 = w0.add(144 + g * 96);
                        let ql01 = _mm256_loadu_si256(p0.cast());
                        let ql23 = _mm256_loadu_si256(p0.add(32).cast());
                        let qh = _mm256_loadu_si256(p0.add(64).cast());
                        let mut d0a = $dpbusd(
                            _mm256_set1_epi32(x.neg32_sums[g]),
                            _mm256_or_si256(_mm256_and_si256(ql01, mask4), _mm256_and_si256(qh, mask2)),
                            a0,
                        );
                        let mut d0b = $dpbusd(
                            zero,
                            _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql01), mask4),
                                _mm256_and_si256(_mm256_srli_epi16::<2>(qh), mask2),
                            ),
                            a1,
                        );
                        d0a = $dpbusd(
                            d0a,
                            _mm256_or_si256(
                                _mm256_and_si256(ql23, mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<2>(qh), mask2),
                            ),
                            a2,
                        );
                        d0b = $dpbusd(
                            d0b,
                            _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql23), mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<4>(qh), mask2),
                            ),
                            a3,
                        );
                        let sc0 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w0.add(16 + g * 8).cast()));
                        sum0 = _mm256_add_epi32(sum0, _mm256_mullo_epi32(_mm256_add_epi32(d0a, d0b), sc0));
                    }
                    let d0 = _mm256_cvtph_ps(_mm_loadu_si128(w0.cast()));
                    acc0 = _mm256_fmadd_ps(
                        _mm256_cvtepi32_ps(sum0),
                        _mm256_mul_ps(d0, _mm256_set1_ps(x.d)),
                        acc0,
                    );
                }
                _mm256_storeu_ps(out0.as_mut_ptr(), acc0);
            }
        }

        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $features)]
        unsafe fn $decode_fn(
            data: &[u8],
            q: &[Q8],
            blocks: usize,
            tile_bytes: usize,
            t_start: usize,
            t_end: usize,
            out_ptr: *mut f32,
        ) {
            use std::arch::x86_64::*;
            unsafe {
                let mut t = t_start;
                let mut tmp0 = [0.0f32; 8];
                let mut tmp1 = [0.0f32; 8];
                while t + 1 < t_end {
                    if t + 3 < t_end {
                        let n0 = data.as_ptr().add((t + 2) * tile_bytes);
                        let n1 = data.as_ptr().add((t + 3) * tile_bytes);
                        _mm_prefetch::<_MM_HINT_T0>(n0.cast());
                        _mm_prefetch::<_MM_HINT_T0>(n1.cast());
                    }
                    let s0 = &data[t * tile_bytes..(t + 1) * tile_bytes];
                    let s1 = &data[(t + 1) * tile_bytes..(t + 2) * tile_bytes];
                    $score2_fn(s0, s1, q, blocks, &mut tmp0, &mut tmp1);
                    std::ptr::copy_nonoverlapping(tmp0.as_ptr(), out_ptr.add(t * W), W);
                    std::ptr::copy_nonoverlapping(tmp1.as_ptr(), out_ptr.add((t + 1) * W), W);
                    t += 2;
                }
                if t < t_end {
                    let s0 = &data[t * tile_bytes..(t + 1) * tile_bytes];
                    $score1_fn(s0, q, blocks, &mut tmp0);
                    std::ptr::copy_nonoverlapping(tmp0.as_ptr(), out_ptr.add(t * W), W);
                }
            }
        }

        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $features)]
        unsafe fn $many_fn(
            tile: &[u8],
            q: &[Q8],
            blocks: usize,
            out_col: *mut f32,
            out_stride: usize,
            count: usize,
        ) {
            use std::arch::x86_64::*;
            unsafe {
                let mask4 = _mm256_set1_epi8(0x0F);
                let mask2 = _mm256_set1_epi8(0x30);
                let mut base = 0;

                while base + 8 <= count {
                    let mut acc = [_mm256_setzero_ps(); 8];
                    for (b, w_slice) in tile.chunks_exact(TB6).enumerate() {
                        let w = w_slice.as_ptr();
                        if b + 1 < blocks {
                            _mm_prefetch::<_MM_HINT_T0>(w.add(TB6).cast());
                            _mm_prefetch::<_MM_HINT_T0>(w.add(TB6 + 512).cast());
                            _mm_prefetch::<_MM_HINT_T0>(w.add(TB6 + 1024).cast());
                        }
                        let x: [&Q8; 8] = std::array::from_fn(|j| &q[(base + j) * blocks + b]);
                        let mut sum = [_mm256_setzero_si256(); 8];
                        for g in 0..16 {
                            let mut dot: [__m256i; 8] =
                                std::array::from_fn(|j| _mm256_set1_epi32(x[j].neg32_sums[g]));
                            let p = w.add(144 + g * 96);
                            let ql01 = _mm256_loadu_si256(p.cast());
                            let qh = _mm256_loadu_si256(p.add(64).cast());
                            let q0 = _mm256_or_si256(_mm256_and_si256(ql01, mask4), _mm256_and_si256(qh, mask2));
                            let off0 = g * 16;
                            for j in 0..8 {
                                let a = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    x[j].q.as_ptr().add(off0).cast::<i32>(),
                                ));
                                dot[j] = $dpbusd(dot[j], q0, a);
                            }
                            let q1 = _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql01), mask4),
                                _mm256_and_si256(_mm256_srli_epi16::<2>(qh), mask2),
                            );
                            for j in 0..8 {
                                let a = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    x[j].q.as_ptr().add(off0 + 4).cast::<i32>(),
                                ));
                                dot[j] = $dpbusd(dot[j], q1, a);
                            }
                            let ql23 = _mm256_loadu_si256(p.add(32).cast());
                            let q2 = _mm256_or_si256(
                                _mm256_and_si256(ql23, mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<2>(qh), mask2),
                            );
                            for j in 0..8 {
                                let a = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    x[j].q.as_ptr().add(off0 + 8).cast::<i32>(),
                                ));
                                dot[j] = $dpbusd(dot[j], q2, a);
                            }
                            let q3 = _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql23), mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<4>(qh), mask2),
                            );
                            for j in 0..8 {
                                let a = _mm256_set1_epi32(std::ptr::read_unaligned(
                                    x[j].q.as_ptr().add(off0 + 12).cast::<i32>(),
                                ));
                                dot[j] = $dpbusd(dot[j], q3, a);
                            }
                            let sc = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w.add(16 + g * 8).cast()));
                            for j in 0..8 {
                                sum[j] = _mm256_add_epi32(sum[j], _mm256_mullo_epi32(dot[j], sc));
                            }
                        }
                        let d = _mm256_cvtph_ps(_mm_loadu_si128(w.cast()));
                        for j in 0..8 {
                            acc[j] = _mm256_fmadd_ps(
                                _mm256_cvtepi32_ps(sum[j]),
                                _mm256_mul_ps(d, _mm256_set1_ps(x[j].d)),
                                acc[j],
                            );
                        }
                    }
                    for j in 0..8 {
                        _mm256_storeu_ps(out_col.add((base + j) * out_stride), acc[j]);
                    }
                    base += 8;
                }

                while base + 4 <= count {
                    let mut acc = [_mm256_setzero_ps(); 4];
                    for (b, w_slice) in tile.chunks_exact(TB6).enumerate() {
                        let w = w_slice.as_ptr();
                        let x: [&Q8; 4] = std::array::from_fn(|j| &q[(base + j) * blocks + b]);
                        let mut sum = [_mm256_setzero_si256(); 4];
                        for g in 0..16 {
                            let mut dot: [__m256i; 4] =
                                std::array::from_fn(|j| _mm256_set1_epi32(x[j].neg32_sums[g]));
                            let p = w.add(144 + g * 96);
                            let ql01 = _mm256_loadu_si256(p.cast());
                            let ql23 = _mm256_loadu_si256(p.add(32).cast());
                            let qh = _mm256_loadu_si256(p.add(64).cast());
                            let q0 = _mm256_or_si256(_mm256_and_si256(ql01, mask4), _mm256_and_si256(qh, mask2));
                            let q1 = _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql01), mask4),
                                _mm256_and_si256(_mm256_srli_epi16::<2>(qh), mask2),
                            );
                            let q2 = _mm256_or_si256(
                                _mm256_and_si256(ql23, mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<2>(qh), mask2),
                            );
                            let q3 = _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16::<4>(ql23), mask4),
                                _mm256_and_si256(_mm256_slli_epi16::<4>(qh), mask2),
                            );
                            let off0 = g * 16;
                            for j in 0..4 {
                                let xp = x[j].q.as_ptr().add(off0);
                                dot[j] = $dpbusd(dot[j], q0, _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>())));
                                dot[j] = $dpbusd(dot[j], q1, _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>())));
                                dot[j] = $dpbusd(dot[j], q2, _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>())));
                                dot[j] = $dpbusd(dot[j], q3, _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>())));
                            }
                            let sc = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w.add(16 + g * 8).cast()));
                            for j in 0..4 {
                                sum[j] = _mm256_add_epi32(sum[j], _mm256_mullo_epi32(dot[j], sc));
                            }
                        }
                        let d = _mm256_cvtph_ps(_mm_loadu_si128(w.cast()));
                        for j in 0..4 {
                            acc[j] = _mm256_fmadd_ps(
                                _mm256_cvtepi32_ps(sum[j]),
                                _mm256_mul_ps(d, _mm256_set1_ps(x[j].d)),
                                acc[j],
                            );
                        }
                    }
                    for j in 0..4 {
                        _mm256_storeu_ps(out_col.add((base + j) * out_stride), acc[j]);
                    }
                    base += 4;
                }

                let mut tmp = [0.0f32; 8];
                while base < count {
                    $score1_fn(tile, &q[base * blocks..], blocks, &mut tmp);
                    std::ptr::copy_nonoverlapping(tmp.as_ptr(), out_col.add(base * out_stride), W);
                    base += 1;
                }
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
def_q6_vnni_kernels!(
    q6_score_2tiles_avxvnni,
    q6_score_1tile_avxvnni,
    q6_decode_range_avxvnni,
    q6_many_avxvnni,
    "avx2,fma,f16c,avxvnni",
    _mm256_dpbusd_avx_epi32
);

#[cfg(target_arch = "x86_64")]
def_q6_vnni_kernels!(
    q6_score_2tiles_vnni,
    q6_score_1tile_vnni,
    q6_decode_range_vnni,
    q6_many_vnni,
    "avx2,fma,f16c,avx512vnni,avx512vl",
    _mm256_dpbusd_epi32
);

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn q6_score_2tiles_fma(
    t0: &[u8],
    t1: &[u8],
    q: &[Q8],
    blocks: usize,
    out0: &mut [f32; 8],
    out1: &mut [f32; 8],
) {
    use std::arch::x86_64::*;
    unsafe {
        let mask4 = _mm256_set1_epi8(0x0F);
        let mask2 = _mm256_set1_epi8(0x30);
        let ones = _mm256_set1_epi16(1);
        let w0_base = t0.as_ptr();
        let w1_base = t1.as_ptr();
        let mut acc0 = _mm256_setzero_ps();
        let mut acc1 = _mm256_setzero_ps();
        for b in 0..blocks {
            let w0 = w0_base.add(b * TB6);
            let w1 = w1_base.add(b * TB6);
            let x = &q[b];
            let mut sum0 = _mm256_setzero_si256();
            let mut sum1 = _mm256_setzero_si256();
            for g in 0..16 {
                let xp = x.q.as_ptr().add(g * 16);
                let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));
                let bias = _mm256_set1_epi32(x.neg32_sums[g]);

                let p0 = w0.add(144 + g * 96);
                let ql01 = _mm256_loadu_si256(p0.cast());
                let ql23 = _mm256_loadu_si256(p0.add(32).cast());
                let qh = _mm256_loadu_si256(p0.add(64).cast());
                let q0 = _mm256_or_si256(_mm256_and_si256(ql01, mask4), _mm256_and_si256(qh, mask2));
                let q1 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<4>(ql01), mask4),
                    _mm256_and_si256(_mm256_srli_epi16::<2>(qh), mask2),
                );
                let q2 = _mm256_or_si256(
                    _mm256_and_si256(ql23, mask4),
                    _mm256_and_si256(_mm256_slli_epi16::<2>(qh), mask2),
                );
                let q3 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<4>(ql23), mask4),
                    _mm256_and_si256(_mm256_slli_epi16::<4>(qh), mask2),
                );
                let p01 = _mm256_add_epi16(_mm256_maddubs_epi16(q0, a0), _mm256_maddubs_epi16(q1, a1));
                let p23 = _mm256_add_epi16(_mm256_maddubs_epi16(q2, a2), _mm256_maddubs_epi16(q3, a3));
                let d0 = _mm256_add_epi32(
                    _mm256_add_epi32(_mm256_madd_epi16(p01, ones), _mm256_madd_epi16(p23, ones)),
                    bias,
                );
                let sc0 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w0.add(16 + g * 8).cast()));
                sum0 = _mm256_add_epi32(sum0, _mm256_mullo_epi32(d0, sc0));

                let p1 = w1.add(144 + g * 96);
                let ql01 = _mm256_loadu_si256(p1.cast());
                let ql23 = _mm256_loadu_si256(p1.add(32).cast());
                let qh = _mm256_loadu_si256(p1.add(64).cast());
                let q0 = _mm256_or_si256(_mm256_and_si256(ql01, mask4), _mm256_and_si256(qh, mask2));
                let q1 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<4>(ql01), mask4),
                    _mm256_and_si256(_mm256_srli_epi16::<2>(qh), mask2),
                );
                let q2 = _mm256_or_si256(
                    _mm256_and_si256(ql23, mask4),
                    _mm256_and_si256(_mm256_slli_epi16::<2>(qh), mask2),
                );
                let q3 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<4>(ql23), mask4),
                    _mm256_and_si256(_mm256_slli_epi16::<4>(qh), mask2),
                );
                let p01 = _mm256_add_epi16(_mm256_maddubs_epi16(q0, a0), _mm256_maddubs_epi16(q1, a1));
                let p23 = _mm256_add_epi16(_mm256_maddubs_epi16(q2, a2), _mm256_maddubs_epi16(q3, a3));
                let d1 = _mm256_add_epi32(
                    _mm256_add_epi32(_mm256_madd_epi16(p01, ones), _mm256_madd_epi16(p23, ones)),
                    bias,
                );
                let sc1 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w1.add(16 + g * 8).cast()));
                sum1 = _mm256_add_epi32(sum1, _mm256_mullo_epi32(d1, sc1));
            }
            let xd = _mm256_set1_ps(x.d);
            acc0 = _mm256_fmadd_ps(
                _mm256_cvtepi32_ps(sum0),
                _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(w0.cast())), xd),
                acc0,
            );
            acc1 = _mm256_fmadd_ps(
                _mm256_cvtepi32_ps(sum1),
                _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(w1.cast())), xd),
                acc1,
            );
        }
        _mm256_storeu_ps(out0.as_mut_ptr(), acc0);
        _mm256_storeu_ps(out1.as_mut_ptr(), acc1);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn q6_score_1tile_fma(t0: &[u8], q: &[Q8], blocks: usize, out0: &mut [f32; 8]) {
    use std::arch::x86_64::*;
    unsafe {
        let mask4 = _mm256_set1_epi8(0x0F);
        let mask2 = _mm256_set1_epi8(0x30);
        let ones = _mm256_set1_epi16(1);
        let w0_base = t0.as_ptr();
        let mut acc0 = _mm256_setzero_ps();
        for b in 0..blocks {
            let w0 = w0_base.add(b * TB6);
            let x = &q[b];
            let mut sum0 = _mm256_setzero_si256();
            for g in 0..16 {
                let xp = x.q.as_ptr().add(g * 16);
                let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));
                let p0 = w0.add(144 + g * 96);
                let ql01 = _mm256_loadu_si256(p0.cast());
                let ql23 = _mm256_loadu_si256(p0.add(32).cast());
                let qh = _mm256_loadu_si256(p0.add(64).cast());
                let q0 = _mm256_or_si256(_mm256_and_si256(ql01, mask4), _mm256_and_si256(qh, mask2));
                let q1 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<4>(ql01), mask4),
                    _mm256_and_si256(_mm256_srli_epi16::<2>(qh), mask2),
                );
                let q2 = _mm256_or_si256(
                    _mm256_and_si256(ql23, mask4),
                    _mm256_and_si256(_mm256_slli_epi16::<2>(qh), mask2),
                );
                let q3 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<4>(ql23), mask4),
                    _mm256_and_si256(_mm256_slli_epi16::<4>(qh), mask2),
                );
                let p01 = _mm256_add_epi16(_mm256_maddubs_epi16(q0, a0), _mm256_maddubs_epi16(q1, a1));
                let p23 = _mm256_add_epi16(_mm256_maddubs_epi16(q2, a2), _mm256_maddubs_epi16(q3, a3));
                let d0 = _mm256_add_epi32(
                    _mm256_add_epi32(_mm256_madd_epi16(p01, ones), _mm256_madd_epi16(p23, ones)),
                    _mm256_set1_epi32(x.neg32_sums[g]),
                );
                let sc0 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w0.add(16 + g * 8).cast()));
                sum0 = _mm256_add_epi32(sum0, _mm256_mullo_epi32(d0, sc0));
            }
            acc0 = _mm256_fmadd_ps(
                _mm256_cvtepi32_ps(sum0),
                _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(w0.cast())), _mm256_set1_ps(x.d)),
                acc0,
            );
        }
        _mm256_storeu_ps(out0.as_mut_ptr(), acc0);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn q6_decode_range_fma(
    data: &[u8],
    q: &[Q8],
    blocks: usize,
    tile_bytes: usize,
    t_start: usize,
    t_end: usize,
    out_ptr: *mut f32,
) {
    unsafe {
        let mut t = t_start;
        let mut tmp0 = [0.0f32; 8];
        let mut tmp1 = [0.0f32; 8];
        while t + 1 < t_end {
            q6_score_2tiles_fma(
                &data[t * tile_bytes..(t + 1) * tile_bytes],
                &data[(t + 1) * tile_bytes..(t + 2) * tile_bytes],
                q,
                blocks,
                &mut tmp0,
                &mut tmp1,
            );
            std::ptr::copy_nonoverlapping(tmp0.as_ptr(), out_ptr.add(t * W), W);
            std::ptr::copy_nonoverlapping(tmp1.as_ptr(), out_ptr.add((t + 1) * W), W);
            t += 2;
        }
        if t < t_end {
            q6_score_1tile_fma(
                &data[t * tile_bytes..(t + 1) * tile_bytes],
                q,
                blocks,
                &mut tmp0,
            );
            std::ptr::copy_nonoverlapping(tmp0.as_ptr(), out_ptr.add(t * W), W);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn q6_many_fma(
    tile: &[u8],
    q: &[Q8],
    blocks: usize,
    out_col: *mut f32,
    out_stride: usize,
    count: usize,
) {
    use std::arch::x86_64::*;
    unsafe {
        let mask4 = _mm256_set1_epi8(0x0F);
        let mask2 = _mm256_set1_epi8(0x30);
        let ones = _mm256_set1_epi16(1);
        let mut base = 0;
        while base + 4 <= count {
            let mut acc = [_mm256_setzero_ps(); 4];
            for (b, w_slice) in tile.chunks_exact(TB6).enumerate() {
                let w = w_slice.as_ptr();
                let x: [&Q8; 4] = std::array::from_fn(|j| &q[(base + j) * blocks + b]);
                let mut sum = [_mm256_setzero_si256(); 4];
                for g in 0..16 {
                    let p = w.add(144 + g * 96);
                    let ql01 = _mm256_loadu_si256(p.cast());
                    let ql23 = _mm256_loadu_si256(p.add(32).cast());
                    let qh = _mm256_loadu_si256(p.add(64).cast());
                    let q0 = _mm256_or_si256(_mm256_and_si256(ql01, mask4), _mm256_and_si256(qh, mask2));
                    let q1 = _mm256_or_si256(
                        _mm256_and_si256(_mm256_srli_epi16::<4>(ql01), mask4),
                        _mm256_and_si256(_mm256_srli_epi16::<2>(qh), mask2),
                    );
                    let q2 = _mm256_or_si256(
                        _mm256_and_si256(ql23, mask4),
                        _mm256_and_si256(_mm256_slli_epi16::<2>(qh), mask2),
                    );
                    let q3 = _mm256_or_si256(
                        _mm256_and_si256(_mm256_srli_epi16::<4>(ql23), mask4),
                        _mm256_and_si256(_mm256_slli_epi16::<4>(qh), mask2),
                    );
                    let sc = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w.add(16 + g * 8).cast()));
                    let off = g * 16;
                    for j in 0..4 {
                        let xp = x[j].q.as_ptr().add(off);
                        let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                        let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                        let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                        let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));
                        let p01 = _mm256_add_epi16(_mm256_maddubs_epi16(q0, a0), _mm256_maddubs_epi16(q1, a1));
                        let p23 = _mm256_add_epi16(_mm256_maddubs_epi16(q2, a2), _mm256_maddubs_epi16(q3, a3));
                        let d = _mm256_add_epi32(
                            _mm256_add_epi32(_mm256_madd_epi16(p01, ones), _mm256_madd_epi16(p23, ones)),
                            _mm256_set1_epi32(x[j].neg32_sums[g]),
                        );
                        sum[j] = _mm256_add_epi32(sum[j], _mm256_mullo_epi32(d, sc));
                    }
                }
                let d = _mm256_cvtph_ps(_mm_loadu_si128(w.cast()));
                for j in 0..4 {
                    acc[j] = _mm256_fmadd_ps(
                        _mm256_cvtepi32_ps(sum[j]),
                        _mm256_mul_ps(d, _mm256_set1_ps(x[j].d)),
                        acc[j],
                    );
                }
            }
            for j in 0..4 {
                _mm256_storeu_ps(out_col.add((base + j) * out_stride), acc[j]);
            }
            base += 4;
        }
        let mut tmp = [0.0f32; 8];
        while base < count {
            q6_score_1tile_fma(tile, &q[base * blocks..], blocks, &mut tmp);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), out_col.add(base * out_stride), W);
            base += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn q6_score_1tile_avx2(t0: &[u8], q: &[Q8], blocks: usize, out0: &mut [f32; 8]) {
    use std::arch::x86_64::*;
    unsafe {
        let mask4 = _mm256_set1_epi8(0x0F);
        let mask2 = _mm256_set1_epi8(0x30);
        let ones = _mm256_set1_epi16(1);
        let w0_base = t0.as_ptr();
        let mut acc0 = _mm256_setzero_ps();
        for b in 0..blocks {
            let w0 = w0_base.add(b * TB6);
            let x = &q[b];
            let mut sum0 = _mm256_setzero_si256();
            for g in 0..16 {
                let xp = x.q.as_ptr().add(g * 16);
                let a0 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.cast::<i32>()));
                let a1 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(4).cast::<i32>()));
                let a2 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(8).cast::<i32>()));
                let a3 = _mm256_set1_epi32(std::ptr::read_unaligned(xp.add(12).cast::<i32>()));
                let p0 = w0.add(144 + g * 96);
                let ql01 = _mm256_loadu_si256(p0.cast());
                let ql23 = _mm256_loadu_si256(p0.add(32).cast());
                let qh = _mm256_loadu_si256(p0.add(64).cast());
                let q0 = _mm256_or_si256(_mm256_and_si256(ql01, mask4), _mm256_and_si256(qh, mask2));
                let q1 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<4>(ql01), mask4),
                    _mm256_and_si256(_mm256_srli_epi16::<2>(qh), mask2),
                );
                let q2 = _mm256_or_si256(
                    _mm256_and_si256(ql23, mask4),
                    _mm256_and_si256(_mm256_slli_epi16::<2>(qh), mask2),
                );
                let q3 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16::<4>(ql23), mask4),
                    _mm256_and_si256(_mm256_slli_epi16::<4>(qh), mask2),
                );
                let p01 = _mm256_add_epi16(_mm256_maddubs_epi16(q0, a0), _mm256_maddubs_epi16(q1, a1));
                let p23 = _mm256_add_epi16(_mm256_maddubs_epi16(q2, a2), _mm256_maddubs_epi16(q3, a3));
                let d0 = _mm256_add_epi32(
                    _mm256_add_epi32(_mm256_madd_epi16(p01, ones), _mm256_madd_epi16(p23, ones)),
                    _mm256_set1_epi32(x.neg32_sums[g]),
                );
                let sc0 = _mm256_cvtepi8_epi32(_mm_loadl_epi64(w0.add(16 + g * 8).cast()));
                sum0 = _mm256_add_epi32(sum0, _mm256_mullo_epi32(d0, sc0));
            }
            let d0 = load_f16x8_fallback(w0);
            acc0 = _mm256_add_ps(
                acc0,
                _mm256_mul_ps(
                    _mm256_cvtepi32_ps(sum0),
                    _mm256_mul_ps(d0, _mm256_set1_ps(x.d)),
                ),
            );
        }
        _mm256_storeu_ps(out0.as_mut_ptr(), acc0);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn q6_decode_range_avx2(
    data: &[u8],
    q: &[Q8],
    blocks: usize,
    tile_bytes: usize,
    t_start: usize,
    t_end: usize,
    out_ptr: *mut f32,
) {
    unsafe {
        let mut tmp = [0.0f32; 8];
        for t in t_start..t_end {
            q6_score_1tile_avx2(&data[t * tile_bytes..(t + 1) * tile_bytes], q, blocks, &mut tmp);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), out_ptr.add(t * W), W);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn q6_many_avx2(
    tile: &[u8],
    q: &[Q8],
    blocks: usize,
    out_col: *mut f32,
    out_stride: usize,
    count: usize,
) {
    unsafe {
        let mut tmp = [0.0f32; 8];
        for base in 0..count {
            q6_score_1tile_avx2(tile, &q[base * blocks..], blocks, &mut tmp);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), out_col.add(base * out_stride), W);
        }
    }
}
