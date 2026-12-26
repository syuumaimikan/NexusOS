use super::matrix::{Matrix, Reader};
use super::{Error, ModelProvider};
use alloc::{vec, vec::Vec};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Config {
    dim: usize,
    hidden: usize,
    layers: usize,
    heads: usize,
    kv_heads: usize,
    vocab: usize,
    seq: usize,
}
impl Config {
    fn kv(self) -> usize {
        self.dim * self.kv_heads / self.heads
    }
}
struct Weights {
    emb: Matrix,
    att: Vec<f32>,
    q: Matrix,
    k: Matrix,
    v: Matrix,
    o: Matrix,
    ffn: Vec<f32>,
    w1: Matrix,
    w2: Matrix,
    w3: Matrix,
    norm: Vec<f32>,
    cls: Option<Matrix>,
}
pub struct Llama {
    c: Config,
    w: Weights,
    rope_denominators: Vec<f32>,
}
pub struct State {
    config: Config,
    pos: usize,
    capacity: usize,
    rope_cos: Vec<f32>,
    rope_sin: Vec<f32>,
    logits_valid: bool,
    x: Vec<f32>,
    xb: Vec<f32>,
    xb2: Vec<f32>,
    h: Vec<f32>,
    h2: Vec<f32>,
    q: Vec<f32>,
    k: Vec<f32>,
    v: Vec<f32>,
    att: Vec<f32>,
    logits: Vec<f32>,
}

impl Llama {
    /// Checked legacy llama2.c f32 or group-32 NQ81 checkpoint, capped at 16 MiB.
    /// Reject unsupported geometry and nonfinite weights before inference.
    pub fn load(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < 28 || bytes.len() > 16 * 1024 * 1024 {
            return Err(Error::InvalidModel);
        }
        let quantized = bytes.starts_with(b"NQ81");
        let bytes = if quantized {
            bytes.get(4..).ok_or(Error::InvalidModel)?
        } else {
            bytes
        };
        if bytes.len() < 28 {
            return Err(Error::InvalidModel);
        }
        let mut fields = [0i32; 7];
        for (i, f) in fields.iter_mut().enumerate() {
            *f = i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        }
        if fields.iter().enumerate().any(|(i, &v)| v <= 0 && i != 5)
            || fields[5] == 0
            || fields[5] == i32::MIN
        {
            return Err(Error::InvalidModel);
        }
        let c = Config {
            dim: fields[0] as usize,
            hidden: fields[1] as usize,
            layers: fields[2] as usize,
            heads: fields[3] as usize,
            kv_heads: fields[4] as usize,
            vocab: fields[5].unsigned_abs() as usize,
            seq: fields[6] as usize,
        };
        if c.dim > 256
            || c.hidden > 1024
            || c.layers > 8
            || c.heads > c.dim
            || c.kv_heads > c.heads
            || c.vocab < 259
            || c.vocab > 4096
            || c.seq > 512
            || !c.dim.is_multiple_of(c.heads)
            || !c.heads.is_multiple_of(c.kv_heads)
            || !(c.dim / c.heads).is_multiple_of(2)
        {
            return Err(Error::InvalidModel);
        }
        let (d, h, l, kv) = (c.dim, c.hidden, c.layers, c.kv());
        let rope_denominators = (0..d / c.heads)
            .step_by(2)
            .map(|i| libm::powf(10000., i as f32 / (d / c.heads) as f32))
            .collect();
        if quantized {
            let mut r = Reader { bytes, at: 28 };
            let w = Weights {
                emb: r.matrix(c.vocab, d)?,
                att: r.floats(l * d)?,
                q: r.matrix(l * d, d)?,
                k: r.matrix(l * kv, d)?,
                v: r.matrix(l * kv, d)?,
                o: r.matrix(l * d, d)?,
                ffn: r.floats(l * d)?,
                w1: r.matrix(l * h, d)?,
                w2: r.matrix(l * d, h)?,
                w3: r.matrix(l * h, d)?,
                norm: r.floats(d)?,
                cls: if fields[5] < 0 {
                    Some(r.matrix(c.vocab, d)?)
                } else {
                    None
                },
            };
            if r.at != bytes.len() {
                return Err(Error::InvalidModel);
            }
            return Ok(Self {
                c,
                w,
                rope_denominators,
            });
        }
        let count = c.vocab * d
            + 2 * l * d
            + 2 * l * d * d
            + 2 * l * d * kv
            + 3 * l * d * h
            + d
            + c.seq * (d / c.heads)
            + if fields[5] < 0 { c.vocab * d } else { 0 };
        if bytes.len() != 28 + count * 4 {
            return Err(Error::InvalidModel);
        }
        // Validate all weights before allocating. Bounds above make size math safe.
        if bytes[28..]
            .as_chunks::<4>()
            .0
            .iter()
            .any(|v| !f32::from_le_bytes(*v).is_finite())
        {
            return Err(Error::InvalidModel);
        }
        let mut at = 28;
        let mut take = |n: usize| {
            let result = bytes[at..at + n * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|v| f32::from_le_bytes(*v))
                .collect();
            at += n * 4;
            result
        };
        let w = Weights {
            emb: Matrix::F32(take(c.vocab * d)),
            att: take(l * d),
            q: Matrix::F32(take(l * d * d)),
            k: Matrix::F32(take(l * d * kv)),
            v: Matrix::F32(take(l * d * kv)),
            o: Matrix::F32(take(l * d * d)),
            ffn: take(l * d),
            w1: Matrix::F32(take(l * d * h)),
            w2: Matrix::F32(take(l * d * h)),
            w3: Matrix::F32(take(l * d * h)),
            norm: take(d),
            cls: None,
        };
        at += c.seq * (d / c.heads) * 4; // obsolete serialized RoPE tables
        let cls = if fields[5] < 0 {
            Some(
                bytes[at..]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|v| f32::from_le_bytes(*v))
                    .collect(),
            )
        } else {
            None
        };
        Ok(Self {
            c,
            w: Weights {
                cls: cls.map(Matrix::F32),
                ..w
            },
            rope_denominators,
        })
    }
}
fn norm(out: &mut [f32], x: &[f32], w: &[f32]) -> Result<(), Error> {
    let mut sum = 0.;
    for &v in x {
        sum += v * v;
    }
    if !sum.is_finite() {
        return Err(Error::Numerical);
    }
    let scale = 1. / libm::sqrtf(sum / x.len() as f32 + 1e-5);
    for i in 0..x.len() {
        out[i] = w[i] * (scale * x[i]);
        if !out[i].is_finite() {
            return Err(Error::Numerical);
        }
    }
    Ok(())
}
fn softmax(x: &mut [f32]) -> Result<(), Error> {
    if x.iter().any(|v| !v.is_finite()) {
        return Err(Error::Numerical);
    }
    let max = x.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut sum = 0.;
    for v in x.iter_mut() {
        *v = libm::expf(*v - max);
        sum += *v;
    }
    if !sum.is_finite() || sum <= 0. {
        return Err(Error::Numerical);
    }
    for v in x {
        *v /= sum;
    }
    Ok(())
}
impl ModelProvider for Llama {
    type State = State;
    fn context_len(&self) -> usize {
        self.c.seq
    }
    fn vocab_size(&self) -> usize {
        self.c.vocab
    }
    fn new_state(&self) -> State {
        self.state_with_capacity(self.c.seq)
    }
    fn new_state_for(&self, context: usize) -> Result<State, Error> {
        if context == 0 || context > self.c.seq {
            return Err(Error::Limit);
        }
        Ok(self.state_with_capacity(context))
    }
    fn prefill(&self, s: &mut State, token: u32) -> Result<(), Error> {
        self.forward(s, token, false)
    }
    fn next(&self, s: &mut State, token: u32) -> Result<u32, Error> {
        self.forward(s, token, true)?;
        let mut best = 0;
        for i in 1..self.c.vocab {
            if s.logits[i] > s.logits[best] {
                best = i;
            }
        }
        Ok(best as u32)
    }
}
impl State {
    /// Logits exist only after a successful output projection, not prefill.
    pub fn logits(&self) -> Option<&[f32]> {
        self.logits_valid.then_some(&self.logits)
    }
    pub fn kv_bytes(&self) -> usize {
        (self.k.len() + self.v.len()) * 4
    }
}
impl Llama {
    pub fn weight_bytes(&self) -> usize {
        let w = &self.w;
        [&w.emb, &w.q, &w.k, &w.v, &w.o, &w.w1, &w.w2, &w.w3]
            .iter()
            .map(|m| m.bytes())
            .sum::<usize>()
            + (w.att.len() + w.ffn.len() + w.norm.len() + self.rope_denominators.len()) * 4
            + w.cls.as_ref().map_or(0, Matrix::bytes)
    }
    fn state_with_capacity(&self, capacity: usize) -> State {
        let c = self.c;
        State {
            config: c,
            pos: 0,
            capacity,
            rope_cos: vec![0.; c.dim / c.heads / 2],
            rope_sin: vec![0.; c.dim / c.heads / 2],
            logits_valid: false,
            x: vec![0.; c.dim],
            xb: vec![0.; c.dim],
            xb2: vec![0.; c.dim],
            h: vec![0.; c.hidden],
            h2: vec![0.; c.hidden],
            q: vec![0.; c.dim],
            k: vec![0.; c.layers * capacity * c.kv()],
            v: vec![0.; c.layers * capacity * c.kv()],
            att: vec![0.; capacity],
            logits: vec![0.; c.vocab],
        }
    }
    fn forward(&self, s: &mut State, token: u32, project: bool) -> Result<(), Error> {
        s.logits_valid = false;
        let c = self.c;
        let w = &self.w;
        if s.config != c {
            return Err(Error::InvalidRequest);
        }
        let (d, kv, h, hs, pos) = (c.dim, c.kv(), c.hidden, c.dim / c.heads, s.pos);
        if token as usize >= c.vocab {
            return Err(Error::InvalidRequest);
        }
        if pos >= s.capacity {
            return Err(Error::Limit);
        }
        w.emb.row(token as usize, &mut s.x);
        for (i, &denominator) in self.rope_denominators.iter().enumerate() {
            let angle = pos as f32 / denominator;
            s.rope_cos[i] = libm::cosf(angle);
            s.rope_sin[i] = libm::sinf(angle);
        }
        for l in 0..c.layers {
            norm(&mut s.xb, &s.x, &w.att[l * d..(l + 1) * d])?;
            let lo = l * s.capacity * kv;
            let at = lo + pos * kv;
            w.q.mat(&mut s.q, &s.xb, l * d)?;
            w.k.mat(&mut s.k[at..at + kv], &s.xb, l * kv)?;
            w.v.mat(&mut s.v[at..at + kv], &s.xb, l * kv)?;
            for i in (0..d).step_by(2) {
                let (co, si) = (s.rope_cos[(i % hs) / 2], s.rope_sin[(i % hs) / 2]);
                let (a, b) = (s.q[i], s.q[i + 1]);
                s.q[i] = a * co - b * si;
                s.q[i + 1] = a * si + b * co;
                if i < kv {
                    let (a, b) = (s.k[at + i], s.k[at + i + 1]);
                    s.k[at + i] = a * co - b * si;
                    s.k[at + i + 1] = a * si + b * co;
                }
            }
            for head in 0..c.heads {
                let offset = head / (c.heads / c.kv_heads) * hs;
                for t in 0..=pos {
                    let mut score = 0.;
                    for i in 0..hs {
                        score += s.q[head * hs + i] * s.k[lo + t * kv + offset + i];
                    }
                    s.att[t] = score / libm::sqrtf(hs as f32);
                }
                softmax(&mut s.att[..=pos])?;
                s.xb[head * hs..(head + 1) * hs].fill(0.);
                for t in 0..=pos {
                    for i in 0..hs {
                        s.xb[head * hs + i] += s.att[t] * s.v[lo + t * kv + offset + i];
                    }
                }
            }
            w.o.mat(&mut s.xb2, &s.xb, l * d)?;
            for i in 0..d {
                s.x[i] += s.xb2[i];
            }
            norm(&mut s.xb, &s.x, &w.ffn[l * d..(l + 1) * d])?;
            w.w1.mat(&mut s.h, &s.xb, l * h)?;
            w.w3.mat(&mut s.h2, &s.xb, l * h)?;
            for i in 0..h {
                s.h[i] *= 1. / (1. + libm::expf(-s.h[i]));
                s.h[i] *= s.h2[i];
            }
            w.w2.mat(&mut s.xb, &s.h, l * d)?;
            for i in 0..d {
                s.x[i] += s.xb[i];
            }
        }
        // Prefill skips the final projection, but must not accept nonfinite
        // residuals that the projection's normalization would otherwise reject.
        if s.x.iter().any(|value| !value.is_finite()) {
            return Err(Error::Numerical);
        }
        if project {
            norm(&mut s.xb, &s.x, &w.norm)?;
            w.cls
                .as_ref()
                .unwrap_or(&w.emb)
                .mat(&mut s.logits, &s.xb, 0)?;
            s.logits_valid = true;
        }
        s.pos += 1;
        Ok(())
    }
}
