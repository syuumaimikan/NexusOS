//! The matrix arithmetic a frame needs, in `f32`.
//!
//! Floating point here, where the CPU renderer uses fixed point, because this
//! runs a few dozen operations a frame rather than a few per pixel: the
//! software floating point the user target is built with is fine at that rate,
//! and the GPU on the other end wants floats anyway.
//!
//! There is no `libm` in `no_std`, so the sine is a polynomial. Its error is
//! under a millionth over a whole turn, which is far below a pixel.

/// A turn, in radians.
pub const TAU: f32 = core::f32::consts::TAU;
const PI: f32 = core::f32::consts::PI;
const HALF_PI: f32 = core::f32::consts::FRAC_PI_2;

/// Sine, for any angle.
#[must_use]
pub fn sin(angle: f32) -> f32 {
    // Into [-pi, pi]: subtract whole turns. `as i32` truncates towards zero,
    // which is why the half turn is added in the right direction first.
    let turns = angle / TAU;
    let whole = if turns >= 0.0 {
        (turns + 0.5) as i32
    } else {
        (turns - 0.5) as i32
    };
    let mut x = angle - whole as f32 * TAU;
    // Into [-pi/2, pi/2], where the series converges quickly: sine is
    // symmetric about the quarter turns.
    if x > HALF_PI {
        x = PI - x;
    } else if x < -HALF_PI {
        x = -PI - x;
    }
    let square = x * x;
    // x - x^3/3! + x^5/5! - x^7/7! + x^9/9!, nested.
    x * (1.0 - square / 6.0 * (1.0 - square / 20.0 * (1.0 - square / 42.0 * (1.0 - square / 72.0))))
}

/// Cosine, for any angle.
#[must_use]
pub fn cos(angle: f32) -> f32 {
    sin(angle + HALF_PI)
}

/// A 4x4 matrix, stored as four columns, which is how the shader reads it: one
/// constant per column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub columns: [[f32; 4]; 4],
}

impl Matrix {
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            columns: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    #[must_use]
    pub const fn translation(x: f32, y: f32, z: f32) -> Self {
        let mut out = Self::identity();
        out.columns[3] = [x, y, z, 1.0];
        out
    }

    /// Turn about the x axis, by `angle` radians, y towards z.
    #[must_use]
    pub fn turn_x(angle: f32) -> Self {
        let (s, c) = (sin(angle), cos(angle));
        let mut out = Self::identity();
        out.columns[1] = [0.0, c, s, 0.0];
        out.columns[2] = [0.0, -s, c, 0.0];
        out
    }

    /// Turn about the y axis, z towards x.
    #[must_use]
    pub fn turn_y(angle: f32) -> Self {
        let (s, c) = (sin(angle), cos(angle));
        let mut out = Self::identity();
        out.columns[0] = [c, 0.0, -s, 0.0];
        out.columns[2] = [s, 0.0, c, 0.0];
        out
    }

    /// A perspective projection in OpenGL's clip space, looking down -z.
    ///
    /// `focal` is one over the tangent of half the vertical field of view --
    /// given rather than an angle, because there is no tangent here and the
    /// caller picks a number anyway.
    #[must_use]
    pub fn perspective(focal: f32, aspect: f32, near: f32, far: f32) -> Self {
        let depth = near - far;
        Self {
            columns: [
                [focal / aspect, 0.0, 0.0, 0.0],
                [0.0, focal, 0.0, 0.0],
                [0.0, 0.0, (far + near) / depth, -1.0],
                [0.0, 0.0, 2.0 * far * near / depth, 0.0],
            ],
        }
    }

    /// `self * other`: `other` first, then `self`.
    #[must_use]
    pub fn then_after(&self, other: &Self) -> Self {
        let mut out = [[0.0f32; 4]; 4];
        for (column, out_column) in out.iter_mut().enumerate() {
            for (row, cell) in out_column.iter_mut().enumerate() {
                let mut sum = 0.0;
                for k in 0..4 {
                    sum += self.columns[k][row] * other.columns[column][k];
                }
                *cell = sum;
            }
        }
        Self { columns: out }
    }

    /// The matrix applied to a point or direction.
    #[must_use]
    pub fn apply(&self, v: [f32; 4]) -> [f32; 4] {
        let mut out = [0.0f32; 4];
        for (row, cell) in out.iter_mut().enumerate() {
            *cell = (0..4).map(|k| self.columns[k][row] * v[k]).sum();
        }
        out
    }

    /// A direction carried back through the rotation part: the transpose of
    /// the upper 3x3, which for a rotation is its inverse. Used to put a light
    /// into the model's own space, so the shader can light untransformed
    /// normals with one dot product.
    #[must_use]
    pub fn unrotate(&self, direction: [f32; 3]) -> [f32; 3] {
        let mut out = [0.0f32; 3];
        for (axis, cell) in out.iter_mut().enumerate() {
            *cell = (0..3).map(|k| self.columns[axis][k] * direction[k]).sum();
        }
        out
    }

    /// The sixteen numbers in the order the shader's constants take them.
    #[must_use]
    pub fn flat(&self) -> [f32; 16] {
        let mut out = [0.0f32; 16];
        for (column, values) in self.columns.iter().enumerate() {
            out[column * 4..column * 4 + 4].copy_from_slice(values);
        }
        out
    }
}
