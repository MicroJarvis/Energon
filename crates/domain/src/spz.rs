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
fn checked_mul(a: usize, b: usize) -> Result<usize, SpzError> {
    a.checked_mul(b).ok_or_else(|| malformed("size overflow"))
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
    let mut max_abs = 0.0_f64;
    for p in positions {
        for &v in p {
            if !v.is_finite() {
                return Err(ContractError::NonFiniteValue {
                    field: "position",
                    index: None,
                }
                .into());
            }
            max_abs = max_abs.max(v.abs());
        }
    }
    for bits in (0..=SPZ_FRACTIONAL_BITS).rev() {
        let limit = 8_388_607.0 / (1_u64 << bits) as f64;
        if max_abs <= limit {
            return Ok(bits);
        }
    }
    Err(ContractError::InvalidScale {
        value: max_abs,
        detail: "position exceeds signed 24-bit SPZ range",
        index: None,
    }
    .into())
}

fn quantize_sh(v: f32, bucket_size: i32) -> u8 {
    let q = (f64::from(v) * 128.0).round() as i32 + 128;
    (((q + bucket_size / 2) / bucket_size) * bucket_size).clamp(0, 255) as u8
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
    validate_degree(g.sh_degree())?;
    let active_count = g.active_count();
    if active_count as u64 > SPZ_MAX_POINTS || active_count > u32::MAX as usize {
        return Err(SpzError::ExcessiveCount {
            count: active_count as u64,
        });
    }
    let degree = g.sh_degree();
    let rest = sh_rest_per_channel(degree);
    let mut positions = Vec::with_capacity(active_count);
    for row in g.active().iter() {
        let (p, shift) = g
            .world_parts(row)
            .map_err(|_| malformed("invalid Gaussian row"))?;
        positions.push([p[0] + shift[0], p[1] + shift[1], p[2] + shift[2]]);
    }
    let fractional_bits = choose_fractional_bits(&positions)?;
    let position_bytes = checked_mul(active_count, 9)?;
    let sh_bytes = checked_mul(checked_mul(active_count, rest)?, 3)?;
    let total = checked_add(
        LEGACY_HEADER_BYTES,
        checked_add(
            position_bytes,
            checked_add(
                active_count,
                checked_add(
                    checked_mul(active_count, 3)?,
                    checked_add(
                        checked_mul(active_count, 3)?,
                        checked_add(checked_mul(active_count, 3)?, checked_add(sh_bytes, 0)?)?,
                    )?,
                )?,
            )?,
        )?,
    )?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&SPZ_MAGIC.to_le_bytes());
    out.extend_from_slice(&SPZ_VERSION.to_le_bytes());
    out.extend_from_slice(&(active_count as u32).to_le_bytes());
    out.push(degree);
    out.push(fractional_bits);
    out.push(0);
    out.push(0);
    let scale = (1_u64 << fractional_bits) as f64;
    for (row, p) in g.active().iter().zip(positions) {
        for v in p {
            let fixed = (v * scale).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
            out.extend_from_slice(&(fixed as u32).to_le_bytes()[..3]);
        }
        let alpha = sigmoid(f64::from(
            g.opacity_logit(row)
                .map_err(|_| malformed("invalid Gaussian row"))?,
        ))
        .map_err(SpzError::Contract)?;
        out.push(round_u8(alpha * 255.0).clamp(1, 254));
        for c in g
            .sh_dc(row)
            .map_err(|_| malformed("invalid Gaussian row"))?
        {
            out.push(round_u8(f64::from(c) * (SPZ_COLOR_SCALE * 255.0) + 127.5));
        }
        for v in g
            .log_scale(row)
            .map_err(|_| malformed("invalid Gaussian row"))?
        {
            out.push(round_u8((f64::from(v) + 10.0) * 16.0));
        }
        out.extend_from_slice(&encode_quaternion(
            g.rotation_wxyz(row)
                .map_err(|_| malformed("invalid Gaussian row"))?,
        )?);
        for k in 0..rest {
            for channel in 0..3 {
                let index = channel * rest + k;
                let value = g
                    .sh_rest(row, index)
                    .map_err(|_| malformed("invalid Gaussian row"))?;
                let bucket = if k < 3 { 1 << (8 - 5) } else { 1 << (8 - 4) };
                out.push(quantize_sh(value, bucket));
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

pub fn write_spz_writer<W: Write>(
    mut writer: W,
    g: &Gaussians,
) -> Result<SpzWriteSummary, SpzError> {
    let (header, payload) = encode_payload(g)?;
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
    let file = File::create(path)?;
    write_spz_writer(file, g)
}

fn parse_payload(payload: &[u8]) -> Result<(SpzHeader, Gaussians), SpzError> {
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
    if u64::from(num_points) > SPZ_MAX_POINTS {
        return Err(SpzError::ExcessiveCount {
            count: u64::from(num_points),
        });
    }
    let degree = payload[12];
    validate_degree(degree)?;
    let fractional_bits = payload[13];
    if fractional_bits > 23 {
        return Err(malformed("fractionalBits exceeds 24-bit coordinate width"));
    }
    if payload[14] & !FLAG_ANTIALIASED != 0 || payload[15] != 0 {
        return Err(malformed("unsupported flags or reserved byte"));
    }
    let n =
        usize::try_from(num_points).map_err(|_| malformed("point count does not fit platform"))?;
    let rest = sh_rest_per_channel(degree);
    let per = checked_add(
        9,
        checked_add(
            1,
            checked_add(3, checked_add(3, checked_add(3, checked_mul(rest, 3)?)?)?)?,
        )?,
    )?;
    let expected = checked_add(LEGACY_HEADER_BYTES, checked_mul(n, per)?)?;
    if payload.len() != expected {
        return Err(SpzError::Corrupt {
            detail: "payload length mismatch",
        });
    }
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
        let alpha = f64::from(payload[at]) / 255.0;
        at += 1;
        opacity.push(logit(alpha).map_err(SpzError::Contract)? as f32);
        for column in &mut dc {
            column.push(((f64::from(payload[at]) / 255.0 - 0.5) / SPZ_COLOR_SCALE) as f32);
            at += 1;
        }
        for column in &mut scales {
            column.push(f32::from(payload[at]) / 16.0 - 10.0);
            at += 1;
        }
        let q = decode_quaternion([payload[at], payload[at + 1], payload[at + 2]])?;
        at += 3;
        for axis in 0..4 {
            rotations[axis].push(q[axis]);
        }
        for k in 0..rest {
            for channel in 0..3 {
                sh[channel * rest + k].push((f32::from(payload[at]) - 128.0) / 128.0);
                at += 1;
            }
        }
        let _ = row;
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
    })?;
    Ok((
        SpzHeader {
            version,
            num_points,
            sh_degree: degree,
            fractional_bits,
            flags: payload[14],
        },
        g,
    ))
}

pub fn read_spz_header(bytes: &[u8]) -> Result<SpzHeader, SpzError> {
    let payload = gunzip(bytes)?;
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
    Ok(SpzHeader {
        version,
        num_points: u32::from_le_bytes(payload[8..12].try_into().unwrap()),
        sh_degree: payload[12],
        fractional_bits: payload[13],
        flags: payload[14],
    })
}

pub fn read_spz_bytes(bytes: &[u8]) -> Result<Gaussians, SpzError> {
    let payload = gunzip(bytes)?;
    let (_, g) = parse_payload(&payload)?;
    Ok(g)
}

pub fn read_spz_reader<R: Read>(mut reader: R) -> Result<Gaussians, SpzError> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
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
fn inflate_deflate(data: &[u8]) -> Result<(Vec<u8>, usize), SpzError> {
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
                if out.len() > MAX_DEFLATE_OUTPUT {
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
    Ok((huffman(&lengths[..hlit])?, huffman(&lengths[hlit..])?))
}
fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, SpzError> {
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
        at = checked_add(at, 2)?;
    }
    if at > bytes.len() || bytes.len() - at < 8 {
        return Err(malformed("truncated gzip payload"));
    }
    let end = bytes.len() - 8;
    let (payload, consumed) = inflate_deflate(&bytes[at..end])?;
    if at + consumed != end {
        return Err(malformed("trailing gzip deflate data"));
    }
    let crc = u32::from_le_bytes(bytes[end..end + 4].try_into().unwrap());
    let size = u32::from_le_bytes(bytes[end + 4..].try_into().unwrap());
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
            let g = sample(degree, &[[0.0, 0.0, 0.0], [123.125, -42.75, 0.03125]]);
            let bytes = write_spz_bytes(&g).unwrap();
            let decoded = read_spz_bytes(&bytes).unwrap();
            assert_eq!(decoded.active_count(), 2);
            assert_eq!(decoded.sh_degree(), degree);
            let mut max_position_error = 0.0_f64;
            let mut max_scale_error = 0.0_f64;
            let mut max_rotation_error = 0.0_f64;
            for (a, b) in g.active().iter().zip(decoded.active().iter()) {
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
            println!(
                "spz_v2 degree={degree} max_position_error_m={max_position_error:.12e} max_log_scale_error={max_scale_error:.12e} max_rotation_error_deg={max_rotation_error:.12e}"
            );
        }
        let empty = sample(3, &[]);
        let bytes = write_spz_bytes(&empty).unwrap();
        assert_eq!(read_spz_bytes(&bytes).unwrap().active_count(), 0);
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
        let mut bytes = write_spz_bytes(&g).unwrap();
        bytes[0] ^= 1;
        assert!(matches!(
            read_spz_bytes(&bytes),
            Err(SpzError::Corrupt { .. }) | Err(SpzError::InvalidMagic)
        ));
    }
}
