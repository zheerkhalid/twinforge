//! Optional AI matching for similar videos.
//!
//! The frame hashes of [`crate::videos`] find copies whose pictures are the
//! same up to size, quality, black bars and mirroring. A copy that was
//! colour graded, cropped, given a logo or subtitles, or that starts with a
//! different intro changes those hashes too much. An image-embedding model
//! sees *what* is in a frame rather than its exact pixels, so it still
//! recognises such frames. Its answer is an extra signal next to the hashes,
//! with its own threshold, lined up in time the same way.
//!
//! The model is DINOv2-small (Meta AI, Apache-2.0) in the quantized ONNX
//! export by Xenova on Hugging Face; it runs on the processor with ONNX
//! Runtime (Microsoft, MIT). **Nothing AI is bundled.** Both files are
//! downloaded only when the user switches AI matching on in Settings, from
//! their official places (Hugging Face and nuget.org), checked against a
//! fixed SHA-256, and kept in `%LOCALAPPDATA%\TwinForge\ai`. After that, all
//! of it works offline. "Remove" deletes the folder.

use crate::mf::Frame;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The model looks at square pictures of this size.
pub const SIDE: usize = 224;
/// Two moments look the same to the model from this cosine similarity on
/// (the frames' votes for a time shift).
pub const VOTE: f32 = 0.85;
/// Two videos match by AI when their lined-up frames are this alike on
/// average (the best 80% of the frames). Measured with the real model on
/// natural pictures: a copy cut by 10% on every side, colour graded and
/// with a logo scores 0.86 to 0.93; different films stay below 0.65; two
/// different photos of one series of wallpapers can reach 0.9, which is why
/// AI matches are marked as such and come with "watch both".
pub const SAME: f32 = 0.85;
/// Pairs whose average frames are less alike than this are not looked at
/// more closely (a quick filter).
pub const PREFILTER: f32 = 0.60;

/// Something that turns pictures into embeddings. The real one is the ONNX
/// model; tests use a stand-in.
pub trait Embed: Send + Sync {
    /// Names the model; embeddings of different models never compare.
    fn tag(&self) -> u32;
    /// One vector per picture (`SIDE` x `SIDE` RGB bytes, top row first).
    fn embed(&self, pictures: &[&[u8]]) -> Result<Vec<Vec<f32>>, String>;
}

/// What the model saw in each sampled frame of one video.
#[derive(Clone, Debug, PartialEq)]
pub struct AiPrint {
    pub tag: u32,
    pub dim: u16,
    /// `frames x dim` values, unit length scaled to 127; all zero for a frame
    /// without an embedding (a blank frame).
    pub vecs: Vec<i8>,
    /// The average direction of all frames (not stored; rebuilt on load).
    pub mean: Vec<f32>,
}

/// A vector scaled to unit length and stored in one byte per value.
pub fn quantize(v: &[f32]) -> Vec<i8> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm <= f32::EPSILON || !norm.is_finite() {
        return vec![0; v.len()];
    }
    v.iter()
        .map(|x| (x / norm * 127.0).round().clamp(-127.0, 127.0) as i8)
        .collect()
}

/// Cosine similarity of two stored vectors (0 when either is empty).
pub fn cosine(a: &[i8], b: &[i8]) -> f32 {
    let (mut dot, mut na, mut nb) = (0i32, 0i32, 0i32);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (*x as i32, *y as i32);
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0 || nb == 0 {
        return 0.0;
    }
    dot as f32 / ((na as f32).sqrt() * (nb as f32).sqrt())
}

impl AiPrint {
    /// Builds the print from stored vectors.
    pub fn new(tag: u32, dim: u16, vecs: Vec<i8>) -> AiPrint {
        let d = dim as usize;
        let mut mean = vec![0f32; d];
        if d > 0 {
            for v in vecs.chunks_exact(d) {
                let norm = v.iter().map(|x| (*x as f32).powi(2)).sum::<f32>().sqrt();
                if norm > 0.0 {
                    for (m, x) in mean.iter_mut().zip(v) {
                        *m += *x as f32 / norm;
                    }
                }
            }
        }
        let norm = mean.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            mean.iter_mut().for_each(|m| *m /= norm);
        }
        AiPrint {
            tag,
            dim,
            vecs,
            mean,
        }
    }

    /// Asks the model about the pictures of a video (`None` = blank frame).
    pub fn from_pictures(
        model: &dyn Embed,
        pictures: &[Option<Vec<u8>>],
    ) -> Result<AiPrint, String> {
        let wanted: Vec<(usize, &[u8])> = pictures
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.as_deref().map(|p| (i, p)))
            .collect();
        let mut found: Vec<(usize, Vec<i8>)> = Vec::with_capacity(wanted.len());
        for batch in wanted.chunks(16) {
            let input: Vec<&[u8]> = batch.iter().map(|(_, p)| *p).collect();
            let out = model.embed(&input)?;
            if out.len() != input.len() {
                return Err("the AI model gave an unexpected answer".into());
            }
            for ((i, _), v) in batch.iter().zip(out) {
                found.push((*i, quantize(&v)));
            }
        }
        let dim = found.first().map(|(_, v)| v.len()).unwrap_or(0);
        if dim > u16::MAX as usize || found.iter().any(|(_, v)| v.len() != dim) {
            return Err("the AI model gave an unexpected answer".into());
        }
        let mut vecs = vec![0i8; pictures.len() * dim];
        for (i, v) in found {
            vecs[i * dim..(i + 1) * dim].copy_from_slice(&v);
        }
        Ok(AiPrint::new(model.tag(), dim as u16, vecs))
    }

    /// The vector of frame `i`, `None` for a frame without one.
    pub fn vector(&self, i: usize) -> Option<&[i8]> {
        let d = self.dim as usize;
        let v = self.vecs.get(i * d..(i + 1) * d)?;
        (d > 0 && v.iter().any(|x| *x != 0)).then_some(v)
    }

    /// Made by the same model?
    pub fn compatible(&self, other: &AiPrint) -> bool {
        self.tag == other.tag && self.dim == other.dim && self.dim > 0
    }

    /// How alike the two videos are on average (cosine of the mean frames).
    pub fn overall(&self, other: &AiPrint) -> f32 {
        self.mean.iter().zip(&other.mean).map(|(a, b)| a * b).sum()
    }
}

/// The picture the model is shown for a frame: inside the black bars,
/// scaled to `SIDE` x `SIDE` by averaging.
pub fn prepare(frame: &Frame) -> Vec<u8> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let luma = crate::videos::luma(frame);
    let (x0, y0, x1, y1) = crate::videos::content_box(&luma, w, h);
    let (bw, bh) = ((x1 - x0).max(1) as f32, (y1 - y0).max(1) as f32);
    let mut out = vec![0u8; SIDE * SIDE * 3];
    for oy in 0..SIDE {
        let fy0 = y0 as f32 + oy as f32 * bh / SIDE as f32;
        let fy1 = y0 as f32 + (oy + 1) as f32 * bh / SIDE as f32;
        for ox in 0..SIDE {
            let fx0 = x0 as f32 + ox as f32 * bw / SIDE as f32;
            let fx1 = x0 as f32 + (ox + 1) as f32 * bw / SIDE as f32;
            let mut sum = [0f32; 3];
            let mut weight = 0f32;
            for y in fy0.floor() as usize..(fy1.ceil() as usize).min(y1) {
                let wy = (fy1.min(y as f32 + 1.0) - fy0.max(y as f32)).max(0.0);
                for x in fx0.floor() as usize..(fx1.ceil() as usize).min(x1) {
                    let wx = (fx1.min(x as f32 + 1.0) - fx0.max(x as f32)).max(0.0);
                    let p = (y * w + x) * 3;
                    for c in 0..3 {
                        sum[c] += frame.rgb[p + c] as f32 * wx * wy;
                    }
                    weight += wx * wy;
                }
            }
            let d = (oy * SIDE + ox) * 3;
            for c in 0..3 {
                out[d + c] = if weight > 0.0 {
                    (sum[c] / weight).round().clamp(0.0, 255.0) as u8
                } else {
                    0
                };
            }
        }
    }
    out
}

// --------------------------------------------------------------------------------------
// The files
// --------------------------------------------------------------------------------------

/// One file AI matching needs.
#[derive(Clone, Copy, Debug)]
pub struct Part {
    /// File name in the AI folder.
    pub name: &'static str,
    /// Where it comes from.
    pub url: &'static str,
    /// When set, the file is this entry of the (zip) package at `url`; only
    /// that entry is downloaded, not the whole package.
    pub entry: Option<&'static str>,
    /// Bytes on disk, and bytes downloaded.
    pub size: u64,
    pub download: u64,
    pub sha256: &'static str,
}

/// The model, then the runtime.
pub const PARTS: [Part; 2] = [
    Part {
        name: "dinov2-small-int8.onnx",
        url: "https://huggingface.co/Xenova/dinov2-small/resolve/c2bb04a51fab207c420665f1946016107bffc701/onnx/model_quantized.onnx",
        entry: None,
        size: 24_451_943,
        download: 24_451_943,
        sha256: "3afdc8bc63b50558d6e5770f5b799bb82455c2311183a2de43803f343a29d917",
    },
    Part {
        name: "onnxruntime.dll",
        url: "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.22.0/microsoft.ml.onnxruntime.1.22.0.nupkg",
        entry: Some("runtimes/win-x64/native/onnxruntime.dll"),
        size: 12_418_080,
        download: 4_715_015,
        sha256: "579b636403983254346a5c1d80bd28f1519cd1e284cd204f8d4ff41f8d711559",
    },
];

/// Names this model in stored embeddings.
const MODEL_TAG: u32 = 0xD1_0002;

/// Bytes that are downloaded in all.
pub fn download_size() -> u64 {
    PARTS.iter().map(|p| p.download).sum()
}

/// Bytes the AI folder takes once everything is there.
pub fn installed_size() -> u64 {
    PARTS.iter().map(|p| p.size).sum()
}

/// `%LOCALAPPDATA%\TwinForge\ai`.
pub fn default_dir() -> PathBuf {
    crate::sys::app_dir().join("ai")
}

/// Are all files there (with the right size)?
pub fn installed(dir: &Path) -> bool {
    PARTS.iter().all(|p| {
        std::fs::metadata(dir.join(p.name))
            .map(|m| m.len() == p.size)
            .unwrap_or(false)
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of a file, in lower-case hex.
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(hex(&h.finalize()))
}

/// The location and sizes of one entry of a zip file, from its central
/// directory: (offset of the local header, compressed size, size, method).
pub fn find_zip_entry(directory: &[u8], name: &str) -> Option<(u64, u64, u64, u16)> {
    let mut p = 0usize;
    while p + 46 <= directory.len() {
        let at = |o: usize, n: usize| &directory[p + o..p + o + n];
        if at(0, 4) != b"PK\x01\x02" {
            return None;
        }
        let u16_at = |o: usize| u16::from_le_bytes([directory[p + o], directory[p + o + 1]]);
        let u32_at = |o: usize| u32::from_le_bytes(at(o, 4).try_into().unwrap_or([0; 4]));
        let method = u16_at(10);
        let (csize, size) = (u32_at(20) as u64, u32_at(24) as u64);
        let (nl, el, cl) = (
            u16_at(28) as usize,
            u16_at(30) as usize,
            u16_at(32) as usize,
        );
        let offset = u32_at(42) as u64;
        let entry = directory.get(p + 46..p + 46 + nl)?;
        if entry == name.as_bytes() {
            return Some((offset, csize, size, method));
        }
        p += 46 + nl + el + cl;
    }
    None
}

/// Where the central directory of a zip file is, from the file's last
/// bytes: (offset, size).
pub fn zip_directory(tail: &[u8]) -> Option<(u64, u64)> {
    let i = tail.windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let end = tail.get(i..i + 22)?;
    let size = u32::from_le_bytes(end[12..16].try_into().ok()?) as u64;
    let offset = u32::from_le_bytes(end[16..20].try_into().ok()?) as u64;
    Some((offset, size))
}

/// Download progress the window can show.
#[derive(Default)]
pub struct Fetch {
    pub done: AtomicU64,
    pub cancel: AtomicBool,
}

/// Downloads `url` (or a range of it); also returns the whole file's size.
fn fetch_all(
    url: &str,
    range: Option<&str>,
    fetch: &Fetch,
) -> Result<(Vec<u8>, Option<u64>), String> {
    let mut out = Vec::new();
    let answer = crate::net::get(url, range, &mut |piece| {
        out.extend_from_slice(piece);
        fetch.done.fetch_add(piece.len() as u64, Ordering::Relaxed);
        !fetch.cancel.load(Ordering::Relaxed)
    })?;
    if fetch.cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    match (answer.status, range) {
        (200, None) | (206, Some(_)) => Ok((out, answer.total)),
        (status, _) => Err(format!("the server answered {status} for {url}")),
    }
}

/// The bytes of one part, downloaded.
fn fetch_part(part: &Part, fetch: &Fetch) -> Result<Vec<u8>, String> {
    let Some(entry) = part.entry else {
        return Ok(fetch_all(part.url, None, fetch)?.0);
    };
    // Only the one file from the package: its directory first, then the entry.
    let unreadable = || "the runtime package could not be read".to_string();
    let start = fetch.done.load(Ordering::Relaxed);
    let (tail, total) = fetch_all(part.url, Some("bytes=-65536"), fetch)?;
    let total = total.ok_or_else(unreadable)?;
    let (cd_offset, cd_size) = zip_directory(&tail).ok_or_else(unreadable)?;
    let tail_start = total.saturating_sub(tail.len() as u64);
    let directory = if cd_offset >= tail_start {
        let from = (cd_offset - tail_start) as usize;
        tail.get(from..from + cd_size as usize)
            .ok_or_else(unreadable)?
            .to_vec()
    } else {
        let range = format!("bytes={}-{}", cd_offset, cd_offset + cd_size.max(1) - 1);
        fetch_all(part.url, Some(&range), fetch)?.0
    };
    let (offset, csize, size, method) = find_zip_entry(&directory, entry)
        .ok_or("the runtime package does not hold the expected file")?;
    if method != 8 || size != part.size {
        return Err("the runtime package is not the expected one".into());
    }
    // Progress counts the entry itself.
    fetch.done.store(start, Ordering::Relaxed);
    let range = format!("bytes={}-{}", offset, offset + 30 + 1024 + csize - 1);
    let (raw, _) = fetch_all(part.url, Some(&range), fetch)?;
    if raw.len() < 30 || !raw.starts_with(&[0x50, 0x4b, 3, 4]) {
        return Err(unreadable());
    }
    let nl = u16::from_le_bytes([raw[26], raw[27]]) as usize;
    let el = u16::from_le_bytes([raw[28], raw[29]]) as usize;
    let data = raw
        .get(30 + nl + el..30 + nl + el + csize as usize)
        .ok_or("the runtime package was cut short")?;
    miniz_oxide::inflate::decompress_to_vec_with_limit(data, size as usize)
        .map_err(|_| "the runtime package could not be unpacked".to_string())
}

/// Downloads every missing part into `dir`, checking each against its
/// SHA-256 before it is kept. Safe to call again after a failure.
pub fn install(dir: &Path, fetch: &Fetch) -> Result<(), String> {
    crate::sys::guard_write()?;
    std::fs::create_dir_all(dir).map_err(|e| format!("The AI folder could not be made: {e}"))?;
    for part in PARTS {
        let path = dir.join(part.name);
        if std::fs::metadata(&path)
            .map(|m| m.len() == part.size)
            .unwrap_or(false)
            && file_sha256(&path)
                .map(|h| h == part.sha256)
                .unwrap_or(false)
        {
            fetch.done.fetch_add(part.download, Ordering::Relaxed);
            continue;
        }
        let before = fetch.done.load(Ordering::Relaxed);
        let bytes = fetch_part(&part, fetch)?;
        if hex(&Sha256::digest(&bytes)) != part.sha256 {
            return Err(format!(
                "{} did not arrive as expected (its checksum is wrong); nothing was kept",
                part.name
            ));
        }
        let tmp = dir.join(format!("{}.part", part.name));
        let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(&bytes).map_err(|e| e.to_string())?;
        f.flush().map_err(|e| e.to_string())?;
        drop(f);
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        fetch.done.store(before + part.download, Ordering::Relaxed);
    }
    Ok(())
}

/// Deletes the AI folder.
pub fn remove(dir: &Path) -> Result<(), String> {
    crate::sys::guard_write()?;
    if dir.exists() {
        std::fs::remove_dir_all(dir).map_err(|e| {
            format!("The AI files could not be removed (they are in use until TwinForge is restarted): {e}")
        })?;
    }
    Ok(())
}

// --------------------------------------------------------------------------------------
// The model
// --------------------------------------------------------------------------------------

/// DINOv2-small through ONNX Runtime.
pub struct Onnx {
    session: Mutex<ort::session::Session>,
    output: String,
    /// The output is the whole token sequence: the first token is the
    /// picture's embedding.
    first_token: bool,
}

const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

impl Embed for Onnx {
    fn tag(&self) -> u32 {
        MODEL_TAG
    }

    fn embed(&self, pictures: &[&[u8]]) -> Result<Vec<Vec<f32>>, String> {
        let n = pictures.len();
        if n == 0 {
            return Ok(Vec::new());
        }
        let plane = SIDE * SIDE;
        let mut input = vec![0f32; n * 3 * plane];
        for (k, pic) in pictures.iter().enumerate() {
            if pic.len() != plane * 3 {
                return Err("a picture for the AI model has the wrong size".into());
            }
            for c in 0..3 {
                let base = (k * 3 + c) * plane;
                let (m, s) = (MEAN[c] * 255.0, STD[c] * 255.0);
                for p in 0..plane {
                    input[base + p] = (pic[p * 3 + c] as f32 - m) / s;
                }
            }
        }
        let tensor = ort::value::Tensor::from_array(([n, 3, SIDE, SIDE], input))
            .map_err(|e| format!("AI model: {e}"))?;
        let mut session = self
            .session
            .lock()
            .map_err(|_| "the AI model stopped working".to_string())?;
        let outputs = session
            .run(ort::inputs![tensor])
            .map_err(|e| format!("AI model: {e}"))?;
        let value = outputs
            .get(&self.output)
            .ok_or("the AI model gave no answer")?;
        let (shape, data) = value
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("AI model: {e}"))?;
        let dims: Vec<usize> = shape.iter().map(|d| (*d).max(0) as usize).collect();
        let (dim, stride) = match (self.first_token, dims.as_slice()) {
            (true, [_, tokens, d]) => (*d, tokens * d),
            (false, [_, d]) => (*d, *d),
            _ => return Err("the AI model gave an answer of an unexpected shape".into()),
        };
        if dim == 0 || data.len() < n * stride {
            return Err("the AI model gave an answer of an unexpected shape".into());
        }
        Ok((0..n)
            .map(|k| data[k * stride..k * stride + dim].to_vec())
            .collect())
    }
}

static LOADED: Mutex<Option<(PathBuf, Arc<Onnx>)>> = Mutex::new(None);

/// The model from `dir`, loaded once per run of TwinForge.
pub fn load(dir: &Path) -> Result<Arc<dyn Embed>, String> {
    let mut slot = LOADED
        .lock()
        .map_err(|_| "the AI model could not be loaded".to_string())?;
    if let Some((d, m)) = slot.as_ref() {
        if d == dir {
            return Ok(m.clone());
        }
    }
    if !installed(dir) {
        return Err(
            "AI matching is on, but its files are not downloaded (Settings → Videos)".into(),
        );
    }
    let model = std::panic::catch_unwind(|| open(dir))
        .unwrap_or_else(|_| Err("the AI runtime could not be started".into()))?;
    let model = Arc::new(model);
    *slot = Some((dir.to_path_buf(), model.clone()));
    Ok(model)
}

fn open(dir: &Path) -> Result<Onnx, String> {
    let fail = |e: &dyn std::fmt::Display| format!("the AI model could not be loaded: {e}");
    let env = ort::init_from(dir.join("onnxruntime.dll"))
        .map_err(|e| fail(&e))?
        .with_name("TwinForge")
        .with_telemetry(false)
        .build()
        .map_err(|e| fail(&e))?;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    let session = ort::session::Session::builder(&env)
        .map_err(|e| fail(&e))?
        .with_intra_threads(threads)
        .map_err(|e| fail(&e))?
        .commit_from_file(dir.join(PARTS[0].name))
        .map_err(|e| fail(&e))?;
    let names: Vec<String> = session
        .outputs()
        .iter()
        .map(|o| o.name().to_string())
        .collect();
    let (output, first_token) = if names.iter().any(|n| n == "pooler_output") {
        ("pooler_output".to_string(), false)
    } else {
        (
            names.first().cloned().ok_or("the AI model has no output")?,
            true,
        )
    };
    Ok(Onnx {
        session: Mutex::new(session),
        output,
        first_token,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A stand-in model: the embedding is a coarse colour layout of the
    /// picture, so different pictures differ and a colour grade or a logo
    /// changes it only a little.
    pub struct Mock;

    impl Embed for Mock {
        fn tag(&self) -> u32 {
            7
        }
        fn embed(&self, pictures: &[&[u8]]) -> Result<Vec<Vec<f32>>, String> {
            Ok(pictures
                .iter()
                .map(|p| {
                    let cell = SIDE / 4;
                    let mut v = vec![0f32; 48];
                    for y in 0..SIDE {
                        for x in 0..SIDE {
                            let i = ((y / cell) * 4 + x / cell) * 3;
                            for c in 0..3 {
                                v[i + c] += p[(y * SIDE + x) * 3 + c] as f32;
                            }
                        }
                    }
                    // Each colour on its own scale, so that a colour grade
                    // changes little (as for a real model).
                    for c in 0..3 {
                        let ch: Vec<f32> = (0..16).map(|k| v[k * 3 + c]).collect();
                        let mean = ch.iter().sum::<f32>() / 16.0;
                        let sd = (ch.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / 16.0)
                            .sqrt()
                            .max(1.0);
                        for k in 0..16 {
                            v[k * 3 + c] = (v[k * 3 + c] - mean) / sd;
                        }
                    }
                    v
                })
                .collect())
        }
    }

    #[test]
    fn vectors_and_prints() {
        let q = quantize(&[3.0, 4.0]);
        assert_eq!(q, vec![76, 102]);
        assert!((cosine(&q, &q) - 1.0).abs() < 1e-3);
        assert_eq!(cosine(&q, &[0, 0]), 0.0);
        assert_eq!(quantize(&[0.0, 0.0]), vec![0, 0]);
        assert!(cosine(&quantize(&[1.0, 0.0]), &quantize(&[0.0, 1.0])).abs() < 1e-6);

        let a = vec![0u8; SIDE * SIDE * 3];
        let mut b = a.clone();
        for (i, x) in b.iter_mut().enumerate() {
            *x = (i % 251) as u8;
        }
        let print = AiPrint::from_pictures(&Mock, &[Some(b.clone()), None, Some(b)]).unwrap();
        assert_eq!((print.tag, print.dim, print.vecs.len()), (7, 48, 3 * 48));
        assert!(print.vector(1).is_none() && print.vector(0).is_some());
        assert!(print.vector(3).is_none());
        assert!((print.overall(&print) - 1.0).abs() < 1e-3);
        assert_eq!(AiPrint::new(7, 48, print.vecs.clone()), print);
        assert!(print.compatible(&print));
        assert!(!print.compatible(&AiPrint::new(8, 48, print.vecs.clone())));
    }

    #[test]
    fn preparing_a_frame_cuts_the_bars() {
        // 64 x 64, black bars of 16 rows above and below a red picture.
        let mut rgb = vec![0u8; 64 * 64 * 3];
        for y in 16..48 {
            for x in 0..64 {
                let d = (y * 64 + x) * 3;
                rgb[d..d + 3].copy_from_slice(&[200, 40, (x * 3) as u8]);
            }
        }
        let p = prepare(&Frame {
            width: 64,
            height: 64,
            rgb,
            time_ms: 0,
        });
        assert_eq!(p.len(), SIDE * SIDE * 3);
        // No black left at the top or bottom.
        assert!(p[..SIDE * 3].chunks(3).all(|px| px[0] > 150));
        assert!(p[p.len() - SIDE * 3..].chunks(3).all(|px| px[0] > 150));
    }

    #[test]
    fn zip_directory_and_entries() {
        // A tiny zip made by hand: one stored entry "a/b.txt".
        let name = b"a/b.txt";
        let data = b"hello";
        let mut zip = Vec::new();
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&[20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(data);
        let cd_start = zip.len();
        zip.extend_from_slice(b"PK\x01\x02");
        zip.extend_from_slice(&[20, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(data.len() as u32 + 1).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(name);
        let cd_size = zip.len() - cd_start;
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
        zip.extend_from_slice(&(cd_size as u32).to_le_bytes());
        zip.extend_from_slice(&(cd_start as u32).to_le_bytes());
        zip.extend_from_slice(&[0, 0]);
        let (off, size) = zip_directory(&zip).unwrap();
        assert_eq!((off, size), (cd_start as u64, cd_size as u64));
        let dir = &zip[off as usize..(off + size) as usize];
        assert_eq!(find_zip_entry(dir, "a/b.txt"), Some((0, 5, 6, 8)));
        assert_eq!(find_zip_entry(dir, "a/c.txt"), None);
        assert!(zip_directory(b"no zip here").is_none());
    }

    #[test]
    fn nothing_is_installed_in_an_empty_folder() {
        let dir = std::env::temp_dir().join(format!("twinforge-ai-{}", std::process::id()));
        assert!(!installed(&dir));
        match load(&dir) {
            Err(e) => assert!(e.contains("not downloaded"), "{e}"),
            Ok(_) => panic!("loaded from an empty folder"),
        }
        assert!(download_size() < installed_size());
        assert!(download_size() < 40_000_000);
    }

    /// Calibration on the photos that come with Windows, on request.
    #[test]
    #[ignore]
    fn live_photos() {
        let Some(dir) = std::env::var_os("TWINFORGE_AI_DIR").map(PathBuf::from) else {
            return;
        };
        let model = load(&dir).unwrap();
        let mut files: Vec<PathBuf> = Vec::new();
        for sub in [
            "Screen",
            "Wallpaper/Spotlight",
            "Wallpaper/ThemeA",
            "Wallpaper/ThemeB",
            "Wallpaper/ThemeC",
            "Wallpaper/ThemeD",
            "Wallpaper/Windows",
        ] {
            if let Ok(rd) = std::fs::read_dir(PathBuf::from("C:/Windows/Web").join(sub)) {
                files.extend(
                    rd.flatten()
                        .map(|e| e.path())
                        .filter(|p| crate::util::extension(p) == "jpg"),
                );
            }
        }
        let shrink = |img: &image::RgbImage, crop: f32| {
            let (w, h) = img.dimensions();
            let (x0, y0) = ((w as f32 * crop) as u32, (h as f32 * crop) as u32);
            let sub = image::imageops::crop_imm(img, x0, y0, w - 2 * x0, h - 2 * y0).to_image();
            image::imageops::resize(
                &sub,
                SIDE as u32,
                SIDE as u32,
                image::imageops::FilterType::Triangle,
            )
        };
        let mut plain = Vec::new();
        let mut edited = Vec::new();
        for f in &files {
            let img = image::open(f).unwrap().to_rgb8();
            plain.push(shrink(&img, 0.0).into_raw());
            let mut e = shrink(&img, 0.12);
            for (x, y, px) in e.enumerate_pixels_mut() {
                px.0 = [
                    (px.0[0] as f32 * 0.75 + 50.0) as u8,
                    (px.0[1] as f32 * 0.9 + 10.0) as u8,
                    (px.0[2] as f32 * 0.6) as u8,
                ];
                if x > 168 && y < 45 {
                    px.0 = [250, 250, 250];
                }
            }
            edited.push(e.into_raw());
        }
        fn refs(v: &[Vec<u8>]) -> Vec<&[u8]> {
            v.iter().map(|x| x.as_slice()).collect()
        }
        let a: Vec<Vec<i8>> = model
            .embed(&refs(&plain))
            .unwrap()
            .iter()
            .map(|v| quantize(v))
            .collect();
        let b: Vec<Vec<i8>> = model
            .embed(&refs(&edited))
            .unwrap()
            .iter()
            .map(|v| quantize(v))
            .collect();
        let mut same: Vec<f32> = (0..a.len()).map(|i| cosine(&a[i], &b[i])).collect();
        let mut other = Vec::new();
        for i in 0..a.len() {
            for j in i + 1..a.len() {
                other.push(cosine(&a[i], &a[j]));
            }
        }
        same.sort_by(|x, y| x.total_cmp(y));
        other.sort_by(|x, y| y.total_cmp(x));
        println!(
            "{} photos; re-edits lowest {:?}",
            files.len(),
            &same[..same.len().min(8)]
        );
        println!(
            "different photos highest {:?}",
            &other[..other.len().min(12)]
        );
        let q = |v: &[f32], f: f32| v[((v.len() - 1) as f32 * f) as usize];
        println!(
            "re-edits median {:.3}; different: 5% {:.3}, 10% {:.3}, median {:.3}",
            q(&same, 0.5),
            q(&other, 0.05),
            q(&other, 0.10),
            q(&other, 0.5)
        );
        for (i, f) in files.iter().enumerate() {
            let best = (0..a.len())
                .filter(|&j| j != i)
                .map(|j| (cosine(&a[i], &a[j]), j))
                .max_by(|x, y| x.0.total_cmp(&y.0))
                .unwrap();
            println!(
                "{} ~ {} {:.3}; edit {:.3}",
                crate::util::file_name(f),
                crate::util::file_name(&files[best.1]),
                best.0,
                cosine(&a[i], &b[i])
            );
        }
    }

    /// The real download and model, on request:
    /// `set TWINFORGE_AI_DIR=D:\somewhere` then
    /// `cargo test --lib ai::tests::live -- --ignored --nocapture`.
    /// Downloads into that folder when the files are not there yet.
    #[test]
    #[ignore]
    fn live() {
        let Some(dir) = std::env::var_os("TWINFORGE_AI_DIR").map(PathBuf::from) else {
            println!("TWINFORGE_AI_DIR is not set; skipped");
            return;
        };
        if !installed(&dir) {
            let fetch = Fetch::default();
            install(&dir, &fetch).unwrap();
            println!("downloaded {} bytes", fetch.done.load(Ordering::Relaxed));
        }
        for p in PARTS {
            assert_eq!(file_sha256(&dir.join(p.name)).unwrap(), p.sha256);
        }
        let model = load(&dir).unwrap();
        let pic = |seed: u32| {
            let img = crate::selftest::picture(seed, SIDE as u32, SIDE as u32);
            img.into_raw()
        };
        let (a, b) = (pic(1), pic(2));
        // The same picture, darker and with a white box in a corner.
        let mut graded: Vec<u8> = a.iter().map(|v| (*v as f32 * 0.7 + 20.0) as u8).collect();
        for y in 10..50 {
            for x in 10..80 {
                let d = (y * SIDE + x) * 3;
                graded[d..d + 3].copy_from_slice(&[255, 255, 255]);
            }
        }
        let started = std::time::Instant::now();
        let out = model.embed(&[&a, &graded, &b]).unwrap();
        println!(
            "3 pictures in {:?}, {} values each",
            started.elapsed(),
            out[0].len()
        );
        let q: Vec<Vec<i8>> = out.iter().map(|v| quantize(v)).collect();
        let (same, other) = (cosine(&q[0], &q[1]), cosine(&q[0], &q[2]));
        println!("graded copy {same:.3}, other picture {other:.3}");
        assert!(same > other);
    }
}
