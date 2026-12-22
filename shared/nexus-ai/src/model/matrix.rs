//! Group-32 W8A8 dot products. Accumulation is i32, with one floating-point
//! rescale per group, never dequantizing every weight inside the dot product.
use super::Error;
use alloc::{vec, vec::Vec};
pub(super) const GROUP: usize = 32;
pub(super) enum Matrix {
    F32(Vec<f32>),
    Q8 {
        values: Vec<i8>,
        scales: Vec<f32>,
        cols: usize,
    },
}
impl Matrix {
    pub fn bytes(&self) -> usize {
        match self {
            Self::F32(v) => v.len() * 4,
            Self::Q8 { values, scales, .. } => values.len() + scales.len() * 4,
        }
    }
    pub fn row(&self, row: usize, out: &mut [f32]) {
        match self {
            Self::F32(v) => out.copy_from_slice(&v[row * out.len()..(row + 1) * out.len()]),
            Self::Q8 {
                values,
                scales,
                cols,
            } => {
                let groups = cols.div_ceil(GROUP);
                for (i, x) in out.iter_mut().enumerate() {
                    *x = values[row * cols + i] as f32 * scales[row * groups + i / GROUP];
                }
            }
        }
    }
    pub fn mat(&self, out: &mut [f32], x: &[f32], first_row: usize) -> Result<(), Error> {
        match self {
            Self::F32(w) => {
                for (i, y) in out.iter_mut().enumerate() {
                    let mut sum = 0.;
                    for (j, &v) in x.iter().enumerate() {
                        sum += w[(first_row + i) * x.len() + j] * v;
                    }
                    if !sum.is_finite() {
                        return Err(Error::Numerical);
                    }
                    *y = sum;
                }
            }
            Self::Q8 {
                values,
                scales,
                cols,
            } => {
                // The checked model geometry caps cols at 1024. No per-call heap allocation.
                let mut q = [0i8; 1024];
                let mut factors = [0f32; 32];
                let groups = cols.div_ceil(GROUP);
                for (g, chunk) in x.chunks(GROUP).enumerate() {
                    let mut max = 0f32;
                    for &v in chunk {
                        if !v.is_finite() {
                            return Err(Error::Numerical);
                        }
                        max = max.max(v.abs());
                    }
                    let scale = max / 127.;
                    factors[g] = scale;
                    if scale == 0. {
                        continue;
                    }
                    for (j, &v) in chunk.iter().enumerate() {
                        q[g * GROUP + j] = libm::roundf(v / scale).clamp(-127., 127.) as i8;
                    }
                }
                for (i, y) in out.iter_mut().enumerate() {
                    let row = first_row + i;
                    let mut sum = 0.;
                    for g in 0..groups {
                        let start = g * GROUP;
                        let end = (start + GROUP).min(*cols);
                        let mut dot = 0i32;
                        for j in start..end {
                            dot += i32::from(values[row * cols + j]) * i32::from(q[j]);
                        }
                        sum += (dot as f32 * factors[g]) * scales[row * groups + g];
                    }
                    if !sum.is_finite() {
                        return Err(Error::Numerical);
                    }
                    *y = sum;
                }
            }
        }
        Ok(())
    }
}
/// Checked cursor used only after bounded geometry is validated.
pub(super) struct Reader<'a> {
    pub bytes: &'a [u8],
    pub at: usize,
}
impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Error> {
        let end = self.at.checked_add(n).ok_or(Error::InvalidModel)?;
        let result = self.bytes.get(self.at..end).ok_or(Error::InvalidModel)?;
        self.at = end;
        Ok(result)
    }
    pub fn floats(&mut self, n: usize) -> Result<Vec<f32>, Error> {
        let bytes = self.take(n * 4)?;
        let mut out = Vec::with_capacity(n);
        for &v in bytes.as_chunks::<4>().0 {
            let x = f32::from_le_bytes(v);
            if !x.is_finite() {
                return Err(Error::InvalidModel);
            }
            out.push(x);
        }
        Ok(out)
    }
    pub fn matrix(&mut self, rows: usize, cols: usize) -> Result<Matrix, Error> {
        let groups = cols.div_ceil(GROUP);
        // Verify the whole serialized range before allocating based on dimensions.
        let size = rows * (cols + groups * 4);
        if self.bytes.len().saturating_sub(self.at) < size {
            return Err(Error::InvalidModel);
        }
        let mut values = vec![0; rows * cols];
        let mut scales = Vec::with_capacity(rows * groups);
        for row in 0..rows {
            for g in 0..groups {
                let scale = f32::from_le_bytes(self.take(4)?.try_into().unwrap());
                if !scale.is_finite() || scale < 0. || !(scale * 127.).is_finite() {
                    return Err(Error::InvalidModel);
                }
                scales.push(scale);
                let start = g * GROUP;
                let n = GROUP.min(cols - start);
                for (j, &v) in self.take(n)?.iter().enumerate() {
                    let v = v as i8;
                    if v == i8::MIN || (scale == 0. && v != 0) {
                        return Err(Error::InvalidModel);
                    }
                    values[row * cols + start + j] = v;
                }
            }
        }
        Ok(Matrix::Q8 {
            values,
            scales,
            cols,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn partial_group_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        for (scale, code, tail_scale, tail_code) in [
            (0.5f32, 1i8, 2f32, 4i8),
            (1., -2, 0.5, 5),
            (2., 3, 0.25, -6),
        ] {
            bytes.extend_from_slice(&scale.to_le_bytes());
            bytes.extend_from_slice(&[code as u8; GROUP]);
            bytes.extend_from_slice(&tail_scale.to_le_bytes());
            bytes.push(tail_code as u8);
        }
        bytes
    }

    #[test]
    fn q8_partial_groups_rows_and_offsets_match_explicit_dots() {
        let bytes = partial_group_bytes();
        let mut reader = Reader {
            bytes: &bytes,
            at: 0,
        };
        let matrix = reader.matrix(3, 33).unwrap();
        assert_eq!(reader.at, bytes.len());
        assert_eq!(matrix.bytes(), 3 * (33 + 2 * 4));
        let mut row = [0.; 33];
        matrix.row(1, &mut row);
        assert_eq!(&row[..32], &[-2.; 32]);
        assert_eq!(row[32], 2.5);

        // Both activation groups are exactly representable: scales 1 and 2.
        let mut x = [127.; 33];
        x[32] = -254.;
        let mut all = [0.; 3];
        matrix.mat(&mut all, &x, 0).unwrap();
        // 32 * 127 * row_weight + (-254) * final_row_weight.
        assert_eq!(all, [0., -8763., 24765.]);
        let mut suffix = [0.; 2];
        matrix.mat(&mut suffix, &x, 1).unwrap();
        assert_eq!(suffix, [-8763., 24765.]);
    }

    #[test]
    fn f32_matrix_respects_first_row() {
        let matrix = Matrix::F32(vec![99., 99., 99., 1., -2., 3., -4., 5., 6.]);
        let mut out = [0.; 2];
        matrix.mat(&mut out, &[2., 3., -1.], 1).unwrap();
        assert_eq!(out, [-7., 1.]);
    }

    #[test]
    fn q8_zero_and_nonfinite_activations() {
        let bytes = partial_group_bytes();
        let matrix = Reader {
            bytes: &bytes,
            at: 0,
        }
        .matrix(3, 33)
        .unwrap();
        let mut out = [99.; 3];
        matrix.mat(&mut out, &[0.; 33], 0).unwrap();
        assert_eq!(out, [0.; 3]);
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for index in [0, 32] {
                let mut x = [0.; 33];
                x[index] = value;
                assert_eq!(matrix.mat(&mut out, &x, 0), Err(Error::Numerical));
            }
        }
    }

    #[test]
    fn q8_reader_rejects_every_truncated_prefix() {
        let bytes = partial_group_bytes();
        for len in 0..bytes.len() {
            let mut reader = Reader {
                bytes: &bytes[..len],
                at: 0,
            };
            assert!(matches!(reader.matrix(3, 33), Err(Error::InvalidModel)));
            // Range validation fails before the matrix is allocated or consumed.
            assert_eq!(reader.at, 0);
        }
    }

    #[test]
    fn q8_reader_rejects_invalid_scales_and_codes() {
        for scale in [-1., f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
            let mut bytes = scale.to_le_bytes().to_vec();
            bytes.push(1);
            assert!(matches!(
                (Reader {
                    bytes: &bytes,
                    at: 0
                })
                .matrix(1, 1),
                Err(Error::InvalidModel)
            ));
        }
        for (scale, code) in [(1f32, i8::MIN), (0., 1), (0., -1)] {
            let mut bytes = scale.to_le_bytes().to_vec();
            bytes.push(code as u8);
            assert!(matches!(
                (Reader {
                    bytes: &bytes,
                    at: 0
                })
                .matrix(1, 1),
                Err(Error::InvalidModel)
            ));
        }
        let bytes = [0; 5];
        let matrix = Reader {
            bytes: &bytes,
            at: 0,
        }
        .matrix(1, 1)
        .unwrap();
        let mut out = [99.];
        matrix.mat(&mut out, &[127.], 0).unwrap();
        assert_eq!(out, [0.]);
    }
}
