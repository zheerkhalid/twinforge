//! Similar videos: the same film at another size, quality or format,
//! mirrored, or cut shorter.
//!
//! How it works, in short:
//!
//! 1. **Frames.** From every video up to 48 frames are taken, evenly spread
//!    (one per second for videos shorter than 48 seconds). Windows Media
//!    Foundation decodes them and scales them to 256 x 256 (see [`crate::mf`]);
//!    for types Windows cannot open, an `ffmpeg.exe` that is already on the PC
//!    can do it instead ([`crate::ffmpeg`]).
//! 2. **Fingerprints.** Black bars are cut off, the frame is reduced to the
//!    same 32 x 32 grey matrix as pictures and gets a 64-bit perceptual hash
//!    ([`crate::phash`]), plus the hash of its mirror image. Black, white and
//!    one-colour frames (fades, title cards) carry no information and are
//!    left out of every comparison. Fingerprints are cached, so a second scan
//!    only reads new or changed videos.
//! 3. **Lining up.** Two videos are compared at the moments that should show
//!    the same picture. Where the shorter one starts inside the longer one is
//!    found by letting every pair of matching frames "vote" for a time shift;
//!    the best shifts are scored over all frames.
//! 4. **Checking cuts.** When the frames of a long video are too far apart to
//!    line up exactly with a shorter cut, the longer video is read again
//!    around the best shift, frame by frame, and the shorter video is checked
//!    against it at exactly the right moments.
//! 5. **Groups.** Like pictures, without chaining: videos are visited longest
//!    and sharpest first; each joins the best matching group leader.

use crate::ai;
use crate::ffmpeg;
use crate::mf::{self, Frame, VideoInfo};
use crate::model::{
    Detail, FileEntry, Finder, Group, Item, Progress, ScanConfig, ScanResult, Thumb,
};
use crate::phash::{self, Gray};
use crate::sys::Guard;
use crate::util::{extension, norm_path};
use crate::walk::{self, WalkOptions};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// File types that are read as videos.
pub const EXTENSIONS: [&str; 24] = [
    "mp4", "m4v", "mov", "qt", "wmv", "asf", "avi", "mkv", "webm", "mpg", "mpeg", "mpe", "m2v",
    "ts", "mts", "m2ts", "3gp", "3g2", "flv", "f4v", "ogv", "vob", "divx", "mxf",
];

pub fn is_video(path: &Path) -> bool {
    EXTENSIONS.contains(&extension(path).as_str())
}

const MAX_ERRORS: usize = 200;
/// Frames taken from one video.
pub const MAX_FRAMES: u64 = 48;
/// Frames are decoded at this size (a square: the shape is ignored, as for
/// pictures). Windows scales with few taps, so the frame is taken well above
/// the 32 x 32 of the fingerprint and averaged down here, which keeps fine
/// detail from turning into noise.
const GRID: u32 = 256;
/// Below this brightness spread a frame counts as blank.
const BLANK_SPREAD: f32 = 6.0;
/// How many pairs at most get the slower exact check.
const MAX_CHECKS: usize = 3000;

// --------------------------------------------------------------------------------------
// Reading frames
// --------------------------------------------------------------------------------------

/// Where the frames of one video come from.
pub enum Source {
    Windows(mf::Reader),
    Ffmpeg {
        exe: PathBuf,
        path: PathBuf,
        info: VideoInfo,
        size: (u32, u32),
    },
}

/// The size frames are wanted at.
#[derive(Clone, Copy, Debug)]
pub enum Size {
    /// Exactly this size (fingerprints).
    Exact(u32, u32),
    /// Keep the shape and fit this square (previews).
    Fit(u32),
}

impl Source {
    /// Opens a video with Windows, or with FFmpeg when Windows cannot read
    /// it and `ffmpeg` is given.
    pub fn open(path: &Path, size: Size, ffmpeg: Option<&Path>) -> Result<Source, String> {
        let (side, exact) = match size {
            Size::Exact(w, h) => (w.max(h), Some((w, h))),
            Size::Fit(s) => (s, None),
        };
        let windows = mf::Reader::open(path, side, exact).and_then(|mut r| {
            // Some files open but cannot be decoded: try one frame now.
            let middle = r.info.duration_ms / 2;
            match r.frame_at(middle)? {
                Some(_) => Ok(r),
                None => Err("Windows could not decode any frame of this video".to_string()),
            }
        });
        match (windows, ffmpeg) {
            (Ok(r), _) => Ok(Source::Windows(r)),
            (Err(e), None) => Err(e),
            (Err(e), Some(exe)) => {
                let info = ffmpeg::probe(exe, path).map_err(|f| format!("{e}; {f}"))?;
                let size = match size {
                    Size::Exact(w, h) => (w, h),
                    Size::Fit(s) => {
                        let (w, h) = crate::wic::fit(info.width, info.height, s);
                        ((w + 1) & !1, (h + 1) & !1)
                    }
                };
                Ok(Source::Ffmpeg {
                    exe: exe.to_path_buf(),
                    path: path.to_path_buf(),
                    info,
                    size,
                })
            }
        }
    }

    pub fn info(&self) -> &VideoInfo {
        match self {
            Source::Windows(r) => &r.info,
            Source::Ffmpeg { info, .. } => info,
        }
    }

    pub fn by_ffmpeg(&self) -> bool {
        matches!(self, Source::Ffmpeg { .. })
    }

    /// Up to `count` frames in a row, the first at (or just after) `ms`.
    /// Copies of a video in other containers can be a frame or two apart at
    /// "the same" moment; the frames that follow let comparisons allow for
    /// that.
    pub fn frames_from(
        &mut self,
        ms: u64,
        count: u32,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<Frame>, String> {
        match self {
            Source::Windows(r) => {
                let mut out = Vec::new();
                if let Some(f) = r.frame_at_until(ms, stop)? {
                    out.push(f);
                    while (out.len() as u32) < count {
                        match r.next_frame()? {
                            Some(f) => out.push(f),
                            None => break,
                        }
                    }
                }
                Ok(out)
            }
            Source::Ffmpeg {
                exe,
                path,
                size,
                info,
            } => {
                let ms = ms.min(info.duration_ms.saturating_sub(50));
                ffmpeg::frames_at(exe, path, ms, count, size.0, size.1, stop)
            }
        }
    }

    /// The frame at (or just after) `ms`.
    pub fn frame_at(&mut self, ms: u64) -> Result<Option<Frame>, String> {
        match self {
            Source::Windows(r) => r.frame_at(ms),
            Source::Ffmpeg {
                exe,
                path,
                size,
                info,
            } => {
                let ms = ms.min(info.duration_ms.saturating_sub(50));
                ffmpeg::frame_at(exe, path, ms, size.0, size.1)
            }
        }
    }

    /// Frames every `step_ms` between two moments.
    pub fn frames_between(
        &mut self,
        from_ms: u64,
        to_ms: u64,
        step_ms: u64,
        progress: &Progress,
    ) -> Result<Vec<Frame>, String> {
        match self {
            Source::Windows(r) => {
                let mut out: Vec<Frame> = Vec::new();
                let mut t = from_ms;
                while t <= to_ms && !progress.cancelled() {
                    match r.frame_at_until(t, &|| progress.cancelled())? {
                        Some(f) => {
                            // Low frame rates hand back the same frame twice.
                            if out.last().map(|l| l.time_ms) != Some(f.time_ms) {
                                out.push(f);
                            }
                        }
                        None => break,
                    }
                    t += step_ms;
                }
                Ok(out)
            }
            Source::Ffmpeg {
                exe, path, size, ..
            } => {
                ffmpeg::frames_between(exe, path, from_ms, to_ms, step_ms, size.0, size.1, &|| {
                    progress.cancelled()
                })
            }
        }
    }
}

// --------------------------------------------------------------------------------------
// Fingerprints
// --------------------------------------------------------------------------------------

/// The fingerprint of one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSig {
    /// Where in the video the frame is.
    pub time_ms: u32,
    pub hash: u64,
    /// Hash of the frame mirrored left to right.
    pub mirror: u64,
    /// Black, white or one colour: left out of comparisons.
    pub blank: bool,
    /// Hashes of the next two frames (the frame's own hash when there is
    /// none, or when it is blank). Two copies of a video in different
    /// containers often land a frame or two apart at "the same" moment, which
    /// matters in fast scenes; comparing with the neighbours allows for that.
    pub near: [u64; NEAR],
    pub near_mirror: [u64; NEAR],
}

/// How many following frames are kept next to each sampled frame.
pub const NEAR: usize = 2;

impl FrameSig {
    /// The frame's hash and its neighbours' (mirrored when asked).
    fn hashes(&self, mirror: bool) -> [u64; NEAR + 1] {
        if mirror {
            [self.mirror, self.near_mirror[0], self.near_mirror[1]]
        } else {
            [self.hash, self.near[0], self.near[1]]
        }
    }
}

/// Differing bits between two sampled moments: the closest pair among the
/// frames and their neighbours, so that copies a frame or two apart still
/// line up. `a` is taken mirrored when asked.
pub fn distance(a: &FrameSig, b: &FrameSig, mirror: bool) -> u32 {
    let (ha, hb) = (a.hashes(mirror), b.hashes(false));
    // Each offset from two frames early to two frames late once.
    let d = |x: u64, y: u64| (x ^ y).count_ones();
    d(ha[0], hb[0])
        .min(d(ha[0], hb[1]))
        .min(d(ha[0], hb[2]))
        .min(d(ha[1], hb[0]))
        .min(d(ha[2], hb[0]))
}

/// Everything the comparison needs to know about one video.
#[derive(Clone, Debug, PartialEq)]
pub struct Fingerprint {
    pub info: VideoInfo,
    /// In time order.
    pub frames: Vec<FrameSig>,
    /// What the optional AI model saw in each frame (see [`crate::ai`]).
    pub ai: Option<ai::AiPrint>,
}

impl Fingerprint {
    fn informative(&self) -> usize {
        self.frames.iter().filter(|f| !f.blank).count()
    }

    /// Time between two frames, in milliseconds.
    fn step_ms(&self) -> u64 {
        step_for(self.info.duration_ms)
    }
}

fn step_for(duration_ms: u64) -> u64 {
    (duration_ms / MAX_FRAMES).max(1000)
}

/// The moments frames are taken at: evenly spread, never the very first or
/// last frame (those are often black).
pub fn sample_times(duration_ms: u64) -> Vec<u64> {
    if duration_ms == 0 {
        return vec![0];
    }
    if duration_ms < 1000 {
        return vec![duration_ms / 2];
    }
    let step = step_for(duration_ms);
    (0..MAX_FRAMES)
        .map(|i| step / 2 + i * step)
        .take_while(|t| *t < duration_ms)
        .collect()
}

/// Brightness of each pixel of a frame.
pub(crate) fn luma(frame: &Frame) -> Vec<f32> {
    frame
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .map(|p| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32)
        .collect()
}

/// The part of the frame inside black bars (letterbox / pillarbox):
/// `(x0, y0, x1, y1)`, end exclusive.
pub fn content_box(px: &[f32], w: usize, h: usize) -> (usize, usize, usize, usize) {
    let dark_row = |y: usize| {
        let row = &px[y * w..(y + 1) * w];
        row.iter().all(|v| *v < 40.0) && row.iter().sum::<f32>() / (w as f32) < 22.0
    };
    let dark_col = |x: usize, y0: usize, y1: usize| {
        let col: Vec<f32> = (y0..y1).map(|y| px[y * w + x]).collect();
        col.iter().all(|v| *v < 40.0) && col.iter().sum::<f32>() / (col.len().max(1) as f32) < 22.0
    };
    let (mut y0, mut y1) = (0, h);
    while y0 < h && dark_row(y0) {
        y0 += 1;
    }
    while y1 > y0 && dark_row(y1 - 1) {
        y1 -= 1;
    }
    if (y1 - y0) * 3 < h {
        return (0, 0, w, h); // a dark frame, not bars
    }
    let (mut x0, mut x1) = (0, w);
    while x0 < w && dark_col(x0, y0, y1) {
        x0 += 1;
    }
    while x1 > x0 && dark_col(x1 - 1, y0, y1) {
        x1 -= 1;
    }
    if (x1 - x0) * 3 < w {
        return (0, y0, w, y1);
    }
    (x0, y0, x1, y1)
}

/// Scales a box of the frame to the 32 x 32 grey matrix by averaging.
fn shrink_box(px: &[f32], w: usize, b: (usize, usize, usize, usize)) -> Vec<f32> {
    let n = phash::SIDE;
    let (bx, by) = ((b.2 - b.0) as f32, (b.3 - b.1) as f32);
    let mut out = vec![0.0f32; n * n];
    for oy in 0..n {
        let (y0, y1) = (
            b.1 as f32 + oy as f32 * by / n as f32,
            b.1 as f32 + (oy + 1) as f32 * by / n as f32,
        );
        for ox in 0..n {
            let (x0, x1) = (
                b.0 as f32 + ox as f32 * bx / n as f32,
                b.0 as f32 + (ox + 1) as f32 * bx / n as f32,
            );
            let (mut sum, mut weight) = (0.0f32, 0.0f32);
            for y in y0.floor() as usize..(y1.ceil() as usize).min(b.3) {
                let wy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).max(0.0);
                for x in x0.floor() as usize..(x1.ceil() as usize).min(b.2) {
                    let wx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).max(0.0);
                    sum += px[y * w + x] * wx * wy;
                    weight += wx * wy;
                }
            }
            out[oy * n + ox] = if weight > 0.0 { sum / weight } else { 0.0 };
        }
    }
    out
}

/// The fingerprint of one decoded frame.
pub fn frame_sig(frame: &Frame) -> FrameSig {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let px = luma(frame);
    let b = content_box(&px, w, h);
    let gray = Gray::from_values(shrink_box(&px, w, b));
    let (hash, mirror) = (
        phash::perceptual(&gray),
        phash::perceptual(&gray.oriented(0, true)),
    );
    FrameSig {
        time_ms: frame.time_ms.min(u32::MAX as u64) as u32,
        hash,
        mirror,
        blank: gray.spread() < BLANK_SPREAD,
        near: [hash; NEAR],
        near_mirror: [mirror; NEAR],
    }
}

/// The fingerprint of a frame and the frames right after it.
pub fn run_sig(frames: &[Frame]) -> Option<FrameSig> {
    let mut sig = frame_sig(frames.first()?);
    for (k, f) in frames.iter().skip(1).take(NEAR).enumerate() {
        let next = frame_sig(f);
        if !next.blank {
            sig.near[k] = next.hash;
            sig.near_mirror[k] = next.mirror;
        }
    }
    Some(sig)
}

/// The frame rate seen in the frame times, when the container reports a
/// clearly wrong one (Matroska files often say half the real rate).
/// `gaps` are the times between neighbouring frames, in milliseconds.
fn measured_fps(reported_x100: u32, gaps: &mut [u32]) -> u32 {
    if gaps.len() < 4 {
        return reported_x100;
    }
    gaps.sort_unstable();
    let mid = &gaps[gaps.len() / 4..gaps.len() - gaps.len() / 4];
    let mean = mid.iter().sum::<u32>() as f64 / mid.len().max(1) as f64;
    if mean < 1.0 {
        return reported_x100;
    }
    let seen = 100_000.0 / mean;
    // Snap to the usual rates; the times are only known to the millisecond.
    let usual = [
        1198.8, 1200.0, 1500.0, 2397.6, 2400.0, 2500.0, 2997.0, 3000.0, 4800.0, 5000.0, 5994.0,
        6000.0, 10000.0, 11988.0, 12000.0,
    ];
    let snapped = usual
        .iter()
        .copied()
        .min_by(|x, y| (x - seen).abs().total_cmp(&(y - seen).abs()))
        .filter(|u| (u - seen).abs() <= seen * 0.02)
        .unwrap_or(seen);
    let off = reported_x100 == 0 || (reported_x100 as f64 - snapped).abs() > snapped * 0.05;
    if off {
        snapped.round() as u32
    } else {
        reported_x100
    }
}

/// Frames are decoded at this size for fingerprints.
pub const GRID_SIZE: Size = Size::Exact(GRID, GRID);

/// Longest time one video may take to read (a damaged file, or a key frame
/// only every few minutes); it is then reported and skipped.
pub const FILE_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(180);

/// Reads a video and takes its fingerprint (and what the AI model sees in
/// it, when `model` is given).
pub fn fingerprint(
    path: &Path,
    ffmpeg: Option<&Path>,
    model: Option<&dyn ai::Embed>,
    progress: &Progress,
) -> Result<Fingerprint, String> {
    let mut source = Source::open(path, Size::Exact(GRID, GRID), ffmpeg)?;
    fingerprint_from(&mut source, model, progress)
}

/// The fingerprint from an open video.
pub fn fingerprint_from(
    source: &mut Source,
    model: Option<&dyn ai::Embed>,
    progress: &Progress,
) -> Result<Fingerprint, String> {
    let mut info = source.info().clone();
    if info.duration_ms == 0 {
        return Err("the length of this video is unknown".into());
    }
    let started = std::time::Instant::now();
    let stop = || progress.cancelled() || started.elapsed() > FILE_TIME_LIMIT;
    let mut frames: Vec<FrameSig> = Vec::new();
    let mut pictures: Vec<Option<Vec<u8>>> = Vec::new();
    let mut gaps: Vec<u32> = Vec::new();
    for t in sample_times(info.duration_ms) {
        let run = match source.frames_from(t, NEAR as u32 + 1, &stop) {
            Ok(run) => run,
            Err(_) if progress.cancelled() => return Err("cancelled".into()),
            Err(e) if e == mf::STOPPED => {
                return Err(format!(
                    "reading this video took more than {} minutes; it was skipped",
                    FILE_TIME_LIMIT.as_secs() / 60
                ))
            }
            Err(e) => return Err(e),
        };
        if !source.by_ffmpeg() {
            for w in run.windows(2) {
                if w[1].time_ms > w[0].time_ms {
                    gaps.push((w[1].time_ms - w[0].time_ms) as u32);
                }
            }
        }
        let Some(sig) = run_sig(&run) else { continue };
        // Never the same frame twice (very short or very slow videos).
        if frames.last().map(|l| l.time_ms) != Some(sig.time_ms) {
            if model.is_some() {
                pictures.push((!sig.blank).then(|| ai::prepare(&run[0])));
            }
            frames.push(sig);
        }
    }
    if frames.is_empty() {
        return Err("no frame of this video could be decoded".into());
    }
    if !source.by_ffmpeg() {
        info.fps_x100 = measured_fps(info.fps_x100, &mut gaps);
    }
    let ai = match model {
        Some(m) => Some(ai::AiPrint::from_pictures(m, &pictures)?),
        None => None,
    };
    Ok(Fingerprint { info, frames, ai })
}

// --------------------------------------------------------------------------------------
// Comparing two videos
// --------------------------------------------------------------------------------------

/// How two videos match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    /// 0..=100.
    pub similarity: u8,
    /// One of the two is mirrored.
    pub mirrored: bool,
    /// Where the shorter video (the first one given) starts inside the longer.
    pub offset_ms: i64,
    /// Found by the AI model (the frame hashes alone did not match).
    pub ai: bool,
}

/// What the quick comparison concluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Same(Match),
    /// Promising, but the frames of the longer video are too far apart to be
    /// sure: read it again around this shift.
    Check(Match),
    Different,
}

/// The comparison settings.
#[derive(Clone, Copy, Debug)]
pub struct Rules {
    pub similarity: u8,
    /// Percent the lengths may differ; 100 = also shorter cuts.
    pub length_tolerance: u8,
    pub mirrored: bool,
    /// Also compare what the AI model saw (when both videos have it).
    pub ai: bool,
}

impl Rules {
    pub fn from(cfg: &ScanConfig) -> Rules {
        Rules {
            similarity: cfg.video_similarity.clamp(50, 100),
            length_tolerance: cfg.video_length_tolerance.min(100),
            mirrored: cfg.video_mirrored,
            ai: cfg.video_ai,
        }
    }

    /// Could videos of these lengths match at all? `short <= long`.
    pub fn lengths_fit(&self, short_ms: u64, long_ms: u64) -> bool {
        if short_ms < 1000 && long_ms > 3000 {
            return false;
        }
        if self.length_tolerance >= 100 {
            return true;
        }
        let allowed = (long_ms * self.length_tolerance as u64 / 100).max(1500);
        long_ms - short_ms <= allowed
    }
}

/// Similarity from a list of differing-bit counts: the worst fifth (scene
/// changes, a frame or two of difference) is left out.
fn similarity_of(distances: &mut [u32]) -> u8 {
    if distances.is_empty() {
        return 0;
    }
    distances.sort_unstable();
    let keep = (distances.len() * 4).div_ceil(5).max(1);
    let mean = distances[..keep].iter().sum::<u32>() as f32 / keep as f32;
    phash::similarity(mean.round() as u32)
}

/// Compares `a` (the shorter) with `b` with `a` starting `shift` ms into
/// `b`: the similarity and how many frames could be compared.
fn score(a: &Fingerprint, b: &Fingerprint, shift: i64, mirror: bool) -> (u8, usize) {
    let tolerance = (b.step_ms() / 2 + 250) as i64;
    let mut distances: Vec<u32> = Vec::with_capacity(a.frames.len());
    for fa in a.frames.iter().filter(|f| !f.blank) {
        let target = fa.time_ms as i64 + shift;
        // Nearest frame of b.
        let at = b.frames.partition_point(|f| (f.time_ms as i64) < target);
        let mut best: Option<&FrameSig> = None;
        for k in [at.wrapping_sub(1), at] {
            if let Some(fb) = b.frames.get(k) {
                let gap = (fb.time_ms as i64 - target).abs();
                if gap <= tolerance
                    && best
                        .map(|x| gap < (x.time_ms as i64 - target).abs())
                        .unwrap_or(true)
                {
                    best = Some(fb);
                }
            }
        }
        if let Some(fb) = best.filter(|f| !f.blank) {
            distances.push(distance(fa, fb, mirror));
        }
    }
    let n = distances.len();
    (similarity_of(&mut distances), n)
}

/// Enough frames were compared to say anything.
fn enough(compared: usize, informative: usize) -> bool {
    compared >= informative.min(3) && compared * 2 >= informative && compared > 0
}

/// Quick comparison of two fingerprints from the cache. `a` must be the
/// shorter (or equally long) video. The frame hashes decide first; when they
/// do not find a match and AI matching is on, the model's view decides.
pub fn compare(a: &Fingerprint, b: &Fingerprint, rules: &Rules) -> Verdict {
    let verdict = compare_hashes(a, b, rules);
    if matches!(verdict, Verdict::Same(_)) || !rules.ai {
        return verdict;
    }
    match compare_ai(a, b) {
        Some(m) => Verdict::Same(m),
        None => verdict,
    }
}

/// The AI similarity of `a` starting `shift` ms into `b`: the average cosine
/// of the best 80% of the lined-up frames, and how many were compared.
fn score_ai(
    a: &Fingerprint,
    b: &Fingerprint,
    pa: &ai::AiPrint,
    pb: &ai::AiPrint,
    shift: i64,
) -> (f32, usize) {
    // The model sees the content of a scene, which changes slowly: frames
    // a little further apart still compare.
    let tolerance = (b.step_ms() / 2 + 500) as i64;
    let mut sims: Vec<f32> = Vec::with_capacity(a.frames.len());
    for (i, fa) in a.frames.iter().enumerate() {
        let Some(va) = pa.vector(i) else { continue };
        let target = fa.time_ms as i64 + shift;
        let at = b.frames.partition_point(|f| (f.time_ms as i64) < target);
        let nearest = [at.wrapping_sub(1), at]
            .into_iter()
            .filter(|&k| k < b.frames.len())
            .min_by_key(|&k| (b.frames[k].time_ms as i64 - target).abs());
        if let Some(k) = nearest {
            if (b.frames[k].time_ms as i64 - target).abs() <= tolerance {
                if let Some(vb) = pb.vector(k) {
                    sims.push(ai::cosine(va, vb));
                }
            }
        }
    }
    if sims.is_empty() {
        return (0.0, 0);
    }
    let n = sims.len();
    sims.sort_unstable_by(|x, y| y.total_cmp(x));
    let keep = (n * 4).div_ceil(5).max(1);
    (sims[..keep].iter().sum::<f32>() / keep as f32, n)
}

/// The comparison by the AI model, lined up in time like the hashes.
fn compare_ai(a: &Fingerprint, b: &Fingerprint) -> Option<Match> {
    let (pa, pb) = (a.ai.as_ref()?, b.ai.as_ref()?);
    if !pa.compatible(pb) || pa.overall(pb) < ai::PREFILTER {
        return None;
    }
    let with_vec = |f: &Fingerprint, p: &ai::AiPrint| -> Vec<usize> {
        (0..f.frames.len())
            .filter(|&i| p.vector(i).is_some())
            .collect()
    };
    let (ia, ib) = (with_vec(a, pa), with_vec(b, pb));
    if ia.is_empty() || ib.is_empty() {
        return None;
    }
    let (da, db) = (a.info.duration_ms as i64, b.info.duration_ms as i64);
    let (lo, hi) = (-1000i64, (db - da).max(0) + 1000);
    let mut bins: HashMap<i64, Vec<i64>> = HashMap::new();
    let bin = (b.step_ms().max(a.step_ms()) as i64).max(500);
    for &i in &ia {
        let va = pa.vector(i)?;
        for &j in &ib {
            if ai::cosine(va, pb.vector(j)?) >= ai::VOTE {
                let shift = b.frames[j].time_ms as i64 - a.frames[i].time_ms as i64;
                if (lo..=hi).contains(&shift) {
                    bins.entry(shift.div_euclid(bin)).or_default().push(shift);
                }
            }
        }
    }
    let mut peaks: Vec<(usize, i64)> = bins
        .into_values()
        .map(|mut v| {
            v.sort_unstable();
            (v.len(), v[v.len() / 2])
        })
        .collect();
    peaks.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)));
    let mut tries = vec![0, (db - da).max(0)];
    tries.extend(peaks.into_iter().take(3).map(|p| p.1));
    let mut best: Option<(f32, i64)> = None;
    for shift in tries {
        let (sim, compared) = score_ai(a, b, pa, pb, shift);
        if enough(compared, ia.len()) && best.map(|b| sim > b.0).unwrap_or(true) {
            best = Some((sim, shift));
        }
    }
    let (sim, shift) = best?;
    (sim >= ai::SAME).then(|| Match {
        similarity: (sim * 100.0).round().clamp(0.0, 100.0) as u8,
        mirrored: false,
        offset_ms: shift,
        ai: true,
    })
}

/// The comparison by the frame hashes.
fn compare_hashes(a: &Fingerprint, b: &Fingerprint, rules: &Rules) -> Verdict {
    let (da, db) = (a.info.duration_ms as i64, b.info.duration_ms as i64);
    let informative = a.informative();
    if informative == 0 || b.informative() == 0 {
        return Verdict::Different;
    }
    let slack = 1000i64;
    let (lo, hi) = (-slack, (db - da).max(0) + slack);
    let limit = phash::max_distance(rules.similarity);
    let vote_limit = limit + 3;
    let mirrors: &[bool] = if rules.mirrored {
        &[false, true]
    } else {
        &[false]
    };

    // Every pair of matching frames votes for a shift.
    let mut votes: Vec<(bool, i64)> = Vec::new();
    for &m in mirrors {
        for fa in a.frames.iter().filter(|f| !f.blank) {
            for fb in b.frames.iter().filter(|f| !f.blank) {
                if distance(fa, fb, m) <= vote_limit {
                    let shift = fb.time_ms as i64 - fa.time_ms as i64;
                    if (lo..=hi).contains(&shift) {
                        votes.push((m, shift));
                    }
                }
            }
        }
    }
    // Shifts to try: start-aligned, end-aligned and the strongest votes.
    let bin = (b.step_ms().max(a.step_ms()) as i64).max(500);
    let mut tries: Vec<(bool, i64, usize)> = Vec::new();
    for &m in mirrors {
        tries.push((m, 0, 0));
        tries.push((m, (db - da).max(0), 0));
        let mut bins: HashMap<i64, Vec<i64>> = HashMap::new();
        for (_, shift) in votes.iter().filter(|v| v.0 == m) {
            bins.entry(shift.div_euclid(bin)).or_default().push(*shift);
        }
        let mut peaks: Vec<(usize, i64)> = bins
            .into_values()
            .map(|mut v| {
                v.sort_unstable();
                (v.len(), v[v.len() / 2])
            })
            .collect();
        peaks.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)));
        for (count, shift) in peaks.into_iter().take(3) {
            tries.push((m, shift, count));
        }
    }
    let mut best: Option<(u8, Match, usize)> = None;
    for (m, shift, count) in tries {
        let (sim, compared) = score(a, b, shift, m);
        if !enough(compared, informative) {
            continue;
        }
        let candidate = Match {
            similarity: sim,
            mirrored: m,
            offset_ms: shift,
            ai: false,
        };
        let better = match best {
            None => true,
            Some((s, bm, c)) => {
                sim > s || (sim == s && !m && bm.mirrored) || (sim == s && count > c)
            }
        };
        if better {
            best = Some((sim, candidate, count));
        }
    }
    let strongest = |m: bool| -> Option<(usize, i64)> {
        let mut bins: HashMap<i64, Vec<i64>> = HashMap::new();
        for (_, shift) in votes.iter().filter(|v| v.0 == m) {
            bins.entry(shift.div_euclid(bin)).or_default().push(*shift);
        }
        bins.into_values()
            .map(|mut v| {
                v.sort_unstable();
                (v.len(), v[v.len() / 2])
            })
            .max_by(|x, y| x.0.cmp(&y.0).then(y.1.cmp(&x.1)))
    };
    if let Some((sim, m, _)) = best {
        if sim >= rules.similarity {
            return Verdict::Same(m);
        }
    }
    // The frames of b are too far apart to line up exactly: worth a closer
    // look when several frames agree on a shift.
    if b.step_ms() > 1000 || a.step_ms() > 1000 {
        let needed = (informative / 6).max(2);
        let mut found: Option<(usize, Match)> = None;
        for &m in mirrors {
            if let Some((count, shift)) = strongest(m) {
                if count >= needed && found.map(|f| count > f.0).unwrap_or(true) {
                    found = Some((
                        count,
                        Match {
                            similarity: 0,
                            mirrored: m,
                            offset_ms: shift,
                            ai: false,
                        },
                    ));
                }
            }
        }
        if let Some((_, m)) = found {
            return Verdict::Check(m);
        }
    }
    // Close, but not close enough: copies from different containers can be
    // a frame or two apart, which matters in fast scenes. The exact check
    // looks a little around the best shift.
    if let Some((sim, m, _)) = best {
        if sim + 20 >= rules.similarity {
            return Verdict::Check(m);
        }
    }
    Verdict::Different
}

/// The exact check: reads the longer video (`b_path`) again around the
/// suggested shift, finds the shift to the frame, then compares the frames
/// of `a` with the frames of `b` at exactly the matching moments.
pub fn check(
    a: &Fingerprint,
    b: &Fingerprint,
    b_path: &Path,
    hint: Match,
    rules: &Rules,
    ffmpeg: Option<&Path>,
    progress: &Progress,
) -> Result<Option<Match>, String> {
    let mut source = Source::open(b_path, Size::Exact(GRID, GRID), ffmpeg)?;
    let stop = || progress.cancelled();
    let usable: Vec<&FrameSig> = a.frames.iter().filter(|f| !f.blank).collect();
    if usable.is_empty() {
        return Ok(None);
    }
    let db = b.info.duration_ms as i64;
    let window = (b.step_ms() as i64).clamp(1000, 20_000);
    // Find the exact shift from up to three anchor frames of a.
    let limit = phash::max_distance(rules.similarity);
    let mut shift: Option<i64> = None;
    for anchor in [usable.len() / 2, usable.len() / 4, usable.len() * 3 / 4] {
        let fa = usable[anchor.min(usable.len() - 1)];
        let centre = fa.time_ms as i64 + hint.offset_ms;
        let from = (centre - window).clamp(0, db);
        let to = (centre + window).clamp(0, db);
        let frames = source.frames_between(from as u64, to as u64, 100, progress)?;
        let best = frames
            .iter()
            .map(|f| (distance(fa, &frame_sig(f), hint.mirrored), f.time_ms))
            .min();
        if let Some((d, t)) = best {
            if d <= limit + 4 {
                shift = Some(t as i64 - fa.time_ms as i64);
                break;
            }
        }
        if progress.cancelled() {
            return Ok(None);
        }
    }
    let Some(shift) = shift else { return Ok(None) };
    // Compare at exactly the matching moments (at most 24 frames).
    let take = usable.len().min(24);
    let mut distances = Vec::with_capacity(take);
    for k in 0..take {
        let fa = usable[k * usable.len() / take];
        let t = fa.time_ms as i64 + shift;
        if t < 0 || t > db {
            continue;
        }
        let run = match source.frames_from(t as u64, NEAR as u32 + 1, &stop) {
            Ok(run) => run,
            Err(_) if progress.cancelled() => return Ok(None),
            Err(e) => return Err(e),
        };
        if let Some(fb) = run_sig(&run) {
            if !fb.blank {
                distances.push(distance(fa, &fb, hint.mirrored));
            }
        }
        if progress.cancelled() {
            return Ok(None);
        }
    }
    if !enough(distances.len(), take) {
        return Ok(None);
    }
    let sim = similarity_of(&mut distances);
    Ok((sim >= rules.similarity).then_some(Match {
        similarity: sim,
        mirrored: hint.mirrored,
        offset_ms: shift,
        ai: false,
    }))
}

// --------------------------------------------------------------------------------------
// Cache
// --------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct Known {
    size: u64,
    modified: i64,
    print: Fingerprint,
}

/// Version 2: frames carry their neighbours' hashes, the date is exact to
/// 100 ns, and an optional block holds what the AI model saw.
const CACHE_MAGIC: &[u8; 8] = b"TFVIDS2\n";
const CACHE_MAX_ENTRIES: usize = 500_000;
/// Bytes per stored frame.
const FRAME_BYTES: usize = 4 + 8 + 8 + 1 + 16 * NEAR;

fn cache_file(cfg: &ScanConfig) -> Option<PathBuf> {
    cfg.cache_path.as_ref().map(|p| p.with_extension("vids"))
}

/// The last-write time of a file in 100 ns steps, so that a file rewritten
/// within the same second (with the same size) is still seen as changed.
fn exact_modified(path: &Path, fallback_secs: i64) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| (d.as_nanos() / 100).min(i64::MAX as u128) as i64)
        .unwrap_or(fallback_secs.saturating_mul(10_000_000))
}

fn load_cache(path: &Path) -> HashMap<String, Known> {
    let mut map = HashMap::new();
    let Ok(bytes) = std::fs::read(path) else {
        return map;
    };
    if bytes.len() < 8 || &bytes[..8] != CACHE_MAGIC {
        return map;
    }
    let mut r = &bytes[8..];
    let mut take = |n: usize| -> Option<Vec<u8>> {
        if r.len() < n {
            return None;
        }
        let mut buf = vec![0u8; n];
        r.read_exact(&mut buf).ok()?;
        Some(buf)
    };
    let u16_of = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]);
    let u32_of = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap_or([0; 4]));
    let u64_of = |b: &[u8]| u64::from_le_bytes(b[..8].try_into().unwrap_or([0; 8]));
    while let Some(len) = take(4) {
        let len = u32_of(&len) as usize;
        if len > 4096 {
            break;
        }
        let Some(key) = take(len).and_then(|k| String::from_utf8(k).ok()) else {
            break;
        };
        // size, modified, width, height, duration, fps, turns, codec length
        let Some(head) = take(8 + 8 + 4 + 4 + 8 + 4 + 1 + 1) else {
            break;
        };
        let Some(codec) = take(head[37] as usize).and_then(|c| String::from_utf8(c).ok()) else {
            break;
        };
        let Some(count) = take(2) else { break };
        let count = u16_of(&count) as usize;
        if count as u64 > MAX_FRAMES + 2 {
            break;
        }
        let Some(raw) = take(count * FRAME_BYTES) else {
            break;
        };
        let frames = raw
            .as_chunks::<FRAME_BYTES>()
            .0
            .iter()
            .map(|c| {
                let at = |k: usize| u64_of(&c[21 + 8 * k..]);
                FrameSig {
                    time_ms: u32_of(&c[0..4]),
                    hash: u64_of(&c[4..12]),
                    mirror: u64_of(&c[12..20]),
                    blank: c[20] != 0,
                    near: [at(0), at(1)],
                    near_mirror: [at(2), at(3)],
                }
            })
            .collect();
        let Some(ai_head) = take(6) else { break };
        let (tag, dim) = (u32_of(&ai_head[..4]), u16_of(&ai_head[4..6]) as usize);
        if dim > 4096 {
            break;
        }
        let ai = if dim > 0 {
            let Some(raw) = take(count * dim) else { break };
            Some(ai::AiPrint::new(
                tag,
                dim as u16,
                raw.into_iter().map(|b| b as i8).collect(),
            ))
        } else {
            None
        };
        map.insert(
            key,
            Known {
                size: u64_of(&head[0..8]),
                modified: u64_of(&head[8..16]) as i64,
                print: Fingerprint {
                    info: VideoInfo {
                        width: u32_of(&head[16..20]),
                        height: u32_of(&head[20..24]),
                        duration_ms: u64_of(&head[24..32]),
                        fps_x100: u32_of(&head[32..36]),
                        turns: head[36],
                        codec,
                    },
                    frames,
                    ai,
                },
            },
        );
    }
    map
}

fn save_cache(path: &Path, map: &HashMap<String, Known>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("vids.tmp");
    {
        let mut out = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        out.write_all(CACHE_MAGIC)?;
        for (key, k) in map.iter().take(CACHE_MAX_ENTRIES) {
            let info = &k.print.info;
            let codec = &info.codec.as_bytes()[..info.codec.len().min(255)];
            let frames = &k.print.frames[..k.print.frames.len().min(u16::MAX as usize)];
            out.write_all(&(key.len() as u32).to_le_bytes())?;
            out.write_all(key.as_bytes())?;
            out.write_all(&k.size.to_le_bytes())?;
            out.write_all(&k.modified.to_le_bytes())?;
            out.write_all(&info.width.to_le_bytes())?;
            out.write_all(&info.height.to_le_bytes())?;
            out.write_all(&info.duration_ms.to_le_bytes())?;
            out.write_all(&info.fps_x100.to_le_bytes())?;
            out.write_all(&[info.turns, codec.len() as u8])?;
            out.write_all(codec)?;
            out.write_all(&(frames.len() as u16).to_le_bytes())?;
            for f in frames {
                out.write_all(&f.time_ms.to_le_bytes())?;
                out.write_all(&f.hash.to_le_bytes())?;
                out.write_all(&f.mirror.to_le_bytes())?;
                out.write_all(&[u8::from(f.blank)])?;
                for h in f.near.iter().chain(&f.near_mirror) {
                    out.write_all(&h.to_le_bytes())?;
                }
            }
            match &k.print.ai {
                Some(p) if p.vecs.len() == frames.len() * p.dim as usize => {
                    out.write_all(&p.tag.to_le_bytes())?;
                    out.write_all(&p.dim.to_le_bytes())?;
                    let raw: Vec<u8> = p.vecs.iter().map(|v| *v as u8).collect();
                    out.write_all(&raw)?;
                }
                _ => out.write_all(&[0u8; 6])?,
            }
        }
        out.flush()?;
    }
    std::fs::rename(&tmp, path)
}

// --------------------------------------------------------------------------------------
// The scan
// --------------------------------------------------------------------------------------

/// One video that was read successfully.
#[derive(Clone, Debug)]
struct Clip {
    file: FileEntry,
    print: Fingerprint,
}

/// The FFmpeg to use for this scan, if allowed and present.
pub fn ffmpeg_for(cfg: &ScanConfig) -> Option<PathBuf> {
    if !cfg.use_ffmpeg {
        return None;
    }
    ffmpeg::locate(cfg.ffmpeg_path.as_deref())
}

/// Overall bitrate of a file in kilobits per second.
pub fn bitrate_kbps(size: u64, duration_ms: u64) -> u32 {
    if duration_ms == 0 {
        return 0;
    }
    (size as f64 * 8.0 / duration_ms as f64)
        .round()
        .min(u32::MAX as f64) as u32
}

/// Ranks videos so that the best copy of a group comes first: longer first
/// (lengths within about 3% count as equal), then more pixels, then the
/// larger file.
fn rank_key(
    c: &Clip,
) -> (
    std::cmp::Reverse<i64>,
    std::cmp::Reverse<u64>,
    std::cmp::Reverse<u64>,
) {
    let secs = (c.print.info.duration_ms as f64 / 1000.0).max(0.5);
    let bucket = (secs.ln() / 1.03f64.ln()).round() as i64;
    let px = c.print.info.width as u64 * c.print.info.height as u64;
    (
        std::cmp::Reverse(bucket),
        std::cmp::Reverse(px),
        std::cmp::Reverse(c.file.size),
    )
}

#[cfg(test)]
thread_local! {
    /// Tests put a stand-in AI model here.
    static TEST_MODEL: std::cell::RefCell<Option<std::sync::Arc<dyn ai::Embed>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn model_override() -> Option<Result<std::sync::Arc<dyn ai::Embed>, String>> {
    TEST_MODEL.with(|m| m.borrow().clone().map(Ok))
}

#[cfg(not(test))]
fn model_override() -> Option<Result<std::sync::Arc<dyn ai::Embed>, String>> {
    None
}

/// Finds groups of videos that look alike.
pub fn scan(cfg: &ScanConfig, progress: &Progress) -> ScanResult {
    scan_with(cfg, &Guard::real(), progress)
}

/// [`scan`] with an explicit guard (tests use their own).
pub fn scan_with(cfg: &ScanConfig, guard: &Guard, progress: &Progress) -> ScanResult {
    let mut result = ScanResult::empty(Finder::SimilarVideos);
    progress.set_stage_count(4);
    let tree = walk::walk_with(cfg, WalkOptions::ALL, guard, progress);
    result.errors = tree.errors;
    let files: Vec<FileEntry> = tree
        .files
        .into_iter()
        .filter(|f| is_video(&f.path))
        .collect();
    result.files_scanned = files.len() as u64;
    result.bytes_scanned = files.iter().map(|f| f.size).sum();
    if progress.cancelled() {
        result.cancelled = true;
        return result;
    }
    let ffmpeg = ffmpeg_for(cfg);
    let mut rules = Rules::from(cfg);
    // The AI model, when switched on and downloaded.
    let model: Option<std::sync::Arc<dyn ai::Embed>> = if cfg.video_ai {
        let dir = cfg.ai_dir.clone().unwrap_or_else(ai::default_dir);
        match model_override()
            .or_else(|| Some(ai::load(&dir)))
            .transpose()
        {
            Ok(m) => m,
            Err(e) => {
                result.errors.push(format!("AI matching was skipped: {e}"));
                rules.ai = false;
                None
            }
        }
    } else {
        None
    };
    let model_ref: Option<&dyn ai::Embed> = model.as_deref();

    // Stage 2: fingerprints, several videos at a time.
    let cache_path = cache_file(cfg);
    let mut cache = cache_path.as_deref().map(load_cache).unwrap_or_default();
    progress.set_stage("Reading videos", files.len() as u64, 0);
    let next = AtomicUsize::new(0);
    let (bytes_read, hits) = (AtomicU64::new(0), AtomicU64::new(0));
    let found: Mutex<Vec<(usize, Clip)>> = Mutex::new(Vec::new());
    let learned: Mutex<Vec<(String, Known)>> = Mutex::new(Vec::new());
    let errors: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let cache_ref = &cache;
    let ffmpeg_ref = ffmpeg.as_deref();
    std::thread::scope(|scope| {
        for _ in 0..cfg.worker_count().min(files.len().max(1)) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= files.len() || progress.cancelled() {
                    break;
                }
                let file = &files[i];
                progress.set_current(&file.path);
                let key = norm_path(&file.path.to_string_lossy());
                let modified = exact_modified(&file.path, file.modified);
                let known = cache_ref.get(&key).filter(|k| {
                    k.size == file.size
                        && k.modified == modified
                        // With AI matching on, what the model saw is needed too.
                        && model_ref.is_none_or(|m| {
                            k.print.ai.as_ref().is_some_and(|p| p.tag == m.tag())
                        })
                });
                let outcome = match known {
                    Some(k) => {
                        hits.fetch_add(1, Ordering::Relaxed);
                        Ok(k.print.clone())
                    }
                    None => {
                        // A decoder bug must not take the whole scan down.
                        let path = file.path.clone();
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            fingerprint(&path, ffmpeg_ref, model_ref, progress)
                        }))
                        .unwrap_or_else(|_| Err("the video could not be decoded".into()))
                        .inspect(|print| {
                            bytes_read.fetch_add(file.size, Ordering::Relaxed);
                            if let Ok(mut l) = learned.lock() {
                                l.push((
                                    key.clone(),
                                    Known {
                                        size: file.size,
                                        modified,
                                        print: print.clone(),
                                    },
                                ));
                            }
                        })
                    }
                };
                match outcome {
                    Ok(print) => {
                        if let Ok(mut f) = found.lock() {
                            f.push((
                                i,
                                Clip {
                                    file: file.clone(),
                                    print,
                                },
                            ));
                        }
                    }
                    Err(_) if progress.cancelled() => {}
                    Err(e) => {
                        if let Ok(mut errs) = errors.lock() {
                            if errs.len() < MAX_ERRORS {
                                errs.push(format!("{}: {e}", file.path.to_string_lossy()));
                            }
                        }
                    }
                }
                progress.add_item();
            });
        }
    });
    result.bytes_read = bytes_read.into_inner();
    result.cache_hits = hits.into_inner();
    result
        .errors
        .extend(errors.into_inner().unwrap_or_default());
    let learned = learned.into_inner().unwrap_or_default();
    if let (Some(path), false) = (&cache_path, learned.is_empty()) {
        cache.extend(learned);
        if let Err(e) = save_cache(path, &cache) {
            result
                .errors
                .push(format!("The video cache could not be saved: {e}"));
        }
    }
    // The cache is on disk now; the comparisons need only the clips.
    drop(cache);
    let mut clips = found.into_inner().unwrap_or_default();
    clips.sort_by_key(|(i, _)| *i);
    let clips: Vec<Clip> = clips.into_iter().map(|(_, c)| c).collect();
    if progress.cancelled() {
        result.cancelled = true;
        return result;
    }

    // Stage 3: compare every pair whose lengths fit, shortest first.
    let mut by_length: Vec<usize> = (0..clips.len()).collect();
    by_length.sort_by_key(|&i| (clips[i].print.info.duration_ms, i));
    progress.set_stage("Comparing videos", clips.len() as u64, 0);
    let edges: Mutex<Vec<(usize, usize, Match)>> = Mutex::new(Vec::new());
    let checks: Mutex<Vec<(usize, usize, Match)>> = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..cfg.worker_count().min(clips.len().max(1)) {
            scope.spawn(|| loop {
                let n = next.fetch_add(1, Ordering::Relaxed);
                if n >= by_length.len() || progress.cancelled() {
                    break;
                }
                let a = by_length[n];
                let pa = &clips[a].print;
                let (mut same, mut maybe) = (Vec::new(), Vec::new());
                for &b in &by_length[n + 1..] {
                    let pb = &clips[b].print;
                    if !rules.lengths_fit(pa.info.duration_ms, pb.info.duration_ms) {
                        if rules.length_tolerance < 100 {
                            break; // sorted by length: the rest is longer still
                        }
                        continue;
                    }
                    match compare(pa, pb, &rules) {
                        Verdict::Same(m) => same.push((a, b, m)),
                        Verdict::Check(m) => maybe.push((a, b, m)),
                        Verdict::Different => {}
                    }
                }
                if let Ok(mut e) = edges.lock() {
                    e.extend(same);
                }
                if let Ok(mut c) = checks.lock() {
                    c.extend(maybe);
                }
                progress.add_item();
            });
        }
    });
    let mut edges = edges.into_inner().unwrap_or_default();
    let mut checks = checks.into_inner().unwrap_or_default();
    if progress.cancelled() {
        result.cancelled = true;
        return result;
    }

    // Stage 4: the exact check for promising pairs, the most promising first
    // when there are too many.
    checks.sort_by_key(|(a, b, m)| (std::cmp::Reverse(m.similarity), *a, *b));
    checks.truncate(MAX_CHECKS);
    progress.set_stage("Checking possible matches", checks.len() as u64, 0);
    if !checks.is_empty() {
        let confirmed: Mutex<Vec<(usize, usize, Match)>> = Mutex::new(Vec::new());
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..cfg.worker_count().min(checks.len()) {
                scope.spawn(|| loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    if n >= checks.len() || progress.cancelled() {
                        break;
                    }
                    let (a, b, hint) = checks[n];
                    progress.set_current(&clips[b].file.path);
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        check(
                            &clips[a].print,
                            &clips[b].print,
                            &clips[b].file.path,
                            hint,
                            &rules,
                            ffmpeg_ref,
                            progress,
                        )
                    }));
                    if let Ok(Ok(Some(m))) = outcome {
                        if let Ok(mut c) = confirmed.lock() {
                            c.push((a, b, m));
                        }
                    }
                    progress.add_item();
                });
            }
        });
        edges.extend(confirmed.into_inner().unwrap_or_default());
    }
    if progress.cancelled() {
        result.cancelled = true;
        return result;
    }

    // Groups, without chaining: best copies first, each joins the most
    // similar leader it matches.
    let mut links: HashMap<(usize, usize), Match> = HashMap::new();
    for (a, b, m) in edges {
        links.insert((a, b), m);
    }
    let link = |x: usize, y: usize| links.get(&(x, y)).or_else(|| links.get(&(y, x)));
    let mut order: Vec<usize> = (0..clips.len()).collect();
    order.sort_by(|&x, &y| {
        rank_key(&clips[x])
            .cmp(&rank_key(&clips[y]))
            .then_with(|| clips[x].file.path.cmp(&clips[y].file.path))
    });
    let mut groups: Vec<Vec<(usize, Option<Match>)>> = Vec::new();
    for &v in &order {
        let best = groups
            .iter()
            .enumerate()
            .filter_map(|(g, members)| link(members[0].0, v).map(|m| (g, *m)))
            .max_by_key(|(g, m)| (m.similarity, std::cmp::Reverse(*g)));
        match best {
            Some((g, m)) => groups[g].push((v, Some(m))),
            None => groups.push(vec![(v, None)]),
        }
    }
    for mut members in groups {
        if members.len() < 2 {
            continue;
        }
        let leader = members[0].0;
        members[1..].sort_by_key(|(_, m)| std::cmp::Reverse(m.map(|m| m.similarity).unwrap_or(0)));
        let lowest = members
            .iter()
            .filter_map(|(_, m)| m.map(|m| m.similarity))
            .min()
            .unwrap_or(100);
        let lead_ms = clips[leader].print.info.duration_ms;
        let items: Vec<Item> = members
            .iter()
            .map(|(i, m)| {
                let c = &clips[*i];
                let info = &c.print.info;
                // A clearly shorter member is a cut of the leader.
                let cut_at_ms = m.and_then(|m| {
                    let shorter =
                        info.duration_ms + 2000 < lead_ms && info.duration_ms * 100 < lead_ms * 97;
                    shorter.then_some(m.offset_ms.max(0) as u64)
                });
                Item::with_detail(
                    c.file.clone(),
                    Detail::Video {
                        width: info.width,
                        height: info.height,
                        duration_ms: info.duration_ms,
                        fps_x100: info.fps_x100,
                        bitrate_kbps: bitrate_kbps(c.file.size, info.duration_ms),
                        codec: info.codec.clone(),
                        similarity: m.map(|m| m.similarity).unwrap_or(100),
                        mirrored: m.map(|m| m.mirrored).unwrap_or(false),
                        cut_at_ms,
                        by_ai: m.map(|m| m.ai).unwrap_or(false),
                    },
                )
            })
            .collect();
        let label = if lowest >= 100 {
            format!("{} videos, 100% alike", items.len())
        } else {
            format!("{} videos, {lowest}% to 100% alike", items.len())
        };
        result.groups.push(Group::new(items, label));
    }
    result.cancelled = progress.cancelled();
    result
}

// --------------------------------------------------------------------------------------
// Previews and hints
// --------------------------------------------------------------------------------------

static PREVIEW_FFMPEG: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The FFmpeg the preview pictures may use (set from the settings).
pub fn set_preview_ffmpeg(exe: Option<PathBuf>) {
    if let Ok(mut f) = PREVIEW_FFMPEG.lock() {
        *f = exe;
    }
}

/// A frame from about a third into the video, scaled to fit `max_side`.
pub fn load_thumbnail(path: &Path, max_side: u32) -> Option<Thumb> {
    let ffmpeg = PREVIEW_FFMPEG.lock().ok().and_then(|f| f.clone());
    let work = || -> Option<Thumb> {
        let mut source =
            Source::open(path, Size::Fit(max_side.clamp(16, 2048)), ffmpeg.as_deref()).ok()?;
        let info = source.info().clone();
        let at = info.duration_ms / 3;
        let frame = source.frame_at(at).ok()??;
        let mut rgba = Vec::with_capacity(frame.rgb.len() / 3 * 4);
        for px in frame.rgb.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        Some(Thumb {
            width: frame.width,
            height: frame.height,
            rgba,
            full_width: info.width,
            full_height: info.height,
        })
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).ok()?
}

/// "1:05", "1:02:09".
pub fn fmt_clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// "4.5 Mbps", "800 kbps".
pub fn fmt_bitrate(kbps: u32) -> String {
    if kbps >= 1000 {
        format!("{:.1} Mbps", kbps as f64 / 1000.0)
    } else {
        format!("{kbps} kbps")
    }
}

/// "29.97 fps", "25 fps".
pub fn fmt_fps(fps_x100: u32) -> String {
    if fps_x100.is_multiple_of(100) {
        format!("{} fps", fps_x100 / 100)
    } else {
        format!("{:.2} fps", fps_x100 as f64 / 100.0)
    }
}

/// A plain-language hint about how two videos of a group differ.
pub fn difference_hint(a: &Item, b: &Item) -> String {
    struct V<'a> {
        w: u32,
        h: u32,
        ms: u64,
        kbps: u32,
        codec: &'a str,
        sim: u8,
        mirrored: bool,
        cut: Option<u64>,
        by_ai: bool,
    }
    fn view(i: &Item) -> Option<V<'_>> {
        match &i.detail {
            Detail::Video {
                width,
                height,
                duration_ms,
                bitrate_kbps,
                codec,
                similarity,
                mirrored,
                cut_at_ms,
                by_ai,
                ..
            } => Some(V {
                w: *width,
                h: *height,
                ms: *duration_ms,
                kbps: *bitrate_kbps,
                codec,
                sim: *similarity,
                mirrored: *mirrored,
                cut: *cut_at_ms,
                by_ai: *by_ai,
            }),
            _ => None,
        }
    }
    let (Some(x), Some(y)) = (view(a), view(b)) else {
        return "No video details are known for one of these files.".into();
    };
    let mut out: Vec<String> = Vec::new();
    if x.mirrored != y.mirrored {
        out.push("One is mirrored left to right.".into());
    }
    if let Some(at) = x.cut {
        out.push(format!(
            "This file is a part of the other: {} long, starting at {}.",
            fmt_clock(x.ms),
            fmt_clock(at)
        ));
    } else if let Some(at) = y.cut {
        out.push(format!(
            "The other file is a part of this one: {} long, starting at {}.",
            fmt_clock(y.ms),
            fmt_clock(at)
        ));
    } else {
        let gap = x.ms.abs_diff(y.ms);
        if gap >= 1500 {
            out.push(format!(
                "Lengths differ by {} ({} and {}).",
                if gap >= 60_000 {
                    fmt_clock(gap)
                } else {
                    format!("{} seconds", (gap + 500) / 1000)
                },
                fmt_clock(x.ms),
                fmt_clock(y.ms)
            ));
        }
    }
    let (px, py) = (x.w as u64 * x.h as u64, y.w as u64 * y.h as u64);
    if px != py {
        out.push(format!(
            "{} resolution ({} x {} instead of {} x {}).",
            if px < py { "Lower" } else { "Higher" },
            x.w,
            x.h,
            y.w,
            y.h
        ));
    }
    let kind = |i: &Item, codec: &str| {
        let ext = extension(&i.file.path).to_uppercase();
        if codec.is_empty() {
            ext
        } else {
            format!("{codec} in {ext}")
        }
    };
    let (ka, kb) = (kind(a, x.codec), kind(b, y.codec));
    if ka != kb {
        out.push(format!("Different format ({ka} and {kb})."));
    }
    if x.kbps > 0 && y.kbps > 0 && px == py {
        let (lo, hi) = (x.kbps.min(y.kbps) as f64, x.kbps.max(y.kbps) as f64);
        if hi > lo * 1.15 {
            out.push(format!(
                "{} bitrate ({} instead of {}): {} compressed.",
                if x.kbps < y.kbps { "Lower" } else { "Higher" },
                fmt_bitrate(x.kbps),
                fmt_bitrate(y.kbps),
                if x.kbps < y.kbps {
                    "more strongly"
                } else {
                    "less strongly"
                }
            ));
        }
    }
    if out.is_empty() {
        if a.file.size == b.file.size {
            return "Same resolution, length and file size.".into();
        }
        out.push("Same resolution and length, slightly different files.".into());
    }
    if x.by_ai || y.by_ai {
        out.push(
            "Matched by AI: the pictures differ more than size or quality explain \
             (colour, cropping, a logo or subtitles, or another intro)."
                .into(),
        );
    }
    let alike = x.sim.min(y.sim);
    if alike < 95 {
        out.push(format!("Looks {alike}% alike: watch both before removing."));
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selftest::picture;
    use crate::util::file_name;
    use std::fs;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("twinforge-videos-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// How a sample video is made.
    #[derive(Clone, Copy)]
    struct Clip {
        seed: u32,
        /// Frame size of the file.
        w: u32,
        h: u32,
        /// Height of the picture inside it (black bars above and below).
        content_h: u32,
        from_ms: u64,
        to_ms: u64,
        fps: u32,
        kbps: u32,
        mirror: bool,
        /// A new scene this often; each scene pans sideways by `pan` frame
        /// widths over its length.
        scene_ms: u64,
        pan: f32,
        /// The content is this many frames ahead of the time stamps (what a
        /// copy in another container can look like).
        ahead: u32,
        /// Re-edits: cut this share off every side and blow the rest up,
        /// change the colours, put a logo in a corner.
        crop: f32,
        tint: bool,
        logo: bool,
        /// Scenes show these pictures in turn instead of generated ones.
        photos: &'static [&'static str],
    }

    impl Clip {
        fn new(seed: u32, secs: u64) -> Clip {
            Clip {
                seed,
                w: 640,
                h: 352,
                content_h: 352,
                from_ms: 0,
                to_ms: secs * 1000,
                fps: 10,
                kbps: 1500,
                mirror: false,
                scene_ms: 3000,
                pan: 0.2,
                ahead: 0,
                crop: 0.0,
                tint: false,
                logo: false,
                photos: &[],
            }
        }

        /// Fast action: 30 frames per second, a new scene every second, and
        /// the camera sweeping two and a half frame widths a second.
        fn fast(seed: u32, secs: u64) -> Clip {
            Clip {
                fps: 30,
                kbps: 4000,
                scene_ms: 1000,
                pan: 2.5,
                ..Clip::new(seed, secs)
            }
        }
    }

    /// A made-up film: a new scene every `scene_ms`, each panning sideways.
    /// The content depends only on the time, not on the frame size.
    fn write(path: &Path, c: Clip) {
        let src_w = (c.w as f32 * (1.0 + c.pan)).ceil() as u32;
        let pan_px = src_w - c.w;
        let mut scenes: HashMap<u64, image::RgbImage> = HashMap::new();
        let frames = ((c.to_ms - c.from_ms) * c.fps as u64 / 1000) as u32;
        let bar = (c.h - c.content_h) / 2;
        mf::write_video(path, c.w, c.h, c.fps, c.kbps * 1000, &mut |n| {
            if n >= frames {
                return None;
            }
            let t = c.from_ms + (n + c.ahead) as u64 * 1000 / c.fps as u64;
            let scene = t / c.scene_ms;
            let img = scenes.entry(scene).or_insert_with(|| {
                if c.photos.is_empty() {
                    picture(c.seed * 50 + scene as u32, src_w, c.content_h)
                } else {
                    let file = c.photos[scene as usize % c.photos.len()];
                    let photo = image::open(file).unwrap().to_rgb8();
                    image::imageops::resize(
                        &photo,
                        src_w,
                        c.content_h,
                        image::imageops::FilterType::Triangle,
                    )
                }
            });
            let shift = (t % c.scene_ms) as f32 / c.scene_ms as f32 * pan_px as f32;
            let keep = 1.0 - 2.0 * c.crop;
            let mut rgb = vec![0u8; (c.w * c.h * 3) as usize];
            for y in 0..c.content_h {
                let sy =
                    ((c.crop + y as f32 / c.content_h as f32 * keep) * c.content_h as f32) as u32;
                for x in 0..c.w {
                    // A mirrored copy shows at x what the film shows at w - 1 - x.
                    let mx = if c.mirror { c.w - 1 - x } else { x };
                    let fx = (c.crop + mx as f32 / c.w as f32 * keep) * c.w as f32;
                    let sx = (fx + shift) as u32;
                    let mut px = img.get_pixel(sx.min(src_w - 1), sy.min(c.content_h - 1)).0;
                    if c.tint {
                        px = [
                            (px[0] as f32 * 0.75 + 50.0) as u8,
                            (px[1] as f32 * 0.9 + 10.0) as u8,
                            (px[2] as f32 * 0.6) as u8,
                        ];
                    }
                    if c.logo && x > c.w * 3 / 4 && y < c.content_h / 5 {
                        px = [250, 250, 250];
                    }
                    let d = (((y + bar) * c.w + x) * 3) as usize;
                    rgb[d..d + 3].copy_from_slice(&px);
                }
            }
            Some(rgb)
        })
        .unwrap_or_else(|e| panic!("writing {}: {e}", path.display()));
    }

    fn group_names(r: &ScanResult) -> Vec<Vec<String>> {
        let mut all: Vec<Vec<String>> = r
            .groups
            .iter()
            .map(|g| {
                let mut v: Vec<String> = g.items.iter().map(|i| file_name(&i.file.path)).collect();
                v.sort();
                v
            })
            .collect();
        all.sort();
        all
    }

    fn run(cfg: &ScanConfig) -> ScanResult {
        scan_with(cfg, &Guard::none(), &Progress::new())
    }

    #[test]
    fn sample_times_are_spread_and_capped() {
        assert_eq!(sample_times(0), vec![0]);
        assert_eq!(sample_times(600), vec![300]);
        assert_eq!(sample_times(3000), vec![500, 1500, 2500]);
        let long = sample_times(2 * 3600 * 1000);
        assert_eq!(long.len() as u64, MAX_FRAMES);
        assert!(long.windows(2).all(|w| w[1] - w[0] == 150_000));
        assert!(*long.last().unwrap() < 2 * 3600 * 1000);
        assert_eq!(sample_times(48_000).len(), 48);
    }

    #[test]
    fn black_bars_are_cut_off() {
        let (w, h) = (64usize, 64usize);
        // Picture in rows 10..54 and columns 4..60.
        let px: Vec<f32> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if (10..54).contains(&y) && (4..60).contains(&x) {
                    60.0 + ((x * 7 + y * 3) % 150) as f32
                } else {
                    3.0
                }
            })
            .collect();
        assert_eq!(content_box(&px, w, h), (4, 10, 60, 54));
        // A dark night scene is not "all bars".
        let night: Vec<f32> = (0..w * h).map(|i| (i % 13) as f32).collect();
        assert_eq!(content_box(&night, w, h), (0, 0, w, h));
    }

    fn print(len_ms: u64, hashes: &[(u32, u64)]) -> Fingerprint {
        Fingerprint {
            info: VideoInfo {
                width: 640,
                height: 360,
                duration_ms: len_ms,
                ..Default::default()
            },
            frames: hashes
                .iter()
                .map(|&(t, h)| FrameSig {
                    time_ms: t,
                    hash: h,
                    mirror: h.rotate_left(17),
                    blank: false,
                    near: [h; NEAR],
                    near_mirror: [h.rotate_left(17); NEAR],
                })
                .collect(),
            ai: None,
        }
    }

    fn noise(n: usize, mut x: u64) -> Vec<u64> {
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            })
            .collect()
    }

    #[test]
    fn comparing_fingerprints() {
        let rules = Rules {
            similarity: 90,
            length_tolerance: 10,
            mirrored: true,
            ai: false,
        };
        // 20 s, one frame per second; content = one hash per second of film.
        let film = noise(60, 7);
        let at = |from: usize, n: usize| -> Vec<(u32, u64)> {
            (0..n)
                .map(|k| (k as u32 * 1000 + 500, film[from + k]))
                .collect()
        };
        let a = print(20_000, &at(0, 20));
        let copy = print(20_000, &at(0, 20));
        assert!(
            matches!(compare(&a, &copy, &rules), Verdict::Same(m) if m.similarity == 100 && !m.mirrored)
        );
        // A few bits of noise per frame still match.
        let mut noisy = copy.clone();
        for (k, f) in noisy.frames.iter_mut().enumerate() {
            f.hash ^= 0b101 << (k % 50);
        }
        assert!(matches!(compare(&a, &noisy, &rules), Verdict::Same(m) if m.similarity >= 95));
        // Another film does not.
        let other = print(
            20_000,
            &noise(20, 99)
                .iter()
                .enumerate()
                .map(|(k, h)| (k as u32 * 1000 + 500, *h))
                .collect::<Vec<_>>(),
        );
        assert_eq!(compare(&a, &other, &rules), Verdict::Different);
        // A mirrored copy: its frames carry a's mirror hashes.
        let mirrored = Fingerprint {
            frames: a
                .frames
                .iter()
                .map(|f| FrameSig {
                    hash: f.mirror,
                    mirror: f.hash,
                    near: f.near_mirror,
                    near_mirror: f.near,
                    ..*f
                })
                .collect(),
            ..a.clone()
        };
        assert!(matches!(compare(&a, &mirrored, &rules), Verdict::Same(m) if m.mirrored));
        let no_mirror = Rules {
            mirrored: false,
            ..rules
        };
        assert_eq!(compare(&a, &mirrored, &no_mirror), Verdict::Different);
        // A 10 s cut taken from 6 s into a 40 s film lines up at 6 s.
        let long = print(40_000, &at(0, 40));
        let cut = print(10_000, &at(6, 10));
        let any = Rules {
            length_tolerance: 100,
            ..rules
        };
        assert!(any.lengths_fit(10_000, 40_000) && !rules.lengths_fit(10_000, 40_000));
        match compare(&cut, &long, &any) {
            Verdict::Same(m) => assert_eq!((m.offset_ms, m.similarity), (6000, 100)),
            v => panic!("{v:?}"),
        }
        // Lengths: 10% of the longer, at least 1.5 s.
        assert!(rules.lengths_fit(18_000, 20_000) && !rules.lengths_fit(17_900, 20_000));
        assert!(rules.lengths_fit(4_000, 5_500) && !rules.lengths_fit(500, 20_000));
        // Blank frames never count.
        let mut blank = a.clone();
        for f in &mut blank.frames {
            f.blank = true;
        }
        assert_eq!(compare(&blank, &blank, &rules), Verdict::Different);
    }

    #[test]
    fn many_unrelated_videos_compare_quickly() {
        let rules = Rules {
            similarity: 90,
            length_tolerance: 100,
            mirrored: true,
            ai: false,
        };
        let prints: Vec<Fingerprint> = (0..300)
            .map(|i| {
                let h = noise(48, 1000 + i);
                print(
                    120_000,
                    &h.iter()
                        .enumerate()
                        .map(|(k, h)| (k as u32 * 2500 + 1250, *h))
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        let started = std::time::Instant::now();
        let mut same = 0;
        for i in 0..prints.len() {
            for j in i + 1..prints.len() {
                if compare(&prints[i], &prints[j], &rules) != Verdict::Different {
                    same += 1;
                }
            }
        }
        let secs = started.elapsed().as_secs_f64();
        assert_eq!(same, 0);
        assert!(secs < 60.0, "{secs:.1} s");
        println!("44,850 pairs of 48-frame videos compared in {secs:.2} s");
    }

    #[test]
    fn cache_round_trip() {
        let dir = temp("cache-file");
        let mut map = HashMap::new();
        let mut p = print(12_345, &[(500, 1), (1500, u64::MAX)]);
        p.info.codec = "H.264".into();
        p.info.fps_x100 = 2997;
        p.info.turns = 1;
        p.frames[1].blank = true;
        map.insert(
            "x:\\a\\film.mp4".to_string(),
            Known {
                size: 99,
                modified: 7,
                print: p,
            },
        );
        let file = dir.join("hash-cache.vids");
        save_cache(&file, &map).unwrap();
        assert_eq!(load_cache(&file), map);
        let mut bytes = fs::read(&file).unwrap();
        bytes.truncate(bytes.len() - 5);
        fs::write(&file, &bytes).unwrap();
        assert!(load_cache(&file).is_empty(), "a cut-off entry is dropped");
        fs::write(&file, b"nonsense").unwrap();
        assert!(load_cache(&file).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hints_and_formats() {
        let v = |name: &str,
                 size: u64,
                 w: u32,
                 h: u32,
                 ms: u64,
                 codec: &str,
                 sim: u8,
                 mirrored: bool,
                 cut: Option<u64>| {
            Item::with_detail(
                FileEntry {
                    path: PathBuf::from(name),
                    size,
                    ..Default::default()
                },
                Detail::Video {
                    width: w,
                    height: h,
                    duration_ms: ms,
                    fps_x100: 2500,
                    bitrate_kbps: bitrate_kbps(size, ms),
                    codec: codec.into(),
                    similarity: sim,
                    mirrored,
                    cut_at_ms: cut,
                    by_ai: false,
                },
            )
        };
        let big = v(
            "a.mp4",
            100_000_000,
            1920,
            1080,
            60_000,
            "H.264",
            100,
            false,
            None,
        );
        let small = v(
            "b.mp4", 10_000_000, 1280, 720, 60_000, "H.264", 97, false, None,
        );
        assert!(difference_hint(&small, &big)
            .contains("Lower resolution (1280 x 720 instead of 1920 x 1080)"));
        let wmv = v(
            "b.wmv", 50_000_000, 1920, 1080, 60_000, "WMV", 96, false, None,
        );
        let h = difference_hint(&wmv, &big);
        assert!(
            h.contains("Different format (WMV in WMV and H.264 in MP4)")
                && h.contains("Lower bitrate"),
            "{h}"
        );
        let cut = v(
            "c.mp4",
            9_000_000,
            1920,
            1080,
            12_000,
            "H.264",
            93,
            false,
            Some(65_000),
        );
        let h = difference_hint(&cut, &big);
        assert!(
            h.contains("a part of the other: 0:12 long, starting at 1:05")
                && h.contains("93% alike"),
            "{h}"
        );
        assert!(difference_hint(&big, &cut).contains("The other file is a part of this one"));
        let m = v(
            "m.mp4",
            100_000_000,
            1920,
            1080,
            60_000,
            "H.264",
            96,
            true,
            None,
        );
        assert!(difference_hint(&m, &big).starts_with("One is mirrored"));
        assert_eq!(
            difference_hint(&big, &big.clone()),
            "Same resolution, length and file size."
        );
        assert!(difference_hint(&Item::default(), &big).contains("No video details"));
        assert_eq!(fmt_clock(3_725_000), "1:02:05");
        assert_eq!(fmt_bitrate(4500), "4.5 Mbps");
        assert_eq!(fmt_bitrate(800), "800 kbps");
        assert_eq!(fmt_fps(2997), "29.97 fps");
        assert_eq!(fmt_fps(2500), "25 fps");
        assert_eq!(bitrate_kbps(1_000_000, 8_000), 1000);
        assert!(is_video(Path::new("x.MKV")) && !is_video(Path::new("x.jpg")));
    }

    #[cfg(windows)]
    #[test]
    fn finds_resized_mirrored_trimmed_and_cut_copies() {
        let dir = temp("scan");
        let v = dir.join("videos");
        fs::create_dir_all(&v).unwrap();
        let base = Clip::new(3, 24);
        write(&v.join("holiday.mp4"), base);
        write(
            &v.join("holiday-small.mp4"),
            Clip {
                w: 320,
                h: 176,
                content_h: 176,
                kbps: 250,
                ..base
            },
        );
        write(
            &v.join("holiday-mirrored.mp4"),
            Clip {
                mirror: true,
                ..base
            },
        );
        write(
            &v.join("holiday-end-trimmed.mp4"),
            Clip {
                to_ms: 22_500,
                ..base
            },
        );
        write(
            &v.join("holiday-cut.mp4"),
            Clip {
                from_ms: 7_300,
                to_ms: 17_300,
                ..base
            },
        );
        let film = Clip {
            w: 640,
            h: 272,
            content_h: 272,
            ..Clip::new(7, 12)
        };
        write(&v.join("film-wide.mp4"), film);
        write(
            &v.join("film-with-bars.wmv"),
            Clip {
                h: 352,
                content_h: 272,
                kbps: 900,
                ..film
            },
        );
        write(&v.join("other.mp4"), Clip::new(11, 24));
        fs::write(v.join("broken.mp4"), b"this is not a video").unwrap();
        fs::write(v.join("notes.txt"), b"not a video").unwrap();

        let mut cfg = ScanConfig::for_paths(&[&v]);
        cfg.min_size = 0;
        cfg.use_ffmpeg = false;
        cfg.cache_path = Some(dir.join("app\\hash-cache.bin"));
        let started = std::time::Instant::now();
        let r = run(&cfg);
        println!("first scan: {:.1} s", started.elapsed().as_secs_f64());
        for g in &r.groups {
            println!("{}", g.label);
            for i in &g.items {
                println!("  {} {:?}", file_name(&i.file.path), i.detail);
            }
        }
        assert_eq!(
            group_names(&r),
            vec![
                vec!["film-wide.mp4", "film-with-bars.wmv"],
                vec![
                    "holiday-end-trimmed.mp4",
                    "holiday-mirrored.mp4",
                    "holiday-small.mp4",
                    "holiday.mp4"
                ],
            ]
        );
        assert_eq!(r.files_scanned, 9);
        assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
        assert!(r.errors[0].contains("broken.mp4"));
        let g = r.groups.iter().find(|g| g.items.len() == 4).unwrap();
        assert!(g.label.starts_with("4 videos"));
        let detail = |name: &str| {
            g.items
                .iter()
                .find(|i| file_name(&i.file.path) == name)
                .map(|i| i.detail.clone())
                .unwrap()
        };
        // "Mirrored" is relative to the group's leader: exactly the mirrored
        // copy differs from the original in this flag.
        let flag = |name: &str| matches!(detail(name), Detail::Video { mirrored: true, .. });
        assert_ne!(flag("holiday-mirrored.mp4"), flag("holiday.mp4"));
        assert_eq!(flag("holiday.mp4"), flag("holiday-small.mp4"));
        assert!(
            matches!(detail("holiday-small.mp4"), Detail::Video { width: 320, height: 176, similarity, .. } if similarity >= 90)
        );
        // The leader is a full-length, full-size copy.
        assert!(matches!(
            g.items[0].detail,
            Detail::Video { width: 640, height: 352, similarity: 100, duration_ms, codec: ref c, .. } if (23_500..=24_500).contains(&duration_ms) && c == "H.264"
        ));

        // Rescans read nothing again.
        let again = run(&cfg);
        assert_eq!((again.cache_hits, again.bytes_read), (8, 0));
        assert_eq!(group_names(&again), group_names(&r));

        // Without mirrored matching the mirrored copy drops out.
        cfg.video_mirrored = false;
        let r = run(&cfg);
        assert!(!r.groups.iter().any(|g| g
            .items
            .iter()
            .any(|i| file_name(&i.file.path) == "holiday-mirrored.mp4")));

        // With cuts allowed, the 10-second part joins, lined up at 7.3 s.
        cfg.video_mirrored = true;
        cfg.video_length_tolerance = 100;
        let r = run(&cfg);
        let g = r
            .groups
            .iter()
            .find(|g| g.items.len() == 5)
            .unwrap_or_else(|| panic!("{:?}", group_names(&r)));
        let cut = g
            .items
            .iter()
            .find(|i| file_name(&i.file.path) == "holiday-cut.mp4")
            .unwrap();
        match cut.detail {
            Detail::Video {
                cut_at_ms: Some(at),
                ..
            } => assert!((6_800..=7_800).contains(&at), "{at}"),
            ref d => panic!("{d:?}"),
        }
        assert_eq!(r.groups.len(), 2);

        // A stricter similarity never finds more.
        let mut last = usize::MAX;
        for s in [70u8, 85, 95, 100] {
            cfg.video_similarity = s;
            let n: usize = run(&cfg).groups.iter().map(|g| g.items.len()).sum();
            assert!(n <= last, "similarity {s} found {n}, looser found {last}");
            last = n;
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_cut_from_a_long_video_is_checked_exactly() {
        let dir = temp("long");
        let long = Clip {
            w: 320,
            h: 176,
            content_h: 176,
            fps: 8,
            kbps: 400,
            ..Clip::new(5, 150)
        };
        write(&dir.join("lecture.mp4"), long);
        write(
            &dir.join("lecture-part.mp4"),
            Clip {
                from_ms: 61_700,
                to_ms: 81_700,
                w: 480,
                h: 272,
                content_h: 272,
                kbps: 700,
                ..long
            },
        );
        write(
            &dir.join("unrelated.mp4"),
            Clip {
                seed: 13,
                to_ms: 20_000,
                ..long
            },
        );
        let mut cfg = ScanConfig::for_paths(&[&dir]);
        cfg.min_size = 0;
        cfg.use_ffmpeg = false;
        cfg.video_length_tolerance = 100;
        let r = run(&cfg);
        assert_eq!(
            group_names(&r),
            vec![vec!["lecture-part.mp4", "lecture.mp4"]],
            "{:?}",
            r.groups
        );
        match &r.groups[0].items[1].detail {
            Detail::Video {
                cut_at_ms: Some(at),
                similarity,
                ..
            } => {
                assert!((61_200..=62_200).contains(at), "{at}");
                assert!(*similarity >= 90);
            }
            d => panic!("{d:?}"),
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Copies whose frames are a frame or two apart at "the same" time
    /// (what remuxing to another container often does) still match in fast
    /// scenes, and other fast films still do not.
    #[cfg(windows)]
    #[test]
    fn fast_copies_a_frame_or_two_apart_match() {
        let dir = temp("fast");
        let base = Clip::fast(21, 12);
        write(&dir.join("race.mp4"), base);
        write(
            &dir.join("race-a-frame-later.mp4"),
            Clip { ahead: 1, ..base },
        );
        write(
            &dir.join("race-two-frames-small.mp4"),
            Clip {
                ahead: 2,
                w: 480,
                h: 272,
                content_h: 272,
                kbps: 1500,
                ..base
            },
        );
        write(&dir.join("other-race.mp4"), Clip::fast(22, 12));
        write(&dir.join("third-race.mp4"), Clip::fast(23, 12));
        let mut cfg = ScanConfig::for_paths(&[&dir]);
        cfg.min_size = 0;
        cfg.use_ffmpeg = false;
        let r = run(&cfg);
        assert_eq!(
            group_names(&r),
            vec![vec![
                "race-a-frame-later.mp4",
                "race-two-frames-small.mp4",
                "race.mp4"
            ]],
            "{:?}",
            r.groups
        );
        // How much the neighbouring frames help: the same comparison with
        // only the sampled frame itself.
        let p = Progress::new();
        let print = |name: &str| fingerprint(&dir.join(name), None, None, &p).unwrap();
        let (a, b) = (print("race.mp4"), print("race-a-frame-later.mp4"));
        let alone = |f: &Fingerprint| Fingerprint {
            frames: f
                .frames
                .iter()
                .map(|s| FrameSig {
                    near: [s.hash; NEAR],
                    near_mirror: [s.mirror; NEAR],
                    ..*s
                })
                .collect(),
            ..f.clone()
        };
        let (with, without) = (
            score(&a, &b, 0, false).0,
            score(&alone(&a), &alone(&b), 0, false).0,
        );
        println!("a frame apart: {with}% with neighbours, {without}% without");
        assert!(with >= 95 && with > without, "{with} / {without}");
        // Different fast films stay far apart, even at a low setting.
        let other = print("other-race.mp4");
        let loose = Rules {
            similarity: 75,
            length_tolerance: 10,
            mirrored: true,
            ai: false,
        };
        let v = compare(&a, &other, &loose);
        assert!(!matches!(v, Verdict::Same(_)), "{v:?}");
        println!("other film: {}%", score(&a, &other, 0, false).0);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Runs FFmpeg (only in tests) to make files the Windows writer cannot.
    fn ffmpeg_make(exe: &Path, args: &[&str]) {
        let out = std::process::Command::new(exe)
            .args(["-hide_banner", "-v", "error", "-y"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// MP4 and MKV copies of a fast film, a rotated phone video, and odd
    /// files (empty, sound only, not a video, 10-bit HEVC, variable frame
    /// rate). Needs FFmpeg on the PATH to make the files; skipped without.
    #[cfg(windows)]
    #[test]
    fn containers_rotation_and_odd_files() {
        let Some(exe) = ffmpeg::locate(None) else {
            println!("FFmpeg is not on the PATH; skipped");
            return;
        };
        let dir = temp("odd");
        let s = |p: PathBuf| p.to_string_lossy().into_owned();
        let src = dir.join("source.mp4");
        write(&src, Clip::fast(31, 10));
        // Re-encoded with B-frames, then the same stream put in Matroska.
        let x264 = dir.join("clip x264 é.mp4");
        ffmpeg_make(
            &exe,
            &[
                "-i",
                &s(src.clone()),
                "-c:v",
                "libx264",
                "-bf",
                "3",
                "-pix_fmt",
                "yuv420p",
                &s(x264.clone()),
            ],
        );
        ffmpeg_make(
            &exe,
            &[
                "-i",
                &s(x264.clone()),
                "-c",
                "copy",
                &s(dir.join("clip x264.mkv")),
            ],
        );
        // Variable frame rate: about a third of the frames left out at random.
        ffmpeg_make(
            &exe,
            &[
                "-i",
                &s(src.clone()),
                "-vf",
                "select='lt(random(0),0.7)'",
                "-fps_mode",
                "vfr",
                "-c:v",
                "libx264",
                &s(dir.join("clip vfr.mp4")),
            ],
        );
        // 10-bit HEVC (Windows reads it only with the HEVC extension).
        ffmpeg_make(
            &exe,
            &[
                "-i",
                &s(src.clone()),
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p10le",
                "-x265-params",
                "log-level=error",
                &s(dir.join("clip hevc10.mkv")),
            ],
        );
        // A phone video: stored sideways, with a note to turn it; and the
        // same film turned for real.
        let phone = dir.join("phone.mp4");
        write(
            &phone,
            Clip {
                kbps: 4000,
                pan: 0.0,
                ..Clip::new(32, 8)
            },
        );
        ffmpeg_make(
            &exe,
            &[
                "-display_rotation",
                "90",
                "-i",
                &s(phone.clone()),
                "-c",
                "copy",
                &s(dir.join("phone rotated.mp4")),
            ],
        );
        ffmpeg_make(
            &exe,
            &[
                "-i",
                &s(dir.join("phone rotated.mp4")),
                "-c:v",
                "libx264",
                "-crf",
                "15",
                &s(dir.join("phone upright.mp4")),
            ],
        );
        fs::remove_file(&phone).unwrap();
        // Odd files.
        fs::write(dir.join("empty.mp4"), b"").unwrap();
        fs::write(dir.join("text.mkv"), b"not a video, only text").unwrap();
        ffmpeg_make(
            &exe,
            &[
                "-f",
                "lavfi",
                "-i",
                "sine=duration=5",
                "-c:a",
                "aac",
                &s(dir.join("sound only.mp4")),
            ],
        );

        let mut cfg = ScanConfig::for_paths(&[&dir]);
        cfg.min_size = 0;
        cfg.use_ffmpeg = true;
        cfg.ffmpeg_path = Some(exe.clone());
        // The phone video is a smooth, still picture, where a re-encode moves
        // the hashes a little more; a sideways or upside-down reading would
        // be about 55% alike.
        cfg.video_similarity = 85;
        let r = run(&cfg);
        for g in &r.groups {
            for i in &g.items {
                println!("  {} {:?}", file_name(&i.file.path), i.detail);
            }
        }
        println!("{:#?}", r.errors);
        assert_eq!(
            group_names(&r),
            vec![
                vec![
                    "clip hevc10.mkv",
                    "clip vfr.mp4",
                    "clip x264 é.mp4",
                    "clip x264.mkv",
                    "source.mp4"
                ],
                vec!["phone rotated.mp4", "phone upright.mp4"],
            ]
        );
        // The Matroska copy shows the real frame rate.
        let mkv = r.groups[0]
            .items
            .iter()
            .find(|i| file_name(&i.file.path) == "clip x264.mkv")
            .unwrap();
        assert!(
            matches!(mkv.detail, Detail::Video { fps_x100: 3000, .. }),
            "{:?}",
            mkv.detail
        );
        // The rotated video is reported upright.
        let rotated = r.groups[1]
            .items
            .iter()
            .find(|i| file_name(&i.file.path) == "phone rotated.mp4")
            .unwrap();
        assert!(
            matches!(
                rotated.detail,
                Detail::Video {
                    width: 352,
                    height: 640,
                    ..
                }
            ),
            "{:?}",
            rotated.detail
        );
        // The odd files are listed as not read; nothing else is.
        assert_eq!(r.errors.len(), 3, "{:?}", r.errors);
        for name in ["empty.mp4", "text.mkv", "sound only.mp4"] {
            assert!(r.errors.iter().any(|e| e.contains(name)), "{name}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A re-edit the frame hashes cannot see (cropped, colour graded, a
    /// logo) is found with AI matching on, and only then. A stand-in model
    /// is used; the real one has its own test in `ai`.
    #[cfg(windows)]
    #[test]
    fn ai_matching_finds_re_edits() {
        let dir = temp("ai");
        let base = Clip::new(41, 15);
        write(&dir.join("show.mp4"), base);
        write(
            &dir.join("show re-edit.mp4"),
            Clip {
                crop: 0.07,
                tint: true,
                logo: false,
                ..base
            },
        );
        write(&dir.join("other show.mp4"), Clip::new(42, 15));
        write(&dir.join("third show.mp4"), Clip::new(43, 15));
        let mut cfg = ScanConfig::for_paths(&[&dir]);
        cfg.min_size = 0;
        cfg.use_ffmpeg = false;
        cfg.cache_path = Some(dir.join("app\\hash-cache.bin"));
        let plain = run(&cfg);
        assert!(plain.groups.is_empty(), "{:?}", group_names(&plain));

        TEST_MODEL.with(|m| *m.borrow_mut() = Some(std::sync::Arc::new(ai::tests::Mock)));
        cfg.video_ai = true;
        let r = run(&cfg);
        // Cached prints without the model's view are read again.
        assert_eq!((r.cache_hits, r.files_scanned), (0, 4));
        assert_eq!(group_names(&r), vec![vec!["show re-edit.mp4", "show.mp4"]]);
        let edit = r.groups[0]
            .items
            .iter()
            .find(|i| file_name(&i.file.path) == "show re-edit.mp4")
            .unwrap();
        assert!(
            matches!(edit.detail, Detail::Video { by_ai: true, .. }),
            "{:?}",
            edit.detail
        );
        assert!(difference_hint(edit, &r.groups[0].items[0]).contains("Matched by AI"));
        // A rescan uses the cache, the model's view included.
        let again = run(&cfg);
        assert_eq!((again.cache_hits, again.bytes_read), (4, 0));
        assert_eq!(group_names(&again), group_names(&r));
        // Switched off again: the cached views are ignored.
        cfg.video_ai = false;
        assert!(run(&cfg).groups.is_empty());
        TEST_MODEL.with(|m| *m.borrow_mut() = None);
        // On, but without the files: a note, and the scan still works.
        cfg.video_ai = true;
        cfg.ai_dir = Some(dir.join("no-ai-here"));
        let r = run(&cfg);
        assert!(r.groups.is_empty());
        assert!(
            r.errors
                .iter()
                .any(|e| e.contains("AI matching was skipped")),
            "{:?}",
            r.errors
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The same with the real model, on request (it must be downloaded):
    /// `set TWINFORGE_AI_DIR=D:\somewhere` then
    /// `cargo test --release --lib videos::tests::ai_live -- --ignored --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn ai_live() {
        let Some(ai_dir) = std::env::var_os("TWINFORGE_AI_DIR").map(PathBuf::from) else {
            println!("TWINFORGE_AI_DIR is not set; skipped");
            return;
        };
        // Real photos (the ones that come with Windows): the model knows
        // natural pictures, not generated patterns.
        const WEB: &str = "C:/Windows/Web/";
        let photo =
            |name: &str| -> &'static str { Box::leak(format!("{WEB}{name}").into_boxed_str()) };
        let film = |names: &[&str]| -> &'static [&'static str] {
            Box::leak(
                names
                    .iter()
                    .map(|n| photo(n))
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
            )
        };
        let films = [
            film(&["Screen/img100.jpg", "Screen/img101.jpg"]),
            film(&["Screen/img102.jpg", "Screen/img103.jpg"]),
            film(&["Screen/img105.jpg", "Wallpaper/Spotlight/img50.jpg"]),
            film(&["Wallpaper/ThemeB/img24.jpg", "Wallpaper/ThemeB/img27.jpg"]),
            film(&["Wallpaper/ThemeB/img25.jpg", "Wallpaper/ThemeC/img31.jpg"]),
        ];
        if films
            .iter()
            .any(|f| f.iter().any(|p| !Path::new(p).is_file()))
        {
            println!("the Windows photos are not there; skipped");
            return;
        }
        let dir = temp("ai-live");
        let base = Clip {
            photos: films[0],
            ..Clip::new(0, 12)
        };
        write(&dir.join("show.mp4"), base);
        write(
            &dir.join("show re-edit.mp4"),
            Clip {
                crop: 0.1,
                tint: true,
                logo: true,
                ..base
            },
        );
        let fast = Clip {
            photos: films[1],
            ..Clip::fast(0, 12)
        };
        write(&dir.join("race.mp4"), fast);
        write(
            &dir.join("race re-edit.mp4"),
            Clip {
                crop: 0.1,
                tint: true,
                logo: true,
                ahead: 1,
                ..fast
            },
        );
        for (k, f) in films[2..].iter().enumerate() {
            write(
                &dir.join(format!("other {k}.mp4")),
                Clip {
                    photos: f,
                    ..Clip::new(0, 12)
                },
            );
        }
        let mut cfg = ScanConfig::for_paths(&[&dir]);
        cfg.min_size = 0;
        cfg.use_ffmpeg = false;
        cfg.video_ai = true;
        cfg.ai_dir = Some(ai_dir);
        let started = std::time::Instant::now();
        let r = run(&cfg);
        println!(
            "{:.1} s, errors {:?}",
            started.elapsed().as_secs_f64(),
            r.errors
        );
        for g in &r.groups {
            for i in &g.items {
                println!("  {} {:?}", file_name(&i.file.path), i.detail);
            }
        }
        assert_eq!(
            group_names(&r),
            vec![
                vec!["race re-edit.mp4", "race.mp4"],
                vec!["show re-edit.mp4", "show.mp4"]
            ]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Cancelling stops a scan that is in the middle of a long video quickly.
    #[cfg(windows)]
    #[test]
    fn cancel_is_quick() {
        let dir = temp("cancel");
        for k in 0..3 {
            write(
                &dir.join(format!("long {k}.mp4")),
                Clip {
                    w: 320,
                    h: 176,
                    content_h: 176,
                    kbps: 300,
                    ..Clip::new(50 + k, 120)
                },
            );
        }
        let mut cfg = ScanConfig::for_paths(&[&dir]);
        cfg.min_size = 0;
        cfg.threads = 1;
        let p = std::sync::Arc::new(Progress::new());
        let started = std::time::Instant::now();
        let scan = {
            let (cfg, p) = (cfg.clone(), p.clone());
            std::thread::spawn(move || scan_with(&cfg, &Guard::none(), &p))
        };
        std::thread::sleep(std::time::Duration::from_millis(400));
        p.cancel();
        let cancelled_at = started.elapsed();
        let r = scan.join().unwrap();
        let after = started.elapsed() - cancelled_at;
        assert!(r.cancelled && r.groups.is_empty());
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(after.as_secs_f64() < 2.0, "{after:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exact_dates_tell_rewrites_apart() {
        let dir = temp("dates");
        let f = dir.join("a.mp4");
        fs::write(&f, b"0123456789").unwrap();
        let second = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let file = fs::File::options().write(true).open(&f).unwrap();
        file.set_modified(second + std::time::Duration::from_millis(100))
            .unwrap();
        let first = exact_modified(&f, 0);
        file.set_modified(second + std::time::Duration::from_millis(700))
            .unwrap();
        drop(file);
        // The same second, the same size: still a different date.
        assert_ne!(exact_modified(&f, 0), first);
        assert_eq!(first / 10_000_000, 1_700_000_000);
        assert_eq!(exact_modified(&dir.join("missing"), 5), 50_000_000);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn thumbnails_and_cancel() {
        let dir = temp("thumb");
        write(&dir.join("a.mp4"), Clip::new(3, 6));
        let t = load_thumbnail(&dir.join("a.mp4"), 96).expect("a preview frame");
        assert_eq!((t.full_width, t.full_height), (640, 352));
        assert_eq!(t.width, 96);
        assert!((52..=54).contains(&t.height), "{}", t.height);
        assert_eq!(t.rgba.len() as u32, t.width * t.height * 4);
        assert!(load_thumbnail(&dir.join("missing.mp4"), 96).is_none());
        let p = Progress::new();
        p.cancel();
        let r = scan_with(&ScanConfig::for_paths(&[&dir]), &Guard::none(), &p);
        assert!(r.cancelled && r.groups.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Prints how every pair of videos in a folder compares, on request:
    /// `set TWINFORGE_VIDEO_DIR=...` then
    /// `cargo test --release --lib videos::tests::pairs -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn pairs() {
        let Some(dir) = std::env::var_os("TWINFORGE_VIDEO_DIR") else {
            return;
        };
        let p = Progress::new();
        let exe = ffmpeg::locate(None);
        let mut prints: Vec<(String, Fingerprint)> = Vec::new();
        for e in fs::read_dir(dir).unwrap().flatten() {
            let path = e.path();
            if is_video(&path) {
                if let Ok(mut s) = Source::open(&path, GRID_SIZE, None) {
                    let run = s.frames_from(1000, 6, &|| false).unwrap_or_default();
                    let t: Vec<u64> = run.iter().map(|f| f.time_ms).collect();
                    let i = s.info();
                    println!(
                        "{}: {} x {}, turns {}, frames from 1 s at {t:?}",
                        file_name(&path),
                        i.width,
                        i.height,
                        i.turns
                    );
                }
                match fingerprint(&path, exe.as_deref(), None, &p) {
                    Ok(f) => prints.push((file_name(&path), f)),
                    Err(e) => println!("{}: {e}", file_name(&path)),
                }
            }
        }
        let rules = Rules {
            similarity: 90,
            length_tolerance: 100,
            mirrored: true,
            ai: false,
        };
        for (n, f) in &prints {
            let blank = f.frames.iter().filter(|x| x.blank).count();
            let times: Vec<u32> = f.frames.iter().take(4).map(|x| x.time_ms).collect();
            println!(
                "{n}: {} ms, {} frames, {blank} blank, {} fps, times {times:?}",
                f.info.duration_ms,
                f.frames.len(),
                f.info.fps_x100
            );
        }
        for i in 0..prints.len() {
            for j in i + 1..prints.len() {
                let (a, b) = if prints[i].1.info.duration_ms <= prints[j].1.info.duration_ms {
                    (&prints[i], &prints[j])
                } else {
                    (&prints[j], &prints[i])
                };
                let v = compare(&a.1, &b.1, &rules);
                let (s0, c0) = score(&a.1, &b.1, 0, false);
                println!("{} vs {}: {v:?}  (at 0: {s0}% over {c0})", a.0, b.0);
                if std::env::var_os("TWINFORGE_CHECK").is_some() {
                    let dir = PathBuf::from(std::env::var_os("TWINFORGE_VIDEO_DIR").unwrap());
                    for m in [false, true] {
                        let hint = Match {
                            similarity: 0,
                            mirrored: m,
                            offset_ms: 0,
                            ai: false,
                        };
                        let r = check(
                            &a.1,
                            &b.1,
                            &dir.join(&b.0),
                            hint,
                            &rules,
                            exe.as_deref(),
                            &p,
                        );
                        println!("    check(mirror {m}): {r:?}");
                    }
                }
            }
        }
    }

    /// FFmpeg (only when it is on this PC) reads the same frames as Windows.
    #[cfg(windows)]
    #[test]
    fn ffmpeg_and_windows_agree() {
        let Some(exe) = ffmpeg::locate(None) else {
            println!("FFmpeg is not on the PATH; skipped");
            return;
        };
        let dir = temp("ffmpeg");
        let path = dir.join("a.mp4");
        write(&path, Clip::new(9, 12));
        let p = Progress::new();
        let by_windows = fingerprint(&path, None, None, &p).unwrap();
        let info = ffmpeg::probe(&exe, &path).unwrap();
        assert_eq!((info.width, info.height), (640, 352));
        assert!((11_500..=12_500).contains(&info.duration_ms));
        let mut source = Source::Ffmpeg {
            exe: exe.clone(),
            path: path.clone(),
            info,
            size: (GRID, GRID),
        };
        let by_ffmpeg = fingerprint_from(&mut source, None, &p).unwrap();
        assert_eq!(by_ffmpeg.frames.len(), by_windows.frames.len());
        let rules = Rules {
            similarity: 90,
            length_tolerance: 10,
            mirrored: false,
            ai: false,
        };
        match compare(&by_windows, &by_ffmpeg, &rules) {
            Verdict::Same(m) => assert!(m.similarity >= 95, "{m:?}"),
            v => panic!("{v:?}"),
        }
        let frames = source.frames_between(2000, 3000, 250, &p).unwrap();
        assert!((4..=5).contains(&frames.len()), "{}", frames.len());
        fs::remove_dir_all(&dir).unwrap();
    }
}
