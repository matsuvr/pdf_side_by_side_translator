use super::*;
use std::ffi::c_void;

unsafe extern "C" {
    fn dequantize_row_q4_K(src: *const c_void, dst: *mut f32, count: i64);
    fn dequantize_row_q6_K(src: *const c_void, dst: *mut f32, count: i64);
}

impl Engine {
    /// Verify the actual Metal buffers against ggml's scalar decoder, including
    /// FP32 normalization weights. This is compiled only for the developer probe.
    pub fn verify_placement(&self, path: &Path) -> Result<(usize, usize)> {
        use sha2::{Digest, Sha256};
        let raw = std::fs::read(path)?;
        let digest = Sha256::digest(&raw);
        ensure!(
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
                == crate::MODEL_SHA256
        );
        let dir = GgufDirectory::read(&raw).map_err(anyhow::Error::from_boxed)?;
        let mut coefficients = 0;
        let mut norm_count = 0;
        let mut verify = |name: &str, matrix: &Matrix, width: usize| -> Result<()> {
            let rows = matrix.rows;
            let tensor = dir
                .tensor(name, &[width, rows], &[12, 14])
                .map_err(anyhow::Error::from_boxed)?;
            let q6 = tensor.ty == 14;
            let kernel = self
                .client
                .pipeline(&format!("audit_{width}_{rows}_{}", u8::from(q6)))?;
            let slab = 128;
            let buf = self.client.empty(slab * width * 4)?;
            let mut oracle = vec![0f32; slab * width];
            for row in (0..rows).step_by(slab) {
                let n = (rows - row).min(slab) * width;
                self.client.submit(|cmd| {
                    cmd.dispatch(
                        &kernel,
                        (n / 128, 1),
                        128,
                        &[&matrix.q, &matrix.scale, &buf],
                        Some(row as u32),
                    )
                })?;
                let offset = tensor.offset + row * (tensor.len / rows);
                // The pinned directory bounds the block-aligned slice and
                // each destination holds at least n f32s.
                unsafe {
                    let dequant = if q6 {
                        dequantize_row_q6_K
                    } else {
                        dequantize_row_q4_K
                    };
                    dequant(raw[offset..].as_ptr().cast(), oracle.as_mut_ptr(), n as i64);
                }
                let actual: &[f32] = bytemuck::cast_slice(&buf.bytes()[..n * 4]);
                if let Some(index) = actual
                    .iter()
                    .zip(&oracle)
                    .position(|(a, b)| a.to_bits() != b.to_bits())
                {
                    anyhow::bail!(
                        "{name} at {}: Metal {} vs ggml {}",
                        row * width + index,
                        actual[index],
                        oracle[index]
                    );
                }
                coefficients += n;
            }
            Ok(())
        };
        let mut norm = |name: &str, buf: &Buffer| -> Result<()> {
            let count = buf.bytes().len() / 4;
            let tensor = dir
                .tensor(name, &[count], &[0])
                .map_err(anyhow::Error::from_boxed)?;
            ensure!(
                buf.bytes() == &raw[tensor.offset..tensor.offset + tensor.len],
                "{name}"
            );
            norm_count += count;
            Ok(())
        };
        verify("token_embd.weight", &self.embed, D)?;
        verify("output.weight", &self.head, D)?;
        norm("output_norm.weight", &self.final_norm)?;
        for (i, l) in self.layers.iter().enumerate() {
            for (name, matrix, width) in [
                ("attn_qkv.weight", &l.qkv, D),
                ("attn_output.weight", &l.o, 2048),
                ("ffn_up.weight", &l.up, D),
                ("ffn_down.weight", &l.down, 6144),
            ] {
                verify(&format!("blk.{i}.{name}"), matrix, width)?;
            }
            for (name, buf) in [
                ("attn_norm.weight", &l.attn_norm),
                ("attn_q_norm.weight", &l.q_norm),
                ("attn_k_norm.weight", &l.k_norm),
                ("post_attention_norm", &l.post_attn),
                ("ffn_norm.weight", &l.ffn_norm),
                ("post_ffw_norm", &l.post_ffn),
            ] {
                norm(&format!("blk.{i}.{name}"), buf)?;
            }
        }
        Ok((coefficients, norm_count))
    }
}
