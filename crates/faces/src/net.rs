//! The detector network: a flat list of convolutions, additions and concatenations read from the
//! `.bgfd` file `model/convert.py` writes, run on the CPU in plain Rust.
//!
//! Every size is checked when the file is read ([`Net::parse`]) and again against the picture
//! when it runs ([`Net::run`]), so a damaged file or an odd picture size gives an error, never a
//! panic.

use rayon::prelude::{IndexedParallelIterator, ParallelIterator, ParallelSliceMut};

/// A feature map: `c` channels of `h` × `w`, channel-major.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tensor {
    pub c: usize,
    pub h: usize,
    pub w: usize,
    pub data: Vec<f32>,
}

#[derive(Clone, Debug)]
struct Conv {
    input: usize,
    out: usize,
    cin: usize,
    cout: usize,
    k: usize,
    stride: usize,
    pad: usize,
    dil: usize,
    groups: usize,
    relu: bool,
    weights: Vec<f32>,
    bias: Vec<f32>,
}

#[derive(Clone, Debug)]
enum Op {
    Conv(Conv),
    Add { a: usize, b: usize, out: usize, relu: bool },
    Concat { inputs: Vec<usize>, out: usize },
    Output { tensor: usize, head: usize, level: usize },
}

/// The network as read from a `.bgfd` file.
#[derive(Clone, Debug)]
pub(crate) struct Net {
    ops: Vec<Op>,
    tensors: usize,
}

/// The raw head outputs: per level, the scores (2 per anchor) and box offsets (4 per anchor).
pub(crate) struct Heads {
    pub scores: Vec<Tensor>,
    pub boxes: Vec<Tensor>,
}

/// Largest tensor id, op count and weight count a file may use: far above the real model, low
/// enough that a damaged header can't ask for gigabytes.
const MAX_TENSORS: usize = 4096;
const MAX_OPS: usize = 4096;
const MAX_WEIGHTS: usize = 16 << 20;
pub(crate) const LEVELS: usize = 4;

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u32(&mut self) -> Result<usize, String> {
        let s = self.b.get(self.at..self.at + 4).ok_or("the model file ends early")?;
        self.at += 4;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
    }
    fn f16s(&mut self, n: usize) -> Result<Vec<f32>, String> {
        let s = self.b.get(self.at..self.at + 2 * n).ok_or("the model file ends early")?;
        self.at += 2 * n;
        Ok(s.chunks_exact(2).map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]]))).collect())
    }
    fn tensor(&mut self) -> Result<usize, String> {
        let t = self.u32()?;
        if t >= MAX_TENSORS {
            return Err(format!("tensor id {t} out of range"));
        }
        Ok(t)
    }
}

/// IEEE 754 half to single precision.
pub(crate) fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) as u32) << 31;
    let exp = ((h >> 10) & 0x1f) as u32;
    let frac = (h & 0x3ff) as u32;
    let bits = match (exp, frac) {
        (0, 0) => sign,
        (0, f) => {
            // subnormal: normalise
            let mut e = 127 - 15 + 1;
            let mut f = f;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((f & 0x3ff) << 13)
        }
        (0x1f, f) => sign | 0x7f80_0000 | (f << 13),
        (e, f) => sign | ((e + 127 - 15) << 23) | (f << 13),
    };
    f32::from_bits(bits)
}

impl Net {
    pub(crate) fn parse(b: &[u8]) -> Result<Net, String> {
        if b.get(..8) != Some(b"BGFD0001".as_slice()) {
            return Err("not a face model file".into());
        }
        let mut r = Reader { b, at: 8 };
        let n = r.u32()?;
        if n > MAX_OPS {
            return Err("too many operations".into());
        }
        let mut ops = Vec::with_capacity(n);
        let mut weights = 0usize;
        for _ in 0..n {
            let op = match r.u32()? {
                1 => Op::Conv(read_conv(&mut r, &mut weights)?),
                2 => Op::Add { a: r.tensor()?, b: r.tensor()?, out: r.tensor()?, relu: r.u32()? != 0 },
                3 => {
                    let k = r.u32()?;
                    if k == 0 || k > 16 {
                        return Err("bad concatenation".into());
                    }
                    let inputs = (0..k).map(|_| r.tensor()).collect::<Result<Vec<_>, _>>()?;
                    Op::Concat { inputs, out: r.tensor()? }
                }
                4 => {
                    let (tensor, head, level) = (r.tensor()?, r.u32()?, r.u32()?);
                    if head > 1 || level >= LEVELS {
                        return Err("bad output".into());
                    }
                    Op::Output { tensor, head, level }
                }
                k => return Err(format!("unknown operation {k}")),
            };
            ops.push(op);
        }
        if r.at != b.len() {
            return Err("trailing bytes after the model".into());
        }
        let tensors = ops
            .iter()
            .map(|o| match o {
                Op::Conv(c) => c.input.max(c.out),
                Op::Add { a, b, out, .. } => *a.max(b).max(out),
                Op::Concat { inputs, out } => inputs.iter().copied().max().unwrap_or(0).max(*out),
                Op::Output { tensor, .. } => *tensor,
            })
            .max()
            .unwrap_or(0)
            + 1;
        let outputs = ops.iter().filter(|o| matches!(o, Op::Output { .. })).count();
        if outputs != 2 * LEVELS {
            return Err("the model must have a score and a box output per level".into());
        }
        Ok(Net { ops, tensors })
    }

    /// Run on a normalised 3-channel picture. Errors when a size doesn't fit (channel counts that
    /// don't match, an addition of different sizes): a damaged model or a picture too small.
    pub(crate) fn run(&self, input: Tensor) -> Result<Heads, String> {
        let mut t: Vec<Option<Tensor>> = vec![None; self.tensors];
        t[0] = Some(input);
        let empty = || (0..LEVELS).map(|_| Tensor::default()).collect::<Vec<_>>();
        let mut heads = Heads { scores: empty(), boxes: empty() };
        for op in &self.ops {
            match op {
                Op::Conv(c) => {
                    let x = t.get(c.input).and_then(Option::as_ref).ok_or("missing tensor")?;
                    let y = conv(x, c)?;
                    t[c.out] = Some(y);
                }
                Op::Add { a, b, out, relu } => {
                    let (x, y) = (get(&t, *a)?, get(&t, *b)?);
                    if (x.c, x.h, x.w) != (y.c, y.h, y.w) {
                        return Err("addition of different sizes".into());
                    }
                    let data = x.data.iter().zip(&y.data).map(|(p, q)| if *relu { (p + q).max(0.0) } else { p + q }).collect();
                    t[*out] = Some(Tensor { c: x.c, h: x.h, w: x.w, data });
                }
                Op::Concat { inputs, out } => {
                    let first = get(&t, inputs[0])?;
                    let (h, w) = (first.h, first.w);
                    let mut data = Vec::new();
                    let mut c = 0;
                    for i in inputs {
                        let x = get(&t, *i)?;
                        if (x.h, x.w) != (h, w) {
                            return Err("concatenation of different sizes".into());
                        }
                        data.extend_from_slice(&x.data);
                        c += x.c;
                    }
                    t[*out] = Some(Tensor { c, h, w, data });
                }
                Op::Output { tensor, head, level } => {
                    let x = get(&t, *tensor)?.clone();
                    if *head == 0 { heads.scores[*level] = x } else { heads.boxes[*level] = x }
                }
            }
        }
        Ok(heads)
    }
}

fn get(t: &[Option<Tensor>], i: usize) -> Result<&Tensor, String> {
    t.get(i).and_then(Option::as_ref).ok_or_else(|| "missing tensor".to_string())
}

fn read_conv(r: &mut Reader, weights: &mut usize) -> Result<Conv, String> {
    let (input, out) = (r.tensor()?, r.tensor()?);
    let (cin, cout, k, stride, pad, dil, groups, relu) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()? != 0);
    let sane = (1..=4096).contains(&cin)
        && (1..=4096).contains(&cout)
        && (1..=7).contains(&k)
        && (1..=4).contains(&stride)
        && pad <= 8
        && (1..=8).contains(&dil)
        && groups >= 1
        && cin % groups == 0
        && cout % groups == 0;
    if !sane {
        return Err("bad convolution".into());
    }
    let n = cout * (cin / groups) * k * k;
    *weights += n + cout;
    if *weights > MAX_WEIGHTS {
        return Err("too many weights".into());
    }
    let w = r.f16s(n)?;
    let bias = r.f16s(cout)?;
    Ok(Conv { input, out, cin, cout, k, stride, pad, dil, groups, relu, weights: w, bias })
}

/// One convolution (with its bias and optional ReLU), over output channels in parallel.
fn conv(x: &Tensor, c: &Conv) -> Result<Tensor, String> {
    if x.c != c.cin || x.data.len() != x.c * x.h * x.w {
        return Err("convolution input has the wrong channel count".into());
    }
    let span = c.dil * (c.k - 1) + 1;
    if x.h + 2 * c.pad < span || x.w + 2 * c.pad < span {
        return Err("the picture is too small for the model".into());
    }
    let ho = (x.h + 2 * c.pad - span) / c.stride + 1;
    let wo = (x.w + 2 * c.pad - span) / c.stride + 1;
    let mut data = vec![0.0f32; c.cout * ho * wo];
    let cig = c.cin / c.groups;
    let cog = c.cout / c.groups;
    data.par_chunks_mut(ho * wo).enumerate().for_each(|(o, plane)| {
        let g = o / cog;
        plane.fill(c.bias[o]);
        for ci in 0..cig {
            let src = &x.data[(g * cig + ci) * x.h * x.w..][..x.h * x.w];
            let wk = &c.weights[(o * cig + ci) * c.k * c.k..][..c.k * c.k];
            if c.k == 1 && c.stride == 1 && c.pad == 0 {
                let wv = wk[0];
                plane.iter_mut().zip(src).for_each(|(p, s)| *p += wv * s);
            } else {
                accumulate(plane, src, wk, x.w, x.h, wo, ho, c);
            }
        }
        if c.relu {
            plane.iter_mut().for_each(|p| *p = p.max(0.0));
        }
    });
    Ok(Tensor { c: c.cout, h: ho, w: wo, data })
}

/// Add one input channel's contribution through a k × k kernel to an output plane.
#[allow(clippy::too_many_arguments)]
fn accumulate(plane: &mut [f32], src: &[f32], wk: &[f32], w: usize, h: usize, wo: usize, ho: usize, c: &Conv) {
    let (pad, s, d) = (c.pad as isize, c.stride as isize, c.dil as isize);
    for ky in 0..c.k {
        for kx in 0..c.k {
            let wv = wk[ky * c.k + kx];
            if wv == 0.0 {
                continue;
            }
            let (oy0, ox0) = (ky as isize * d - pad, kx as isize * d - pad);
            // output columns whose input column is inside the picture
            let x_lo = if ox0 < 0 { ((-ox0) + s - 1) / s } else { 0 } as usize;
            let x_hi = ((w as isize - 1 - ox0).div_euclid(s) + 1).clamp(0, wo as isize) as usize;
            for oy in 0..ho {
                let iy = oy as isize * s + oy0;
                if iy < 0 || iy >= h as isize {
                    continue;
                }
                let row = &src[iy as usize * w..][..w];
                let out = &mut plane[oy * wo..][..wo];
                for ox in x_lo..x_hi {
                    out[ox] += wv * row[(ox as isize * s + ox0) as usize];
                }
            }
        }
    }
}
