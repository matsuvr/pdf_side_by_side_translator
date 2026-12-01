use cubecl::prelude::*;
use half::f16;

// Consecutive 256-weight spans for eight output rows share a cache tile.
#[cube]
fn placed_word(row: usize, col_word: usize, #[comptime] width: usize) -> usize {
    row / 8 * width + (col_word / 32) * 256 + (row % 8) * 32 + col_word % 32
}

// GGUF stores Q4_K and Q6_K in blocks of 256 coefficients. Each lane
// gathers the original bits for eight consecutive coefficients. No rounding,
// fitting, codebook search or conversion to a new quantizer occurs here.
#[cube]
fn byte_at(src: &[u16], i: usize) -> u32 {
    (u32::cast_from(src[i / 2]) >> ((i % 2) * 8) as u32) & 255u32
}

#[cube(launch_unchecked)]
pub fn place(
    src: &[u16],
    codes: &mut [u32],
    scales: &mut [f32],
    words: u32,
    #[comptime] q6: bool,
    #[comptime] width: usize,
) {
    let word = ABSOLUTE_POS;
    let block = word / 32;
    let lane = word % 32;
    let dest = placed_word(word / (width / 8), word % (width / 8), width);
    let base = block * if q6 { 210usize } else { 144usize };
    let mut lo = 0u32;
    let mut hi = 0u32;
    if q6 {
        let half = lane / 16;
        let segment = (lane % 16) / 4;
        #[unroll]
        for j in 0usize..8usize {
            let k = (lane % 4) * 8 + j;
            let low = (byte_at(src, base + half * 64 + (segment % 2) * 32 + k)
                >> (4 * (segment / 2)) as u32)
                & 15u32;
            let high = (byte_at(src, base + 128 + half * 32 + k) >> (2 * segment) as u32) & 3u32;
            lo |= low << (j * 4) as u32;
            hi |= high << (j * 2) as u32;
        }
        let next = plane_shuffle(hi, UNIT_POS_PLANE ^ 1u32);
        if lane % 2 == 0 {
            codes[words as usize + dest / 2] = hi | (next << 16u32);
            let scale_code = i32::cast_from(byte_at(src, base + 192 + lane / 2));
            let signed = if scale_code >= 128 {
                scale_code - 256
            } else {
                scale_code
            };
            scales[dest / 2] =
                f32::cast_from(f16::reinterpret(src[base / 2 + 104])) * f32::cast_from(signed);
        }
    } else {
        let group = lane / 4;
        #[unroll]
        for j in 0usize..8usize {
            let code = (byte_at(src, base + 16 + (group / 2) * 32 + (lane % 4) * 8 + j)
                >> ((group % 2) * 4) as u32)
                & 15u32;
            lo |= code << (4 * j) as u32;
        }
        if lane % 4 == 0 {
            let i = group % 4;
            let x = byte_at(src, base + 4 + i);
            let y = byte_at(src, base + 8 + i);
            let z = byte_at(src, base + 12 + i);
            let sc = if group < 4 {
                x & 63
            } else {
                (z & 15) | ((x >> 6u32) << 4u32)
            };
            let mn = if group < 4 {
                y & 63
            } else {
                (z >> 4u32) | ((y >> 6u32) << 4u32)
            };
            scales[dest / 2] = f32::cast_from(f16::reinterpret(src[base / 2])) * f32::cast_from(sc);
            scales[dest / 2 + 1] =
                -f32::cast_from(f16::reinterpret(src[base / 2 + 1])) * f32::cast_from(mn);
        }
    }
    codes[dest] = lo;
}

#[cube]
fn weight8(lo: u32, hi: u32, j: usize, d: f32, bias: f32, #[comptime] q6: bool) -> f32 {
    let nibble = (lo >> (j * 4) as u32) & 15u32;
    if q6 {
        let code = nibble | (((hi >> (j * 2) as u32) & 3u32) << 4u32);
        (f32::cast_from(code) - 32.0) * d
    } else {
        f32::cast_from(nibble) * d + bias
    }
}

// Each SIMD group scores one output row. Its 32 lanes fetch 256 consecutive
// 4-bit weights and consume them directly from registers.
#[cube(launch_unchecked)]
pub fn matvec(
    q: &[u32],
    scale: &[f32],
    x: &[Vector<f32, Const<4>>],
    y: &mut [f32],
    #[comptime] width: usize,
    #[comptime] rows: usize,
    #[comptime] q6: bool,
) {
    let row = (CUBE_POS_X * 4 + PLANE_POS) as usize;
    let lane = UNIT_POS_PLANE as usize;
    let token = CUBE_POS_Y as usize;
    let mut sum = 0.0f32;
    #[unroll]
    for tile in 0..width / 256 {
        let w = tile * 32 + lane;
        let word = placed_word(row, w, width);
        let bits = q[word];
        let xl = x[token * (width / 4) + w * 2];
        let xh = x[token * (width / 4) + w * 2 + 1];
        let high = if q6 {
            (q[rows * (width / 8) + word / 2] >> ((word % 2) * 16) as u32) & 65535u32
        } else {
            u32::new(0i64)
        };
        let mi = if q6 { word / 2 } else { (word / 4) * 2 };
        let d = scale[mi];
        let bias = if q6 { f32::new(0.0f32) } else { scale[mi + 1] };
        #[unroll]
        for j in 0usize..4usize {
            sum += xl.extract(j) * weight8(bits, high, j, d, bias, q6);
            sum += xh.extract(j) * weight8(bits, high, j + 4, d, bias, q6);
        }
    }
    let total = plane_sum(sum);
    if lane == 0 {
        y[token * rows + row] = total;
    }
}

#[cube(launch)]
pub fn embed(q: &[u32], scale: &[f32], ids: &[u32], out: &mut [f32]) {
    let i = ABSOLUTE_POS;
    let w = ids[i / 1536] as usize * 1536 + i % 1536;
    let word = placed_word(w / 1536, (w % 1536) / 8, 1536usize);
    let bits = (q[word] >> ((w % 8) * 4) as u32) & 15;
    let group = (word / 4) * 2;
    out[i] = f32::cast_from(bits) * scale[group] + scale[group + 1];
}

// A single SIMD group owns a complete RMS normalization. The residual
// variant fuses the addition after the post-attention and post-MLP norms.
#[cube(launch)]
pub fn norm(
    x: &[f32],
    weight: &[f32],
    residual: &[f32],
    out: &mut [f32],
    offset: u32,
    #[comptime] add: bool,
) {
    let token = CUBE_POS_X as usize;
    let base = (token + offset as usize) * 1536;
    let lane = UNIT_POS as usize;
    let mut sq = 0.0f32;
    for i in 0..48 {
        let v = x[base + i * 32 + lane];
        sq += v * v;
    }
    let inv = f32::recip(f32::sqrt(plane_sum(sq) / 1536.0 + 1e-6));
    for i in 0..48 {
        let col = i * 32 + lane;
        let v = x[base + col] * inv * weight[col];
        out[token * 1536 + col] = if add { v + residual[base + col] } else { v };
    }
}

#[cube(launch)]
pub fn prepare_qkv(
    qkv: &[f32],
    qnorm: &[f32],
    knorm: &[f32],
    rope: &[f32],
    q: &mut [f32],
    keys: &mut [f16],
    values: &mut [f16],
    start: u32,
) {
    let head = CUBE_POS_X as usize;
    let token = CUBE_POS_Y as usize;
    let pos = start as usize + token;
    let lane = UNIT_POS as usize;
    let base = token * 2304usize + head * 128usize;
    let mut sq = 0.0f32;
    #[unroll]
    for j in 0usize..4usize {
        let v = qkv[base + j * 32usize + lane];
        sq += v * v;
    }
    let inv = f32::recip(f32::sqrt(plane_sum(sq) / 128. + 1e-6f32));
    #[unroll]
    for j in 0usize..2usize {
        let i = lane + j * 32usize;
        let angle = f32::cast_from(pos) * rope[i];
        let c = f32::cos(angle) * rope[64usize];
        let s = f32::sin(angle) * rope[64usize];
        let a = qkv[base + i] * inv;
        let b = qkv[base + i + 64usize] * inv;
        if head == 16usize {
            let a = a * knorm[i];
            let b = b * knorm[i + 64usize];
            keys[pos * 128usize + i] = f16::cast_from(a * c - b * s);
            keys[pos * 128usize + i + 64usize] = f16::cast_from(b * c + a * s);
            values[pos * 128usize + i] = f16::cast_from(qkv[base + 128usize + i]);
            values[pos * 128usize + i + 64usize] = f16::cast_from(qkv[base + 192usize + i]);
        } else {
            let a = a * qnorm[i];
            let b = b * qnorm[i + 64usize];
            let dest = (token * 16usize + head) * 128usize + i;
            q[dest] = a * c - b * s;
            q[dest + 64usize] = b * c + a * s;
        }
    }
}

#[cube(launch)]
pub fn attention(
    q: &[f32],
    keys: &[f16],
    values: &[f16],
    out: &mut [f32],
    start: u32,
    #[comptime] full: bool,
) {
    let token = CUBE_POS_Y as usize;
    let pos = token + start as usize;
    let head = CUBE_POS_X as usize;
    let lane = UNIT_POS_PLANE as usize;
    let plane = PLANE_POS as usize;
    let mut partial: Shared<[f32]> = Shared::new_slice(1040usize);
    let base = (token * 16 + head) * 128 + lane;
    let first = if full || pos < 2048 {
        0usize
    } else {
        pos + 1 - 2048
    };
    let mut peak = f32::new(-1.0e30f32);
    let mut total = 0.0f32;
    let mut acc = Array::<f32>::new(4usize);
    let mut query = Array::<f32>::new(4usize);
    #[unroll]
    for j in 0usize..4usize {
        acc[j] = 0.;
        query[j] = q[base + j * 32];
    }
    let end = pos + 1;
    for step in 0usize..(end - first + 7 - plane) / 8 {
        let p = first + plane + step * 8;
        let idx = p * 128 + lane;
        let mut dot = 0.0f32;
        #[unroll]
        for j in 0usize..4usize {
            dot += query[j] * f32::cast_from(keys[idx + j * 32]);
        }
        let score = plane_sum(dot) * 0.08838834765;
        let next = f32::max(peak, score);
        let old = f32::exp(peak - next);
        let w = f32::exp(score - next);
        #[unroll]
        for j in 0usize..4usize {
            acc[j] = acc[j] * old + w * f32::cast_from(values[idx + j * 32]);
        }
        total = total * old + w;
        peak = next;
    }
    #[unroll]
    for j in 0usize..4usize {
        partial[plane * 128 + j * 32 + lane] = acc[j];
    }
    if lane == 0 {
        partial[1024usize + plane] = peak;
        partial[1032usize + plane] = total;
    }
    sync_cube();
    if plane == 0 {
        let mut maximum = f32::new(-1.0e30f32);
        #[unroll]
        for i in 0usize..8usize {
            maximum = f32::max(maximum, partial[1024usize + i]);
        }
        let mut weight_sum = 0.0f32;
        #[unroll]
        for j in 0usize..4usize {
            acc[j] = 0.;
        }
        #[unroll]
        for i in 0usize..8usize {
            let w = f32::exp(partial[1024usize + i] - maximum);
            weight_sum += w * partial[1032usize + i];
            #[unroll]
            for j in 0usize..4usize {
                acc[j] += w * partial[i * 128 + j * 32 + lane];
            }
        }
        #[unroll]
        for j in 0usize..4usize {
            out[base + j * 32] = acc[j] / weight_sum;
        }
    }
}

#[cube(launch)]
pub fn swiglu(ff: &[f32], y: &mut [f32]) {
    let i = ABSOLUTE_POS;
    let base = i / 6144 * 12288 + i % 6144;
    let gate = ff[base];
    y[i] = gate / (1. + f32::exp(-gate)) * ff[base + 6144];
}

// One 64x64 output tile per group. Each of four SIMD groups keeps its
// 32x32 quadrant in sixteen FP32 accumulators across all K tiles.
#[cube(launch_unchecked)]
pub fn matmul(
    q: &[u32],
    scale: &[f32],
    x: &[Vector<f32, Const<4>>],
    y: &mut [f32],
    count: u32,
    #[comptime] width: usize,
    #[comptime] rows: usize,
    #[comptime] q6: bool,
) {
    let unit = UNIT_POS as usize;
    let plane = PLANE_POS as usize;
    let row = CUBE_POS_X as usize * 64;
    let tok = CUBE_POS_Y as usize * 64;
    let mut a: Shared<[f16]> = Shared::new_slice(2048usize);
    let mut b: Shared<[f16]> = Shared::new_slice(2048usize);
    let mut acc = Sequence::<cmma::Matrix<f32>>::new();
    #[unroll]
    for _i in 0usize..16usize {
        acc.push(cmma::Matrix::from_value(
            cmma::MatrixIdent::Accumulator,
            8usize,
            8usize,
            8usize,
            cmma::MatrixLayout::Undefined,
            0.0f32,
        ));
    }
    for tile in 0..width / 32 {
        #[unroll]
        for j in 0usize..4usize {
            let word = unit + j * 128;
            let t = tok + word / 8;
            if t < count as usize {
                let v = x[t * (width / 4) + tile * 8 + word % 8];
                #[unroll]
                for c in 0usize..4usize {
                    a[word * 4 + c] = f16::cast_from(v.extract(c));
                }
            } else {
                #[unroll]
                for c in 0usize..4usize {
                    a[word * 4 + c] = f16::from_int(0);
                }
            }
        }
        #[unroll]
        for j in 0usize..2usize {
            let word = unit + j * 128;
            let r = row + word / 4;
            let wi = placed_word(r, tile * 4 + word % 4, width);
            let bits = q[wi];
            let high = if q6 {
                (q[rows * (width / 8) + wi / 2] >> ((wi % 2) * 16) as u32) & 65535u32
            } else {
                u32::new(0i64)
            };
            let mi = if q6 { wi / 2 } else { (wi / 4) * 2 };
            let d = scale[mi];
            let bias = if q6 { f32::new(0.0f32) } else { scale[mi + 1] };
            #[unroll]
            for c in 0usize..8usize {
                b[word * 8 + c] = f16::cast_from(weight8(bits, high, c, d, bias, q6));
            }
        }
        sync_cube();
        #[unroll]
        for k in 0usize..4usize {
            let mut right = Sequence::<cmma::Matrix<f16>>::new();
            #[unroll]
            for j in 0usize..4usize {
                let bi = (plane % 2 * 32 + j * 8) * 32 + k * 8;
                right.push(cmma::Matrix::from_slice(
                    cmma::MatrixIdent::B,
                    8usize,
                    8usize,
                    8usize,
                    cmma::MatrixLayout::ColMajor,
                    &b[bi..2048usize],
                    32,
                ));
            }
            #[unroll]
            for i in 0usize..4usize {
                let ai = (plane / 2 * 32 + i * 8) * 32 + k * 8;
                let left = cmma::Matrix::<f16>::from_slice(
                    cmma::MatrixIdent::A,
                    8usize,
                    8usize,
                    8usize,
                    cmma::MatrixLayout::RowMajor,
                    &a[ai..2048usize],
                    32,
                );
                #[unroll]
                for j in 0usize..4usize {
                    cmma::execute(&left, &right[j], &acc[i * 4 + j], &acc[i * 4 + j]);
                }
            }
        }
        sync_cube();
    }
    #[unroll]
    for i in 0usize..4usize {
        #[unroll]
        for j in 0usize..4usize {
            let dest = (tok + plane / 2 * 32 + i * 8) * rows + row + plane % 2 * 32 + j * 8;
            cmma::store(
                &mut y[dest..(tok + 64) * rows],
                &acc[i * 4 + j],
                rows as u32,
                cmma::MatrixLayout::RowMajor,
            );
        }
    }
}

#[cube(launch_unchecked)]
pub fn last_query(
    q: &[f32],
    residual: &[f32],
    query_out: &mut [f32],
    residual_out: &mut [f32],
    last: u32,
) {
    let i = ABSOLUTE_POS;
    query_out[i] = q[last as usize * 2048 + i];
    if i < 1536 {
        residual_out[i] = residual[last as usize * 1536 + i];
    }
}

// A development check exports a bounded slab of the same GPU planes used
// by the dot product, in logical GGUF order for llama.cpp's independent oracle.
#[cfg(feature = "reference")]
#[cube(launch_unchecked)]
pub fn audit(
    q: &[u32],
    scale: &[f32],
    out: &mut [f32],
    start_row: u32,
    #[comptime] width: usize,
    #[comptime] rows: usize,
    #[comptime] q6: bool,
) {
    let i = ABSOLUTE_POS;
    let wi = placed_word(start_row as usize + i / width, (i % width) / 8, width);
    let hi = if q6 {
        (q[rows * (width / 8) + wi / 2] >> ((wi % 2) * 16) as u32) & 65535u32
    } else {
        u32::new(0)
    };
    let m = if q6 { wi / 2 } else { wi / 4 * 2 };
    let bias = if q6 { f32::new(0.0f32) } else { scale[m + 1] };
    out[i] = weight8(q[wi], hi, i % 8, scale[m], bias, q6);
}
