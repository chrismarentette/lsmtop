//! Bounded, cached GGUF v2/v3 header-only parser and VRAM estimator.
//!
//! Ported from `gputaskman`'s `gguf.py`. Reads ONLY the magic, version,
//! KV metadata, and tensor info table — NEVER tensor weight payloads.
//! All estimates produced here are strictly **estimated**, never measured VRAM.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

const MAX_KV_COUNT: u64 = 100_000;
const MAX_TENSOR_COUNT: u64 = 200_000;
const MAX_DIMS: u32 = 16;
const MAX_STRING_LEN: u64 = 1 << 20; // 1 MiB
const MAX_ARRAY_KEEP: u64 = 4096;
const MAX_ARRAY_DEPTH: usize = 8;
const MAX_CACHE_ENTRIES: usize = 64;

const GGUF_MAGIC: &[u8; 4] = b"GGUF";
const GGUF_TYPE_STRING: u32 = 8;
const GGUF_TYPE_ARRAY: u32 = 9;

/// Concise, strictly-labeled estimate returned to sampling/UI layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GgufEstimate {
    pub estimated_weight_bytes: u64,
    pub estimated_kv_bytes_per_token: Option<u64>,
    pub split_complete: bool,
    pub split_parts_read: usize,
}

impl GgufEstimate {
    /// Format a compact badge strictly labeled as estimated (`est wt ...`).
    pub fn format_badge(&self) -> String {
        let wt = fmt_bytes_short(self.estimated_weight_bytes);
        match self.estimated_kv_bytes_per_token {
            Some(kv) => format!("est wt {wt} | kv {}/tok", fmt_bytes_short(kv)),
            None => format!("est wt {wt}"),
        }
    }
}

fn fmt_bytes_short(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1}G", b / GIB)
    } else if b >= MIB {
        format!("{:.1}M", b / MIB)
    } else if b >= KIB {
        format!("{:.1}K", b / KIB)
    } else {
        format!("{bytes}B")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GgufMetaVal {
    UInt(u64),
    Int(i64),
    Bool(bool),
    Str(String),
    UIntArray(Vec<u64>),
    IntArray(Vec<i64>),
    BoolArray(Vec<bool>),
    Other,
}

impl GgufMetaVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_pos_u64(&self) -> Option<u64> {
        match self {
            Self::UInt(v) if *v > 0 => Some(*v),
            Self::Int(v) if *v > 0 => Some(*v as u64),
            _ => None,
        }
    }

    fn as_nonneg_u64(&self) -> Option<u64> {
        match self {
            Self::UInt(v) => Some(*v),
            Self::Int(v) if *v >= 0 => Some(*v as u64),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GgufInfo {
    pub path: PathBuf,
    pub file_size: u64,
    pub version: u32,
    pub metadata: HashMap<String, GgufMetaVal>,
    pub n_params: u64,
    pub tensor_bytes: u64,
    pub layer_bytes: HashMap<usize, u64>,
    pub token_embd_bytes: u64,
    pub ple_bytes: u64,
    pub output_bytes: u64,
    pub other_bytes: u64,
    pub split_parts: Vec<PathBuf>,
    pub split_first_missing: bool,
    tensors: Vec<(String, u64, u64)>,
}

impl GgufInfo {
    fn new(path: PathBuf, file_size: u64, version: u32) -> Self {
        Self {
            path,
            file_size,
            version,
            metadata: HashMap::new(),
            n_params: 0,
            tensor_bytes: 0,
            layer_bytes: HashMap::new(),
            token_embd_bytes: 0,
            ple_bytes: 0,
            output_bytes: 0,
            other_bytes: 0,
            split_parts: Vec::new(),
            split_first_missing: false,
            tensors: Vec::new(),
        }
    }

    fn meta(&self, key: &str) -> Option<&GgufMetaVal> {
        let arch = self.metadata.get("general.architecture")?.as_str()?;
        let full = format!("{arch}.{key}");
        self.metadata.get(&full)
    }

    pub fn n_layers(&self) -> usize {
        self.meta("block_count")
            .and_then(GgufMetaVal::as_pos_u64)
            .unwrap_or(0) as usize
    }

    pub fn split_count(&self) -> usize {
        self.metadata
            .get("split.count")
            .and_then(GgufMetaVal::as_nonneg_u64)
            .unwrap_or(0) as usize
    }

    pub fn split_no(&self) -> Option<usize> {
        self.metadata
            .get("split.no")
            .and_then(GgufMetaVal::as_nonneg_u64)
            .map(|v| v as usize)
    }

    pub fn is_split_part(&self) -> bool {
        self.split_count() > 1
    }

    pub fn is_split_complete(&self) -> bool {
        self.is_split_part() && self.split_parts.len() == self.split_count()
    }

    fn recurrent_layers(&self) -> Option<Vec<bool>> {
        let n = self.n_layers();
        if n == 0 {
            return None;
        }
        if let Some(flags) = self.meta("attention.recurrent_layers") {
            match flags {
                GgufMetaVal::UInt(v) => return Some(vec![*v != 0; n]),
                GgufMetaVal::Int(v) if *v >= 0 => return Some(vec![*v != 0; n]),
                GgufMetaVal::Bool(b) => return Some(vec![*b; n]),
                GgufMetaVal::BoolArray(arr) if arr.len() == n => return Some(arr.clone()),
                GgufMetaVal::UIntArray(arr) if arr.len() == n => {
                    return Some(arr.iter().map(|v| *v != 0).collect());
                }
                GgufMetaVal::IntArray(arr) if arr.len() == n => {
                    return Some(arr.iter().map(|v| *v != 0).collect());
                }
                _ => {}
            }
        }
        if let Some(every) = self
            .meta("full_attention_interval")
            .and_then(GgufMetaVal::as_pos_u64)
        {
            let every = every as usize;
            return Some((0..n).map(|i| (i + 1) % every != 0).collect());
        }
        None
    }

    /// Bytes llama.cpp would place on the GPU (input tables stay on CPU).
    pub fn gpu_weight_bytes(&self, n_gpu_layers: Option<usize>) -> u64 {
        let l = if self.n_layers() > 0 {
            self.n_layers()
        } else {
            self.layer_bytes.keys().copied().max().map_or(0, |m| m + 1)
        };
        let ngl = n_gpu_layers.unwrap_or(l + 1);
        let first_gpu = l.saturating_sub(ngl);
        let mut total: u64 = self
            .layer_bytes
            .iter()
            .filter(|(idx, _)| **idx >= first_gpu)
            .map(|(_, b)| *b)
            .sum();
        if ngl > l {
            total = total.saturating_add(self.output_bytes);
        }
        if self.layer_bytes.is_empty() && (!self.is_split_part() || self.is_split_complete()) {
            total = self.tensor_bytes.saturating_sub(self.ple_bytes);
        }
        total
    }

    /// Estimated per-token KV cache bytes (K+V across non-recurrent layers) at
    /// `type_bytes` per element (f16 = 2.0).
    pub fn kv_bytes_per_token(&self, type_bytes: f64, v_type_bytes: Option<f64>) -> Option<u64> {
        let l = self.n_layers();
        if l == 0 {
            return None;
        }
        let n_head_val = self.meta("attention.head_count");
        let n_kv_val = self.meta("attention.head_count_kv").or(n_head_val)?;
        let n_embd = self.meta("embedding_length").and_then(GgufMetaVal::as_pos_u64);

        let n_head_max: Option<u64> = match n_head_val {
            Some(GgufMetaVal::UInt(v)) if *v > 0 => Some(*v),
            Some(GgufMetaVal::Int(v)) if *v > 0 => Some(*v as u64),
            Some(GgufMetaVal::UIntArray(arr)) if arr.len() == l => arr.iter().copied().max().filter(|v| *v > 0),
            Some(GgufMetaVal::IntArray(arr)) if arr.len() == l && arr.iter().all(|v| *v >= 0) => {
                arr.iter().map(|v| *v as u64).max().filter(|v| *v > 0)
            }
            Some(_) => return None,
            None => None,
        };

        let head_dim = match (n_embd, n_head_max) {
            (Some(e), Some(h)) if h > 0 => Some(e / h),
            _ => None,
        };
        let k_len = self
            .meta("attention.key_length")
            .and_then(GgufMetaVal::as_pos_u64)
            .or(head_dim)?;
        let v_len = self
            .meta("attention.value_length")
            .and_then(GgufMetaVal::as_pos_u64)
            .or(head_dim)?;

        let per_layer: Vec<u64> = match n_kv_val {
            GgufMetaVal::UInt(v) => vec![*v; l],
            GgufMetaVal::Int(v) if *v >= 0 => vec![*v as u64; l],
            GgufMetaVal::UIntArray(arr) if arr.len() == l => arr.clone(),
            GgufMetaVal::IntArray(arr) if arr.len() == l && arr.iter().all(|v| *v >= 0) => {
                arr.iter().map(|v| *v as u64).collect()
            }
            _ => return None,
        };

        let recurrent = self.recurrent_layers().unwrap_or_else(|| vec![false; l]);
        let vb = v_type_bytes.unwrap_or(type_bytes);
        let total: f64 = per_layer
            .iter()
            .zip(recurrent.iter())
            .filter(|(_, r)| !**r)
            .map(|(h, _)| (*h as f64) * (k_len as f64 * type_bytes + v_len as f64 * vb))
            .sum();
        Some(total.max(0.0) as u64)
    }

    pub fn to_estimate(&self) -> GgufEstimate {
        GgufEstimate {
            estimated_weight_bytes: self.gpu_weight_bytes(None),
            estimated_kv_bytes_per_token: self.kv_bytes_per_token(2.0, None),
            split_complete: !self.is_split_part() || self.is_split_complete(),
            split_parts_read: if self.split_parts.is_empty() {
                1
            } else {
                self.split_parts.len()
            },
        }
    }
}

struct BoundedReader<R: Read + Seek> {
    inner: R,
    file_size: u64,
    pos: u64,
}

impl<R: Read + Seek> BoundedReader<R> {
    fn new(inner: R, file_size: u64, pos: u64) -> Self {
        Self {
            inner,
            file_size,
            pos,
        }
    }

    fn ensure_avail(&self, n: u64) -> Result<(), String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| "GGUF offset overflow".to_string())?;
        if end > self.file_size {
            return Err("truncated GGUF header".to_string());
        }
        Ok(())
    }

    fn read_exact_bytes(&mut self, n: usize) -> Result<Vec<u8>, String> {
        self.ensure_avail(n as u64)?;
        let mut buf = vec![0u8; n];
        self.inner
            .read_exact(&mut buf)
            .map_err(|e| format!("read error: {e}"))?;
        self.pos += n as u64;
        Ok(buf)
    }

    fn skip(&mut self, n: u64) -> Result<(), String> {
        self.ensure_avail(n)?;
        self.inner
            .seek(SeekFrom::Current(n as i64))
            .map_err(|e| format!("seek error: {e}"))?;
        self.pos += n;
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.read_exact_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let b = self.read_exact_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let b = self.read_exact_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        let b = self.read_exact_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_i64(&mut self) -> Result<i64, String> {
        let b = self.read_exact_bytes(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_i32(&mut self) -> Result<i32, String> {
        let b = self.read_exact_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i16(&mut self) -> Result<i16, String> {
        let b = self.read_exact_bytes(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn read_i8(&mut self) -> Result<i8, String> {
        Ok(self.read_u8()? as i8)
    }

    fn read_string(&mut self) -> Result<String, String> {
        let n = self.read_u64()?;
        if n > MAX_STRING_LEN {
            return Err(format!("GGUF string length {n} exceeds cap"));
        }
        let raw = self.read_exact_bytes(n as usize)?;
        Ok(String::from_utf8_lossy(&raw).into_owned())
    }

    fn skip_string(&mut self) -> Result<(), String> {
        let n = self.read_u64()?;
        self.skip(n)
    }

    fn read_value(&mut self, vtype: u32, depth: usize) -> Result<GgufMetaVal, String> {
        match vtype {
            0 => Ok(GgufMetaVal::UInt(self.read_u8()? as u64)),
            1 => Ok(GgufMetaVal::Int(self.read_i8()? as i64)),
            2 => Ok(GgufMetaVal::UInt(self.read_u16()? as u64)),
            3 => Ok(GgufMetaVal::Int(self.read_i16()? as i64)),
            4 => Ok(GgufMetaVal::UInt(self.read_u32()? as u64)),
            5 => Ok(GgufMetaVal::Int(self.read_i32()? as i64)),
            6 => {
                self.skip(4)?;
                Ok(GgufMetaVal::Other)
            }
            7 => Ok(GgufMetaVal::Bool(self.read_u8()? != 0)),
            GGUF_TYPE_STRING => {
                let n = self.read_u64()?;
                if n > MAX_STRING_LEN {
                    self.skip(n)?;
                    Ok(GgufMetaVal::Other)
                } else {
                    let raw = self.read_exact_bytes(n as usize)?;
                    Ok(GgufMetaVal::Str(String::from_utf8_lossy(&raw).into_owned()))
                }
            }
            GGUF_TYPE_ARRAY => {
                if depth >= MAX_ARRAY_DEPTH {
                    return Err("GGUF array nesting too deep".to_string());
                }
                let etype = self.read_u32()?;
                let n = self.read_u64()?;
                if let Some(esize) = scalar_size(etype) {
                    if n <= MAX_ARRAY_KEEP {
                        let mut u_out = Vec::new();
                        let mut i_out = Vec::new();
                        let mut b_out = Vec::new();
                        for _ in 0..n {
                            match etype {
                                0 => u_out.push(self.read_u8()? as u64),
                                1 => i_out.push(self.read_i8()? as i64),
                                2 => u_out.push(self.read_u16()? as u64),
                                3 => i_out.push(self.read_i16()? as i64),
                                4 => u_out.push(self.read_u32()? as u64),
                                5 => i_out.push(self.read_i32()? as i64),
                                7 => b_out.push(self.read_u8()? != 0),
                                10 => u_out.push(self.read_u64()?),
                                11 => i_out.push(self.read_i64()?),
                                _ => self.skip(esize)?,
                            }
                        }
                        return Ok(match etype {
                            0 | 2 | 4 | 10 => GgufMetaVal::UIntArray(u_out),
                            1 | 3 | 5 | 11 => GgufMetaVal::IntArray(i_out),
                            7 => GgufMetaVal::BoolArray(b_out),
                            _ => GgufMetaVal::Other,
                        });
                    }
                    let skip_bytes = n
                        .checked_mul(esize)
                        .ok_or_else(|| "GGUF array size overflow".to_string())?;
                    self.skip(skip_bytes)?;
                    Ok(GgufMetaVal::Other)
                } else if etype == GGUF_TYPE_STRING {
                    if n > MAX_KV_COUNT {
                        return Err(format!("GGUF string array length {n} exceeds cap"));
                    }
                    for _ in 0..n {
                        self.skip_string()?;
                    }
                    Ok(GgufMetaVal::Other)
                } else {
                    if n > MAX_KV_COUNT {
                        return Err(format!("GGUF nested array length {n} exceeds cap"));
                    }
                    for _ in 0..n {
                        self.read_value(etype, depth + 1)?;
                    }
                    Ok(GgufMetaVal::Other)
                }
            }
            10 => Ok(GgufMetaVal::UInt(self.read_u64()?)),
            11 => Ok(GgufMetaVal::Int(self.read_i64()?)),
            12 => {
                self.skip(8)?;
                Ok(GgufMetaVal::Other)
            }
            _ => Err(format!("unknown GGUF value type {vtype}")),
        }
    }
}

fn scalar_size(vtype: u32) -> Option<u64> {
    match vtype {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4..=6 => Some(4),
        10..=12 => Some(8),
        _ => None,
    }
}

fn parse_blk_index(name: &str) -> Option<usize> {
    let rest = name.strip_prefix("blk.")?;
    let idx_str = rest.split('.').next()?;
    idx_str.parse::<usize>().ok()
}

fn tally(info: &mut GgufInfo, tensors: &[(String, u64, u64)], complete: bool) {
    let mut names = HashSet::new();
    for (name, n, nbytes) in tensors {
        info.n_params = info.n_params.saturating_add(*n);
        info.tensor_bytes = info.tensor_bytes.saturating_add(*nbytes);
        names.insert(name.as_str());
        if let Some(idx) = parse_blk_index(name) {
            *info.layer_bytes.entry(idx).or_insert(0) += *nbytes;
        } else if name.starts_with("token_embd.") {
            info.token_embd_bytes = info.token_embd_bytes.saturating_add(*nbytes);
        } else if name.starts_with("per_layer_token_embd.") {
            info.ple_bytes = info.ple_bytes.saturating_add(*nbytes);
        } else if name.starts_with("output") {
            info.output_bytes = info.output_bytes.saturating_add(*nbytes);
        } else {
            info.other_bytes = info.other_bytes.saturating_add(*nbytes);
        }
    }
    if complete && !names.contains("output.weight") && !info.layer_bytes.is_empty() {
        info.output_bytes = info.output_bytes.saturating_add(info.token_embd_bytes);
    }
}

/// Parse a single GGUF v2/v3 file header from disk without reading weight payloads.
pub fn parse_gguf_header(path: &Path) -> Result<GgufInfo, String> {
    let file = File::open(path).map_err(|e| format!("open error: {e}"))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("stat error: {e}"))?
        .len();
    let reader = BufReader::new(file);
    let mut info = parse_gguf_reader(reader, file_size, path.to_path_buf())?;
    let complete = !info.is_split_part();
    let tensors = info.tensors.clone();
    tally(&mut info, &tensors, complete);
    Ok(info)
}

pub fn parse_gguf_reader<R: Read + Seek>(
    reader: R,
    file_size: u64,
    path: PathBuf,
) -> Result<GgufInfo, String> {
    if file_size < 24 {
        return Err("truncated GGUF header".to_string());
    }
    let mut r = BoundedReader::new(reader, file_size, 0);
    let magic = r.read_exact_bytes(4)?;
    if magic.as_slice() != GGUF_MAGIC {
        return Err("not a GGUF file".to_string());
    }
    let version = r.read_u32()?;
    if version != 2 && version != 3 {
        return Err(format!("unsupported GGUF version {version}"));
    }
    let n_tensors = r.read_u64()?;
    let n_kv = r.read_u64()?;
    if n_tensors > MAX_TENSOR_COUNT {
        return Err(format!("GGUF tensor count {n_tensors} exceeds cap"));
    }
    if n_kv > MAX_KV_COUNT {
        return Err(format!("GGUF kv count {n_kv} exceeds cap"));
    }

    let mut info = GgufInfo::new(path, file_size, version);
    for _ in 0..n_kv {
        let key = r.read_string()?;
        let vtype = r.read_u32()?;
        let val = r.read_value(vtype, 0)?;
        info.metadata.insert(key, val);
    }

    let mut raw_tensors: Vec<(u64, String, u64)> = Vec::with_capacity(n_tensors.min(4096) as usize);
    for _ in 0..n_tensors {
        let name = r.read_string()?;
        let n_dims = r.read_u32()?;
        if n_dims > MAX_DIMS {
            return Err(format!("GGUF tensor dims {n_dims} exceeds cap"));
        }
        let mut n_elems: u64 = 1;
        for _ in 0..n_dims {
            let d = r.read_u64()?;
            n_elems = n_elems.saturating_mul(d);
        }
        let _ggml_type = r.read_u32()?;
        let offset = r.read_u64()?;
        raw_tensors.push((offset, name, n_elems));
    }

    let align = info
        .metadata
        .get("general.alignment")
        .and_then(GgufMetaVal::as_pos_u64)
        .unwrap_or(32);
    if align == 0 {
        return Err("invalid general.alignment: 0".to_string());
    }
    let data_start = r
        .pos
        .checked_add(align - 1)
        .map(|v| (v / align) * align)
        .ok_or_else(|| "GGUF alignment overflow".to_string())?;
    let data_size = file_size.saturating_sub(data_start);

    raw_tensors.sort_by_key(|(off, _, _)| *off);
    for (i, (off, name, n_elems)) in raw_tensors.iter().enumerate() {
        let clamped_off = (*off).min(data_size);
        let raw_end = raw_tensors.get(i + 1).map(|(next, _, _)| *next).unwrap_or(data_size);
        let end = raw_end.min(data_size);
        info.tensors
            .push((name.clone(), *n_elems, end.saturating_sub(clamped_off)));
    }
    Ok(info)
}

/// Parse llama.cpp split filename `<prefix>-00001-of-00003.gguf`.
fn split_paths(path: &Path, count: usize) -> Option<(usize, Vec<PathBuf>)> {
    let fname = path.file_name()?.to_str()?;
    let stem = fname.strip_suffix(".gguf")?;
    let (prefix, rest) = stem.rsplit_once("-of-")?;
    if rest.len() != 5 || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let total: usize = rest.parse().ok()?;
    if total != count || total <= 1 {
        return None;
    }
    let (base, num_s) = prefix.rsplit_once('-')?;
    if num_s.len() != 5 || !num_s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number: usize = num_s.parse().ok()?;
    if number < 1 || number > count {
        return None;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let all = (1..=count)
        .map(|i| parent.join(format!("{base}-{i:05}-of-{count:05}.gguf")))
        .collect();
    Some((number, all))
}

fn merge_split_info(part: &GgufInfo) -> GgufInfo {
    let count = part.split_count();
    if count <= 1 {
        return part.clone();
    }
    let Some((number, paths)) = split_paths(&part.path, count) else {
        return part.clone();
    };
    if part.split_no() != Some(number - 1) {
        return part.clone();
    }

    let mut found: Vec<GgufInfo> = Vec::new();
    let mut first_idx: Option<usize> = None;
    for (idx, p) in paths.iter().enumerate() {
        let Some(info) = read_gguf_info_cached(p) else {
            continue;
        };
        if info.split_no() != Some(idx) || info.split_count() != count {
            continue;
        }
        if idx == 0 {
            first_idx = Some(found.len());
        }
        found.push(info);
    }
    if found.is_empty() {
        return part.clone();
    }

    let first = first_idx.map(|i| &found[i]);
    let metadata = if let Some(f) = first {
        f.metadata.clone()
    } else {
        let mut m = HashMap::new();
        m.insert("split.count".to_string(), GgufMetaVal::UInt(count as u64));
        m
    };
    let mut merged = GgufInfo::new(
        first.map(|f| f.path.clone()).unwrap_or_else(|| found[0].path.clone()),
        found.iter().map(|f| f.file_size).sum(),
        first.map(|f| f.version).unwrap_or(found[0].version),
    );
    merged.metadata = metadata;
    merged.split_parts = found.iter().map(|f| f.path.clone()).collect();
    merged.split_first_missing = first.is_none();
    let all_tensors: Vec<(String, u64, u64)> = found
        .iter()
        .flat_map(|f| f.tensors.iter().cloned())
        .collect();
    let complete = merged.is_split_complete();
    tally(&mut merged, &all_tensors, complete);
    merged.tensors = all_tensors;
    merged
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    size: u64,
    mtime: Option<SystemTime>,
}

fn cache() -> &'static Mutex<HashMap<CacheKey, GgufInfo>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, GgufInfo>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_gguf_info_cached(path: &Path) -> Option<GgufInfo> {
    let meta = std::fs::metadata(path).ok()?;
    let key = CacheKey {
        path: path.to_path_buf(),
        size: meta.len(),
        mtime: meta.modified().ok(),
    };
    if let Ok(guard) = cache().lock() {
        if let Some(hit) = guard.get(&key) {
            return Some(hit.clone());
        }
    }
    let parsed = parse_gguf_header(path).ok()?;
    if let Ok(mut guard) = cache().lock() {
        if guard.len() >= MAX_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(key, parsed.clone());
    }
    Some(parsed)
}

/// Read a bounded, mtime+size+path cached GGUF estimate (merges split siblings when present).
pub fn read_gguf_estimate(path: &Path) -> Option<GgufEstimate> {
    let info = read_gguf_info_cached(path)?;
    let full = if info.is_split_part() {
        merge_split_info(&info)
    } else {
        info
    };
    Some(full.to_estimate())
}

#[cfg(test)]
pub fn cache_len() -> usize {
    cache().lock().map(|g| g.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn push_str(buf: &mut Vec<u8>, s: &str) {
        buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
    }

    fn push_kv_str(buf: &mut Vec<u8>, k: &str, v: &str) {
        push_str(buf, k);
        buf.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
        push_str(buf, v);
    }

    fn push_kv_u32(buf: &mut Vec<u8>, k: &str, v: u32) {
        push_str(buf, k);
        buf.extend_from_slice(&4u32.to_le_bytes());
        buf.extend_from_slice(&v.to_le_bytes());
    }

    fn push_kv_u16(buf: &mut Vec<u8>, k: &str, v: u16) {
        push_str(buf, k);
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&v.to_le_bytes());
    }

    fn push_tensor(buf: &mut Vec<u8>, name: &str, dims: &[u64], offset: u64) {
        push_str(buf, name);
        buf.extend_from_slice(&(dims.len() as u32).to_le_bytes());
        for d in dims {
            buf.extend_from_slice(&d.to_le_bytes());
        }
        buf.extend_from_slice(&0u32.to_le_bytes()); // ggml_type F32
        buf.extend_from_slice(&offset.to_le_bytes());
    }

    fn build_gguf_v3(kvs: Vec<(&str, KvSpec)>, tensors: &[(&str, &[u64], u64)], payload_len: u64) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(GGUF_MAGIC);
        buf.extend_from_slice(&3u32.to_le_bytes());
        buf.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
        buf.extend_from_slice(&(kvs.len() as u64).to_le_bytes());
        for (k, spec) in kvs {
            match spec {
                KvSpec::Str(v) => push_kv_str(&mut buf, k, v),
                KvSpec::U32(v) => push_kv_u32(&mut buf, k, v),
                KvSpec::U16(v) => push_kv_u16(&mut buf, k, v),
            }
        }
        for (name, dims, off) in tensors {
            push_tensor(&mut buf, name, dims, *off);
        }
        // align to 32
        let rem = buf.len() % 32;
        if rem != 0 {
            buf.resize(buf.len() + (32 - rem), 0);
        }
        buf.resize(buf.len() + payload_len as usize, 0);
        buf
    }

    enum KvSpec<'a> {
        Str(&'a str),
        U32(u32),
        U16(u16),
    }

    #[test]
    #[serial_test::serial]
    fn valid_single_file_weights_and_kv_math() {
        let kvs = vec![
            ("general.architecture", KvSpec::Str("llama")),
            ("llama.block_count", KvSpec::U32(4)),
            ("llama.attention.head_count", KvSpec::U32(8)),
            ("llama.attention.head_count_kv", KvSpec::U32(2)),
            ("llama.embedding_length", KvSpec::U32(1024)), // head_dim = 128
        ];
        // token_embd: 0..1024 (stays on CPU, unless tied output)
        // blk.0: 1024..3072 (2048)
        // blk.1: 3072..5120 (2048)
        // output.weight: 5120..6144 (1024)
        let tensors = [
            ("token_embd.weight", &[256u64][..], 0),
            ("blk.0.attn_q.weight", &[512u64][..], 1024),
            ("blk.1.attn_q.weight", &[512u64][..], 3072),
            ("output.weight", &[256u64][..], 5120),
        ];
        let data = build_gguf_v3(kvs, &tensors, 6144);
        let tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.as_file().write_all(&data).unwrap();
        tmp.as_file().flush().unwrap();

        let est = read_gguf_estimate(tmp.path()).expect("valid gguf");
        // GPU weights = blk.0 (2048) + blk.1 (2048) + output.weight (1024) = 5120
        assert_eq!(est.estimated_weight_bytes, 5120);
        // KV/tok (f16=2B) = 4 layers * 2 kv_heads * (128*2 + 128*2) = 4 * 2 * 512 = 4096
        assert_eq!(est.estimated_kv_bytes_per_token, Some(4096));
        assert!(est.split_complete);
        assert_eq!(est.format_badge(), "est wt 5.0K | kv 4.0K/tok");
    }

    #[test]
    #[serial_test::serial]
    fn split_file_merge_sums_parts_and_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("model-00001-of-00002.gguf");
        let p2 = dir.path().join("model-00002-of-00002.gguf");

        let d1 = build_gguf_v3(
            vec![
                ("general.architecture", KvSpec::Str("llama")),
                ("llama.block_count", KvSpec::U32(2)),
                ("llama.attention.head_count", KvSpec::U32(4)),
                ("llama.attention.head_count_kv", KvSpec::U32(2)),
                ("llama.embedding_length", KvSpec::U32(256)), // head_dim = 64
                ("split.no", KvSpec::U16(0)),
                ("split.count", KvSpec::U16(2)),
            ],
            &[("blk.0.attn_q.weight", &[512u64][..], 0)],
            2048,
        );
        let d2 = build_gguf_v3(
            vec![
                ("split.no", KvSpec::U16(1)),
                ("split.count", KvSpec::U16(2)),
            ],
            &[
                ("blk.1.attn_q.weight", &[512u64][..], 0),
                ("output.weight", &[256u64][..], 2048),
            ],
            3072,
        );
        std::fs::write(&p1, d1).unwrap();
        std::fs::write(&p2, d2).unwrap();

        let est = read_gguf_estimate(&p1).expect("merged split");
        assert!(est.split_complete);
        assert_eq!(est.split_parts_read, 2);
        assert_eq!(est.estimated_weight_bytes, 2048 + 2048 + 1024);
        // 2 layers * 2 kv_heads * (64*2 + 64*2) = 1024
        assert_eq!(est.estimated_kv_bytes_per_token, Some(1024));
    }

    #[test]
    #[serial_test::serial]
    fn corrupt_truncated_oversized_headers_fail_cleanly() {
        let dir = tempfile::tempdir().unwrap();

        // Wrong magic
        let bad = dir.path().join("bad.gguf");
        std::fs::write(&bad, b"NOTG\x03\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00").unwrap();
        assert!(parse_gguf_header(&bad).is_err());

        // Truncated
        let trunc = dir.path().join("trunc.gguf");
        std::fs::write(&trunc, b"GGUF\x03\x00\x00\x00").unwrap();
        assert!(parse_gguf_header(&trunc).is_err());

        // Oversized KV count
        let huge = dir.path().join("huge.gguf");
        let mut hbuf = Vec::new();
        hbuf.extend_from_slice(GGUF_MAGIC);
        hbuf.extend_from_slice(&3u32.to_le_bytes());
        hbuf.extend_from_slice(&0u64.to_le_bytes());
        hbuf.extend_from_slice(&u64::MAX.to_le_bytes());
        std::fs::write(&huge, hbuf).unwrap();
        assert!(parse_gguf_header(&huge).is_err());
        assert!(read_gguf_estimate(&huge).is_none());
    }

    #[test]
    #[serial_test::serial]
    fn mtime_size_cache_hits_and_invalidates() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("cached.gguf");
        let d1 = build_gguf_v3(
            vec![("general.architecture", KvSpec::Str("llama"))],
            &[("blk.0.w", &[100u64][..], 0)],
            1024,
        );
        std::fs::write(&p, &d1).unwrap();
        let e1 = read_gguf_estimate(&p).unwrap();
        assert_eq!(e1.estimated_weight_bytes, 1024);
        let len_after_first = cache_len();
        assert!(len_after_first >= 1);

        // Cache hit (same size & mtime)
        let e2 = read_gguf_estimate(&p).unwrap();
        assert_eq!(e2.estimated_weight_bytes, 1024);
        assert_eq!(cache_len(), len_after_first);

        // Change size -> invalidates and reparses
        let d2 = build_gguf_v3(
            vec![("general.architecture", KvSpec::Str("llama"))],
            &[("blk.0.w", &[100u64][..], 0)],
            4096,
        );
        std::fs::write(&p, &d2).unwrap();
        let e3 = read_gguf_estimate(&p).unwrap();
        assert_eq!(e3.estimated_weight_bytes, 4096);
    }
}
