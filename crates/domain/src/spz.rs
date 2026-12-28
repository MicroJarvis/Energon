//! Pure-Rust SPZ v2 codec.
//!
//! Energon writes the legacy, standard-compatible SPZ v2 gzip container because the workspace
//! intentionally has no gzip or Zstandard dependency. The canonical payload is RUB coordinates
//! (right-handed, +Y up, +Z back) in metres, with planar SH storage in Energon and coefficient-major
//! RGB interleaving on the wire. Encoding is lossy and validates every live row before writing.

use crate::gaussian::{QuaternionWxyz, logit, sigmoid};
use crate::{Column, GaussianColumns, Gaussians, LayoutError};
use energon_core::error::ContractError;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

pub const SPZ_MAGIC: u32 = 0x5053_474e;
pub const SPZ_VERSION: u32 = 2;
pub const SPZ_FRACTIONAL_BITS: u8 = 12;
pub const SPZ_COLOR_SCALE: f64 = 0.15;
pub const SPZ_MAX_POINTS: u64 = 100_000_000;

#[derive(Debug)]
pub enum SpzError {
    Contract(ContractError),
    Storage(energon_core::StorageError),
    Io(io::Error),
    UnsupportedVersion { version: u32 },
    InvalidMagic,
    Corrupt { detail: &'static str },
    ExcessiveCount { count: u64 },
}

impl fmt::Display for SpzError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contract(e) => write!(f, "SPZ attribute contract: {e}"),
            Self::Storage(e) => write!(f, "SPZ storage error: {e:?}"),
            Self::Io(e) => write!(f, "SPZ I/O error: {e}"),
            Self::UnsupportedVersion { version } => write!(f, "unsupported SPZ version {version}"),
            Self::InvalidMagic => write!(f, "invalid SPZ magic"),
            Self::Corrupt { detail } => write!(f, "corrupt SPZ stream: {detail}"),
            Self::ExcessiveCount { count } => write!(f, "excessive SPZ point count {count}"),
        }
    }
}
impl std::error::Error for SpzError {}
impl From<ContractError> for SpzError {
    fn from(e: ContractError) -> Self {
        Self::Contract(e)
    }
}
impl From<energon_core::StorageError> for SpzError {
    fn from(e: energon_core::StorageError) -> Self {
        Self::Storage(e)
    }
}
impl From<io::Error> for SpzError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpzHeader {
    pub version: u32,
    pub num_points: u32,
    pub sh_degree: u8,
    pub fractional_bits: u8,
    pub flags: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpzWriteSummary {
    pub vertex_count: usize,
    pub sh_degree: u8,
    pub fractional_bits: u8,
    pub bytes_written: usize,
}

const FLAG_ANTIALIASED: u8 = 1;
const LEGACY_HEADER_BYTES: usize = 16;
const MAX_DEFLATE_OUTPUT: usize = 1024 * 1024 * 1024;
const LENGTH_BASE: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODE_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn malformed(detail: &'static str) -> SpzError {
    SpzError::Corrupt { detail }
}
fn checked_add(a: usize, b: usize) -> Result<usize, SpzError> {
    a.checked_add(b).ok_or_else(|| malformed("size overflow"))
}
fn round_u8(v: f64) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}
fn sh_rest_per_channel(degree: u8) -> usize {
    (usize::from(degree) + 1).pow(2) - 1
}

fn validate_degree(degree: u8) -> Result<(), SpzError> {
    if degree > 3 {
        return Err(malformed("SPZ v2 supports SH0 through SH3"));
    }
    Ok(())
}

fn choose_fractional_bits(positions: &[[f64; 3]]) -> Result<u8, SpzError> {
    let (mut min, mut max) = (0.0_f64, 0.0_f64);
    for p in positions {
        for &v in p {
            if !v.is_finite() {
                return Err(ContractError::NonFiniteValue {
                    field: "position",
                    index: None,
                }
                .into());
            }
            min = min.min(v);
            max = max.max(v);
        }
    }
    for bits in (0..=SPZ_FRACTIONAL_BITS).rev() {
        let factor = (1_u64 << bits) as f64;
        if (min * factor).round() >= -8_388_608. && (max * factor).round() <= 8_388_607. {
            return Ok(bits);
        }
    }
    Err(ContractError::InvalidScale {
        value: max.max(-min),
        detail: "position exceeds signed 24-bit SPZ range",
        index: None,
    }
    .into())
}

fn finite(value: f32, field: &'static str) -> Result<f64, SpzError> {
    if !value.is_finite() {
        return Err(ContractError::NonFiniteValue { field, index: None }.into());
    }
    Ok(f64::from(value))
}

fn quantize_sh(v: f32, bucket_size: i32) -> Result<u8, SpzError> {
    let q = (finite(v, "sh_rest")?.clamp(-1., 1.) * 128.0).round() as i32 + 128;
    Ok((((q + bucket_size / 2) / bucket_size) * bucket_size).clamp(0, 255) as u8)
}

// Legacy SPZ serializes whole arrays, in this order. Offsets include the header.
struct Layout {
    alpha: usize,
    dc: usize,
    scales: usize,
    rotations: usize,
    sh: usize,
    end: usize,
}
impl Layout {
    fn new(n: usize, degree: u8) -> Result<Self, SpzError> {
        validate_degree(degree)?;
        let stride = 19 + 3 * sh_rest_per_channel(degree);
        if n as u64 > SPZ_MAX_POINTS || n > (MAX_DEFLATE_OUTPUT - LEGACY_HEADER_BYTES) / stride {
            return Err(SpzError::ExcessiveCount { count: n as u64 });
        }
        let alpha = LEGACY_HEADER_BYTES + n * 9;
        let dc = alpha + n;
        let scales = dc + n * 3;
        let rotations = scales + n * 3;
        let sh = rotations + n * 3;
        Ok(Self {
            alpha,
            dc,
            scales,
            rotations,
            sh,
            end: LEGACY_HEADER_BYTES + n * stride,
        })
    }
}

fn encode_quaternion(q: [f32; 4]) -> Result<[u8; 3], SpzError> {
    let q = QuaternionWxyz::from_raw(q.map(f64::from))?.as_array();
    Ok([
        round_u8(q[1] * 127.5 + 127.5),
        round_u8(q[2] * 127.5 + 127.5),
        round_u8(q[3] * 127.5 + 127.5),
    ])
}
fn decode_quaternion(raw: [u8; 3]) -> Result<[f32; 4], SpzError> {
    let x = f64::from(raw[0]) / 127.5 - 1.0;
    let y = f64::from(raw[1]) / 127.5 - 1.0;
    let z = f64::from(raw[2]) / 127.5 - 1.0;
    let w = (1.0 - x * x - y * y - z * z).max(0.0).sqrt();
    Ok(QuaternionWxyz::from_raw([w, x, y, z])?
        .as_array()
        .map(|v| v as f32))
}

fn encode_payload(g: &Gaussians) -> Result<(SpzHeader, Vec<u8>), SpzError> {
    if g.origin_shift().is_none() {
        return Err(ContractError::UnknownUnits {
            operation: "SPZ export",
        }
        .into());
    }
    let active_count = g.active_count()?;
    let degree = g.sh_degree();
    let layout = Layout::new(active_count, degree)?;
    let rest = sh_rest_per_channel(degree);
    let mut positions = Vec::with_capacity(active_count);
    for row in g.active().iter()? {
        let (p, shift) = g
            .world_parts(row)
            .map_err(|_| malformed("invalid Gaussian row"))?;
        positions.push([p[0] + shift[0], p[1] + shift[1], p[2] + shift[2]]);
    }
    let fractional_bits = choose_fractional_bits(&positions)?;
    let mut out = vec![0; layout.end];
    out[..4].copy_from_slice(&SPZ_MAGIC.to_le_bytes());
    out[4..8].copy_from_slice(&SPZ_VERSION.to_le_bytes());
    out[8..12].copy_from_slice(&(active_count as u32).to_le_bytes());
    out[12] = degree;
    out[13] = fractional_bits;
    let scale = (1_u64 << fractional_bits) as f64;
    let bad_row = |_| malformed("invalid Gaussian row");
    for (i, (row, p)) in g.active().iter()?.zip(positions).enumerate() {
        for (axis, v) in p.into_iter().enumerate() {
            let fixed = (v * scale).round() as i32;
            let at = LEGACY_HEADER_BYTES + i * 9 + axis * 3;
            out[at..at + 3].copy_from_slice(&fixed.to_le_bytes()[..3]);
        }
        let alpha = sigmoid(f64::from(g.opacity_logit(row).map_err(bad_row)?))?;
        out[layout.alpha + i] = round_u8(alpha * 255.);
        let dc = g.sh_dc(row).map_err(bad_row)?;
        let scales = g.log_scale(row).map_err(bad_row)?;
        for axis in 0..3 {
            out[layout.dc + 3 * i + axis] =
                round_u8(finite(dc[axis], "sh_dc")? * (SPZ_COLOR_SCALE * 255.) + 127.5);
            out[layout.scales + 3 * i + axis] =
                round_u8((finite(scales[axis], "log_scale")? + 10.) * 16.);
        }
        let at = layout.rotations + 3 * i;
        out[at..at + 3]
            .copy_from_slice(&encode_quaternion(g.rotation_wxyz(row).map_err(bad_row)?)?);
        for k in 0..rest {
            for channel in 0..3 {
                let value = g.sh_rest(row, channel * rest + k).map_err(bad_row)?;
                out[layout.sh + (i * rest + k) * 3 + channel] =
                    quantize_sh(value, if k < 3 { 8 } else { 16 })?;
            }
        }
    }
    Ok((
        SpzHeader {
            version: SPZ_VERSION,
            num_points: active_count as u32,
            sh_degree: degree,
            fractional_bits,
            flags: 0,
        },
        out,
    ))
}

pub fn write_spz_bytes(g: &Gaussians) -> Result<Vec<u8>, SpzError> {
    let (_, payload) = encode_payload(g)?;
    gzip_store(&payload)
}

pub fn write_spz_writer<W: Write>(writer: W, g: &Gaussians) -> Result<SpzWriteSummary, SpzError> {
    write_encoded(writer, encode_payload(g)?)
}

fn write_encoded(
    mut writer: impl Write,
    (header, payload): (SpzHeader, Vec<u8>),
) -> Result<SpzWriteSummary, SpzError> {
    let bytes = gzip_store(&payload)?;
    writer.write_all(&bytes)?;
    Ok(SpzWriteSummary {
        vertex_count: usize::try_from(header.num_points).unwrap_or(usize::MAX),
        sh_degree: header.sh_degree,
        fractional_bits: header.fractional_bits,
        bytes_written: bytes.len(),
    })
}

pub fn write_spz_path(path: &Path, g: &Gaussians) -> Result<SpzWriteSummary, SpzError> {
    let encoded = encode_payload(g)?;
    write_encoded(File::create(path)?, encoded)
}

fn parse_header(payload: &[u8]) -> Result<(SpzHeader, Layout), SpzError> {
    if payload.len() < LEGACY_HEADER_BYTES {
        return Err(malformed("truncated header"));
    }
    let magic = u32::from_le_bytes(payload[0..4].try_into().unwrap());
    if magic != SPZ_MAGIC {
        return Err(SpzError::InvalidMagic);
    }
    let version = u32::from_le_bytes(payload[4..8].try_into().unwrap());
    if version != SPZ_VERSION {
        return Err(SpzError::UnsupportedVersion { version });
    }
    let num_points = u32::from_le_bytes(payload[8..12].try_into().unwrap());
    let degree = payload[12];
    let layout = Layout::new(num_points as usize, degree)?;
    let fractional_bits = payload[13];
    if fractional_bits > 23 {
        return Err(malformed("fractionalBits exceeds 24-bit coordinate width"));
    }
    if payload[14] & !FLAG_ANTIALIASED != 0 || payload[15] != 0 {
        return Err(malformed("unsupported flags or reserved byte"));
    }
    if payload.len() != layout.end {
        return Err(malformed("payload length mismatch"));
    }
    Ok((
        SpzHeader {
            version,
            num_points,
            sh_degree: degree,
            fractional_bits,
            flags: payload[14],
        },
        layout,
    ))
}

pub(crate) fn decode_spz(bytes: &[u8]) -> Result<(SpzHeader, Gaussians), SpzError> {
    let payload = gunzip(bytes)?;
    let (header, layout) = parse_header(&payload)?;
    let SpzHeader {
        num_points,
        sh_degree: degree,
        fractional_bits,
        ..
    } = header;
    let n = num_points as usize;
    let rest = sh_rest_per_channel(degree);
    let mut center_cols = [
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    ];
    let mut scales = [
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    ];
    let mut rotations = [
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    ];
    let mut opacity = Vec::with_capacity(n);
    let mut dc = [
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    ];
    let mut sh = (0..rest * 3)
        .map(|_| Vec::with_capacity(n))
        .collect::<Vec<_>>();
    let mut at = LEGACY_HEADER_BYTES;
    let inv_scale = 1.0 / (1_u64 << fractional_bits) as f64;
    for row in 0..n {
        for column in &mut center_cols {
            let mut raw = [0_u8; 4];
            raw[..3].copy_from_slice(&payload[at..at + 3]);
            at += 3;
            let fixed = i32::from_le_bytes(raw) << 8 >> 8;
            column.push((f64::from(fixed) * inv_scale) as f32);
        }
        // Both end codes occur in standard files. Keep logits finite and
        // preserve the original byte on re-encoding.
        let alpha = f64::from(payload[layout.alpha + row]) / 255.;
        opacity.push(logit(alpha.clamp(1e-6, 1. - 1e-6))? as f32);
        for axis in 0..3 {
            let color = payload[layout.dc + 3 * row + axis];
            dc[axis].push(((f64::from(color) / 255. - 0.5) / SPZ_COLOR_SCALE) as f32);
            scales[axis].push(f32::from(payload[layout.scales + 3 * row + axis]) / 16. - 10.);
        }
        let start = layout.rotations + 3 * row;
        let q = decode_quaternion(payload[start..start + 3].try_into().unwrap())?;
        for axis in 0..4 {
            rotations[axis].push(q[axis]);
        }
        for k in 0..rest {
            for channel in 0..3 {
                let code = payload[layout.sh + (row * rest + k) * 3 + channel];
                sh[channel * rest + k].push((f32::from(code) - 128.) / 128.);
            }
        }
    }
    let columns = GaussianColumns {
        centers: center_cols.map(|v| Column::from_slice(&v)),
        log_scales: scales.map(|v| Column::from_slice(&v)),
        rotations_wxyz: rotations.map(|v| Column::from_slice(&v)),
        opacity_logits: Column::from_slice(&opacity),
        sh_dc: dc.map(|v| Column::from_slice(&v)),
        sh_rest: sh.into_iter().map(|v| Column::from_slice(&v)).collect(),
    };
    let g = Gaussians::new(degree, columns).map_err(|e| match e {
        LayoutError::InvalidShDegree | LayoutError::InvalidShCount => {
            malformed("invalid decoded SH layout")
        }
        LayoutError::TooManyRows => SpzError::ExcessiveCount {
            count: u64::from(num_points),
        },
        LayoutError::LengthMismatch
        | LayoutError::InvalidTriangle
        | LayoutError::InvalidVertexColor => malformed("invalid decoded column layout"),
        LayoutError::Storage(error) => SpzError::Storage(error),
    })?;
    Ok((header, g))
}

pub fn read_spz_header(bytes: &[u8]) -> Result<SpzHeader, SpzError> {
    Ok(parse_header(&gunzip(bytes)?)?.0)
}

pub fn read_spz_bytes(bytes: &[u8]) -> Result<Gaussians, SpzError> {
    Ok(decode_spz(bytes)?.1)
}

const MAX_INPUT: usize = MAX_DEFLATE_OUTPUT + 1024 * 1024;

pub fn read_spz_reader<R: Read>(reader: R) -> Result<Gaussians, SpzError> {
    let mut bytes = Vec::new();
    reader.take(MAX_INPUT as u64 + 1).read_to_end(&mut bytes)?;
    read_spz_bytes(&bytes)
}

pub fn read_spz_path(path: &Path) -> Result<Gaussians, SpzError> {
    read_spz_reader(File::open(path)?)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
fn gzip_store(payload: &[u8]) -> Result<Vec<u8>, SpzError> {
    let mut out = Vec::with_capacity(payload.len() + payload.len() / 65_535 * 5 + 32);
    out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3]);
    if payload.is_empty() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    for (i, chunk) in payload.chunks(65_535).enumerate() {
        let final_block = i + 1 == payload.len().div_ceil(65_535);
        out.push(if final_block { 1 } else { 0 });
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&crc32(payload).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    Ok(out)
}

#[derive(Clone)]
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bits: u64,
    count: u8,
}
impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bits: 0,
            count: 0,
        }
    }
    fn read(&mut self, n: u8) -> Result<u32, SpzError> {
        while self.count < n {
            if self.pos >= self.data.len() {
                return Err(malformed("truncated deflate bits"));
            }
            self.bits |= u64::from(self.data[self.pos]) << self.count;
            self.pos += 1;
            self.count += 8;
        }
        let out = (self.bits & ((1_u64 << n) - 1)) as u32;
        self.bits >>= n;
        self.count -= n;
        Ok(out)
    }
    fn align(&mut self) {
        self.bits = 0;
        self.count = 0;
    }
    fn byte_pos(&self) -> usize {
        self.pos
    }
}
#[derive(Clone)]
struct Huffman {
    by_len: Vec<Vec<(u16, u16)>>,
}
fn reverse_bits(mut x: u16, n: u8) -> u16 {
    let mut r = 0;
    for _ in 0..n {
        r = (r << 1) | (x & 1);
        x >>= 1;
    }
    r
}
fn huffman(lengths: &[u8]) -> Result<Huffman, SpzError> {
    let max = usize::from(*lengths.iter().max().unwrap_or(&0));
    if max == 0 || max > 15 {
        return Err(malformed("invalid Huffman tree"));
    }
    let mut count = vec![0_u16; max + 1];
    for &len in lengths {
        if len > 0 {
            count[usize::from(len)] += 1;
        }
    }
    let mut open = 1_i32;
    for &used in &count[1..] {
        open = 2 * open - i32::from(used);
        if open < 0 {
            return Err(malformed("oversubscribed Huffman tree"));
        }
    }
    if open != 0 && max != 1 {
        return Err(malformed("incomplete Huffman tree"));
    }
    let mut next = vec![0_u16; max + 1];
    let mut code = 0_u16;
    for bits in 1..=max {
        code = (code + count[bits - 1]) << 1;
        next[bits] = code;
    }
    let mut by_len = vec![Vec::new(); max + 1];
    for (symbol, &len) in lengths.iter().enumerate() {
        if len != 0 {
            let c = next[usize::from(len)];
            next[usize::from(len)] += 1;
            by_len[usize::from(len)].push((reverse_bits(c, len), symbol as u16));
        }
    }
    Ok(Huffman { by_len })
}
fn decode_symbol(bits: &mut BitReader<'_>, tree: &Huffman) -> Result<usize, SpzError> {
    let mut code = 0_u16;
    for len in 1..tree.by_len.len() {
        code |= (bits.read(1)? as u16) << (len - 1);
        if let Some((_, symbol)) = tree.by_len[len].iter().find(|(c, _)| *c == code) {
            return Ok(usize::from(*symbol));
        }
    }
    Err(malformed("invalid Huffman symbol"))
}
fn fixed_trees() -> Result<(Huffman, Huffman), SpzError> {
    let mut lit = vec![0; 288];
    lit[..=143].fill(8);
    lit[144..=255].fill(9);
    lit[256..=279].fill(7);
    lit[280..].fill(8);
    let dist = vec![5; 32];
    Ok((huffman(&lit)?, huffman(&dist)?))
}
fn inflate_deflate(data: &[u8], limit: usize) -> Result<(Vec<u8>, usize), SpzError> {
    let mut bits = BitReader::new(data);
    let mut out = Vec::new();
    let (fixed_lit, fixed_dist) = fixed_trees()?;
    loop {
        let final_block = bits.read(1)? != 0;
        let kind = bits.read(2)?;
        if kind == 0 {
            bits.align();
            let len = bits.read(16)? as usize;
            let nlen = bits.read(16)? as usize;
            if (len as u16) != !(nlen as u16) {
                return Err(malformed("stored deflate length check"));
            }
            if out.len() + len > limit {
                return Err(malformed("stored deflate output limit"));
            }
            for _ in 0..len {
                out.push(bits.read(8)? as u8);
            }
        } else {
            let (lit, dist) = if kind == 1 {
                (fixed_lit.clone(), fixed_dist.clone())
            } else if kind == 2 {
                dynamic_trees(&mut bits)?
            } else {
                return Err(malformed("reserved deflate block type"));
            };
            loop {
                let symbol = decode_symbol(&mut bits, &lit)?;
                match symbol {
                    0..=255 => out.push(symbol as u8),
                    256 => break,
                    257..=285 => {
                        let i = symbol - 257;
                        let mut len = LENGTH_BASE[i];
                        len += bits.read(LENGTH_EXTRA[i])? as usize;
                        let ds = decode_symbol(&mut bits, &dist)?;
                        if ds >= DIST_BASE.len() {
                            return Err(malformed("invalid deflate distance"));
                        }
                        let distance = DIST_BASE[ds] + bits.read(DIST_EXTRA[ds])? as usize;
                        if distance == 0 || distance > out.len() {
                            return Err(malformed("deflate distance outside window"));
                        }
                        for _ in 0..len {
                            let value = out[out.len() - distance];
                            out.push(value);
                        }
                    }
                    _ => return Err(malformed("invalid deflate length symbol")),
                }
                if out.len() > limit {
                    return Err(malformed("deflate output limit"));
                }
            }
        }
        if final_block {
            return Ok((out, bits.byte_pos()));
        }
    }
}
fn dynamic_trees(bits: &mut BitReader<'_>) -> Result<(Huffman, Huffman), SpzError> {
    let hlit = bits.read(5)? as usize + 257;
    let hdist = bits.read(5)? as usize + 1;
    let hclen = bits.read(4)? as usize + 4;
    let mut code_lengths = vec![0_u8; 19];
    for i in 0..hclen {
        code_lengths[CODE_ORDER[i]] = bits.read(3)? as u8;
    }
    if hlit > 286 || code_lengths.iter().filter(|&&l| l != 0).count() < 2 {
        return Err(malformed("invalid dynamic Huffman header"));
    }
    let code_tree = huffman(&code_lengths)?;
    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let symbol = decode_symbol(bits, &code_tree)?;
        match symbol {
            0..=15 => lengths.push(symbol as u8),
            16 => {
                let prev = *lengths
                    .last()
                    .ok_or_else(|| malformed("repeat without previous length"))?;
                let n = bits.read(2)? as usize + 3;
                if lengths.len() + n > total {
                    return Err(malformed("Huffman repeat overflow"));
                }
                lengths.extend(std::iter::repeat_n(prev, n));
            }
            17 => {
                let n = bits.read(3)? as usize + 3;
                if lengths.len() + n > total {
                    return Err(malformed("Huffman zero repeat overflow"));
                }
                lengths.extend(std::iter::repeat_n(0, n));
            }
            18 => {
                let n = bits.read(7)? as usize + 11;
                if lengths.len() + n > total {
                    return Err(malformed("Huffman zero repeat overflow"));
                }
                lengths.extend(std::iter::repeat_n(0, n));
            }
            _ => return Err(malformed("invalid code-length symbol")),
        }
    }
    if lengths[256] == 0 {
        return Err(malformed("missing end-of-block code"));
    }
    // A literal-only block can omit the distance alphabet.
    let distance = if lengths[hlit..].iter().all(|&len| len == 0) {
        Huffman { by_len: Vec::new() }
    } else {
        huffman(&lengths[hlit..])?
    };
    Ok((huffman(&lengths[..hlit])?, distance))
}
fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, SpzError> {
    if bytes.len() > MAX_INPUT {
        return Err(malformed("gzip input limit"));
    }
    if bytes.len() < 18 || bytes[0] != 0x1f || bytes[1] != 0x8b || bytes[2] != 8 {
        return Err(malformed("missing gzip wrapper"));
    }
    let flags = bytes[3];
    if flags & 0xe0 != 0 {
        return Err(malformed("invalid gzip flags"));
    }
    let mut at = 10;
    if flags & 4 != 0 {
        if at + 2 > bytes.len() {
            return Err(malformed("truncated gzip extra length"));
        }
        let n = u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()) as usize;
        at = checked_add(at, 2 + n)?;
    }
    for mask in [8_u8, 16] {
        if flags & mask != 0 {
            while at < bytes.len() && bytes[at] != 0 {
                at += 1;
            }
            at = checked_add(at, 1)?;
        }
    }
    if flags & 2 != 0 {
        if at + 2 > bytes.len() || bytes[at..at + 2] != crc32(&bytes[..at]).to_le_bytes()[..2] {
            return Err(malformed("gzip header checksum"));
        }
        at += 2;
    }
    if at > bytes.len() || bytes.len() - at < 8 {
        return Err(malformed("truncated gzip payload"));
    }
    let end = bytes.len() - 8;
    let size = u32::from_le_bytes(bytes[end + 4..].try_into().unwrap());
    if size as usize > MAX_DEFLATE_OUTPUT {
        return Err(malformed("gzip output limit"));
    }
    let (payload, consumed) = inflate_deflate(&bytes[at..end], size as usize)?;
    if at + consumed != end {
        return Err(malformed("trailing gzip deflate data"));
    }
    let crc = u32::from_le_bytes(bytes[end..end + 4].try_into().unwrap());
    if crc32(&payload) != crc || size != payload.len() as u32 {
        return Err(malformed("gzip checksum mismatch"));
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(degree: u8, positions: &[[f32; 3]]) -> Gaussians {
        let n = positions.len();
        let rest = sh_rest_per_channel(degree);
        Gaussians::new(
            degree,
            GaussianColumns {
                centers: std::array::from_fn(|axis| {
                    Column::from_slice(&positions.iter().map(|p| p[axis]).collect::<Vec<_>>())
                }),
                log_scales: std::array::from_fn(|axis| Column::filled(n, [-10.0, 0.0, 5.0][axis])),
                rotations_wxyz: std::array::from_fn(|axis| {
                    Column::filled(n, [0.5, -0.5, 0.5, 0.5][axis])
                }),
                opacity_logits: Column::filled(n, 1.0),
                sh_dc: std::array::from_fn(|axis| Column::filled(n, [0.0, 0.5, 1.0][axis])),
                sh_rest: (0..rest * 3)
                    .map(|i| Column::filled(n, (i as f32 - 10.0) / 32.0))
                    .collect(),
            },
        )
        .unwrap()
    }

    #[test]
    fn v2_roundtrips_sh0_through_sh3_and_empty() {
        for degree in 0..=3 {
            let g = sample(
                degree,
                &[[-0.1, 0.3, -0.7], [123.125 + 1. / 8192., -42.75, 0.03125]],
            );
            let bytes = write_spz_bytes(&g).unwrap();
            let decoded = read_spz_bytes(&bytes).unwrap();
            assert_eq!(decoded.active_count(), Ok(2));
            assert_eq!(decoded.sh_degree(), degree);
            let mut max_position_error = 0.0_f64;
            let mut max_scale_error = 0.0_f64;
            let mut max_rotation_error = 0.0_f64;
            for (a, b) in g
                .active()
                .iter()
                .unwrap()
                .zip(decoded.active().iter().unwrap())
            {
                let (pa, sa) = g.world_parts(a).unwrap();
                let (pb, sb) = decoded.world_parts(b).unwrap();
                for axis in 0..3 {
                    max_position_error =
                        max_position_error.max((pa[axis] + sa[axis] - pb[axis] - sb[axis]).abs());
                    assert!(max_position_error <= 0.5 / 4096.0 + 1e-6);
                    max_scale_error = max_scale_error.max(f64::from(
                        (g.log_scale(a).unwrap()[axis] - decoded.log_scale(b).unwrap()[axis]).abs(),
                    ));
                }
                let qa =
                    QuaternionWxyz::from_raw(g.rotation_wxyz(a).unwrap().map(f64::from)).unwrap();
                let qb = QuaternionWxyz::from_raw(decoded.rotation_wxyz(b).unwrap().map(f64::from))
                    .unwrap();
                max_rotation_error = max_rotation_error.max(qa.angular_error_deg(qb));
            }
            assert_eq!(max_position_error, 1. / 8192.);
            assert!(max_scale_error <= 1. / 32.);
            assert!(max_rotation_error < 1.);
            println!(
                "spz_v2 degree={degree} max_position_error_m={max_position_error:.12e} max_log_scale_error={max_scale_error:.12e} max_rotation_error_deg={max_rotation_error:.12e}"
            );
        }
        let empty = sample(3, &[]);
        let bytes = write_spz_bytes(&empty).unwrap();
        assert_eq!(read_spz_bytes(&bytes).unwrap().active_count(), Ok(0));
    }

    #[test]
    fn v2_handles_large_offset_by_lowering_fractional_precision() {
        let g = sample(0, &[[8000.25, -8000.25, 0.0]]);
        let bytes = write_spz_bytes(&g).unwrap();
        let payload = gunzip(&bytes).unwrap();
        assert_eq!(payload[13], 10);
        let decoded = read_spz_bytes(&bytes).unwrap();
        let (p, shift) = decoded.world_parts(0).unwrap();
        assert!((p[0] + shift[0] - 8000.25).abs() <= 0.5 / 1024.0 + 1e-6);
    }

    #[test]
    fn rejects_bad_header_without_writing() {
        let g = sample(0, &[[0.0, 0.0, 0.0]]);
        let mut sink = Vec::new();
        let bad = Gaussians::new(
            0,
            GaussianColumns {
                centers: std::array::from_fn(|_| Column::from_slice(&[f32::NAN])),
                log_scales: std::array::from_fn(|_| Column::filled(1, 0.0)),
                rotations_wxyz: std::array::from_fn(|i| {
                    Column::filled(1, if i == 0 { 1.0 } else { 0.0 })
                }),
                opacity_logits: Column::filled(1, 0.0),
                sh_dc: std::array::from_fn(|_| Column::filled(1, 0.0)),
                sh_rest: Vec::new(),
            },
        )
        .unwrap();
        assert!(write_spz_writer(&mut sink, &bad).is_err());
        assert!(sink.is_empty());
        let dir = std::env::temp_dir().join(format!("energon-spz-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("preserve.spz");
        assert!(write_spz_path(&path, &bad).is_err());
        assert!(!path.exists());
        std::fs::write(&path, b"preserve").unwrap();
        assert!(write_spz_path(&path, &bad).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"preserve");
        std::fs::remove_dir_all(dir).unwrap();
        let mut bytes = write_spz_bytes(&g).unwrap();
        bytes[0] ^= 1;
        assert!(matches!(
            read_spz_bytes(&bytes),
            Err(SpzError::Corrupt { .. }) | Err(SpzError::InvalidMagic)
        ));
    }

    #[test]
    fn independent_dynamic_gzip_v2_uses_contiguous_arrays() {
        // Python gzip.compress(mtime=0) of 128 repeated pairs *per array*.
        // Header is NGSP, v2, N=256, SH1, 12 fractional bits. The two
        // positions are (1,2,3) and (-1,0,2), alpha codes 0 and 255.
        let bytes = [
            31, 139, 8, 0, 0, 0, 0, 0, 2, 19, 237, 200, 33, 14, 194, 64, 16, 64, 209, 41, 186, 162,
            71, 88, 141, 106, 122, 130, 117, 160, 154, 77, 48, 4, 181, 162, 2, 137, 172, 28, 89,
            129, 64, 17, 228, 74, 36, 178, 18, 217, 227, 244, 6, 237, 246, 26, 157, 63, 51, 249,
            147, 188, 246, 116, 9, 7, 201, 83, 228, 43, 243, 175, 68, 156, 72, 45, 50, 47, 27, 59,
            4, 65, 16, 4, 65, 144, 189, 203, 98, 123, 245, 61, 53, 183, 35, 165, 54, 155, 52, 58,
            31, 40, 181, 89, 85, 237, 250, 39, 165, 54, 235, 207, 225, 26, 239, 143, 94, 135, 215,
            39, 125, 127, 227, 127, 66, 16, 4, 65, 16, 4, 217, 183, 172, 86, 65, 23, 213, 16, 28,
            0, 0,
        ];
        assert_eq!((bytes[10] >> 1) & 3, 2);
        let g = read_spz_bytes(&bytes).unwrap();
        assert_eq!(g.active_count(), Ok(256));
        assert_eq!(g.center(0).unwrap(), [1., 2., 3.]);
        assert_eq!(g.center(127).unwrap(), [-1., 0., 2.]);
        assert_eq!(g.log_scale(1).unwrap(), [-8., -6., -5.]);
        assert!(g.opacity_logit(0).unwrap() < -13.);
        assert!(g.opacity_logit(1).unwrap() > 13.);
        assert_eq!(g.sh_rest(0, 1).unwrap(), -40. / 128.);
        assert_eq!(g.sh_rest(1, 3).unwrap(), 16. / 128.);
        assert_eq!(
            gunzip(&write_spz_bytes(&g).unwrap()).unwrap(),
            gunzip(&bytes).unwrap()
        );
    }

    #[test]
    fn invalid_headers_and_gzip_fail_for_header_and_full_decode() {
        let raw = encode_payload(&sample(0, &[])).unwrap().1;
        for (offset, value) in [
            (0, 0),
            (4, 1),
            (4, 3),
            (8, 1),
            (11, 255),
            (12, 4),
            (13, 24),
            (14, 2),
            (15, 1),
        ] {
            let mut invalid = raw.clone();
            invalid[offset] = value;
            let stream = gzip_store(&invalid).unwrap();
            let error = read_spz_header(&stream).unwrap_err();
            match offset {
                0 => assert!(matches!(error, SpzError::InvalidMagic)),
                4 => assert!(matches!(error, SpzError::UnsupportedVersion { .. })),
                11 => assert!(matches!(error, SpzError::ExcessiveCount { .. })),
                _ => assert!(matches!(error, SpzError::Corrupt { .. })),
            }
            assert!(read_spz_bytes(&stream).is_err());
        }
        let mut bytes = gzip_store(&raw).unwrap();
        for len in 0..bytes.len() {
            assert!(read_spz_bytes(&bytes[..len]).is_err());
        }
        let crc = bytes.len() - 8;
        bytes[crc] ^= 1;
        assert!(read_spz_bytes(&bytes).is_err());
        assert!(huffman(&[1, 1, 1, 15]).is_err());
    }

    #[test]
    fn extreme_attributes_saturate_but_nonfinite_and_unknown_frames_fail() {
        let mut g = sample(1, &[[-8_388_608., 0., 0.]]);
        let mut columns = g.columns().clone();
        columns.log_scales[0] = Column::filled(1, -100.);
        columns.log_scales[1] = Column::filled(1, 100.);
        columns.sh_rest[0] = Column::filled(1, f32::MAX);
        let clipped = Gaussians::new(1, columns.clone()).unwrap();
        let decoded = read_spz_bytes(&write_spz_bytes(&clipped).unwrap()).unwrap();
        assert_eq!(decoded.log_scale(0).unwrap(), [-10., 5.9375, 5.]);
        assert_eq!(decoded.sh_rest(0, 0).unwrap(), 127. / 128.);
        for field in 0..3 {
            let mut bad = columns.clone();
            let dst = match field {
                0 => &mut bad.sh_dc[0],
                1 => &mut bad.log_scales[0],
                _ => &mut bad.sh_rest[0],
            };
            *dst = Column::filled(1, f32::INFINITY);
            let mut sink = Vec::new();
            assert!(write_spz_writer(&mut sink, &Gaussians::new(1, bad).unwrap()).is_err());
            assert!(sink.is_empty());
        }
        g.origin_shift = None;
        assert!(matches!(
            write_spz_bytes(&g),
            Err(SpzError::Contract(ContractError::UnknownUnits { .. }))
        ));
    }
}
