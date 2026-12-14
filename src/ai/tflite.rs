// SPDX-License-Identifier: GPL-3.0-only
//! A small, self-contained TensorFlow Lite interpreter in pure Rust, replacing LiteRT
//! (org.tensorflow.lite.Interpreter) for the four bundled float32 models: deeplab_v3,
//! selfie_multiclass, nafnet_rgb_large and unet_rgb_fast.
//!
//! It reads the .tflite flatbuffer directly (no generated code), supports exactly the builtin
//! operators those models use, with TFLite's reference semantics (NHWC tensors, OHWI conv
//! filters, 1HWO depthwise filters, SAME/VALID padding, dilation, fused RELU/RELU6, numpy
//! broadcasting, align_corners / half_pixel_centers), and runs them on all cores:
//! convolutions (also transposed ones) become a cache-blocked GEMM over im2col tiles with
//! weights pre-packed at load time; everything else is a straight NHWC loop that the compiler
//! vectorises. Intermediate tensors are freed after their last consumer and their memory is
//! reused by later operators and later runs.

use std::sync::Arc;

use super::par;

pub type Result<T> = std::result::Result<T, String>;

// ------------------------------------------------------------------------------------------
// Flatbuffer reading
// ------------------------------------------------------------------------------------------

struct Fb<'a> {
    d: &'a [u8],
}

#[derive(Clone, Copy)]
struct Table {
    pos: usize,
    vt: usize,
    vt_len: usize,
}

impl<'a> Fb<'a> {
    fn bytes(&self, o: usize, n: usize) -> Result<&'a [u8]> {
        self.d.get(o..o.checked_add(n).ok_or("bad offset")?).ok_or_else(|| "model file truncated".to_string())
    }
    fn u8(&self, o: usize) -> Result<u8> {
        Ok(self.bytes(o, 1)?[0])
    }
    fn u16(&self, o: usize) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(o, 2)?.try_into().unwrap()))
    }
    fn u32(&self, o: usize) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(o, 4)?.try_into().unwrap()))
    }
    fn i32(&self, o: usize) -> Result<i32> {
        Ok(i32::from_le_bytes(self.bytes(o, 4)?.try_into().unwrap()))
    }
    fn u64(&self, o: usize) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(o, 8)?.try_into().unwrap()))
    }
    fn f32(&self, o: usize) -> Result<f32> {
        Ok(f32::from_le_bytes(self.bytes(o, 4)?.try_into().unwrap()))
    }
    /// Follows a uoffset stored at `o`.
    fn deref(&self, o: usize) -> Result<usize> {
        Ok(o + self.u32(o)? as usize)
    }
    fn table(&self, pos: usize) -> Result<Table> {
        let vt = (pos as i64 - self.i32(pos)? as i64) as usize;
        let vt_len = self.u16(vt)? as usize;
        Ok(Table { pos, vt, vt_len })
    }
    fn root(&self) -> Result<Table> {
        self.table(self.deref(0)?)
    }
    /// Absolute position of field `i`, if present.
    fn field(&self, t: Table, i: usize) -> Result<Option<usize>> {
        let p = 4 + 2 * i;
        if p + 2 > t.vt_len {
            return Ok(None);
        }
        let off = self.u16(t.vt + p)? as usize;
        Ok(if off == 0 { None } else { Some(t.pos + off) })
    }
    fn sub(&self, t: Table, i: usize) -> Result<Option<Table>> {
        match self.field(t, i)? {
            Some(p) => Ok(Some(self.table(self.deref(p)?)?)),
            None => Ok(None),
        }
    }
    /// (first element position, length) of a vector field.
    fn vector(&self, t: Table, i: usize) -> Result<Option<(usize, usize)>> {
        match self.field(t, i)? {
            Some(p) => {
                let v = self.deref(p)?;
                Ok(Some((v + 4, self.u32(v)? as usize)))
            }
            None => Ok(None),
        }
    }
    fn tables(&self, t: Table, i: usize) -> Result<Vec<Table>> {
        let Some((s, n)) = self.vector(t, i)? else { return Ok(vec![]) };
        (0..n).map(|k| self.table(self.deref(s + 4 * k)?)).collect()
    }
    fn ints(&self, t: Table, i: usize) -> Result<Vec<i32>> {
        let Some((s, n)) = self.vector(t, i)? else { return Ok(vec![]) };
        (0..n).map(|k| self.i32(s + 4 * k)).collect()
    }
    fn blob(&self, t: Table, i: usize) -> Result<&'a [u8]> {
        let Some((s, n)) = self.vector(t, i)? else { return Ok(&[]) };
        self.bytes(s, n)
    }
    fn string(&self, t: Table, i: usize) -> Result<String> {
        Ok(String::from_utf8_lossy(self.blob(t, i)?).into_owned())
    }
    fn get_u8(&self, t: Table, i: usize, def: u8) -> Result<u8> {
        self.field(t, i)?.map_or(Ok(def), |p| self.u8(p))
    }
    fn get_i32(&self, t: Table, i: usize, def: i32) -> Result<i32> {
        self.field(t, i)?.map_or(Ok(def), |p| self.i32(p))
    }
    fn get_u32(&self, t: Table, i: usize, def: u32) -> Result<u32> {
        self.field(t, i)?.map_or(Ok(def), |p| self.u32(p))
    }
    fn get_u64(&self, t: Table, i: usize, def: u64) -> Result<u64> {
        self.field(t, i)?.map_or(Ok(def), |p| self.u64(p))
    }
    fn get_f32(&self, t: Table, i: usize, def: f32) -> Result<f32> {
        self.field(t, i)?.map_or(Ok(def), |p| self.f32(p))
    }
}

// ------------------------------------------------------------------------------------------
// Model
// ------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DType {
    F32,
    I32,
}

#[derive(Clone, Debug)]
pub enum Data {
    F(Vec<f32>),
    I(Vec<i32>),
}

impl Data {
    fn f(&self) -> Result<&[f32]> {
        match self {
            Data::F(v) => Ok(v),
            Data::I(_) => Err("expected a float tensor".into()),
        }
    }
    fn i(&self) -> Result<&[i32]> {
        match self {
            Data::I(v) => Ok(v),
            Data::F(_) => Err("expected an int32 tensor".into()),
        }
    }
}

struct TensorInfo {
    shape: Vec<usize>,
    name: String,
    konst: Option<Data>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    None,
    Relu,
    ReluN1To1,
    Relu6,
    Tanh,
}

impl Act {
    fn from(code: u8) -> Result<Act> {
        Ok(match code {
            0 => Act::None,
            1 => Act::Relu,
            2 => Act::ReluN1To1,
            3 => Act::Relu6,
            4 => Act::Tanh,
            c => return Err(format!("unsupported fused activation {c}")),
        })
    }
    #[inline(always)]
    fn apply(self, v: f32) -> f32 {
        match self {
            Act::None => v,
            Act::Relu => v.max(0.0),
            Act::ReluN1To1 => v.clamp(-1.0, 1.0),
            Act::Relu6 => v.clamp(0.0, 6.0),
            Act::Tanh => v.tanh(),
        }
    }
    fn apply_slice(self, v: &mut [f32]) {
        match self {
            Act::None => {}
            Act::Relu => v.iter_mut().for_each(|x| *x = x.max(0.0)),
            Act::ReluN1To1 => v.iter_mut().for_each(|x| *x = x.clamp(-1.0, 1.0)),
            Act::Relu6 => v.iter_mut().for_each(|x| *x = x.clamp(0.0, 6.0)),
            Act::Tanh => v.iter_mut().for_each(|x| *x = x.tanh()),
        }
    }
}

/// SAME (TFLite Padding 0) or VALID (1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pad {
    Same,
    Valid,
}

impl Pad {
    fn from(code: u8) -> Result<Pad> {
        match code {
            0 => Ok(Pad::Same),
            1 => Ok(Pad::Valid),
            c => Err(format!("unsupported padding {c}")),
        }
    }
    /// Output size of a sliding window (TFLite ComputeOutSize).
    fn out_size(self, in_size: usize, filter: usize, stride: usize, dilation: usize) -> usize {
        let eff = (filter - 1) * dilation + 1;
        match self {
            Pad::Same => in_size.div_ceil(stride),
            Pad::Valid => (in_size + stride).saturating_sub(eff) / stride,
        }
    }
}

/// TFLite ComputePaddingWithOffset: leading padding (the odd pixel goes to the end).
fn pad_before(stride: usize, dilation: usize, in_size: usize, filter: usize, out_size: usize) -> usize {
    let eff = (filter - 1) * dilation + 1;
    let total = (out_size as i64 - 1) * stride as i64 + eff as i64 - in_size as i64;
    (total.max(0) / 2) as usize
}

/// Weights packed for the GEMM micro-kernel: column panels of NR, each K rows of NR floats.
struct Packed {
    k: usize,
    n: usize,
    nr: usize,
    data: Vec<f32>,
}

impl Packed {
    /// `get(k, n)` gives B[k][n] of the K x N matrix.
    fn new(k: usize, n: usize, get: impl Fn(usize, usize) -> f32) -> Packed {
        let nr = if n <= 8 { 8 } else { 16 };
        let panels = n.div_ceil(nr);
        let mut data = vec![0f32; panels * k * nr];
        for p in 0..panels {
            for kk in 0..k {
                for j in 0..nr {
                    let col = p * nr + j;
                    if col < n {
                        data[(p * k + kk) * nr + j] = get(kk, col);
                    }
                }
            }
        }
        Packed { k, n, nr, data }
    }
    fn panels(&self) -> usize {
        self.n.div_ceil(self.nr)
    }
}

struct ConvOp {
    pad: Pad,
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    act: Act,
    kh: usize,
    kw: usize,
    cin: usize,
    cout: usize,
    w: Packed,
    bias: Vec<f32>,
}

struct DwOp {
    pad: Pad,
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    mult: usize,
    act: Act,
    kh: usize,
    kw: usize,
    cout: usize,
    // [kh][kw][cout]
    w: Vec<f32>,
    bias: Vec<f32>,
}

struct TConvOp {
    pad: Pad,
    sw: usize,
    sh: usize,
    act: Act,
    kh: usize,
    kw: usize,
    cin: usize,
    cout: usize,
    // B[i][(fy*kw+fx)*cout+o] = filter[o][fy][fx][i]
    w: Packed,
    bias: Vec<f32>,
}

enum Op {
    Add(Act),
    Mul(Act),
    SqDiff,
    AvgPool { pad: Pad, sw: usize, sh: usize, fw: usize, fh: usize, act: Act },
    Concat { axis: i32, act: Act },
    Conv(Box<ConvOp>),
    Depthwise(Box<DwOp>),
    DepthToSpace(usize),
    Reshape(Vec<i32>),
    ResizeBilinear { align: bool, half: bool },
    ResizeNearest { align: bool, half: bool },
    Softmax(f32),
    Transpose,
    Mean(bool),
    Sum(bool),
    StridedSlice { begin_mask: u32, end_mask: u32, shrink_mask: u32, offset: bool },
    Split(usize),
    Neg,
    Rsqrt,
    TransposeConv(Box<TConvOp>),
    Shape,
    Pack { n: usize, axis: i32 },
}

impl Op {
    fn name(&self) -> &'static str {
        match self {
            Op::Add(_) => "add",
            Op::Mul(_) => "mul",
            Op::SqDiff => "squared_difference",
            Op::AvgPool { .. } => "average_pool",
            Op::Concat { .. } => "concatenation",
            Op::Conv(c) if c.kh == 1 && c.kw == 1 => "conv1x1",
            Op::Conv(_) => "conv",
            Op::Depthwise(_) => "depthwise",
            Op::DepthToSpace(_) => "depth_to_space",
            Op::Reshape(_) => "reshape",
            Op::ResizeBilinear { .. } => "resize_bilinear",
            Op::ResizeNearest { .. } => "resize_nearest",
            Op::Softmax(_) => "softmax",
            Op::Transpose => "transpose",
            Op::Mean(_) => "mean",
            Op::Sum(_) => "sum",
            Op::StridedSlice { .. } => "strided_slice",
            Op::Split(_) => "split",
            Op::Neg => "neg",
            Op::Rsqrt => "rsqrt",
            Op::TransposeConv(_) => "transpose_conv",
            Op::Shape => "shape",
            Op::Pack { .. } => "pack",
        }
    }
}

/// LUMEN_AI_PROFILE=1 prints the time per operator type after each run.
pub(crate) fn profiling() -> bool {
    static P: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *P.get_or_init(|| crate::hook!("LUMENCTRL_AI_PROFILE").ok().is_some())
}

struct Node {
    op: Op,
    inputs: Vec<i32>,
    outputs: Vec<usize>,
}

/// A loaded model: parsed graph with constant tensors decoded and conv weights packed.
pub struct Model {
    tensors: Vec<TensorInfo>,
    nodes: Vec<Node>,
    inputs: Vec<usize>,
    outputs: Vec<usize>,
    /// Index of the last node reading each tensor (usize::MAX: never freed).
    last_use: Vec<usize>,
}

const OP_ADD: i32 = 0;
const OP_AVERAGE_POOL_2D: i32 = 1;
const OP_CONCATENATION: i32 = 2;
const OP_CONV_2D: i32 = 3;
const OP_DEPTHWISE_CONV_2D: i32 = 4;
const OP_DEPTH_TO_SPACE: i32 = 5;
const OP_MUL: i32 = 18;
const OP_RESHAPE: i32 = 22;
const OP_RESIZE_BILINEAR: i32 = 23;
const OP_SOFTMAX: i32 = 25;
const OP_TRANSPOSE: i32 = 39;
const OP_MEAN: i32 = 40;
const OP_STRIDED_SLICE: i32 = 45;
const OP_SPLIT: i32 = 49;
const OP_NEG: i32 = 59;
const OP_TRANSPOSE_CONV: i32 = 67;
const OP_SUM: i32 = 74;
const OP_RSQRT: i32 = 76;
const OP_SHAPE: i32 = 77;
const OP_PACK: i32 = 83;
const OP_RESIZE_NEAREST_NEIGHBOR: i32 = 97;
const OP_SQUARED_DIFFERENCE: i32 = 99;

impl Model {
    pub fn load(path: &std::path::Path) -> Result<Model> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Model::parse(&bytes)
    }

    pub fn parse(d: &[u8]) -> Result<Model> {
        let fb = Fb { d };
        if d.len() < 8 || &d[4..8] != b"TFL3" {
            return Err("not a TensorFlow Lite model".into());
        }
        let root = fb.root()?;
        // Model{version 0, operator_codes 1, subgraphs 2, description 3, buffers 4}
        let mut codes = vec![];
        for oc in fb.tables(root, 1)? {
            // OperatorCode{deprecated_builtin_code 0: i8, custom_code 1, version 2, builtin_code 3}
            let dep = fb.get_u8(oc, 0, 0)? as i8 as i32;
            let code = fb.get_i32(oc, 3, 0)?.max(dep);
            if fb.field(oc, 1)?.is_some() {
                return Err(format!("custom operator {} not supported", fb.string(oc, 1)?));
            }
            codes.push(code);
        }
        let buffers = fb.tables(root, 4)?;
        let sg = *fb.tables(root, 2)?.first().ok_or("model has no subgraph")?;
        // SubGraph{tensors 0, inputs 1, outputs 2, operators 3}
        let mut tensors = vec![];
        for t in fb.tables(sg, 0)? {
            // Tensor{shape 0, type 1, buffer 2, name 3, quantization 4}
            let shape: Vec<usize> = fb.ints(t, 0)?.iter().map(|&s| s.max(0) as usize).collect();
            let dtype = match fb.get_u8(t, 1, 0)? {
                0 => DType::F32,
                2 => DType::I32,
                ty => return Err(format!("tensor type {ty} not supported (only float32 / int32 models)")),
            };
            let name = fb.string(t, 3)?;
            let bi = fb.get_u32(t, 2, 0)? as usize;
            let mut raw: &[u8] = &[];
            if let Some(&b) = buffers.get(bi) {
                // Buffer{data 0, offset 1: u64, size 2: u64}
                raw = fb.blob(b, 0)?;
                let off = fb.get_u64(b, 1, 0)?;
                if raw.is_empty() && off > 1 {
                    raw = fb.bytes(off as usize, fb.get_u64(b, 2, 0)? as usize)?;
                }
            }
            let konst = if raw.is_empty() {
                None
            } else {
                Some(match dtype {
                    DType::F32 => Data::F(raw.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()),
                    DType::I32 => Data::I(raw.chunks_exact(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect()),
                })
            };
            tensors.push(TensorInfo { shape, name, konst });
        }
        let inputs: Vec<usize> = fb.ints(sg, 1)?.iter().map(|&i| i as usize).collect();
        let outputs: Vec<usize> = fb.ints(sg, 2)?.iter().map(|&i| i as usize).collect();
        let mut nodes = vec![];
        for o in fb.tables(sg, 3)? {
            // Operator{opcode_index 0, inputs 1, outputs 2, builtin_options_type 3, builtin_options 4}
            let code = *codes.get(fb.get_u32(o, 0, 0)? as usize).ok_or("bad opcode index")?;
            let ins = fb.ints(o, 1)?;
            let outs: Vec<usize> = fb.ints(o, 2)?.iter().map(|&i| i as usize).collect();
            for &i in ins.iter().filter(|&&i| i >= 0) {
                if i as usize >= tensors.len() {
                    return Err("bad tensor index".into());
                }
            }
            if outs.iter().any(|&i| i >= tensors.len()) {
                return Err("bad tensor index".into());
            }
            let opt = fb.sub(o, 4)?;
            let u8o = |i: usize, def: u8| -> Result<u8> { opt.map_or(Ok(def), |t| fb.get_u8(t, i, def)) };
            let i32o = |i: usize, def: i32| -> Result<i32> { opt.map_or(Ok(def), |t| fb.get_i32(t, i, def)) };
            let pos = |v: i32| -> usize { v.max(1) as usize };
            let konst_f = |i: i32| -> Result<(&[usize], &[f32])> {
                let t = tensors.get(i as usize).ok_or("missing weights")?;
                match &t.konst {
                    Some(Data::F(v)) => Ok((&t.shape, v)),
                    _ => Err(format!("weights of {} are not constant float32", t.name)),
                }
            };
            let bias_of = |ins: &[i32], idx: usize, n: usize| -> Result<Vec<f32>> {
                match ins.get(idx) {
                    Some(&b) if b >= 0 => {
                        let (_, v) = konst_f(b)?;
                        if v.len() != n {
                            return Err("bias size mismatch".into());
                        }
                        Ok(v.to_vec())
                    }
                    _ => Ok(vec![0.0; n]),
                }
            };
            let op = match code {
                OP_ADD => Op::Add(Act::from(u8o(0, 0)?)?),
                OP_MUL => Op::Mul(Act::from(u8o(0, 0)?)?),
                OP_SQUARED_DIFFERENCE => Op::SqDiff,
                OP_AVERAGE_POOL_2D => Op::AvgPool {
                    pad: Pad::from(u8o(0, 0)?)?,
                    sw: pos(i32o(1, 1)?),
                    sh: pos(i32o(2, 1)?),
                    fw: pos(i32o(3, 1)?),
                    fh: pos(i32o(4, 1)?),
                    act: Act::from(u8o(5, 0)?)?,
                },
                OP_CONCATENATION => Op::Concat { axis: i32o(0, 0)?, act: Act::from(u8o(1, 0)?)? },
                OP_CONV_2D => {
                    let (ws, w) = konst_f(ins[1])?;
                    if ws.len() != 4 {
                        return Err("conv filter must be OHWI".into());
                    }
                    let (cout, kh, kw, cin) = (ws[0], ws[1], ws[2], ws[3]);
                    let k = kh * kw * cin;
                    // im2col row order is (ky, kx, ci), the same as one OHWI filter.
                    let packed = Packed::new(k, cout, |kk, o| w[o * k + kk]);
                    Op::Conv(Box::new(ConvOp {
                        pad: Pad::from(u8o(0, 0)?)?,
                        sw: pos(i32o(1, 1)?),
                        sh: pos(i32o(2, 1)?),
                        act: Act::from(u8o(3, 0)?)?,
                        dw: pos(i32o(4, 1)?),
                        dh: pos(i32o(5, 1)?),
                        kh,
                        kw,
                        cin,
                        cout,
                        w: packed,
                        bias: bias_of(&ins, 2, cout)?,
                    }))
                }
                OP_DEPTHWISE_CONV_2D => {
                    let (ws, w) = konst_f(ins[1])?;
                    if ws.len() != 4 || ws[0] != 1 {
                        return Err("depthwise filter must be 1HWO".into());
                    }
                    let (kh, kw, cout) = (ws[1], ws[2], ws[3]);
                    Op::Depthwise(Box::new(DwOp {
                        pad: Pad::from(u8o(0, 0)?)?,
                        sw: pos(i32o(1, 1)?),
                        sh: pos(i32o(2, 1)?),
                        mult: i32o(3, 0)?.max(0) as usize,
                        act: Act::from(u8o(4, 0)?)?,
                        dw: pos(i32o(5, 1)?),
                        dh: pos(i32o(6, 1)?),
                        kh,
                        kw,
                        cout,
                        w: w.to_vec(),
                        bias: bias_of(&ins, 2, cout)?,
                    }))
                }
                OP_DEPTH_TO_SPACE => Op::DepthToSpace(pos(i32o(0, 1)?)),
                OP_RESHAPE => Op::Reshape(opt.map_or(Ok(vec![]), |t| fb.ints(t, 0))?),
                OP_RESIZE_BILINEAR => Op::ResizeBilinear { align: u8o(2, 0)? != 0, half: u8o(3, 0)? != 0 },
                OP_RESIZE_NEAREST_NEIGHBOR => Op::ResizeNearest { align: u8o(0, 0)? != 0, half: u8o(1, 0)? != 0 },
                OP_SOFTMAX => Op::Softmax(opt.map_or(Ok(0.0), |t| fb.get_f32(t, 0, 0.0))?),
                OP_TRANSPOSE => Op::Transpose,
                OP_MEAN => Op::Mean(u8o(0, 0)? != 0),
                OP_SUM => Op::Sum(u8o(0, 0)? != 0),
                OP_STRIDED_SLICE => {
                    if i32o(2, 0)? != 0 || i32o(3, 0)? != 0 {
                        return Err("strided slice with ellipsis / new axis masks not supported".into());
                    }
                    Op::StridedSlice {
                        begin_mask: i32o(0, 0)? as u32,
                        end_mask: i32o(1, 0)? as u32,
                        shrink_mask: i32o(4, 0)? as u32,
                        offset: u8o(5, 0)? != 0,
                    }
                }
                OP_SPLIT => Op::Split(pos(i32o(0, 1)?)),
                OP_NEG => Op::Neg,
                OP_RSQRT => Op::Rsqrt,
                OP_TRANSPOSE_CONV => {
                    let (ws, w) = konst_f(ins[1])?;
                    if ws.len() != 4 {
                        return Err("transpose conv filter must be OHWI".into());
                    }
                    let (cout, kh, kw, cin) = (ws[0], ws[1], ws[2], ws[3]);
                    let n = kh * kw * cout;
                    let packed = Packed::new(cin, n, |i, col| {
                        let o = col % cout;
                        let f = col / cout;
                        w[((o * kh + f / kw) * kw + f % kw) * cin + i]
                    });
                    Op::TransposeConv(Box::new(TConvOp {
                        pad: Pad::from(u8o(0, 0)?)?,
                        sw: pos(i32o(1, 1)?),
                        sh: pos(i32o(2, 1)?),
                        act: Act::from(u8o(3, 0)?)?,
                        kh,
                        kw,
                        cin,
                        cout,
                        w: packed,
                        bias: bias_of(&ins, 3, cout)?,
                    }))
                }
                OP_SHAPE => {
                    if u8o(0, 2)? != 2 {
                        return Err("SHAPE must output int32".into());
                    }
                    Op::Shape
                }
                OP_PACK => Op::Pack { n: i32o(0, 0)?.max(0) as usize, axis: i32o(1, 0)? },
                c => return Err(format!("TFLite builtin operator {c} not supported")),
            };
            nodes.push(Node { op, inputs: ins, outputs: outs });
        }
        let mut last_use = vec![0usize; tensors.len()];
        for (ni, n) in nodes.iter().enumerate() {
            for &i in n.inputs.iter().filter(|&&i| i >= 0) {
                last_use[i as usize] = ni;
            }
        }
        for &o in &outputs {
            last_use[o] = usize::MAX;
        }
        Ok(Model { tensors, nodes, inputs, outputs, last_use })
    }

    pub fn input_shape(&self, i: usize) -> &[usize] {
        &self.tensors[self.inputs[i]].shape
    }
}

// ------------------------------------------------------------------------------------------
// Interpreter
// ------------------------------------------------------------------------------------------

struct Val {
    shape: Vec<usize>,
    data: Data,
}

/// Recycles float buffers between operators and runs (big allocations are mmap'd and would
/// otherwise be page-faulted in again for every tensor).
#[derive(Default)]
struct BufPool {
    free: Vec<Vec<f32>>,
}

impl BufPool {
    /// A buffer of `n` floats. Contents are unspecified (old values or zero): every operator
    /// writes all of its output.
    fn take(&mut self, n: usize) -> Vec<f32> {
        // Best fit among buffers already long enough; else grow the largest.
        let mut best: Option<usize> = None;
        for (i, b) in self.free.iter().enumerate() {
            if b.len() >= n && best.is_none_or(|j| b.len() < self.free[j].len()) {
                best = Some(i);
            }
        }
        if best.is_none() && !self.free.is_empty() {
            best = (0..self.free.len()).max_by_key(|&i| self.free[i].len());
        }
        match best {
            Some(i) => {
                let mut v = self.free.swap_remove(i);
                if v.len() >= n {
                    v.truncate(n);
                } else {
                    v.resize(n, 0.0);
                }
                v
            }
            None => vec![0.0; n],
        }
    }
    fn give(&mut self, v: Vec<f32>) {
        if !v.is_empty() {
            self.free.push(v);
        }
    }
}

/// Runs a [Model]. Keeps its scratch memory between runs (one interpreter per thread).
pub struct Interpreter {
    model: Arc<Model>,
    slots: Vec<Option<Val>>,
    pool: BufPool,
    /// LUMEN_AI_PROFILE: (operator type, ms) summed over runs, runs, whole run() time.
    prof: Vec<(&'static str, f64)>,
    prof_runs: usize,
    prof_total: f64,
}

impl Drop for Interpreter {
    fn drop(&mut self) {
        if self.prof_runs > 0 {
            self.prof.sort_by(|a, b| b.1.total_cmp(&a.1));
            let ops: f64 = self.prof.iter().map(|p| p.1).sum();
            let n = self.prof_runs as f64;
            eprintln!(
                "tflite profile, {} runs, per run: total {:.1} ms, operators {:.1} ms, interpreter {:.1} ms; {}",
                self.prof_runs,
                self.prof_total / n,
                ops / n,
                (self.prof_total - ops) / n,
                self.prof.iter().map(|(name, t)| format!("{name} {:.1} ms", t / n)).collect::<Vec<_>>().join(", ")
            );
        }
    }
}

impl Interpreter {
    pub fn new(model: Arc<Model>) -> Interpreter {
        let n = model.tensors.len();
        Interpreter { model, slots: (0..n).map(|_| None).collect(), pool: BufPool::default(), prof: vec![], prof_runs: 0, prof_total: 0.0 }
    }

    /// Runs the graph on one float input (NHWC, the model's input shape) and returns the first
    /// output with its shape.
    pub fn run(&mut self, input: &[f32]) -> Result<(Vec<usize>, Vec<f32>)> {
        let model = self.model.clone();
        let in_idx = model.inputs[0];
        let shape = model.tensors[in_idx].shape.clone();
        if shape.iter().product::<usize>() != input.len() {
            return Err(format!("input has {} values, model wants {:?}", input.len(), shape));
        }
        let mut buf = self.pool.take(input.len());
        buf.copy_from_slice(input);
        self.slots[in_idx] = Some(Val { shape, data: Data::F(buf) });
        let profile = profiling();
        let run_t0 = profile.then(std::time::Instant::now);
        for (ni, node) in model.nodes.iter().enumerate() {
            let t0 = profile.then(std::time::Instant::now);
            let outs = exec(&model, node, &self.slots, &mut self.pool).map_err(|e| format!("operator {ni}: {e}"))?;
            if let Some(t0) = t0 {
                let name = node.op.name();
                let dt = t0.elapsed().as_secs_f64() * 1000.0;
                match self.prof.iter_mut().find(|(n, _)| *n == name) {
                    Some(e) => e.1 += dt,
                    None => self.prof.push((name, dt)),
                }
            }
            if outs.len() != node.outputs.len() {
                return Err(format!("operator {ni}: wrong number of outputs"));
            }
            for (&o, v) in node.outputs.iter().zip(outs) {
                debug_assert!(
                    model.tensors[o].shape.is_empty() || model.tensors[o].shape == v.shape,
                    "operator {ni} output {} shape {:?} != {:?}",
                    model.tensors[o].name,
                    v.shape,
                    model.tensors[o].shape
                );
                if let Some(old) = self.slots[o].replace(v) {
                    self.recycle(old);
                }
            }
            for &i in node.inputs.iter().filter(|&&i| i >= 0) {
                let i = i as usize;
                if model.last_use[i] == ni
                    && let Some(old) = self.slots[i].take()
                {
                    self.recycle(old);
                }
            }
        }
        let out_idx = model.outputs[0];
        let v = self.slots[out_idx].take().ok_or("model produced no output")?;
        // Anything left over (unused outputs) goes back to the pool.
        for s in self.slots.iter_mut() {
            if let Some(v) = s.take()
                && let Data::F(b) = v.data
            {
                self.pool.give(b);
            }
        }
        if let Some(t0) = run_t0 {
            self.prof_runs += 1;
            self.prof_total += t0.elapsed().as_secs_f64() * 1000.0;
        }
        match v.data {
            Data::F(b) => Ok((v.shape, b)),
            Data::I(_) => Err("model output is not float".into()),
        }
    }

    fn recycle(&mut self, v: Val) {
        if let Data::F(b) = v.data {
            self.pool.give(b);
        }
    }
}

fn get<'a>(model: &'a Model, slots: &'a [Option<Val>], idx: i32) -> Result<(&'a [usize], &'a Data)> {
    if idx < 0 {
        return Err("missing input".into());
    }
    let i = idx as usize;
    if let Some(v) = &slots[i] {
        return Ok((&v.shape, &v.data));
    }
    let t = &model.tensors[i];
    match &t.konst {
        Some(d) => Ok((&t.shape, d)),
        None => Err(format!("tensor {} has no value", t.name)),
    }
}

fn numel(s: &[usize]) -> usize {
    s.iter().product()
}

fn norm_axis(axis: i32, rank: usize) -> Result<usize> {
    let a = if axis < 0 { axis + rank as i32 } else { axis };
    if a < 0 || a as usize >= rank.max(1) {
        return Err(format!("axis {axis} out of range for rank {rank}"));
    }
    Ok(a as usize)
}

fn exec(model: &Model, node: &Node, slots: &[Option<Val>], pool: &mut BufPool) -> Result<Vec<Val>> {
    let inp = |k: usize| -> Result<(&[usize], &Data)> { get(model, slots, *node.inputs.get(k).ok_or("missing input")?) };
    let one = |shape: Vec<usize>, data: Vec<f32>| -> Result<Vec<Val>> { Ok(vec![Val { shape, data: Data::F(data) }]) };
    match &node.op {
        Op::Add(act) => {
            let (sa, a) = inp(0)?;
            let (sb, b) = inp(1)?;
            let (s, mut o) = binary(pool, sa, a.f()?, sb, b.f()?, Bin::Add)?;
            act_par(*act, &mut o);
            one(s, o)
        }
        Op::Mul(act) => {
            let (sa, a) = inp(0)?;
            let (sb, b) = inp(1)?;
            let (s, mut o) = binary(pool, sa, a.f()?, sb, b.f()?, Bin::Mul)?;
            act_par(*act, &mut o);
            one(s, o)
        }
        Op::SqDiff => {
            let (sa, a) = inp(0)?;
            let (sb, b) = inp(1)?;
            let (s, o) = binary(pool, sa, a.f()?, sb, b.f()?, Bin::SqDiff)?;
            one(s, o)
        }
        Op::Neg => {
            let (s, a) = inp(0)?;
            let o = unary(pool, a.f()?, |x| -x);
            one(s.to_vec(), o)
        }
        Op::Rsqrt => {
            let (s, a) = inp(0)?;
            let o = unary(pool, a.f()?, |x| 1.0 / x.sqrt());
            one(s.to_vec(), o)
        }
        Op::Conv(c) => {
            let (s, a) = inp(0)?;
            let (shape, o) = conv2d(pool, c, s, a.f()?)?;
            one(shape, o)
        }
        Op::Depthwise(c) => {
            let (s, a) = inp(0)?;
            let (shape, o) = depthwise(pool, c, s, a.f()?)?;
            one(shape, o)
        }
        Op::TransposeConv(c) => {
            let (_, os) = inp(0)?;
            let (s, a) = inp(2)?;
            let os: Vec<usize> = os.i()?.iter().map(|&v| v.max(0) as usize).collect();
            let (shape, o) = transpose_conv(pool, c, &os, s, a.f()?)?;
            one(shape, o)
        }
        Op::AvgPool { pad, sw, sh, fw, fh, act } => {
            let (s, a) = inp(0)?;
            let (shape, o) = avg_pool(pool, s, a.f()?, *pad, *sw, *sh, *fw, *fh, *act)?;
            one(shape, o)
        }
        Op::Concat { axis, act } => {
            let n = node.inputs.len();
            let ins: Vec<(&[usize], &Data)> = (0..n).map(&inp).collect::<Result<_>>()?;
            let rank = ins[0].0.len();
            let ax = norm_axis(*axis, rank)?;
            let mut shape = ins[0].0.to_vec();
            shape[ax] = 0;
            for (s, _) in &ins {
                if s.len() != rank || (0..rank).any(|d| d != ax && s[d] != shape[d]) {
                    return Err("concatenation shape mismatch".into());
                }
                shape[ax] += s[ax];
            }
            let outer: usize = shape[..ax].iter().product();
            let inner: usize = shape[ax + 1..].iter().product();
            match ins[0].1 {
                Data::F(_) => {
                    let mut o = pool.take(numel(&shape));
                    let row = shape[ax] * inner;
                    let parts: Vec<(&[f32], usize)> = ins.iter().map(|(s, d)| Ok::<_, String>((d.f()?, s[ax] * inner))).collect::<Result<_>>()?;
                    let out = par::Out::new(&mut o);
                    par::ranges(outer, 64, &|r| {
                        for b in r {
                            // SAFETY: each task owns whole output rows b.
                            let dst = unsafe { out.slice(b * row..(b + 1) * row) };
                            let mut at = 0;
                            for (src, len) in &parts {
                                dst[at..at + len].copy_from_slice(&src[b * len..(b + 1) * len]);
                                at += len;
                            }
                        }
                    });
                    act_par(*act, &mut o);
                    one(shape, o)
                }
                Data::I(_) => {
                    let mut o = Vec::with_capacity(numel(&shape));
                    for b in 0..outer {
                        for (s, d) in &ins {
                            let len = s[ax] * inner;
                            o.extend_from_slice(&d.i()?[b * len..(b + 1) * len]);
                        }
                    }
                    Ok(vec![Val { shape, data: Data::I(o) }])
                }
            }
        }
        Op::DepthToSpace(bs) => {
            let (s, a) = inp(0)?;
            let a = a.f()?;
            if s.len() != 4 || s[3] % (bs * bs) != 0 {
                return Err("depth_to_space shape".into());
            }
            let (b, h, w, c) = (s[0], s[1], s[2], s[3]);
            let oc = c / (bs * bs);
            let (oh, ow) = (h * bs, w * bs);
            let mut o = pool.take(b * oh * ow * oc);
            let out = par::Out::new(&mut o);
            par::ranges(b * oh, 8, &|r| {
                for row in r {
                    let (bi, oy) = (row / oh, row % oh);
                    let (iy, dy) = (oy / bs, oy % bs);
                    // SAFETY: one output row per index.
                    let dst = unsafe { out.slice(row * ow * oc..(row + 1) * ow * oc) };
                    for ox in 0..ow {
                        let (ix, dx) = (ox / bs, ox % bs);
                        let src = ((bi * h + iy) * w + ix) * c + (dy * bs + dx) * oc;
                        dst[ox * oc..(ox + 1) * oc].copy_from_slice(&a[src..src + oc]);
                    }
                }
            });
            one(vec![b, oh, ow, oc], o)
        }
        Op::Reshape(opt_shape) => {
            let (s, a) = inp(0)?;
            let target: Vec<i32> = match node.inputs.get(1) {
                Some(&i) if i >= 0 => get(model, slots, i)?.1.i()?.to_vec(),
                _ if !opt_shape.is_empty() => opt_shape.clone(),
                _ => model.tensors[node.outputs[0]].shape.iter().map(|&v| v as i32).collect(),
            };
            let total = numel(s);
            let known: usize = target.iter().filter(|&&v| v >= 0).map(|&v| v as usize).product();
            let shape: Vec<usize> = target.iter().map(|&v| if v < 0 { total / known.max(1) } else { v as usize }).collect();
            if numel(&shape) != total {
                return Err(format!("cannot reshape {s:?} to {target:?}"));
            }
            match a {
                Data::F(v) => {
                    let mut o = pool.take(v.len());
                    o.copy_from_slice(v);
                    one(shape, o)
                }
                Data::I(v) => Ok(vec![Val { shape, data: Data::I(v.clone()) }]),
            }
        }
        Op::ResizeBilinear { align, half } => {
            let (s, a) = inp(0)?;
            let (_, size) = inp(1)?;
            let size = size.i()?;
            let (shape, o) = resize_bilinear(pool, s, a.f()?, size[0].max(1) as usize, size[1].max(1) as usize, *align, *half)?;
            one(shape, o)
        }
        Op::ResizeNearest { align, half } => {
            let (s, a) = inp(0)?;
            let (_, size) = inp(1)?;
            let size = size.i()?;
            let (shape, o) = resize_nearest(pool, s, a.f()?, size[0].max(1) as usize, size[1].max(1) as usize, *align, *half)?;
            one(shape, o)
        }
        Op::Softmax(beta) => {
            let (s, a) = inp(0)?;
            let a = a.f()?;
            let c = *s.last().unwrap_or(&1);
            let mut o = pool.take(a.len());
            o.copy_from_slice(a);
            let beta = *beta;
            let out = par::Out::new(&mut o);
            par::ranges(a.len() / c.max(1), 256, &|r| {
                // SAFETY: disjoint rows.
                let v = unsafe { out.slice(r.start * c..r.end * c) };
                for row in v.chunks_exact_mut(c) {
                    let m = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                    let mut sum = 0.0;
                    for x in row.iter_mut() {
                        *x = ((*x - m) * beta).exp();
                        sum += *x;
                    }
                    let inv = 1.0 / sum;
                    row.iter_mut().for_each(|x| *x *= inv);
                }
            });
            one(s.to_vec(), o)
        }
        Op::Transpose => {
            let (s, a) = inp(0)?;
            let (_, perm) = inp(1)?;
            let perm = perm.i()?;
            let rank = s.len();
            if perm.len() != rank || rank > 6 {
                return Err("transpose permutation".into());
            }
            let perm: Vec<usize> = perm.iter().map(|&p| norm_axis(p, rank)).collect::<Result<_>>()?;
            let shape: Vec<usize> = perm.iter().map(|&p| s[p]).collect();
            let mut in_strides = vec![1usize; rank];
            for d in (0..rank.saturating_sub(1)).rev() {
                in_strides[d] = in_strides[d + 1] * s[d + 1];
            }
            // Iterate the output in order; pad to 6 dims.
            let mut os = [1usize; 6];
            let mut st = [0usize; 6];
            for d in 0..rank {
                os[6 - rank + d] = shape[d];
                st[6 - rank + d] = in_strides[perm[d]];
            }
            match a {
                Data::F(v) => {
                    let mut o = pool.take(v.len());
                    let mut k = 0;
                    for i0 in 0..os[0] {
                        for i1 in 0..os[1] {
                            for i2 in 0..os[2] {
                                for i3 in 0..os[3] {
                                    for i4 in 0..os[4] {
                                        let base = i0 * st[0] + i1 * st[1] + i2 * st[2] + i3 * st[3] + i4 * st[4];
                                        for i5 in 0..os[5] {
                                            o[k] = v[base + i5 * st[5]];
                                            k += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    one(shape, o)
                }
                Data::I(v) => {
                    let mut o = Vec::with_capacity(v.len());
                    for i0 in 0..os[0] {
                        for i1 in 0..os[1] {
                            for i2 in 0..os[2] {
                                for i3 in 0..os[3] {
                                    for i4 in 0..os[4] {
                                        for i5 in 0..os[5] {
                                            o.push(v[i0 * st[0] + i1 * st[1] + i2 * st[2] + i3 * st[3] + i4 * st[4] + i5 * st[5]]);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Ok(vec![Val { shape, data: Data::I(o) }])
                }
            }
        }
        Op::Mean(keep) | Op::Sum(keep) => {
            let (s, a) = inp(0)?;
            let (_, axes) = inp(1)?;
            let mean = matches!(node.op, Op::Mean(_));
            let (shape, o) = reduce(pool, s, a.f()?, axes.i()?, *keep, mean)?;
            one(shape, o)
        }
        Op::Split(n) => {
            let (_, axis) = inp(0)?;
            let (s, a) = inp(1)?;
            let a = a.f()?;
            let ax = norm_axis(*axis.i()?.first().ok_or("split axis")?, s.len())?;
            if s[ax] % n != 0 {
                return Err("split does not divide the axis".into());
            }
            let part = s[ax] / n;
            let outer: usize = s[..ax].iter().product();
            let inner: usize = s[ax + 1..].iter().product();
            let mut shape = s.to_vec();
            shape[ax] = part;
            let mut outs = vec![];
            for k in 0..*n {
                let mut o = pool.take(outer * part * inner);
                let out = par::Out::new(&mut o);
                par::ranges(outer, 256, &|r| {
                    for b in r {
                        // SAFETY: one output block per b.
                        let dst = unsafe { out.slice(b * part * inner..(b + 1) * part * inner) };
                        let src = (b * s[ax] + k * part) * inner;
                        dst.copy_from_slice(&a[src..src + part * inner]);
                    }
                });
                outs.push(Val { shape: shape.clone(), data: Data::F(o) });
            }
            Ok(outs)
        }
        Op::StridedSlice { begin_mask, end_mask, shrink_mask, offset } => {
            let (s, a) = inp(0)?;
            let (_, begin) = inp(1)?;
            let (_, end) = inp(2)?;
            let strides = match node.inputs.get(3) {
                Some(&i) if i >= 0 => get(model, slots, i)?.1.i()?.to_vec(),
                _ => vec![1; s.len()],
            };
            strided_slice(s, a, begin.i()?, end.i()?, &strides, *begin_mask, *end_mask, *shrink_mask, *offset, pool)
        }
        Op::Shape => {
            let (s, _) = inp(0)?;
            Ok(vec![Val { shape: vec![s.len()], data: Data::I(s.iter().map(|&v| v as i32).collect()) }])
        }
        Op::Pack { n, axis } => {
            let n = (*n).max(node.inputs.len());
            let ins: Vec<(&[usize], &Data)> = (0..n).map(&inp).collect::<Result<_>>()?;
            let s0 = ins[0].0.to_vec();
            if ins.iter().any(|(s, _)| *s != s0.as_slice()) {
                return Err("pack shape mismatch".into());
            }
            let ax = norm_axis(*axis, s0.len() + 1)?;
            let outer: usize = s0[..ax].iter().product();
            let inner: usize = s0[ax..].iter().product();
            let mut shape = s0.clone();
            shape.insert(ax, n);
            match ins[0].1 {
                Data::I(_) => {
                    let mut o = Vec::with_capacity(numel(&shape));
                    for b in 0..outer {
                        for (_, d) in &ins {
                            o.extend_from_slice(&d.i()?[b * inner..(b + 1) * inner]);
                        }
                    }
                    Ok(vec![Val { shape, data: Data::I(o) }])
                }
                Data::F(_) => {
                    let mut o = Vec::with_capacity(numel(&shape));
                    for b in 0..outer {
                        for (_, d) in &ins {
                            o.extend_from_slice(&d.f()?[b * inner..(b + 1) * inner]);
                        }
                    }
                    one(shape, o)
                }
            }
        }
    }
}

// ------------------------------------------------------------------------------------------
// Element-wise
// ------------------------------------------------------------------------------------------

fn act_par(act: Act, v: &mut [f32]) {
    if act == Act::None {
        return;
    }
    let out = par::Out::new(v);
    par::ranges(v.len(), 1 << 15, &|r| act.apply_slice(unsafe { out.slice(r) }));
}

fn unary(pool: &mut BufPool, a: &[f32], f: impl Fn(f32) -> f32 + Sync) -> Vec<f32> {
    let mut o = pool.take(a.len());
    let out = par::Out::new(&mut o);
    par::ranges(a.len(), 1 << 15, &|r| {
        // SAFETY: disjoint ranges.
        let d = unsafe { out.slice(r.clone()) };
        for (x, y) in d.iter_mut().zip(&a[r]) {
            *x = f(*y);
        }
    });
    o
}

/// numpy-style broadcasting binary operator (up to rank 4).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Bin {
    Add,
    Mul,
    SqDiff,
}

impl Bin {
    #[inline(always)]
    fn f(self, x: f32, y: f32) -> f32 {
        match self {
            Bin::Add => x + y,
            Bin::Mul => x * y,
            Bin::SqDiff => (x - y) * (x - y),
        }
    }
}

/// One operand of an element-wise row: a slice, or one value repeated (broadcast).
#[derive(Clone, Copy)]
enum Src<'a> {
    V(&'a [f32]),
    S(f32),
}

/// d[i] = op(a[i], b[i]). NEON on aarch64 (the size-optimised release build would not
/// vectorise these loops, and NAFNet spends half its time in them).
fn bin_row(op: Bin, d: &mut [f32], a: Src, b: Src) {
    let n = d.len();
    if let Src::V(v) = a {
        assert!(v.len() >= n);
    }
    if let Src::V(v) = b {
        assert!(v.len() >= n);
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: lengths checked above.
        unsafe { neon::bin_row(op, d, a, b) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    match (a, b) {
        (Src::V(a), Src::V(b)) => d.iter_mut().zip(a).zip(b).for_each(|((x, p), q)| *x = op.f(*p, *q)),
        (Src::S(p), Src::V(b)) => d.iter_mut().zip(b).for_each(|(x, q)| *x = op.f(p, *q)),
        (Src::V(a), Src::S(q)) => d.iter_mut().zip(a).for_each(|(x, p)| *x = op.f(*p, q)),
        (Src::S(p), Src::S(q)) => d.iter_mut().for_each(|x| *x = op.f(p, q)),
    }
}

/// Sum of a slice (NEON on aarch64).
#[inline(always)]
fn sum(v: &[f32]) -> f32 {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: reads v.len() floats.
        unsafe { neon::sum(v.as_ptr(), v.len()) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        v.iter().sum()
    }
}

fn binary(pool: &mut BufPool, sa: &[usize], a: &[f32], sb: &[usize], b: &[f32], op: Bin) -> Result<(Vec<usize>, Vec<f32>)> {
    if sa == sb {
        let mut o = pool.take(a.len());
        let out = par::Out::new(&mut o);
        par::ranges(a.len(), 1 << 15, &|r| {
            // SAFETY: disjoint ranges.
            let d = unsafe { out.slice(r.clone()) };
            bin_row(op, d, Src::V(&a[r.clone()]), Src::V(&b[r]));
        });
        return Ok((sa.to_vec(), o));
    }
    let rank = sa.len().max(sb.len());
    if rank > 4 {
        return Err("broadcast beyond rank 4".into());
    }
    let pad = |s: &[usize]| -> [usize; 4] {
        let mut r = [1usize; 4];
        r[4 - s.len()..].copy_from_slice(s);
        r
    };
    let (pa, pb) = (pad(sa), pad(sb));
    let mut os = [1usize; 4];
    for d in 0..4 {
        if pa[d] != pb[d] && pa[d] != 1 && pb[d] != 1 {
            return Err(format!("cannot broadcast {sa:?} with {sb:?}"));
        }
        os[d] = pa[d].max(pb[d]);
    }
    let strides = |p: [usize; 4]| -> [usize; 4] {
        let mut st = [0usize; 4];
        let mut acc = 1;
        for d in (0..4).rev() {
            st[d] = if p[d] == 1 { 0 } else { acc };
            acc *= p[d];
        }
        st
    };
    let (ta, tb) = (strides(pa), strides(pb));
    let total = numel(&os);
    let mut o = pool.take(total);
    let rows = os[0] * os[1] * os[2];
    let c = os[3];
    let out = par::Out::new(&mut o);
    par::ranges(rows, (4096 / c.max(1)).max(1), &|r| {
        for row in r {
            let i2 = row % os[2];
            let i1 = (row / os[2]) % os[1];
            let i0 = row / (os[2] * os[1]);
            let ba = i0 * ta[0] + i1 * ta[1] + i2 * ta[2];
            let bb = i0 * tb[0] + i1 * tb[1] + i2 * tb[2];
            // SAFETY: one output row per task index.
            let d = unsafe { out.slice(row * c..(row + 1) * c) };
            let sa_ = if ta[3] == 0 { Src::S(a[ba]) } else { Src::V(&a[ba..ba + c]) };
            let sb_ = if tb[3] == 0 { Src::S(b[bb]) } else { Src::V(&b[bb..bb + c]) };
            bin_row(op, d, sa_, sb_);
        }
    });
    let shape = os[4 - rank..].to_vec();
    Ok((shape, o))
}

/// MEAN / SUM over the given axes.
fn reduce(pool: &mut BufPool, s: &[usize], a: &[f32], axes: &[i32], keep: bool, mean: bool) -> Result<(Vec<usize>, Vec<f32>)> {
    let rank = s.len();
    let mut red = vec![false; rank];
    for &ax in axes {
        red[norm_axis(ax, rank)?] = true;
    }
    let count: usize = (0..rank).filter(|&d| red[d]).map(|d| s[d]).product();
    let shape: Vec<usize> = if keep {
        (0..rank).map(|d| if red[d] { 1 } else { s[d] }).collect()
    } else {
        (0..rank).filter(|&d| !red[d]).map(|d| s[d]).collect()
    };
    let scale = if mean { 1.0 / count.max(1) as f32 } else { 1.0 };
    let n_out: usize = (0..rank).filter(|&d| !red[d]).map(|d| s[d]).product();
    let mut o = pool.take(n_out);
    // Fast path: only the innermost axis (layer norm style).
    if rank > 0 && red[rank - 1] && (0..rank - 1).all(|d| !red[d]) {
        let c = s[rank - 1];
        let out = par::Out::new(&mut o);
        par::ranges(n_out, 1024, &|r| {
            // SAFETY: disjoint ranges.
            let d = unsafe { out.slice(r.clone()) };
            for (k, x) in r.zip(d.iter_mut()) {
                *x = sum(&a[k * c..(k + 1) * c]) * scale;
            }
        });
        return Ok((shape, o));
    }
    // General path, rank <= 4: accumulate in f64.
    if rank > 4 {
        return Err("reduce beyond rank 4".into());
    }
    let mut p = [1usize; 4];
    let mut rd = [false; 4];
    for d in 0..rank {
        p[4 - rank + d] = s[d];
        rd[4 - rank + d] = red[d];
    }
    let mut ost = [0usize; 4];
    let mut acc_s = 1;
    for d in (0..4).rev() {
        ost[d] = if rd[d] { 0 } else { acc_s };
        if !rd[d] {
            acc_s *= p[d];
        }
    }
    let mut acc = vec![0f64; n_out];
    let mut k = 0;
    for i0 in 0..p[0] {
        for i1 in 0..p[1] {
            for i2 in 0..p[2] {
                let base = i0 * ost[0] + i1 * ost[1] + i2 * ost[2];
                for i3 in 0..p[3] {
                    acc[base + i3 * ost[3]] += a[k] as f64;
                    k += 1;
                }
            }
        }
    }
    for (x, v) in o.iter_mut().zip(acc) {
        *x = (v * scale as f64) as f32;
    }
    Ok((shape, o))
}

#[allow(clippy::too_many_arguments)]
fn strided_slice(
    s: &[usize],
    a: &Data,
    begin: &[i32],
    end: &[i32],
    strides: &[i32],
    begin_mask: u32,
    end_mask: u32,
    shrink_mask: u32,
    offset: bool,
    pool: &mut BufPool,
) -> Result<Vec<Val>> {
    let rank = s.len();
    if rank > 4 || begin.len() != rank || end.len() != rank || strides.len() != rank {
        return Err("strided slice arguments".into());
    }
    let mut starts = [0i64; 4];
    let mut steps = [1i64; 4];
    let mut counts = [1usize; 4];
    let mut shape = vec![];
    for d in 0..rank {
        let dim = s[d] as i64;
        let st = strides[d] as i64;
        if st == 0 {
            return Err("strided slice stride 0".into());
        }
        let clampi = |v: i64, lo: i64, hi: i64| v.max(lo).min(hi);
        let norm = |v: i64| if v < 0 { v + dim } else { v };
        let mut b = if begin_mask & (1 << d) != 0 {
            if st > 0 { 0 } else { dim - 1 }
        } else {
            norm(begin[d] as i64)
        };
        b = if st > 0 { clampi(b, 0, dim) } else { clampi(b, -1, dim - 1) };
        let mut e = if shrink_mask & (1 << d) != 0 {
            b + 1
        } else if end_mask & (1 << d) != 0 {
            if st > 0 { dim } else { -1 }
        } else if offset {
            b + end[d] as i64
        } else {
            norm(end[d] as i64)
        };
        e = if st > 0 { clampi(e, 0, dim) } else { clampi(e, -1, dim - 1) };
        let n = if st > 0 { ((e - b).max(0) + st - 1) / st } else { ((b - e).max(0) + (-st) - 1) / (-st) };
        starts[4 - rank + d] = b;
        steps[4 - rank + d] = st;
        counts[4 - rank + d] = n as usize;
        if shrink_mask & (1 << d) == 0 {
            shape.push(n as usize);
        }
    }
    let mut ps = [1usize; 4];
    ps[4 - rank..].copy_from_slice(s);
    let idx = |i: [usize; 4]| -> usize {
        let mut off = 0i64;
        let mut mul = 1i64;
        for d in (0..4).rev() {
            off += (starts[d] + i[d] as i64 * steps[d]) * mul;
            mul *= ps[d] as i64;
        }
        off as usize
    };
    let mut order = vec![];
    for i0 in 0..counts[0] {
        for i1 in 0..counts[1] {
            for i2 in 0..counts[2] {
                for i3 in 0..counts[3] {
                    order.push(idx([i0, i1, i2, i3]));
                }
            }
        }
    }
    Ok(vec![match a {
        Data::I(v) => Val { shape, data: Data::I(order.iter().map(|&k| v[k]).collect()) },
        Data::F(v) => {
            let mut o = pool.take(order.len());
            for (x, &k) in o.iter_mut().zip(&order) {
                *x = v[k];
            }
            Val { shape, data: Data::F(o) }
        }
    }])
}

// ------------------------------------------------------------------------------------------
// Resize, pooling
// ------------------------------------------------------------------------------------------

fn resize_scale(in_size: usize, out_size: usize, align: bool) -> f32 {
    if align && out_size > 1 { (in_size as f32 - 1.0) / (out_size as f32 - 1.0) } else { in_size as f32 / out_size as f32 }
}

/// TFLite reference ResizeBilinear (float).
fn resize_bilinear(pool: &mut BufPool, s: &[usize], a: &[f32], oh: usize, ow: usize, align: bool, half: bool) -> Result<(Vec<usize>, Vec<f32>)> {
    if s.len() != 4 {
        return Err("resize needs NHWC".into());
    }
    let (b, h, w, c) = (s[0], s[1], s[2], s[3]);
    let (hs, ws) = (resize_scale(h, oh, align), resize_scale(w, ow, align));
    let interp = |v: usize, scale: f32, n: usize| -> (f32, usize, usize) {
        let sv = if half { (v as f32 + 0.5) * scale - 0.5 } else { v as f32 * scale };
        let lo = (sv.floor() as i64).max(0) as usize;
        let hi = (sv.ceil() as i64).min(n as i64 - 1).max(0) as usize;
        (sv, lo, hi)
    };
    let xs: Vec<(f32, usize, usize)> = (0..ow).map(|x| interp(x, ws, w)).collect();
    let mut o = pool.take(b * oh * ow * c);
    let out = par::Out::new(&mut o);
    par::ranges(b * oh, 4, &|r| {
        for row in r {
            let (bi, y) = (row / oh, row % oh);
            let (iy, y0, y1) = interp(y, hs, h);
            let dy = iy - y0 as f32;
            // SAFETY: one output row per index.
            let d = unsafe { out.slice(row * ow * c..(row + 1) * ow * c) };
            for (x, &(ix, x0, x1)) in xs.iter().enumerate() {
                let dx = ix - x0 as f32;
                let p00 = &a[((bi * h + y0) * w + x0) * c..][..c];
                let p01 = &a[((bi * h + y0) * w + x1) * c..][..c];
                let p10 = &a[((bi * h + y1) * w + x0) * c..][..c];
                let p11 = &a[((bi * h + y1) * w + x1) * c..][..c];
                let (w00, w10, w01, w11) = ((1.0 - dy) * (1.0 - dx), dy * (1.0 - dx), (1.0 - dy) * dx, dy * dx);
                for (k, v) in d[x * c..(x + 1) * c].iter_mut().enumerate() {
                    *v = p00[k] * w00 + p10[k] * w10 + p01[k] * w01 + p11[k] * w11;
                }
            }
        }
    });
    Ok((vec![b, oh, ow, c], o))
}

/// TFLite reference ResizeNearestNeighbor.
fn resize_nearest(pool: &mut BufPool, s: &[usize], a: &[f32], oh: usize, ow: usize, align: bool, half: bool) -> Result<(Vec<usize>, Vec<f32>)> {
    if s.len() != 4 {
        return Err("resize needs NHWC".into());
    }
    let (b, h, w, c) = (s[0], s[1], s[2], s[3]);
    let nn = |v: usize, n_in: usize, n_out: usize| -> usize {
        let scale = resize_scale(n_in, n_out, align);
        let off = if half { 0.5 } else { 0.0 };
        let p = (v as f32 + off) * scale;
        let mut r = if align { p.round() as i64 } else { p.floor() as i64 };
        r = r.min(n_in as i64 - 1);
        if half {
            r = r.max(0);
        }
        r.max(0) as usize
    };
    let xs: Vec<usize> = (0..ow).map(|x| nn(x, w, ow)).collect();
    let mut o = pool.take(b * oh * ow * c);
    let out = par::Out::new(&mut o);
    par::ranges(b * oh, 4, &|r| {
        for row in r {
            let (bi, y) = (row / oh, row % oh);
            let iy = nn(y, h, oh);
            // SAFETY: one output row per index.
            let d = unsafe { out.slice(row * ow * c..(row + 1) * ow * c) };
            for (x, &ix) in xs.iter().enumerate() {
                let src = ((bi * h + iy) * w + ix) * c;
                d[x * c..(x + 1) * c].copy_from_slice(&a[src..src + c]);
            }
        }
    });
    Ok((vec![b, oh, ow, c], o))
}

#[allow(clippy::too_many_arguments)]
fn avg_pool(pool: &mut BufPool, s: &[usize], a: &[f32], pad: Pad, sw: usize, sh: usize, fw: usize, fh: usize, act: Act) -> Result<(Vec<usize>, Vec<f32>)> {
    if s.len() != 4 {
        return Err("pool needs NHWC".into());
    }
    let (b, h, w, c) = (s[0], s[1], s[2], s[3]);
    let oh = pad.out_size(h, fh, sh, 1);
    let ow = pad.out_size(w, fw, sw, 1);
    let pt = pad_before(sh, 1, h, fh, oh) as i64;
    let pl = pad_before(sw, 1, w, fw, ow) as i64;
    let mut o = pool.take(b * oh * ow * c);
    let out = par::Out::new(&mut o);
    par::ranges(b * oh * ow, 16, &|r| {
        let mut acc = vec![0f32; c];
        for p in r {
            let bi = p / (oh * ow);
            let oy = (p / ow) % oh;
            let ox = p % ow;
            let y0 = (oy as i64 * sh as i64 - pt).max(0) as usize;
            let y1 = ((oy as i64 * sh as i64 - pt + fh as i64).min(h as i64)).max(0) as usize;
            let x0 = (ox as i64 * sw as i64 - pl).max(0) as usize;
            let x1 = ((ox as i64 * sw as i64 - pl + fw as i64).min(w as i64)).max(0) as usize;
            acc.iter_mut().for_each(|v| *v = 0.0);
            for y in y0..y1 {
                for x in x0..x1 {
                    let src = &a[((bi * h + y) * w + x) * c..][..c];
                    for (v, q) in acc.iter_mut().zip(src) {
                        *v += q;
                    }
                }
            }
            let n = ((y1.saturating_sub(y0)) * (x1.saturating_sub(x0))).max(1) as f32;
            // SAFETY: one output pixel per index.
            let d = unsafe { out.slice(p * c..(p + 1) * c) };
            for (v, q) in d.iter_mut().zip(&acc) {
                *v = act.apply(q / n);
            }
        }
    });
    Ok((vec![b, oh, ow, c], o))
}

// ------------------------------------------------------------------------------------------
// GEMM
// ------------------------------------------------------------------------------------------

/// Rows of A per micro-kernel call.
const MR: usize = 4;
/// Rows of A per task block (im2col tile).
const MB: usize = 64;
/// K block that keeps a B sub-panel in L1.
const KC: usize = 256;

#[inline(always)]
fn fma(a: f32, b: f32, c: f32) -> f32 {
    // aarch64 always has fused multiply-add; elsewhere mul_add may be a libm call.
    #[cfg(target_arch = "aarch64")]
    {
        a.mul_add(b, c)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        a * b + c
    }
}

/// acc[r][j] += sum_p A[r][p] * B[p][j] for MR rows of A (row stride lda) and one packed panel.
/// On aarch64 this is written with NEON intrinsics: the release profile optimises for size
/// (opt-level "s"), which turns off LLVM's loop vectoriser and would leave this scalar.
#[inline(always)]
fn micro<const NR: usize>(kc: usize, a: &[f32], lda: usize, b: &[f32], acc: &mut [[f32; NR]; MR]) {
    assert!(a.len() >= 3 * lda + kc && b.len() >= kc * NR);
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: bounds asserted above; NEON is always present on aarch64.
        unsafe {
            if NR == 16 {
                neon::micro16(kc, a.as_ptr(), lda, b.as_ptr(), acc.as_mut_ptr() as *mut f32);
            } else {
                neon::micro8(kc, a.as_ptr(), lda, b.as_ptr(), acc.as_mut_ptr() as *mut f32);
            }
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let a0 = &a[..kc];
        let a1 = &a[lda..lda + kc];
        let a2 = &a[2 * lda..2 * lda + kc];
        let a3 = &a[3 * lda..3 * lda + kc];
        let b = &b[..kc * NR];
        let mut c = *acc;
        for p in 0..kc {
            let bp: &[f32; NR] = b[p * NR..p * NR + NR].try_into().unwrap();
            let (x0, x1, x2, x3) = (a0[p], a1[p], a2[p], a3[p]);
            for j in 0..NR {
                c[0][j] = fma(x0, bp[j], c[0][j]);
                c[1][j] = fma(x1, bp[j], c[1][j]);
                c[2][j] = fma(x2, bp[j], c[2][j]);
                c[3][j] = fma(x3, bp[j], c[3][j]);
            }
        }
        *acc = c;
    }
}

/// acc[i] += x[i] * w[i]
#[inline(always)]
fn mul_acc(acc: &mut [f32], x: &[f32], w: &[f32]) {
    let n = acc.len();
    assert!(x.len() >= n && w.len() >= n);
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: bounds asserted above.
        unsafe { neon::mul_acc(acc.as_mut_ptr(), x.as_ptr(), w.as_ptr(), n) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for ((v, p), q) in acc.iter_mut().zip(x).zip(w) {
        *v = fma(*p, *q, *v);
    }
}

#[cfg(target_arch = "aarch64")]
mod neon {
    use std::arch::aarch64::*;

    /// 4 rows x 16 columns. Written out by hand: at opt-level "s" LLVM neither unrolls nor
    /// keeps accumulator arrays in registers.
    #[inline(always)]
    pub unsafe fn micro16(kc: usize, a: *const f32, lda: usize, b: *const f32, acc: *mut f32) {
        unsafe {
            let mut c00 = vld1q_f32(acc.add(0));
            let mut c01 = vld1q_f32(acc.add(4));
            let mut c02 = vld1q_f32(acc.add(8));
            let mut c03 = vld1q_f32(acc.add(12));
            let mut c10 = vld1q_f32(acc.add(16));
            let mut c11 = vld1q_f32(acc.add(20));
            let mut c12 = vld1q_f32(acc.add(24));
            let mut c13 = vld1q_f32(acc.add(28));
            let mut c20 = vld1q_f32(acc.add(32));
            let mut c21 = vld1q_f32(acc.add(36));
            let mut c22 = vld1q_f32(acc.add(40));
            let mut c23 = vld1q_f32(acc.add(44));
            let mut c30 = vld1q_f32(acc.add(48));
            let mut c31 = vld1q_f32(acc.add(52));
            let mut c32 = vld1q_f32(acc.add(56));
            let mut c33 = vld1q_f32(acc.add(60));
            let (a0, a1, a2, a3) = (a, a.add(lda), a.add(2 * lda), a.add(3 * lda));
            let mut bp = b;
            for p in 0..kc {
                let b0 = vld1q_f32(bp.add(0));
                let b1 = vld1q_f32(bp.add(4));
                let b2 = vld1q_f32(bp.add(8));
                let b3 = vld1q_f32(bp.add(12));
                let av = vld1q_f32([*a0.add(p), *a1.add(p), *a2.add(p), *a3.add(p)].as_ptr());
                c00 = vfmaq_laneq_f32::<0>(c00, b0, av);
                c01 = vfmaq_laneq_f32::<0>(c01, b1, av);
                c02 = vfmaq_laneq_f32::<0>(c02, b2, av);
                c03 = vfmaq_laneq_f32::<0>(c03, b3, av);
                c10 = vfmaq_laneq_f32::<1>(c10, b0, av);
                c11 = vfmaq_laneq_f32::<1>(c11, b1, av);
                c12 = vfmaq_laneq_f32::<1>(c12, b2, av);
                c13 = vfmaq_laneq_f32::<1>(c13, b3, av);
                c20 = vfmaq_laneq_f32::<2>(c20, b0, av);
                c21 = vfmaq_laneq_f32::<2>(c21, b1, av);
                c22 = vfmaq_laneq_f32::<2>(c22, b2, av);
                c23 = vfmaq_laneq_f32::<2>(c23, b3, av);
                c30 = vfmaq_laneq_f32::<3>(c30, b0, av);
                c31 = vfmaq_laneq_f32::<3>(c31, b1, av);
                c32 = vfmaq_laneq_f32::<3>(c32, b2, av);
                c33 = vfmaq_laneq_f32::<3>(c33, b3, av);
                bp = bp.add(16);
            }
            vst1q_f32(acc.add(0), c00);
            vst1q_f32(acc.add(4), c01);
            vst1q_f32(acc.add(8), c02);
            vst1q_f32(acc.add(12), c03);
            vst1q_f32(acc.add(16), c10);
            vst1q_f32(acc.add(20), c11);
            vst1q_f32(acc.add(24), c12);
            vst1q_f32(acc.add(28), c13);
            vst1q_f32(acc.add(32), c20);
            vst1q_f32(acc.add(36), c21);
            vst1q_f32(acc.add(40), c22);
            vst1q_f32(acc.add(44), c23);
            vst1q_f32(acc.add(48), c30);
            vst1q_f32(acc.add(52), c31);
            vst1q_f32(acc.add(56), c32);
            vst1q_f32(acc.add(60), c33);
        }
    }

    /// 4 rows x 8 columns. Written out by hand: at opt-level "s" LLVM neither unrolls nor
    /// keeps accumulator arrays in registers.
    #[inline(always)]
    pub unsafe fn micro8(kc: usize, a: *const f32, lda: usize, b: *const f32, acc: *mut f32) {
        unsafe {
            let mut c00 = vld1q_f32(acc.add(0));
            let mut c01 = vld1q_f32(acc.add(4));
            let mut c10 = vld1q_f32(acc.add(8));
            let mut c11 = vld1q_f32(acc.add(12));
            let mut c20 = vld1q_f32(acc.add(16));
            let mut c21 = vld1q_f32(acc.add(20));
            let mut c30 = vld1q_f32(acc.add(24));
            let mut c31 = vld1q_f32(acc.add(28));
            let (a0, a1, a2, a3) = (a, a.add(lda), a.add(2 * lda), a.add(3 * lda));
            let mut bp = b;
            for p in 0..kc {
                let b0 = vld1q_f32(bp.add(0));
                let b1 = vld1q_f32(bp.add(4));
                let av = vld1q_f32([*a0.add(p), *a1.add(p), *a2.add(p), *a3.add(p)].as_ptr());
                c00 = vfmaq_laneq_f32::<0>(c00, b0, av);
                c01 = vfmaq_laneq_f32::<0>(c01, b1, av);
                c10 = vfmaq_laneq_f32::<1>(c10, b0, av);
                c11 = vfmaq_laneq_f32::<1>(c11, b1, av);
                c20 = vfmaq_laneq_f32::<2>(c20, b0, av);
                c21 = vfmaq_laneq_f32::<2>(c21, b1, av);
                c30 = vfmaq_laneq_f32::<3>(c30, b0, av);
                c31 = vfmaq_laneq_f32::<3>(c31, b1, av);
                bp = bp.add(8);
            }
            vst1q_f32(acc.add(0), c00);
            vst1q_f32(acc.add(4), c01);
            vst1q_f32(acc.add(8), c10);
            vst1q_f32(acc.add(12), c11);
            vst1q_f32(acc.add(16), c20);
            vst1q_f32(acc.add(20), c21);
            vst1q_f32(acc.add(24), c30);
            vst1q_f32(acc.add(28), c31);
        }
    }

    #[inline(always)]
    unsafe fn bin_loop(d: &mut [f32], la: impl Fn(usize) -> float32x4_t, lb: impl Fn(usize) -> float32x4_t, f: impl Fn(float32x4_t, float32x4_t) -> float32x4_t, tail: impl Fn(usize) -> f32) {
        unsafe {
            let n = d.len();
            let p = d.as_mut_ptr();
            let mut i = 0;
            while i + 4 <= n {
                vst1q_f32(p.add(i), f(la(i), lb(i)));
                i += 4;
            }
            while i < n {
                *p.add(i) = tail(i);
                i += 1;
            }
        }
    }

    pub unsafe fn bin_row(op: super::Bin, d: &mut [f32], a: super::Src, b: super::Src) {
        use super::{Bin, Src};
        unsafe {
            let sq = |x: float32x4_t, y: float32x4_t| {
                let t = vsubq_f32(x, y);
                vmulq_f32(t, t)
            };
            macro_rules! go {
                ($la:expr, $lb:expr, $ta:expr, $tb:expr) => {
                    match op {
                        Bin::Add => bin_loop(d, $la, $lb, |x, y| vaddq_f32(x, y), |i| op.f($ta(i), $tb(i))),
                        Bin::Mul => bin_loop(d, $la, $lb, |x, y| vmulq_f32(x, y), |i| op.f($ta(i), $tb(i))),
                        Bin::SqDiff => bin_loop(d, $la, $lb, sq, |i| op.f($ta(i), $tb(i))),
                    }
                };
            }
            match (a, b) {
                (Src::V(a), Src::V(b)) => {
                    let (pa, pb) = (a.as_ptr(), b.as_ptr());
                    go!(|i| vld1q_f32(pa.add(i)), |i| vld1q_f32(pb.add(i)), |i| *pa.add(i), |i| *pb.add(i))
                }
                (Src::S(x), Src::V(b)) => {
                    let (va, pb) = (vdupq_n_f32(x), b.as_ptr());
                    go!(|_| va, |i| vld1q_f32(pb.add(i)), |_| x, |i| *pb.add(i))
                }
                (Src::V(a), Src::S(y)) => {
                    let (pa, vb) = (a.as_ptr(), vdupq_n_f32(y));
                    go!(|i| vld1q_f32(pa.add(i)), |_| vb, |i| *pa.add(i), |_| y)
                }
                (Src::S(x), Src::S(y)) => d.iter_mut().for_each(|v| *v = op.f(x, y)),
            }
        }
    }

    #[inline(always)]
    pub unsafe fn sum(p: *const f32, n: usize) -> f32 {
        unsafe {
            let mut acc = vdupq_n_f32(0.0);
            let mut i = 0;
            while i + 4 <= n {
                acc = vaddq_f32(acc, vld1q_f32(p.add(i)));
                i += 4;
            }
            let mut s = vaddvq_f32(acc);
            while i < n {
                s += *p.add(i);
                i += 1;
            }
            s
        }
    }

    #[inline(always)]
    pub unsafe fn mul_acc(acc: *mut f32, x: *const f32, w: *const f32, n: usize) {
        unsafe {
            let mut i = 0;
            while i + 4 <= n {
                vst1q_f32(acc.add(i), vfmaq_f32(vld1q_f32(acc.add(i)), vld1q_f32(x.add(i)), vld1q_f32(w.add(i))));
                i += 4;
            }
            while i < n {
                *acc.add(i) = (*x.add(i)).mul_add(*w.add(i), *acc.add(i));
                i += 1;
            }
        }
    }
}

/// C[rows][cols of panels] = A[rows][K] * B + bias, activation. `a` holds `rows` rounded up to MR
/// (extra rows zero), row stride `lda`. Output rows have stride `ldc`.
#[allow(clippy::too_many_arguments)]
fn gemm_block<const NR: usize>(a: &[f32], lda: usize, rows: usize, b: &Packed, panels: std::ops::Range<usize>, bias: Option<&[f32]>, act: Act, out: &mut dyn FnMut(usize, usize, &[f32])) {
    let k = b.k;
    let groups = rows.div_ceil(MR);
    let mut cbuf = vec![[[0f32; NR]; MR]; groups];
    for p in panels {
        let n0 = p * NR;
        let nv = (b.n - n0).min(NR);
        for g in cbuf.iter_mut() {
            for r in g.iter_mut() {
                for j in 0..NR {
                    r[j] = if j < nv { bias.map_or(0.0, |bs| bs[n0 + j]) } else { 0.0 };
                }
            }
        }
        let panel = &b.data[p * k * NR..(p + 1) * k * NR];
        let mut k0 = 0;
        while k0 < k {
            let kc = (k - k0).min(KC);
            let bsub = &panel[k0 * NR..(k0 + kc) * NR];
            for (gi, acc) in cbuf.iter_mut().enumerate() {
                micro::<NR>(kc, &a[gi * MR * lda + k0..], lda, bsub, acc);
            }
            k0 += kc;
        }
        let mut row = [0f32; NR];
        for (gi, acc) in cbuf.iter().enumerate() {
            for (r, accr) in acc.iter().enumerate() {
                let m = gi * MR + r;
                if m >= rows {
                    break;
                }
                for j in 0..nv {
                    row[j] = act.apply(accr[j]);
                }
                out(m, n0, &row[..nv]);
            }
        }
    }
}

fn gemm_dispatch(a: &[f32], lda: usize, rows: usize, b: &Packed, panels: std::ops::Range<usize>, bias: Option<&[f32]>, act: Act, out: &mut dyn FnMut(usize, usize, &[f32])) {
    if b.nr == 8 {
        gemm_block::<8>(a, lda, rows, b, panels, bias, act, out)
    } else {
        gemm_block::<16>(a, lda, rows, b, panels, bias, act, out)
    }
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Vec<f32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Splits an M x N GEMM into tasks: row blocks of MB, and column panel groups when there are
/// too few row blocks to keep every core busy.
fn gemm_tasks(m: usize, b: &Packed) -> (usize, usize, usize) {
    let mblocks = m.div_ceil(MB);
    let panels = b.panels();
    let want = par::threads() * 2;
    let ngroups = if mblocks >= want { 1 } else { want.div_ceil(mblocks).min(panels).max(1) };
    let per_group = panels.div_ceil(ngroups);
    (mblocks, panels.div_ceil(per_group), per_group)
}

fn conv2d(pool: &mut BufPool, c: &ConvOp, s: &[usize], a: &[f32]) -> Result<(Vec<usize>, Vec<f32>)> {
    if s.len() != 4 || s[3] != c.cin {
        return Err(format!("conv input {s:?} does not match filter ({} channels)", c.cin));
    }
    let (bn, h, w) = (s[0], s[1], s[2]);
    let oh = c.pad.out_size(h, c.kh, c.sh, c.dh);
    let ow = c.pad.out_size(w, c.kw, c.sw, c.dw);
    let pt = pad_before(c.sh, c.dh, h, c.kh, oh) as i64;
    let pl = pad_before(c.sw, c.dw, w, c.kw, ow) as i64;
    let m = bn * oh * ow;
    let k = c.w.k;
    let n = c.cout;
    let mut o = pool.take(m * n);
    let pointwise = c.kh == 1 && c.kw == 1 && c.sh == 1 && c.sw == 1;
    let (mblocks, ngroups, per_group) = gemm_tasks(m, &c.w);
    let out = par::Out::new(&mut o);
    par::run(mblocks * ngroups, &|t| {
        let (mb, ng) = (t / ngroups, t % ngroups);
        let m0 = mb * MB;
        let rows = (m - m0).min(MB);
        let panels = ng * per_group..((ng + 1) * per_group).min(c.w.panels());
        let mut write = |r: usize, n0: usize, v: &[f32]| {
            let at = (m0 + r) * n + n0;
            // SAFETY: tasks write disjoint (row block, column panel) regions.
            unsafe { out.slice(at..at + v.len()) }.copy_from_slice(v);
        };
        if pointwise && rows % MR == 0 {
            gemm_dispatch(&a[m0 * k..(m0 + rows) * k], k, rows, &c.w, panels, Some(&c.bias), c.act, &mut write);
            return;
        }
        SCRATCH.with(|sc| {
            let mut sc = sc.borrow_mut();
            let rows_p = rows.div_ceil(MR) * MR;
            sc.clear();
            sc.resize(rows_p * k, 0.0);
            for r in 0..rows {
                let pidx = m0 + r;
                let bi = pidx / (oh * ow);
                let oy = (pidx / ow) % oh;
                let ox = pidx % ow;
                let dst = &mut sc[r * k..(r + 1) * k];
                let mut at = 0;
                for ky in 0..c.kh {
                    let iy = oy as i64 * c.sh as i64 - pt + (ky * c.dh) as i64;
                    for kx in 0..c.kw {
                        let ix = ox as i64 * c.sw as i64 - pl + (kx * c.dw) as i64;
                        if iy >= 0 && (iy as usize) < h && ix >= 0 && (ix as usize) < w {
                            let src = ((bi * h + iy as usize) * w + ix as usize) * c.cin;
                            dst[at..at + c.cin].copy_from_slice(&a[src..src + c.cin]);
                        }
                        // else: stays zero (padding)
                        at += c.cin;
                    }
                }
            }
            gemm_dispatch(&sc, k, rows, &c.w, panels, Some(&c.bias), c.act, &mut write);
        });
    });
    Ok((vec![bn, oh, ow, n], o))
}

fn depthwise(pool: &mut BufPool, c: &DwOp, s: &[usize], a: &[f32]) -> Result<(Vec<usize>, Vec<f32>)> {
    if s.len() != 4 {
        return Err("depthwise needs NHWC".into());
    }
    let (bn, h, w, cin) = (s[0], s[1], s[2], s[3]);
    let mult = if c.mult == 0 { c.cout / cin.max(1) } else { c.mult };
    if cin * mult != c.cout {
        return Err(format!("depthwise channels {cin} x {mult} != {}", c.cout));
    }
    let oh = c.pad.out_size(h, c.kh, c.sh, c.dh);
    let ow = c.pad.out_size(w, c.kw, c.sw, c.dw);
    let pt = pad_before(c.sh, c.dh, h, c.kh, oh) as i64;
    let pl = pad_before(c.sw, c.dw, w, c.kw, ow) as i64;
    let co = c.cout;
    let mut o = pool.take(bn * oh * ow * co);
    let out = par::Out::new(&mut o);
    par::ranges(bn * oh, 1, &|r| {
        for row in r {
            let (bi, oy) = (row / oh, row % oh);
            // SAFETY: one output row per index.
            let d = unsafe { out.slice(row * ow * co..(row + 1) * ow * co) };
            for ox in 0..ow {
                let acc = &mut d[ox * co..(ox + 1) * co];
                acc.copy_from_slice(&c.bias);
                for ky in 0..c.kh {
                    let iy = oy as i64 * c.sh as i64 - pt + (ky * c.dh) as i64;
                    if iy < 0 || iy as usize >= h {
                        continue;
                    }
                    for kx in 0..c.kw {
                        let ix = ox as i64 * c.sw as i64 - pl + (kx * c.dw) as i64;
                        if ix < 0 || ix as usize >= w {
                            continue;
                        }
                        let src = &a[((bi * h + iy as usize) * w + ix as usize) * cin..][..cin];
                        let wt = &c.w[(ky * c.kw + kx) * co..][..co];
                        if mult == 1 {
                            mul_acc(acc, src, wt);
                        } else {
                            for (ci, x) in src.iter().enumerate() {
                                for mi in 0..mult {
                                    let oc = ci * mult + mi;
                                    acc[oc] = fma(*x, wt[oc], acc[oc]);
                                }
                            }
                        }
                    }
                }
                c.act.apply_slice(acc);
            }
        }
    });
    Ok((vec![bn, oh, ow, co], o))
}

/// TFLite TRANSPOSE_CONV: every input pixel times the filter, scattered into the output with
/// the stride. Done as a GEMM (input pixels x [cin] by [cin] x [kh*kw*cout]) followed by a
/// gather per output pixel, so tasks never write the same output.
fn transpose_conv(pool: &mut BufPool, c: &TConvOp, out_shape: &[usize], s: &[usize], a: &[f32]) -> Result<(Vec<usize>, Vec<f32>)> {
    if s.len() != 4 || s[3] != c.cin || out_shape.len() != 4 || out_shape[3] != c.cout {
        return Err(format!("transpose conv shapes {s:?} -> {out_shape:?}"));
    }
    let (bn, h, w) = (s[0], s[1], s[2]);
    let (oh, ow) = (out_shape[1], out_shape[2]);
    // Padding as TFLite computes it: from the output size, as if convolving it down.
    let ph = c.pad.out_size(oh, c.kh, c.sh, 1);
    let pw = c.pad.out_size(ow, c.kw, c.sw, 1);
    let pt = pad_before(c.sh, 1, oh, c.kh, ph) as i64;
    let pl = pad_before(c.sw, 1, ow, c.kw, pw) as i64;
    let m = bn * h * w;
    let n = c.w.n;
    let mut cols = pool.take(m * n);
    {
        let (mblocks, ngroups, per_group) = gemm_tasks(m, &c.w);
        let out = par::Out::new(&mut cols);
        let k = c.cin;
        par::run(mblocks * ngroups, &|t| {
            let (mb, ng) = (t / ngroups, t % ngroups);
            let m0 = mb * MB;
            let rows = (m - m0).min(MB);
            let panels = ng * per_group..((ng + 1) * per_group).min(c.w.panels());
            let mut write = |r: usize, n0: usize, v: &[f32]| {
                let at = (m0 + r) * n + n0;
                // SAFETY: disjoint (row block, panel) regions.
                unsafe { out.slice(at..at + v.len()) }.copy_from_slice(v);
            };
            if rows % MR == 0 {
                gemm_dispatch(&a[m0 * k..(m0 + rows) * k], k, rows, &c.w, panels, None, Act::None, &mut write);
            } else {
                let mut sc = vec![0f32; rows.div_ceil(MR) * MR * k];
                sc[..rows * k].copy_from_slice(&a[m0 * k..(m0 + rows) * k]);
                gemm_dispatch(&sc, k, rows, &c.w, panels, None, Act::None, &mut write);
            }
        });
    }
    let co = c.cout;
    let mut o = pool.take(bn * oh * ow * co);
    let out = par::Out::new(&mut o);
    let cols_ref = &cols;
    par::ranges(bn * oh, 1, &|r| {
        for row in r {
            let (bi, oy) = (row / oh, row % oh);
            // SAFETY: one output row per index.
            let d = unsafe { out.slice(row * ow * co..(row + 1) * ow * co) };
            for ox in 0..ow {
                let acc = &mut d[ox * co..(ox + 1) * co];
                acc.copy_from_slice(&c.bias);
                for fy in 0..c.kh {
                    let ny = oy as i64 + pt - fy as i64;
                    if ny < 0 || ny % c.sh as i64 != 0 || (ny / c.sh as i64) as usize >= h {
                        continue;
                    }
                    let iy = (ny / c.sh as i64) as usize;
                    for fx in 0..c.kw {
                        let nx = ox as i64 + pl - fx as i64;
                        if nx < 0 || nx % c.sw as i64 != 0 || (nx / c.sw as i64) as usize >= w {
                            continue;
                        }
                        let ix = (nx / c.sw as i64) as usize;
                        let src = &cols_ref[((bi * h + iy) * w + ix) * n + (fy * c.kw + fx) * co..][..co];
                        for (v, q) in acc.iter_mut().zip(src) {
                            *v += q;
                        }
                    }
                }
                c.act.apply_slice(acc);
            }
        }
    });
    pool.give(cols);
    Ok((vec![bn, oh, ow, co], o))
}

// ------------------------------------------------------------------------------------------
// Tests
// ------------------------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn close(a: &[f32], b: &[f32], tol: f32) {
        assert_eq!(a.len(), b.len(), "{a:?} vs {b:?}");
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() <= tol, "{a:?} vs {b:?}");
        }
    }

    fn conv_op(pad: Pad, stride: usize, dil: usize, act: Act, shape: [usize; 4], w: &[f32], bias: &[f32]) -> ConvOp {
        let (cout, kh, kw, cin) = (shape[0], shape[1], shape[2], shape[3]);
        let k = kh * kw * cin;
        ConvOp { pad, sw: stride, sh: stride, dw: dil, dh: dil, act, kh, kw, cin, cout, w: Packed::new(k, cout, |kk, o| w[o * k + kk]), bias: bias.to_vec() }
    }

    /// Plain reference convolution (TFLite reference_ops::Conv), for comparison.
    #[allow(clippy::too_many_arguments)]
    fn conv_ref(s: [usize; 4], a: &[f32], ws: [usize; 4], w: &[f32], bias: &[f32], pad: Pad, st: usize, dil: usize) -> Vec<f32> {
        let (h, wd, cin) = (s[1], s[2], s[3]);
        let (cout, kh, kw) = (ws[0], ws[1], ws[2]);
        let oh = pad.out_size(h, kh, st, dil);
        let ow = pad.out_size(wd, kw, st, dil);
        let pt = pad_before(st, dil, h, kh, oh) as i64;
        let pl = pad_before(st, dil, wd, kw, ow) as i64;
        let mut o = vec![0f32; oh * ow * cout];
        for oy in 0..oh {
            for ox in 0..ow {
                for oc in 0..cout {
                    let mut v = bias[oc];
                    for ky in 0..kh {
                        for kx in 0..kw {
                            let iy = oy as i64 * st as i64 - pt + (ky * dil) as i64;
                            let ix = ox as i64 * st as i64 - pl + (kx * dil) as i64;
                            if iy < 0 || ix < 0 || iy as usize >= h || ix as usize >= wd {
                                continue;
                            }
                            for ci in 0..cin {
                                v += a[(iy as usize * wd + ix as usize) * cin + ci] * w[((oc * kh + ky) * kw + kx) * cin + ci];
                            }
                        }
                    }
                    o[(oy * ow + ox) * cout + oc] = v;
                }
            }
        }
        o
    }

    fn pseudo(n: usize, seed: u32) -> Vec<f32> {
        let mut x = seed.wrapping_mul(2654435761).wrapping_add(1);
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x % 2001) as f32 / 1000.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn conv_hand_computed() {
        // 3x3 input, one channel, 2x2 filter of ones, VALID, stride 1: sums of 2x2 windows.
        let a: Vec<f32> = (1..=9).map(|v| v as f32).collect();
        let c = conv_op(Pad::Valid, 1, 1, Act::None, [1, 2, 2, 1], &[1.0; 4], &[0.5]);
        let mut pool = BufPool::default();
        let (s, o) = conv2d(&mut pool, &c, &[1, 3, 3, 1], &a).unwrap();
        assert_eq!(s, vec![1, 2, 2, 1]);
        close(&o, &[12.5, 16.5, 24.5, 28.5], 1e-5);
        // SAME with stride 2 on 3x3, 3x3 ones: out 2x2, padding 1 on each side.
        let c = conv_op(Pad::Same, 2, 1, Act::None, [1, 3, 3, 1], &[1.0; 9], &[0.0]);
        let (s, o) = conv2d(&mut pool, &c, &[1, 3, 3, 1], &a).unwrap();
        assert_eq!(s, vec![1, 2, 2, 1]);
        close(&o, &[12.0, 16.0, 24.0, 28.0], 1e-5);
        // RELU6 clamps.
        let c = conv_op(Pad::Valid, 1, 1, Act::Relu6, [2, 1, 1, 1], &[1.0, -1.0], &[0.0, 0.0]);
        let (_, o) = conv2d(&mut pool, &c, &[1, 1, 2, 1], &[3.0, 9.0]).unwrap();
        close(&o, &[3.0, 0.0, 6.0, 0.0], 0.0);
    }

    #[test]
    fn conv_matches_reference() {
        let mut pool = BufPool::default();
        for &(h, w, cin, cout, k, st, dil, pad) in &[
            (9usize, 7usize, 3usize, 5usize, 3usize, 1usize, 1usize, Pad::Same),
            (16, 16, 28, 28, 3, 2, 1, Pad::Same),
            (11, 13, 6, 21, 1, 1, 1, Pad::Same),
            (12, 12, 8, 17, 2, 2, 1, Pad::Valid),
            (10, 10, 4, 9, 3, 1, 2, Pad::Same),
            (67, 5, 16, 40, 1, 1, 1, Pad::Valid),
        ] {
            let a = pseudo(h * w * cin, 1);
            let wt = pseudo(cout * k * k * cin, 2);
            let bias = pseudo(cout, 3);
            let c = conv_op(pad, st, dil, Act::None, [cout, k, k, cin], &wt, &bias);
            let (_, o) = conv2d(&mut pool, &c, &[1, h, w, cin], &a).unwrap();
            let r = conv_ref([1, h, w, cin], &a, [cout, k, k, cin], &wt, &bias, pad, st, dil);
            close(&o, &r, 1e-3);
        }
    }

    #[test]
    fn depthwise_hand_computed() {
        // 2 channels, 3x3, SAME, filter = identity centre for ch0, sum of all for ch1.
        let a: Vec<f32> = (0..18).map(|v| v as f32).collect(); // [1,3,3,2]
        let mut w = vec![0f32; 18];
        w[(4) * 2] = 1.0; // centre, ch0
        for t in 0..9 {
            w[t * 2 + 1] = 1.0;
        }
        let c = DwOp { pad: Pad::Same, sw: 1, sh: 1, dw: 1, dh: 1, mult: 1, act: Act::None, kh: 3, kw: 3, cout: 2, w, bias: vec![0.0, 1.0] };
        let mut pool = BufPool::default();
        let (s, o) = depthwise(&mut pool, &c, &[1, 3, 3, 2], &a).unwrap();
        assert_eq!(s, vec![1, 3, 3, 2]);
        // ch0 is the input; ch1 at the centre is the sum of all ch1 values + 1.
        let ch1_sum: f32 = (0..9).map(|i| (i * 2 + 1) as f32).sum();
        assert_eq!(o[4 * 2], 8.0);
        assert_eq!(o[4 * 2 + 1], ch1_sum + 1.0);
        // top-left ch1: pixels (0,0),(0,1),(1,0),(1,1) -> 1+3+7+9 + 1
        assert_eq!(o[1], 21.0);
    }

    #[test]
    fn transpose_conv_hand_computed() {
        // 2x2 input, 1 channel, 2x2 filter, stride 2, SAME -> 4x4, each input pixel spreads.
        let w = [1.0, 2.0, 3.0, 4.0]; // [1,2,2,1]
        let c = TConvOp { pad: Pad::Same, sw: 2, sh: 2, act: Act::None, kh: 2, kw: 2, cin: 1, cout: 1, w: Packed::new(1, 4, |_, col| w[col]), bias: vec![0.5] };
        let mut pool = BufPool::default();
        let (s, o) = transpose_conv(&mut pool, &c, &[1, 4, 4, 1], &[1, 2, 2, 1], &[1.0, 10.0, 100.0, 1000.0]).unwrap();
        assert_eq!(s, vec![1, 4, 4, 1]);
        #[rustfmt::skip]
        let want = [1.5, 2.5, 10.5, 20.5, 3.5, 4.5, 30.5, 40.5, 100.5, 200.5, 1000.5, 2000.5, 300.5, 400.5, 3000.5, 4000.5];
        close(&o, &want, 1e-4);
        // 3x3 filter, stride 2, SAME: overlapping contributions, compared with the reference scatter.
        let (h, wd, cin, cout) = (3usize, 4usize, 3usize, 5usize);
        let a = pseudo(h * wd * cin, 7);
        let wt = pseudo(cout * 9 * cin, 8);
        let bias = pseudo(cout, 9);
        let n = 9 * cout;
        let c = TConvOp {
            pad: Pad::Same,
            sw: 2,
            sh: 2,
            act: Act::None,
            kh: 3,
            kw: 3,
            cin,
            cout,
            w: Packed::new(cin, n, |i, col| {
                let (o, f) = (col % cout, col / cout);
                wt[((o * 3 + f / 3) * 3 + f % 3) * cin + i]
            }),
            bias: bias.clone(),
        };
        let (oh, ow) = (6, 8);
        let (_, o) = transpose_conv(&mut pool, &c, &[1, oh, ow, cout], &[1, h, wd, cin], &a).unwrap();
        let pt = pad_before(2, 1, oh, 3, Pad::Same.out_size(oh, 3, 2, 1)) as i64;
        let pl = pad_before(2, 1, ow, 3, Pad::Same.out_size(ow, 3, 2, 1)) as i64;
        let mut r = vec![0f32; oh * ow * cout];
        for iy in 0..h {
            for ix in 0..wd {
                for ci in 0..cin {
                    for fy in 0..3 {
                        for fx in 0..3 {
                            let oy = iy as i64 * 2 - pt + fy as i64;
                            let ox = ix as i64 * 2 - pl + fx as i64;
                            if oy < 0 || ox < 0 || oy >= oh as i64 || ox >= ow as i64 {
                                continue;
                            }
                            for oc in 0..cout {
                                r[(oy as usize * ow + ox as usize) * cout + oc] += a[(iy * wd + ix) * cin + ci] * wt[((oc * 3 + fy) * 3 + fx) * cin + ci];
                            }
                        }
                    }
                }
            }
        }
        for (i, v) in r.iter_mut().enumerate() {
            *v += bias[i % cout];
        }
        close(&o, &r, 1e-4);
    }

    #[test]
    fn broadcast_and_reduce() {
        let mut pool = BufPool::default();
        let a = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]; // [1,2,1,3]
        let (s, o) = binary(&mut pool, &[1, 2, 1, 3], &a, &[3], &[10.0, 20.0, 30.0], Bin::Add).unwrap();
        assert_eq!(s, vec![1, 2, 1, 3]);
        close(&o, &[11.0, 22.0, 33.0, 14.0, 25.0, 36.0], 0.0);
        let (s, o) = binary(&mut pool, &[1, 2, 1, 1], &[2.0, 3.0], &[1, 1, 2, 1], &[1.0, 10.0], Bin::Mul).unwrap();
        assert_eq!(s, vec![1, 2, 2, 1]);
        close(&o, &[2.0, 20.0, 3.0, 30.0], 0.0);
        let (s, o) = binary(&mut pool, &[1, 1, 2, 3], &a, &[], &[1.0], Bin::SqDiff).unwrap();
        assert_eq!(s, vec![1, 1, 2, 3]);
        close(&o, &[0.0, 1.0, 4.0, 9.0, 16.0, 25.0], 0.0);
        let (s, o) = reduce(&mut pool, &[1, 2, 1, 3], &a, &[-1], true, true).unwrap();
        assert_eq!(s, vec![1, 2, 1, 1]);
        close(&o, &[2.0, 5.0], 1e-6);
        let (s, o) = reduce(&mut pool, &[1, 2, 1, 3], &a, &[1, 2], true, true).unwrap();
        assert_eq!(s, vec![1, 1, 1, 3]);
        close(&o, &[2.5, 3.5, 4.5], 1e-6);
        let (s, o) = reduce(&mut pool, &[1, 2, 1, 3], &a, &[1], false, false).unwrap();
        assert_eq!(s, vec![1, 1, 3]);
        close(&o, &[5.0, 7.0, 9.0], 1e-6);
    }

    #[test]
    fn resize_semantics() {
        let mut pool = BufPool::default();
        // align_corners 2 -> 3: 0, 0.5, 1 positions.
        let (_, o) = resize_bilinear(&mut pool, &[1, 1, 2, 1], &[0.0, 10.0], 1, 3, true, false).unwrap();
        close(&o, &[0.0, 5.0, 10.0], 1e-5);
        // half pixel centres 2 -> 4: -0.25, 0.25, 0.75, 1.25 -> clamps at the ends.
        let (_, o) = resize_bilinear(&mut pool, &[1, 1, 2, 1], &[0.0, 10.0], 1, 4, false, true).unwrap();
        close(&o, &[0.0, 2.5, 7.5, 10.0], 1e-5);
        // plain 2 -> 4: 0, 0.5, 1, 1.5
        let (_, o) = resize_bilinear(&mut pool, &[1, 1, 2, 1], &[0.0, 10.0], 1, 4, false, false).unwrap();
        close(&o, &[0.0, 5.0, 10.0, 10.0], 1e-5);
        let (_, o) = resize_nearest(&mut pool, &[1, 1, 2, 1], &[1.0, 2.0], 1, 4, false, false).unwrap();
        close(&o, &[1.0, 1.0, 2.0, 2.0], 0.0);
        let (_, o) = resize_nearest(&mut pool, &[1, 1, 3, 1], &[1.0, 2.0, 3.0], 1, 2, true, false).unwrap();
        close(&o, &[1.0, 3.0], 0.0);
    }

    #[test]
    fn pooling_and_slicing() {
        let mut pool = BufPool::default();
        let a: Vec<f32> = (0..9).map(|v| v as f32).collect();
        let (s, o) = avg_pool(&mut pool, &[1, 3, 3, 1], &a, Pad::Valid, 3, 3, 3, 3, Act::None).unwrap();
        assert_eq!(s, vec![1, 1, 1, 1]);
        close(&o, &[4.0], 1e-6);
        // SAME 2x2 stride 2 on 3x3: edge windows average only the pixels inside.
        let (_, o) = avg_pool(&mut pool, &[1, 3, 3, 1], &a, Pad::Same, 2, 2, 2, 2, Act::None).unwrap();
        close(&o, &[2.0, 3.5, 6.5, 8.0], 1e-6);
        let v = strided_slice(&[4], &Data::I(vec![1, 64, 64, 28]), &[0], &[1], &[1], 0, 0, 1, false, &mut pool).unwrap();
        assert_eq!(v[0].shape, Vec::<usize>::new());
        assert_eq!(v[0].data.i().unwrap(), &[1]);
        let v = strided_slice(&[2, 3], &Data::I(vec![0, 1, 2, 3, 4, 5]), &[0, 1], &[2, 3], &[1, 1], 0, 0, 0, false, &mut pool).unwrap();
        assert_eq!(v[0].shape, vec![2, 2]);
        assert_eq!(v[0].data.i().unwrap(), &[1, 2, 4, 5]);
    }

    /// Builds a tiny .tflite file by hand (ADD of input and a constant, then SOFTMAX) to check
    /// the flatbuffer reader and the run loop end to end.
    #[test]
    fn parses_and_runs_handmade_model() {
        let bytes = handmade_model();
        let m = Arc::new(Model::parse(&bytes).unwrap());
        assert_eq!(m.input_shape(0), &[1, 1, 1, 2]);
        let mut it = Interpreter::new(m);
        let (s, o) = it.run(&[0.0, 0.0]).unwrap();
        assert_eq!(s, vec![1, 1, 1, 2]);
        // softmax([0 + 1, 0 + 2])
        let e = (1f32).exp() / ((1f32).exp() + (2f32).exp());
        close(&o, &[e, 1.0 - e], 1e-6);
        let (_, o) = it.run(&[1.0, 0.0]).unwrap();
        close(&o, &[0.5, 0.5], 1e-6);
    }

    /// A minimal flatbuffer builder: tables are written back to front like flatc does, but this
    /// one appends forward and patches offsets, which flatbuffers allow (offsets are unsigned
    /// and point forward; vtables are found through a signed offset).
    struct B {
        d: Vec<u8>,
    }
    impl B {
        fn pad4(&mut self) {
            while self.d.len() % 4 != 0 {
                self.d.push(0);
            }
        }
        fn u32_at(&mut self, at: usize, v: u32) {
            self.d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        /// Writes a table with the given fields; each field is raw bytes (scalars) or a forward
        /// reference to fill in later. Returns (table pos, field positions).
        fn table(&mut self, fields: &[Option<Vec<u8>>]) -> (usize, Vec<usize>) {
            self.pad4();
            // vtable first, then the table that points back to it.
            let vt = self.d.len();
            let n = fields.len();
            let mut offs = vec![];
            let mut size = 4usize;
            for f in fields {
                match f {
                    Some(b) => {
                        offs.push(size as u16);
                        size += b.len().max(4).next_multiple_of(4);
                    }
                    None => offs.push(0),
                }
            }
            self.d.extend_from_slice(&((4 + 2 * n) as u16).to_le_bytes());
            self.d.extend_from_slice(&(size as u16).to_le_bytes());
            for o in &offs {
                self.d.extend_from_slice(&o.to_le_bytes());
            }
            self.pad4();
            let t = self.d.len();
            self.d.extend_from_slice(&((t - vt) as i32).to_le_bytes());
            let mut pos = vec![];
            for f in fields {
                match f {
                    Some(b) => {
                        pos.push(self.d.len());
                        self.d.extend_from_slice(b);
                        self.pad4();
                    }
                    None => pos.push(0),
                }
            }
            (t, pos)
        }
        fn vec_i32(&mut self, v: &[i32]) -> usize {
            self.pad4();
            let p = self.d.len();
            self.d.extend_from_slice(&(v.len() as u32).to_le_bytes());
            for x in v {
                self.d.extend_from_slice(&x.to_le_bytes());
            }
            p
        }
        fn vec_bytes(&mut self, v: &[u8]) -> usize {
            self.pad4();
            let p = self.d.len();
            self.d.extend_from_slice(&(v.len() as u32).to_le_bytes());
            self.d.extend_from_slice(v);
            p
        }
        /// Vector of table references, filled later through `link`.
        fn vec_refs(&mut self, n: usize) -> Vec<usize> {
            self.pad4();
            self.d.extend_from_slice(&(n as u32).to_le_bytes());
            (0..n)
                .map(|_| {
                    let p = self.d.len();
                    self.d.extend_from_slice(&[0; 4]);
                    p
                })
                .collect()
        }
        fn link(&mut self, slot: usize, target: usize) {
            self.u32_at(slot, (target - slot) as u32);
        }
    }

    fn r() -> Option<Vec<u8>> {
        Some(vec![0; 4])
    }

    pub(crate) fn handmade_model() -> Vec<u8> {
        let mut b = B { d: vec![0, 0, 0, 0, b'T', b'F', b'L', b'3'] };
        // Model{version, operator_codes, subgraphs, description, buffers}
        let (_model, mf) = b.table(&[Some(3u32.to_le_bytes().to_vec()), r(), r(), None, r()]);
        b.link(0, _model);
        // operator codes: ADD (0), SOFTMAX (25)
        let oc = b.vec_refs(2);
        b.link(mf[1], oc[0] - 4);
        for (slot, code) in oc.iter().zip([0i32, 25]) {
            let (t, _) = b.table(&[Some(vec![code as u8]), None, Some(1i32.to_le_bytes().to_vec()), Some(code.to_le_bytes().to_vec())]);
            b.link(*slot, t);
        }
        // buffers: 0 empty, 1 = constant [1, 2]
        let bufs = b.vec_refs(2);
        b.link(mf[4], bufs[0] - 4);
        let (t0, _) = b.table(&[]);
        b.link(bufs[0], t0);
        let (t1, f1) = b.table(&[r()]);
        b.link(bufs[1], t1);
        let data: Vec<u8> = [1.0f32, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let v = b.vec_bytes(&data);
        b.link(f1[0], v);
        // subgraph
        let sgs = b.vec_refs(1);
        b.link(mf[2], sgs[0] - 4);
        let (sg, sf) = b.table(&[r(), r(), r(), r()]);
        b.link(sgs[0], sg);
        // tensors: 0 input, 1 const, 2 sum, 3 output
        let ts = b.vec_refs(4);
        b.link(sf[0], ts[0] - 4);
        for (i, slot) in ts.iter().enumerate() {
            let buf = if i == 1 { 1u32 } else { 0 };
            let (t, tf) = b.table(&[r(), Some(vec![0]), Some(buf.to_le_bytes().to_vec()), r()]);
            b.link(*slot, t);
            let shape = if i == 1 { vec![2] } else { vec![1, 1, 1, 2] };
            let sv = b.vec_i32(&shape);
            b.link(tf[0], sv);
            let nv = b.vec_bytes(format!("t{i}").as_bytes());
            b.link(tf[3], nv);
        }
        let iv = b.vec_i32(&[0]);
        b.link(sf[1], iv);
        let ov = b.vec_i32(&[3]);
        b.link(sf[2], ov);
        let ops = b.vec_refs(2);
        b.link(sf[3], ops[0] - 4);
        // ADD(t0, t1) -> t2 with AddOptions{fused_activation 0}; SOFTMAX(t2) -> t3 beta 1.
        let (add, af) = b.table(&[Some(0u32.to_le_bytes().to_vec()), r(), r(), Some(vec![11]), r()]);
        b.link(ops[0], add);
        let v = b.vec_i32(&[0, 1]);
        b.link(af[1], v);
        let v = b.vec_i32(&[2]);
        b.link(af[2], v);
        let (ao, _) = b.table(&[Some(vec![0])]);
        b.link(af[4], ao);
        let (sm, smf) = b.table(&[Some(1u32.to_le_bytes().to_vec()), r(), r(), Some(vec![9]), r()]);
        b.link(ops[1], sm);
        let v = b.vec_i32(&[2]);
        b.link(smf[1], v);
        let v = b.vec_i32(&[3]);
        b.link(smf[2], v);
        let (so, _) = b.table(&[Some(1.0f32.to_le_bytes().to_vec())]);
        b.link(smf[4], so);
        b.d
    }
}
