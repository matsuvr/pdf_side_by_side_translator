use crate::{
    Result, err,
    gguf::{Gguf, Tensor},
    pool::Pool,
};

pub fn f16(x: u16) -> f32 {
    let sign = ((x as u32) & 0x8000) << 16;
    let exp = (x >> 10) & 31;
    let frac = (x & 1023) as u32;
    match exp {
        0 => {
            if frac == 0 {
                f32::from_bits(sign)
            } else {
                let v = frac as f32 * 2f32.powi(-24);
                if sign != 0 { -v } else { v }
            }
        }
        31 => f32::from_bits(sign | 0x7f800000 | (frac << 13)),
        _ => f32::from_bits(sign | (((exp as u32) + 112) << 23) | (frac << 13)),
    }
}

pub fn bf16(x: u16) -> f32 {
    f32::from_bits((x as u32) << 16)
}

fn h(b: &[u8], i: usize) -> f32 {
    f16(u16::from_le_bytes([b[i], b[i + 1]]))
}

#[inline(always)]
pub(crate) fn sm(b: &[u8], j: usize) -> (i32, i32) {
    if j < 4 {
        ((b[j] & 63) as i32, (b[j + 4] & 63) as i32)
    } else {
        (
            ((b[j + 4] & 15) | ((b[j - 4] >> 6) << 4)) as i32,
            ((b[j + 4] >> 4) | ((b[j] >> 6) << 4)) as i32,
        )
    }
}

#[repr(C, align(32))]
#[derive(Clone, Copy)]
pub(crate) struct Q8 {
    pub(crate) d: f32,
    pub(crate) q: [i8; 256],
    pub(crate) sums: [i32; 16],
    pub(crate) sums16_pair: [i32; 8],
    pub(crate) sums32: [i32; 8],
    pub(crate) sums32_pair: [i32; 4],
    pub(crate) neg32_sums: [i32; 16],
    pub(crate) neg61_sums: [i32; 16],
}

impl Default for Q8 {
    fn default() -> Self {
        Self {
            d: 0.0,
            q: [0; 256],
            sums: [0; 16],
            sums16_pair: [0; 8],
            sums32: [0; 8],
            sums32_pair: [0; 4],
            neg32_sums: [0; 16],
            neg61_sums: [0; 16],
        }
    }
}

impl Q8 {
    #[cfg(test)]
    pub(crate) fn new(x: &[f32]) -> Self {
        let mut out = Self::default();
        Self::quantize_into(x, &mut out);
        out
    }

    #[inline]
    pub(crate) fn quantize_into(x: &[f32], dst: &mut Self) {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") {
            unsafe { Self::avx_into(x, dst) };
            return;
        }
        Self::scalar_into(x, dst);
    }

    pub(crate) fn quantize_slice(pool: &Pool, x: &[f32], dst: &mut [Self]) {
        let total = dst.len();
        debug_assert_eq!(x.len(), total * 256);
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = std::is_x86_feature_detected!("avx2");
        if total >= 32 && pool.num_threads() > 1 {
            let dst_addr = dst.as_mut_ptr() as usize;
            let nth = pool.num_threads().min(total / 8).max(1);
            pool.dispatch(nth, |ith, nth| {
                let start = ith * total / nth;
                let end = (ith + 1) * total / nth;
                let slice = unsafe {
                    std::slice::from_raw_parts_mut((dst_addr as *mut Self).add(start), end - start)
                };
                for (k, d) in slice.iter_mut().enumerate() {
                    let blk = start + k;
                    let src = &x[blk * 256..(blk + 1) * 256];
                    #[cfg(target_arch = "x86_64")]
                    if use_avx2 {
                        unsafe { Self::avx_into(src, d) };
                        continue;
                    }
                    Self::scalar_into(src, d);
                }
            });
        } else {
            for (blk, d) in dst.iter_mut().enumerate() {
                let src = &x[blk * 256..(blk + 1) * 256];
                #[cfg(target_arch = "x86_64")]
                if use_avx2 {
                    unsafe { Self::avx_into(src, d) };
                    continue;
                }
                Self::scalar_into(src, d);
            }
        }
    }

    fn scalar_into(x: &[f32], out: &mut Self) {
        let mut max = 0.0f32;
        for &v in x {
            if v.abs() > max.abs() {
                max = v;
            }
        }
        if max == 0.0 {
            *out = Self::default();
            return;
        }
        let inv = -127.0 / max;
        out.d = 1.0 / inv;
        out.sums = [0; 16];
        for i in 0..256 {
            let q = (x[i] * inv).round_ties_even().clamp(-128., 127.) as i8;
            out.q[i] = q;
            out.sums[i / 16] += q as i32;
        }
        for g in 0..8 {
            out.sums32[g] = out.sums[2 * g] + out.sums[2 * g + 1];
            let a16 = (out.sums[2 * g] as i16) as u16 as u32;
            let b16 = (out.sums[2 * g + 1] as i16) as u16 as u32;
            out.sums16_pair[g] = (a16 | (b16 << 16)) as i32;
        }
        for p in 0..4 {
            let a = (out.sums32[2 * p] as i16) as u16 as u32;
            let b = (out.sums32[2 * p + 1] as i16) as u16 as u32;
            out.sums32_pair[p] = (a | (b << 16)) as i32;
        }
        for g in 0..16 {
            out.neg32_sums[g] = -32 * out.sums[g];
            out.neg61_sums[g] = -61 * out.sums[g];
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn avx_into(x: &[f32], out: &mut Self) {
        use std::arch::x86_64::*;
        unsafe {
            let xp = x.as_ptr();
            let sign = _mm256_set1_ps(-0.0);
            let mut m0 = _mm256_setzero_ps();
            let mut m1 = _mm256_setzero_ps();
            let mut m2 = _mm256_setzero_ps();
            let mut m3 = _mm256_setzero_ps();
            for i in (0..256).step_by(32) {
                m0 = _mm256_max_ps(m0, _mm256_andnot_ps(sign, _mm256_loadu_ps(xp.add(i))));
                m1 = _mm256_max_ps(m1, _mm256_andnot_ps(sign, _mm256_loadu_ps(xp.add(i + 8))));
                m2 = _mm256_max_ps(m2, _mm256_andnot_ps(sign, _mm256_loadu_ps(xp.add(i + 16))));
                m3 = _mm256_max_ps(m3, _mm256_andnot_ps(sign, _mm256_loadu_ps(xp.add(i + 24))));
            }
            let mv = _mm256_max_ps(_mm256_max_ps(m0, m1), _mm256_max_ps(m2, m3));
            let lo = _mm256_castps256_ps128(mv);
            let hi = _mm256_extractf128_ps::<1>(mv);
            let m128 = _mm_max_ps(lo, hi);
            let m128 = _mm_max_ps(m128, _mm_movehl_ps(m128, m128));
            let m128 = _mm_max_ss(m128, _mm_shuffle_ps::<1>(m128, m128));
            let absmax = _mm_cvtss_f32(m128);
            if absmax == 0.0 {
                *out = Self::default();
                return;
            }
            // Find the first lane with |v| == absmax to match Q8::scalar_into bit-for-bit.
            let v_absmax = _mm256_set1_ps(absmax);
            let mut max = absmax;
            for i in (0..256).step_by(8) {
                let v = _mm256_loadu_ps(xp.add(i));
                let eq = _mm256_cmp_ps::<_CMP_EQ_OQ>(_mm256_andnot_ps(sign, v), v_absmax);
                let mask = _mm256_movemask_ps(eq) as u32;
                if mask != 0 {
                    max = *xp.add(i + mask.trailing_zeros() as usize);
                    break;
                }
            }
            let inv = -127.0 / max;
            out.d = 1.0 / inv;
            let a = _mm256_set1_ps(inv);
            let ones8 = _mm256_set1_epi8(1);
            let ones16 = _mm256_set1_epi16(1);
            let qp = out.q.as_mut_ptr();
            for g in 0..8 {
                let base = xp.add(g * 32);
                let c0 = _mm256_cvttps_epi32(_mm256_round_ps::<
                    { _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC },
                >(_mm256_mul_ps(
                    _mm256_loadu_ps(base),
                    a,
                )));
                let c1 = _mm256_cvttps_epi32(_mm256_round_ps::<
                    { _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC },
                >(_mm256_mul_ps(
                    _mm256_loadu_ps(base.add(8)),
                    a,
                )));
                let c2 = _mm256_cvttps_epi32(_mm256_round_ps::<
                    { _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC },
                >(_mm256_mul_ps(
                    _mm256_loadu_ps(base.add(16)),
                    a,
                )));
                let c3 = _mm256_cvttps_epi32(_mm256_round_ps::<
                    { _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC },
                >(_mm256_mul_ps(
                    _mm256_loadu_ps(base.add(24)),
                    a,
                )));
                let p0 = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(c0, c1));
                let p1 = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(c2, c3));
                let p = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi16(p0, p1));
                _mm256_storeu_si256(qp.add(g * 32).cast(), p);

                let s32 = _mm256_madd_epi16(_mm256_maddubs_epi16(ones8, p), ones16);
                let lo128 = _mm256_castsi256_si128(s32);
                let hi128 = _mm256_extracti128_si256::<1>(s32);
                let lo_s = _mm_add_epi32(lo128, _mm_srli_si128::<8>(lo128));
                let s0 = _mm_cvtsi128_si32(_mm_add_epi32(lo_s, _mm_srli_si128::<4>(lo_s)));
                let hi_s = _mm_add_epi32(hi128, _mm_srli_si128::<8>(hi128));
                let s1 = _mm_cvtsi128_si32(_mm_add_epi32(hi_s, _mm_srli_si128::<4>(hi_s)));
                out.sums[2 * g] = s0;
                out.sums[2 * g + 1] = s1;
                let a16 = (s0 as i16) as u16 as u32;
                let b16 = (s1 as i16) as u16 as u32;
                out.sums16_pair[g] = (a16 | (b16 << 16)) as i32;
                out.sums32[g] = s0 + s1;
                out.neg32_sums[2 * g] = -32 * s0;
                out.neg32_sums[2 * g + 1] = -32 * s1;
                out.neg61_sums[2 * g] = -61 * s0;
                out.neg61_sums[2 * g + 1] = -61 * s1;
            }
            for p in 0..4 {
                let lo16 = (out.sums32[2 * p] as i16) as u16 as u32;
                let hi16 = (out.sums32[2 * p + 1] as i16) as u16 as u32;
                out.sums32_pair[p] = (lo16 | (hi16 << 16)) as i32;
            }
        }
    }
}

type Dot = fn(&[u8], &[i8]) -> i32;
fn scalar(a: &[u8], b: &[i8]) -> i32 {
    a.iter().zip(b).map(|(&x, &y)| x as i32 * y as i32).sum()
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn dot32(
    a: std::arch::x86_64::__m256i,
    b: std::arch::x86_64::__m256i,
) -> std::arch::x86_64::__m256i {
    use std::arch::x86_64::*;
    _mm256_madd_epi16(_mm256_maddubs_epi16(a, b), _mm256_set1_epi16(1))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn hsum(a: std::arch::x86_64::__m256i) -> i32 {
    use std::arch::x86_64::*;
    let mut out = [0i32; 8];
    unsafe { _mm256_storeu_si256(out.as_mut_ptr().cast(), a) };
    out.iter().sum()
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn q4_avx(b: &[u8], x: &Q8) -> f32 {
    use std::arch::x86_64::*;
    unsafe {
        let mask = _mm256_set1_epi8(15);
        let mut acc = _mm256_setzero_si256();
        let mut mins = 0;
        for pair in 0..4 {
            let packed = _mm256_loadu_si256(b.as_ptr().add(16 + pair * 32).cast());
            for half in 0..2 {
                let j = pair * 2 + half;
                let q = if half == 0 {
                    _mm256_and_si256(packed, mask)
                } else {
                    _mm256_and_si256(_mm256_srli_epi16::<4>(packed), mask)
                };
                let y = _mm256_loadu_si256(x.q.as_ptr().add(j * 32).cast());
                let (s, m) = sm(&b[4..16], j);
                acc = _mm256_add_epi32(acc, _mm256_mullo_epi32(dot32(q, y), _mm256_set1_epi32(s)));
                mins += m * x.sums32[j];
            }
        }
        x.d * (h(b, 0) * hsum(acc) as f32 - h(b, 2) * mins as f32)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn q6_avx(b: &[u8], x: &Q8) -> f32 {
    use std::arch::x86_64::*;
    unsafe {
        let mask4 = _mm256_set1_epi8(15);
        let mask2 = _mm256_set1_epi8(3);
        let mut acc = _mm256_setzero_si256();
        let mut correction = 0;
        for half in 0..2 {
            let lo0 = _mm256_loadu_si256(b.as_ptr().add(half * 64).cast());
            let lo1 = _mm256_loadu_si256(b.as_ptr().add(half * 64 + 32).cast());
            let hi = _mm256_loadu_si256(b.as_ptr().add(128 + half * 32).cast());
            for group in 0..4 {
                let lo = if group % 2 == 0 { lo0 } else { lo1 };
                let lo = if group < 2 {
                    _mm256_and_si256(lo, mask4)
                } else {
                    _mm256_and_si256(_mm256_srli_epi16::<4>(lo), mask4)
                };
                let hh = match group {
                    0 => hi,
                    1 => _mm256_srli_epi16::<2>(hi),
                    2 => _mm256_srli_epi16::<4>(hi),
                    _ => _mm256_srli_epi16::<6>(hi),
                };
                let q = _mm256_or_si256(lo, _mm256_slli_epi16::<4>(_mm256_and_si256(hh, mask2)));
                let j = half * 4 + group;
                let y = _mm256_loadu_si256(x.q.as_ptr().add(j * 32).cast());
                let s0 = b[192 + 2 * j] as i8 as i32;
                let s1 = b[193 + 2 * j] as i8 as i32;
                let weights = _mm256_setr_epi32(s0, s0, s0, s0, s1, s1, s1, s1);
                acc = _mm256_add_epi32(acc, _mm256_mullo_epi32(dot32(q, y), weights));
                correction += 32 * (s0 * x.sums[2 * j] + s1 * x.sums[2 * j + 1]);
            }
        }
        h(b, 208) * x.d * (hsum(acc) - correction) as f32
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,avx512f,avx512vl,avx512vnni")]
unsafe fn q4_vnni(b: &[u8], x: &Q8) -> f32 {
    use std::arch::x86_64::*;
    unsafe {
        let mask = _mm256_set1_epi8(15);
        let mut acc = _mm256_setzero_si256();
        let mut mins = 0;
        for pair in 0..4 {
            let packed = _mm256_loadu_si256(b.as_ptr().add(16 + pair * 32).cast());
            for half in 0..2 {
                let j = pair * 2 + half;
                let q = if half == 0 {
                    _mm256_and_si256(packed, mask)
                } else {
                    _mm256_and_si256(_mm256_srli_epi16::<4>(packed), mask)
                };
                let y = _mm256_loadu_si256(x.q.as_ptr().add(j * 32).cast());
                let (s, m) = sm(&b[4..16], j);
                acc = _mm256_add_epi32(
                    acc,
                    _mm256_mullo_epi32(
                        _mm256_dpbusd_epi32(_mm256_setzero_si256(), q, y),
                        _mm256_set1_epi32(s),
                    ),
                );
                mins += m * x.sums32[j];
            }
        }
        x.d * (h(b, 0) * hsum(acc) as f32 - h(b, 2) * mins as f32)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,avx512f,avx512vl,avx512vnni")]
unsafe fn q6_vnni(b: &[u8], x: &Q8) -> f32 {
    use std::arch::x86_64::*;
    unsafe {
        let mask4 = _mm256_set1_epi8(15);
        let mask2 = _mm256_set1_epi8(3);
        let mut acc = _mm256_setzero_si256();
        let mut correction = 0;
        for half in 0..2 {
            let lo0 = _mm256_loadu_si256(b.as_ptr().add(half * 64).cast());
            let lo1 = _mm256_loadu_si256(b.as_ptr().add(half * 64 + 32).cast());
            let hi = _mm256_loadu_si256(b.as_ptr().add(128 + half * 32).cast());
            for group in 0..4 {
                let lo = if group % 2 == 0 { lo0 } else { lo1 };
                let lo = if group < 2 {
                    _mm256_and_si256(lo, mask4)
                } else {
                    _mm256_and_si256(_mm256_srli_epi16::<4>(lo), mask4)
                };
                let hh = match group {
                    0 => hi,
                    1 => _mm256_srli_epi16::<2>(hi),
                    2 => _mm256_srli_epi16::<4>(hi),
                    _ => _mm256_srli_epi16::<6>(hi),
                };
                let q = _mm256_or_si256(lo, _mm256_slli_epi16::<4>(_mm256_and_si256(hh, mask2)));
                let j = half * 4 + group;
                let y = _mm256_loadu_si256(x.q.as_ptr().add(j * 32).cast());
                let s0 = b[192 + 2 * j] as i8 as i32;
                let s1 = b[193 + 2 * j] as i8 as i32;
                let weights = _mm256_setr_epi32(s0, s0, s0, s0, s1, s1, s1, s1);
                acc = _mm256_add_epi32(
                    acc,
                    _mm256_mullo_epi32(_mm256_dpbusd_epi32(_mm256_setzero_si256(), q, y), weights),
                );
                correction += 32 * (s0 * x.sums[2 * j] + s1 * x.sums[2 * j + 1]);
            }
        }
        h(b, 208) * x.d * (hsum(acc) - correction) as f32
    }
}

type Kernel = fn(&[u8], &Q8) -> f32;
fn q4_scalar(b: &[u8], x: &Q8) -> f32 {
    q4_dot(b, x, scalar)
}
fn q6_scalar(b: &[u8], x: &Q8) -> f32 {
    q6_dot(b, x, scalar)
}
#[cfg(target_arch = "x86_64")]
fn q4_simd(b: &[u8], x: &Q8) -> f32 {
    unsafe { q4_avx(b, x) }
}
#[cfg(target_arch = "x86_64")]
fn q6_simd(b: &[u8], x: &Q8) -> f32 {
    unsafe { q6_avx(b, x) }
}
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn neon_inner(a: &[u8], b: &[i8]) -> i32 {
    use std::arch::aarch64::*;
    unsafe {
        let mut i = 0;
        let mut sum = 0i32;
        while i + 16 <= a.len() {
            let x = vreinterpretq_s8_u8(vld1q_u8(a.as_ptr().add(i)));
            let y = vld1q_s8(b.as_ptr().add(i));
            sum += vaddlvq_s16(vmull_s8(vget_low_s8(x), vget_low_s8(y)));
            sum += vaddlvq_s16(vmull_s8(vget_high_s8(x), vget_high_s8(y)));
            i += 16;
        }
        sum + scalar(&a[i..], &b[i..])
    }
}
#[cfg(target_arch = "aarch64")]
fn neon_dot(a: &[u8], b: &[i8]) -> i32 {
    unsafe { neon_inner(a, b) }
}
#[cfg(target_arch = "aarch64")]
fn q4_neon(b: &[u8], x: &Q8) -> f32 {
    q4_dot(b, x, neon_dot)
}
#[cfg(target_arch = "aarch64")]
fn q6_neon(b: &[u8], x: &Q8) -> f32 {
    q6_dot(b, x, neon_dot)
}
#[cfg(target_arch = "x86_64")]
fn q4_vnni_dispatch(b: &[u8], x: &Q8) -> f32 {
    unsafe { q4_vnni(b, x) }
}
#[cfg(target_arch = "x86_64")]
fn q6_vnni_dispatch(b: &[u8], x: &Q8) -> f32 {
    unsafe { q6_vnni(b, x) }
}

fn kernel(ty: u32) -> Kernel {
    #[cfg(target_arch = "x86_64")]
    if !cfg!(feature = "force-avx2")
        && std::is_x86_feature_detected!("avx512vnni")
        && std::is_x86_feature_detected!("avx512vl")
        && std::is_x86_feature_detected!("avx512f")
        && std::is_x86_feature_detected!("avx2")
    {
        return if ty == 12 {
            q4_vnni_dispatch
        } else {
            q6_vnni_dispatch
        };
    }
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        return if ty == 12 { q4_simd } else { q6_simd };
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        return if ty == 12 { q4_neon } else { q6_neon };
    }
    if ty == 12 { q4_scalar } else { q6_scalar }
}

fn q4_dot(b: &[u8], x: &Q8, dot: Dot) -> f32 {
    let d = h(b, 0);
    let m = h(b, 2);
    let s = &b[4..16];
    let qs = &b[16..];
    let mut sum = 0;
    let mut mins = 0;
    let mut q = [0u8; 32];
    for j in 0..8 {
        let (scale, minimum) = sm(s, j);
        let start = (j / 2) * 32;
        for i in 0..32 {
            q[i] = if j % 2 == 0 {
                qs[start + i] & 15
            } else {
                qs[start + i] >> 4
            };
        }
        sum += scale * dot(&q, &x.q[j * 32..j * 32 + 32]);
        mins += minimum * x.sums32[j];
    }
    x.d * (d * sum as f32 - m * mins as f32)
}

#[inline(always)]
pub(crate) fn unpack_q6_block(b: &[u8], out: &mut [u8; 256]) {
    for half in 0..2 {
        let ql = &b[half * 64..half * 64 + 64];
        let qh = &b[128 + half * 32..128 + half * 32 + 32];
        let base = half * 128;
        for l in 0..32 {
            let a = ql[l];
            let c = ql[32 + l];
            let hi = qh[l];
            out[base + l] = (a & 0x0F) | ((hi & 0x03) << 4);
            out[base + 32 + l] = (c & 0x0F) | (((hi >> 2) & 0x03) << 4);
            out[base + 64 + l] = (a >> 4) | (((hi >> 4) & 0x03) << 4);
            out[base + 96 + l] = (c >> 4) | (((hi >> 6) & 0x03) << 4);
        }
    }
}

fn q6_dot(b: &[u8], x: &Q8, dot: Dot) -> f32 {
    let mut q = [0u8; 256];
    unpack_q6_block(b, &mut q);
    let mut sum = 0;
    for n in 0..16 {
        let scale = b[192 + n] as i8 as i32;
        sum += scale * (dot(&q[n * 16..n * 16 + 16], &x.q[n * 16..n * 16 + 16]) - 32 * x.sums[n]);
    }
    h(b, 208) * x.d * sum as f32
}

fn q5_dot(b: &[u8], x: &Q8, dot: Dot) -> f32 {
    let d = h(b, 0);
    let m = h(b, 2);
    let s = &b[4..16];
    let qh = &b[16..48];
    let qs = &b[48..176];
    let mut sum = 0;
    let mut mins = 0;
    let mut q = [0u8; 32];
    for j in 0..8 {
        let (scale, minimum) = sm(s, j);
        let start = (j / 2) * 32;
        let bit = 1u8 << j;
        for i in 0..32 {
            let lo = if j % 2 == 0 {
                qs[start + i] & 15
            } else {
                qs[start + i] >> 4
            };
            let hi = if (qh[i] & bit) != 0 { 16 } else { 0 };
            q[i] = lo | hi;
        }
        sum += scale * dot(&q, &x.q[j * 32..j * 32 + 32]);
        mins += minimum * x.sums32[j];
    }
    x.d * (d * sum as f32 - m * mins as f32)
}

fn generic_row_dot(ty: u32, row: &[u8], x: &[f32]) -> f32 {
    match ty {
        0 => row
            .chunks_exact(4)
            .zip(x)
            .map(|(b, &xv)| f32::from_le_bytes(b.try_into().unwrap()) * xv)
            .sum(),
        1 => row
            .chunks_exact(2)
            .zip(x)
            .map(|(b, &xv)| f16(u16::from_le_bytes([b[0], b[1]])) * xv)
            .sum(),
        30 => row
            .chunks_exact(2)
            .zip(x)
            .map(|(b, &xv)| bf16(u16::from_le_bytes([b[0], b[1]])) * xv)
            .sum(),
        2 => {
            let mut acc = 0.0f32;
            for (blk, xv) in row.chunks_exact(18).zip(x.chunks_exact(32)) {
                let d = h(blk, 0);
                let qs = &blk[2..18];
                let mut s = 0.0f32;
                for i in 0..16 {
                    s += ((qs[i] & 15) as i32 - 8) as f32 * xv[i];
                    s += ((qs[i] >> 4) as i32 - 8) as f32 * xv[i + 16];
                }
                acc += d * s;
            }
            acc
        }
        8 => {
            let mut acc = 0.0f32;
            for (blk, xv) in row.chunks_exact(34).zip(x.chunks_exact(32)) {
                let d = h(blk, 0);
                let qs = &blk[2..34];
                let mut s = 0.0f32;
                for i in 0..32 {
                    s += (qs[i] as i8 as f32) * xv[i];
                }
                acc += d * s;
            }
            acc
        }
        _ => unreachable!(),
    }
}

pub fn row_into(g: &Gguf, t: &Tensor, index: usize, out: &mut [f32]) -> Result<()> {
    let n = t.dims[0];
    if out.len() != n {
        return Err(err("row buffer mismatch"));
    }
    let data = g.data(t);
    let bs = match t.ty {
        0 => 4 * n,
        1 | 30 => 2 * n,
        2 => 18 * n / 32,
        8 => 34 * n / 32,
        12 => 144 * n / 256,
        13 => 176 * n / 256,
        14 => 210 * n / 256,
        _ => return Err(err("bad row type")),
    };
    let start = index.checked_mul(bs).ok_or_else(|| err("row overflow"))?;
    let b = data
        .get(start..start + bs)
        .ok_or_else(|| err("row out of bounds"))?;
    match t.ty {
        0 => {
            for (dst, src) in out.iter_mut().zip(b.chunks_exact(4)) {
                *dst = f32::from_le_bytes(src.try_into().unwrap());
            }
        }
        1 => {
            for (dst, src) in out.iter_mut().zip(b.chunks_exact(2)) {
                *dst = f16(u16::from_le_bytes([src[0], src[1]]));
            }
        }
        30 => {
            for (dst, src) in out.iter_mut().zip(b.chunks_exact(2)) {
                *dst = bf16(u16::from_le_bytes([src[0], src[1]]));
            }
        }
        2 => {
            for (blk_out, blk) in out.chunks_exact_mut(32).zip(b.chunks_exact(18)) {
                let d = h(blk, 0);
                let qs = &blk[2..18];
                for i in 0..16 {
                    blk_out[i] = d * ((qs[i] & 15) as i32 - 8) as f32;
                    blk_out[i + 16] = d * ((qs[i] >> 4) as i32 - 8) as f32;
                }
            }
        }
        8 => {
            for (blk_out, blk) in out.chunks_exact_mut(32).zip(b.chunks_exact(34)) {
                let d = h(blk, 0);
                let qs = &blk[2..34];
                for i in 0..32 {
                    blk_out[i] = d * (qs[i] as i8 as f32);
                }
            }
        }
        12 => {
            for (blk_out, blk) in out.chunks_exact_mut(256).zip(b.chunks_exact(144)) {
                let d = h(blk, 0);
                let dmin = h(blk, 2);
                for j in 0..8 {
                    let (s, m) = sm(&blk[4..16], j);
                    let ds = d * s as f32;
                    let dm = dmin * m as f32;
                    let qs = &blk[16 + (j / 2) * 32..16 + (j / 2) * 32 + 32];
                    let dst = &mut blk_out[j * 32..j * 32 + 32];
                    if j % 2 == 0 {
                        for i in 0..32 {
                            dst[i] = ds * (qs[i] & 15) as f32 - dm;
                        }
                    } else {
                        for i in 0..32 {
                            dst[i] = ds * (qs[i] >> 4) as f32 - dm;
                        }
                    }
                }
            }
        }
        13 => {
            for (blk_out, blk) in out.chunks_exact_mut(256).zip(b.chunks_exact(176)) {
                let d = h(blk, 0);
                let dmin = h(blk, 2);
                let qh = &blk[16..48];
                let qs = &blk[48..176];
                for j in 0..8 {
                    let (s, m) = sm(&blk[4..16], j);
                    let ds = d * s as f32;
                    let dm = dmin * m as f32;
                    let bit = 1u8 << j;
                    let start = (j / 2) * 32;
                    let dst = &mut blk_out[j * 32..j * 32 + 32];
                    for i in 0..32 {
                        let lo = if j % 2 == 0 {
                            qs[start + i] & 15
                        } else {
                            qs[start + i] >> 4
                        };
                        let hi = if (qh[i] & bit) != 0 { 16 } else { 0 };
                        dst[i] = ds * (lo | hi) as f32 - dm;
                    }
                }
            }
        }
        14 => {
            let mut q = [0u8; 256];
            for (blk_out, blk) in out.chunks_exact_mut(256).zip(b.chunks_exact(210)) {
                let d = h(blk, 208);
                unpack_q6_block(blk, &mut q);
                for g in 0..16 {
                    let sc = d * blk[192 + g] as i8 as f32;
                    let dst = &mut blk_out[g * 16..g * 16 + 16];
                    for i in 0..16 {
                        dst[i] = sc * (q[g * 16 + i] as f32 - 32.0);
                    }
                }
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn q5_scalar(b: &[u8], x: &Q8) -> f32 {
    q5_dot(b, x, scalar)
}

fn matmul_generic_pooled(pool: &Pool, g: &Gguf, t: &Tensor, x: &[f32], out: &mut [f32], tokens: usize) {
    let n = t.dims[0];
    let m = t.dims[1];
    let row_bytes = match t.ty {
        0 => 4 * n,
        1 | 30 => 2 * n,
        2 => 18 * n / 32,
        8 => 34 * n / 32,
        _ => unreachable!(),
    };
    let data = g.data(t);
    let out_addr = out.as_mut_ptr() as usize;
    let nth = if tokens == 1 {
        pool.decode_threads()
    } else {
        pool.num_threads()
    }
    .min(m)
    .max(1);
    pool.dispatch(nth, |ith, nth| {
        let start = ith * m / nth;
        let end = (ith + 1) * m / nth;
        let out_ptr = out_addr as *mut f32;
        for r in start..end {
            let row = &data[r * row_bytes..(r + 1) * row_bytes];
            for tok in 0..tokens {
                let v = generic_row_dot(t.ty, row, &x[tok * n..(tok + 1) * n]);
                unsafe {
                    *out_ptr.add(tok * m + r) = v;
                }
            }
        }
    });
}

pub(crate) fn matvec_pooled(
    pool: &Pool,
    g: &Gguf,
    t: &Tensor,
    x: &[f32],
    out: &mut [f32],
    q_buf: &mut Vec<Q8>,
) {
    if !matches!(t.ty, 12 | 13 | 14) {
        matmul_generic_pooled(pool, g, t, x, out, 1);
        return;
    }
    let n = t.dims[0];
    let m = t.dims[1];
    assert_eq!(x.len(), n);
    assert_eq!(out.len(), m);
    let blocks = n / 256;
    if q_buf.len() < blocks {
        q_buf.resize(blocks, Q8::default());
    }
    let q = &mut q_buf[..blocks];
    Q8::quantize_slice(pool, x, q);
    let data = g.data(t);
    let dot: Kernel = if t.ty == 13 { q5_scalar } else { kernel(t.ty) };
    let block = match t.ty {
        12 => 144,
        13 => 176,
        _ => 210,
    };
    let row_bytes = blocks * block;
    let out_addr = out.as_mut_ptr() as usize;
    let q_slice: &[Q8] = q;
    let nth = pool.decode_threads().min(m).max(1);
    pool.dispatch(nth, |ith, nth| {
        let start = ith * m / nth;
        let end = (ith + 1) * m / nth;
        let out_slice =
            unsafe { std::slice::from_raw_parts_mut((out_addr as *mut f32).add(start), end - start) };
        for (idx, o) in out_slice.iter_mut().enumerate() {
            let r = start + idx;
            let row = &data[r * row_bytes..(r + 1) * row_bytes];
            *o = row
                .chunks_exact(block)
                .zip(q_slice)
                .map(|(b, xq)| dot(b, xq))
                .sum();
        }
    });
}

pub(crate) fn matmul_batch_pooled(
    pool: &Pool,
    g: &Gguf,
    t: &Tensor,
    x: &[f32],
    out: &mut [f32],
    tokens: usize,
    q_buf: &mut Vec<Q8>,
) {
    if !matches!(t.ty, 12 | 13 | 14) {
        matmul_generic_pooled(pool, g, t, x, out, tokens);
        return;
    }
    if tokens == 1 {
        matvec_pooled(pool, g, t, x, out, q_buf);
        return;
    }
    let n = t.dims[0];
    let m = t.dims[1];
    let blocks = n / 256;
    assert_eq!(x.len(), tokens * n);
    assert_eq!(out.len(), tokens * m);
    let total = tokens * blocks;
    if q_buf.len() < total {
        q_buf.resize(total, Q8::default());
    }
    let q = &mut q_buf[..total];
    Q8::quantize_slice(pool, x, q);
    let data = g.data(t);
    let dot: Kernel = if t.ty == 13 { q5_scalar } else { kernel(t.ty) };
    let block = match t.ty {
        12 => 144,
        13 => 176,
        _ => 210,
    };
    let row_bytes = blocks * block;
    let out_addr = out.as_mut_ptr() as usize;
    let q_slice: &[Q8] = q;
    let nth = pool.num_threads().min(m).max(1);
    pool.dispatch(nth, |ith, nth| {
        let start = ith * m / nth;
        let end = (ith + 1) * m / nth;
        let out_ptr = out_addr as *mut f32;
        for r in start..end {
            let row = &data[r * row_bytes..(r + 1) * row_bytes];
            for tok in 0..tokens {
                let mut acc = 0.0f32;
                for (i, b) in row.chunks_exact(block).enumerate() {
                    acc += dot(b, &q_slice[tok * blocks + i]);
                }
                unsafe {
                    *out_ptr.add(tok * m + r) = acc;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn half() {
        assert_eq!(f16(0x3c00), 1.0);
        assert_eq!(f16(0xc000), -2.0);
        assert_eq!(f16(1), 2f32.powi(-24));
    }
    #[test]
    fn dot_paths() {
        let input: Vec<f32> = (0..256).map(|i| (i as f32 * 0.31).sin()).collect();
        let x = Q8::new(&input);
        let mut y = Q8::default();
        Q8::scalar_into(&input, &mut y);
        assert_eq!(x.q, y.q);
        assert_eq!(x.d, y.d);
        assert_eq!(x.sums, y.sums);
        assert_eq!(x.sums32, y.sums32);
        assert_eq!(x.neg32_sums, y.neg32_sums);
        let mut b4 = (0..144).map(|i| (i * 79 + 17) as u8).collect::<Vec<_>>();
        b4[0..4].copy_from_slice(&[0, 60, 0, 56]);
        let mut b6 = (0..210).map(|i| (i * 71 + 47) as u8).collect::<Vec<_>>();
        b6[208..210].copy_from_slice(&[0, 60]);
        assert_eq!(q4_scalar(&b4, &x), kernel(12)(&b4, &x));
        assert_eq!(q6_scalar(&b6, &x), kernel(14)(&b6, &x));
    }
}
