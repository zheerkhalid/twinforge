//! Video frames through Windows Media Foundation, the video engine that every
//! Windows 10 and 11 PC has (the Films & TV app and File Explorer use it).
//! No extra download: MP4, MOV, M4V, WMV, AVI, MKV, 3GP and MPEG-TS open
//! with the codecs Windows brings (H.264, HEVC when the free extension is
//! installed, MPEG-4, WMV, VC-1, MJPEG, ...).
//!
//! The reader asks Windows to convert and scale each frame to a small RGB
//! picture, so a 4K video costs little more than a small one. A writer is
//! included as well; the tests use it to make their own sample videos.

#[cfg(not(windows))]
use std::path::Path;

/// The error of a read that was stopped on purpose (cancel or time limit).
pub const STOPPED: &str = "stopped";

/// What is known about a video stream before any frame is decoded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    /// Size as shown (already turned upright).
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    /// Frames per second times 100, 0 = unknown.
    pub fps_x100: u32,
    /// Short codec name, empty when unknown.
    pub codec: String,
    /// Clockwise quarter turns the file asks for to show it upright (0..=3);
    /// Windows and FFmpeg hand out the frames already turned.
    pub turns: u8,
}

/// One decoded frame, RGB, top row first, `width * height * 3` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    /// Where in the video the frame really is.
    pub time_ms: u64,
}

impl Frame {
    /// The frame turned clockwise by `turns` quarter turns.
    pub fn turned(self, turns: u8) -> Frame {
        let turns = turns % 4;
        if turns == 0 {
            return self;
        }
        let (w, h) = (self.width as usize, self.height as usize);
        let (nw, nh) = if turns % 2 == 1 { (h, w) } else { (w, h) };
        let mut out = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = match turns {
                    1 => (h - 1 - y, x),
                    2 => (w - 1 - x, h - 1 - y),
                    _ => (y, w - 1 - x),
                };
                let s = (y * w + x) * 3;
                let d = (dy * nw + dx) * 3;
                out[d..d + 3].copy_from_slice(&self.rgb[s..s + 3]);
            }
        }
        Frame {
            width: nw as u32,
            height: nh as u32,
            rgb: out,
            time_ms: self.time_ms,
        }
    }
}

/// A short, readable name for a Media Foundation video subtype. The subtype
/// is usually a FourCC in the first four bytes of the GUID.
pub fn codec_name(fourcc: [u8; 4]) -> String {
    let text: String = fourcc
        .iter()
        .map(|&b| b as char)
        .collect::<String>()
        .trim_end_matches(['\0', ' '])
        .to_uppercase();
    match text.as_str() {
        "H264" | "AVC1" | "X264" => "H.264".into(),
        "HEVC" | "HVC1" | "HEV1" | "H265" => "HEVC".into(),
        "AV01" => "AV1".into(),
        "VP90" | "VP09" => "VP9".into(),
        "VP80" | "VP08" => "VP8".into(),
        "MP4V" | "MP4S" | "M4S2" | "XVID" | "DIVX" | "DX50" | "FMP4" => "MPEG-4".into(),
        "MP43" | "MP42" => "MPEG-4 v3".into(),
        "MPG1" => "MPEG-1".into(),
        "MPG2" | "MP2V" => "MPEG-2".into(),
        "WMV1" | "WMV2" | "WMV3" => "WMV".into(),
        "WVC1" => "VC-1".into(),
        "MJPG" => "MJPEG".into(),
        "H263" => "H.263".into(),
        "DVSD" | "DV25" | "DV50" | "DVH1" => "DV".into(),
        _ if text.chars().all(|c| c.is_ascii_alphanumeric()) && !text.is_empty() => text,
        _ => String::new(),
    }
}

#[cfg(windows)]
mod imp {
    use super::STOPPED;
    use super::{codec_name, Frame, VideoInfo};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::Once;
    use windows::core::Interface;
    use windows::core::{GUID, PCWSTR, PROPVARIANT};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
    const SOURCE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;
    /// After a jump, Windows lands on the key frame before the wanted moment
    /// and decodes forward from there; never more than this many frames.
    const MAX_FORWARD: u32 = 1800;
    /// A wanted moment less than this far ahead is reached by reading on
    /// instead of jumping (jumping restarts at a key frame).
    const READ_ON_MS: u64 = 2500;

    /// COM and Media Foundation are set up once per thread / per process.
    pub fn start() -> Result<(), String> {
        thread_local! {
            static COM: () = {
                // SAFETY: plain COM initialisation for this thread.
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
            };
        }
        COM.with(|_| ());
        static START: Once = Once::new();
        static mut OK: bool = false;
        START.call_once(|| {
            // SAFETY: one-time start of Media Foundation for the process; it is
            // never shut down (the process ends instead).
            unsafe {
                OK = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
            }
        });
        // SAFETY: written once inside `call_once`, only read afterwards.
        if unsafe { OK } {
            Ok(())
        } else {
            Err("Windows Media Foundation is not available on this PC".into())
        }
    }

    fn fail(e: windows::core::Error) -> String {
        format!("Windows could not read this video: {}", e.message())
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// An open video. Frames can be asked for in any order; asking in
    /// increasing order is fastest.
    pub struct Reader {
        reader: IMFSourceReader,
        pub info: VideoInfo,
        /// Size of the decoded frames before turning upright.
        out_w: u32,
        out_h: u32,
        stride: i32,
        /// Timestamp of the last frame read (100 ns), `None` before the first.
        last: Option<i64>,
        ended: bool,
    }

    impl Reader {
        /// Opens a video. Frames come out scaled to fit `max_side` (keeping
        /// the shape), or exactly `exact` (w, h) when given.
        pub fn open(
            path: &Path,
            max_side: u32,
            exact: Option<(u32, u32)>,
        ) -> Result<Reader, String> {
            start()?;
            // SAFETY: COM calls on objects created here; the path buffer
            // outlives the call that reads it.
            unsafe {
                let mut attrs: Option<IMFAttributes> = None;
                MFCreateAttributes(&mut attrs, 2).map_err(fail)?;
                let attrs = attrs.ok_or("Windows could not prepare the video reader")?;
                // Colour conversion, deinterlacing and scaling in software.
                attrs
                    .SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
                    .map_err(fail)?;
                let w = wide(path);
                let reader =
                    MFCreateSourceReaderFromURL(PCWSTR(w.as_ptr()), &attrs).map_err(fail)?;
                reader.SetStreamSelection(ALL, false).map_err(fail)?;
                reader
                    .SetStreamSelection(VIDEO, true)
                    .map_err(|_| "the file has no picture track".to_string())?;
                let native = reader
                    .GetNativeMediaType(VIDEO, 0)
                    .map_err(|_| "the file has no picture track".to_string())?;
                let size = native.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let (sw, sh) = ((size >> 32) as u32, size as u32);
                if sw == 0 || sh == 0 || sw > 16_384 || sh > 16_384 {
                    return Err("the video has an impossible frame size".into());
                }
                let rate = native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                let (num, den) = ((rate >> 32) as u64, (rate as u32) as u64);
                let fps_x100 = if den > 0 && num > 0 {
                    ((num * 100 + den / 2) / den).min(100_000) as u32
                } else {
                    0
                };
                let sub = native.GetGUID(&MF_MT_SUBTYPE).unwrap_or(GUID::zeroed());
                let codec = codec_name(sub.data1.to_le_bytes());
                let rotation = native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0);
                let turns = ((rotation % 360) / 90) as u8;
                let duration = reader
                    .GetPresentationAttribute(SOURCE, &MF_PD_DURATION)
                    .ok()
                    .and_then(|v| u64::try_from(&v).ok())
                    .unwrap_or(0);
                // The video processor turns rotated (phone) videos upright
                // itself, so the frames are asked for in the upright shape.
                let (shown_w, shown_h) = if turns % 2 == 1 { (sh, sw) } else { (sw, sh) };
                let (want_w, want_h) = match exact {
                    Some((w, h)) => (w.max(2), h.max(2)),
                    None => crate::wic::fit(shown_w, shown_h, max_side.max(16)),
                };
                // RGB32 rows must be whole; even sizes keep every converter happy.
                let (want_w, want_h) = ((want_w + 1) & !1, (want_h + 1) & !1);
                let out = MFCreateMediaType().map_err(fail)?;
                out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .map_err(fail)?;
                out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
                    .map_err(fail)?;
                out.SetUINT64(&MF_MT_FRAME_SIZE, ((want_w as u64) << 32) | want_h as u64)
                    .map_err(fail)?;
                out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
                    .map_err(fail)?;
                if reader.SetCurrentMediaType(VIDEO, None, &out).is_err() {
                    // Some converters cannot scale: take the frames at full size.
                    let plain = MFCreateMediaType().map_err(fail)?;
                    plain
                        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                        .map_err(fail)?;
                    plain
                        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
                        .map_err(fail)?;
                    reader
                        .SetCurrentMediaType(VIDEO, None, &plain)
                        .map_err(|e| {
                            format!(
                                "Windows has no decoder for this video ({}): {}",
                                if codec.is_empty() {
                                    "unknown format"
                                } else {
                                    &codec
                                },
                                e.message()
                            )
                        })?;
                }
                // The video processor converts the frame rate to the one the
                // file states. Matroska files often state half the real rate,
                // and every other frame would be dropped: switch that off.
                if let Ok(ex) = reader.cast::<IMFSourceReaderEx>() {
                    for i in 0..8 {
                        let mut t: Option<IMFTransform> = None;
                        if ex.GetTransformForStream(VIDEO, i, None, &mut t).is_err() {
                            break;
                        }
                        if let Some(a) = t.and_then(|t| t.GetAttributes().ok()) {
                            let _ = a.SetUINT32(&MF_XVP_DISABLE_FRC, 1);
                        }
                    }
                }
                let current = reader.GetCurrentMediaType(VIDEO).map_err(fail)?;
                let size = current.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let (out_w, out_h) = ((size >> 32) as u32, size as u32);
                if out_w == 0 || out_h == 0 {
                    return Err("Windows could not prepare the frames of this video".into());
                }
                let stride = current
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .map(|s| s as i32)
                    .unwrap_or((out_w * 4) as i32);
                let (width, height) = (shown_w, shown_h);
                Ok(Reader {
                    reader,
                    info: VideoInfo {
                        width,
                        height,
                        duration_ms: duration / 10_000,
                        fps_x100,
                        codec,
                        turns,
                    },
                    out_w,
                    out_h,
                    stride,
                    last: None,
                    ended: false,
                })
            }
        }

        fn seek(&mut self, ms: u64) -> Result<(), String> {
            let pos = PROPVARIANT::from(ms as i64 * 10_000);
            // SAFETY: COM call with values that live for the call.
            unsafe {
                self.reader
                    .SetCurrentPosition(&GUID::zeroed(), &pos)
                    .map_err(fail)?;
            }
            self.last = None;
            self.ended = false;
            Ok(())
        }

        /// Reads the next frame; `Ok(None)` at the end of the video.
        pub fn next_frame(&mut self) -> Result<Option<Frame>, String> {
            if self.ended {
                return Ok(None);
            }
            // SAFETY: COM calls; the locked buffer is only read within its
            // reported length and unlocked before it is released.
            unsafe {
                for _ in 0..64 {
                    let (mut flags, mut ts) = (0u32, 0i64);
                    let mut sample: Option<IMFSample> = None;
                    self.reader
                        .ReadSample(
                            VIDEO,
                            0,
                            None,
                            Some(&mut flags),
                            Some(&mut ts),
                            Some(&mut sample),
                        )
                        .map_err(fail)?;
                    if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                        return Err("Windows stopped reading this video halfway".into());
                    }
                    let Some(sample) = sample else {
                        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                            self.ended = true;
                            return Ok(None);
                        }
                        continue;
                    };
                    self.last = Some(ts);
                    let buffer = sample.ConvertToContiguousBuffer().map_err(fail)?;
                    let mut ptr: *mut u8 = std::ptr::null_mut();
                    let mut len = 0u32;
                    buffer.Lock(&mut ptr, None, Some(&mut len)).map_err(fail)?;
                    let (w, h) = (self.out_w as usize, self.out_h as usize);
                    let pitch = self.stride.unsigned_abs() as usize;
                    let frame = if ptr.is_null() || pitch < w * 4 || (len as usize) < pitch * h {
                        None
                    } else {
                        let data = std::slice::from_raw_parts(ptr, len as usize);
                        let mut rgb = vec![0u8; w * h * 3];
                        for y in 0..h {
                            // A negative stride means the rows are stored bottom up.
                            let sy = if self.stride < 0 { h - 1 - y } else { y };
                            let row = &data[sy * pitch..sy * pitch + w * 4];
                            for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                                let d = (y * w + x) * 3;
                                rgb[d] = px[2];
                                rgb[d + 1] = px[1];
                                rgb[d + 2] = px[0];
                            }
                        }
                        Some(Frame {
                            width: w as u32,
                            height: h as u32,
                            rgb,
                            time_ms: (ts.max(0) / 10_000) as u64,
                        })
                    };
                    let _ = buffer.Unlock();
                    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                        self.ended = true;
                    }
                    return match frame {
                        // Already upright (see `open`).
                        Some(f) => Ok(Some(f)),
                        None => Err("a frame of this video has an unexpected layout".into()),
                    };
                }
            }
            Err("Windows returned no frames for this video".into())
        }

        /// The first frame at or after `ms`, or the last frame when the
        /// video ends earlier. `None` when nothing could be decoded there.
        pub fn frame_at(&mut self, ms: u64) -> Result<Option<Frame>, String> {
            self.frame_at_until(ms, &|| false)
        }

        /// [`Reader::frame_at`] that gives up (with an error) as soon as
        /// `stop` says so: on cancel, or when a file takes far too long.
        pub fn frame_at_until(
            &mut self,
            ms: u64,
            stop: &dyn Fn() -> bool,
        ) -> Result<Option<Frame>, String> {
            let target = ms as i64 * 10_000;
            let close_ahead = matches!(self.last, Some(t) if t < target && ((target - t) / 10_000) as u64 <= READ_ON_MS);
            if !close_ahead {
                // Windows refuses a jump past the end: go to the last
                // stretch and read to the final frame instead.
                let end = self.info.duration_ms;
                let to = if end > 0 && ms + 500 >= end {
                    end.saturating_sub(1500)
                } else {
                    ms
                };
                self.seek(to)?;
            }
            // Half a frame early counts as "there".
            let half = if self.info.fps_x100 > 0 {
                (500_000_000i64 / self.info.fps_x100 as i64).max(1)
            } else {
                200_000
            };
            let mut previous: Option<Frame> = None;
            for n in 0..MAX_FORWARD {
                if n % 8 == 7 && stop() {
                    return Err(STOPPED.into());
                }
                match self.next_frame()? {
                    None => return Ok(previous),
                    Some(f) => {
                        if f.time_ms as i64 * 10_000 + half >= target {
                            return Ok(Some(f));
                        }
                        previous = Some(f);
                    }
                }
            }
            Ok(previous)
        }
    }

    /// Writes a video file (MP4 with H.264, or WMV for a `.wmv` name) from
    /// RGB frames. Used by the tests and the self-test to make sample videos.
    pub fn write_video(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        frames: &mut dyn FnMut(u32) -> Option<Vec<u8>>,
    ) -> Result<u32, String> {
        start()?;
        let wmv = crate::util::extension(path) == "wmv";
        // SAFETY: COM calls on objects created here; every buffer is locked
        // and filled within its allocated length.
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2).map_err(fail)?;
            let attrs = attrs.ok_or("no attributes")?;
            attrs
                .SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)
                .map_err(fail)?;
            attrs
                .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 0)
                .map_err(fail)?;
            let w = wide(path);
            let writer =
                MFCreateSinkWriterFromURL(PCWSTR(w.as_ptr()), None, &attrs).map_err(fail)?;
            let kind = |sub: &GUID| -> Result<IMFMediaType, String> {
                let t = MFCreateMediaType().map_err(fail)?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .map_err(fail)?;
                t.SetGUID(&MF_MT_SUBTYPE, sub).map_err(fail)?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                    .map_err(fail)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)
                    .map_err(fail)?;
                t.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)
                    .map_err(fail)?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
                    .map_err(fail)?;
                Ok(t)
            };
            let out = kind(if wmv {
                &MFVideoFormat_WMV3
            } else {
                &MFVideoFormat_H264
            })?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).map_err(fail)?;
            let stream = writer.AddStream(&out).map_err(fail)?;
            let input = kind(&MFVideoFormat_RGB32)?;
            input
                .SetUINT32(&MF_MT_DEFAULT_STRIDE, width * 4)
                .map_err(fail)?;
            writer
                .SetInputMediaType(stream, &input, None)
                .map_err(fail)?;
            writer.BeginWriting().map_err(fail)?;
            let length = width * height * 4;
            let step = 10_000_000i64 / fps.max(1) as i64;
            let mut n = 0u32;
            while let Some(rgb) = frames(n) {
                if rgb.len() != (width * height * 3) as usize {
                    return Err("frame has the wrong size".into());
                }
                let buffer = MFCreateMemoryBuffer(length).map_err(fail)?;
                let mut ptr: *mut u8 = std::ptr::null_mut();
                buffer.Lock(&mut ptr, None, None).map_err(fail)?;
                let dst = std::slice::from_raw_parts_mut(ptr, length as usize);
                for (px, out) in rgb
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<4>().0.iter_mut())
                {
                    out.copy_from_slice(&[px[2], px[1], px[0], 255]);
                }
                buffer.Unlock().map_err(fail)?;
                buffer.SetCurrentLength(length).map_err(fail)?;
                let sample = MFCreateSample().map_err(fail)?;
                sample.AddBuffer(&buffer).map_err(fail)?;
                sample.SetSampleTime(n as i64 * step).map_err(fail)?;
                sample.SetSampleDuration(step).map_err(fail)?;
                writer.WriteSample(stream, &sample).map_err(fail)?;
                n += 1;
            }
            writer.Finalize().map_err(fail)?;
            Ok(n)
        }
    }
}

#[cfg(windows)]
pub use imp::{start, write_video, Reader};

#[cfg(not(windows))]
pub struct Reader {
    pub info: VideoInfo,
}

#[cfg(not(windows))]
impl Reader {
    pub fn open(_: &Path, _: u32, _: Option<(u32, u32)>) -> Result<Reader, String> {
        Err("videos need Windows".into())
    }
    pub fn frame_at(&mut self, _: u64) -> Result<Option<Frame>, String> {
        Ok(None)
    }
    pub fn next_frame(&mut self) -> Result<Option<Frame>, String> {
        Ok(None)
    }
    pub fn frame_at_until(
        &mut self,
        _: u64,
        _: &dyn Fn() -> bool,
    ) -> Result<Option<Frame>, String> {
        Ok(None)
    }
}

#[cfg(not(windows))]
pub fn write_video(
    _: &Path,
    _: u32,
    _: u32,
    _: u32,
    _: u32,
    _: &mut dyn FnMut(u32) -> Option<Vec<u8>>,
) -> Result<u32, String> {
    Err("videos need Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_names() {
        assert_eq!(codec_name(*b"H264"), "H.264");
        assert_eq!(codec_name(*b"hvc1"), "HEVC");
        assert_eq!(codec_name(*b"WMV3"), "WMV");
        assert_eq!(codec_name(*b"MP4V"), "MPEG-4");
        assert_eq!(codec_name(*b"ABCD"), "ABCD");
        assert_eq!(codec_name([0x16, 0, 0, 0]), "");
    }

    #[test]
    fn turning_frames() {
        // 3 x 2 frame, pixel value = index.
        let f = Frame {
            width: 3,
            height: 2,
            rgb: (0..6u8).flat_map(|v| [v, v, v]).collect(),
            time_ms: 5,
        };
        let r = f.clone().turned(1);
        assert_eq!((r.width, r.height), (2, 3));
        // Clockwise: the bottom-left pixel (3) becomes the top-left.
        let first: Vec<u8> = r.rgb.chunks(3).map(|p| p[0]).collect();
        assert_eq!(first, [3, 0, 4, 1, 5, 2]);
        assert_eq!(f.clone().turned(2).turned(2), f);
        assert_eq!(f.clone().turned(1).turned(3), f);
        assert_eq!(f.clone().turned(4), f);
    }

    #[cfg(windows)]
    #[test]
    fn writes_and_reads_a_video() {
        let dir = std::env::temp_dir().join(format!("twinforge-mf-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bars.mp4");
        // Top half white, bottom half black; a grey square walks right.
        let (w, h) = (320u32, 176u32);
        let n = write_video(&path, w, h, 10, 600_000, &mut |i| {
            (i < 40).then(|| {
                let mut rgb = vec![0u8; (w * h * 3) as usize];
                for y in 0..h {
                    for x in 0..w {
                        let v = if y < h / 2 { 240 } else { 15 };
                        let sq = x >= i * 6 && x < i * 6 + 40 && (120..160).contains(&y);
                        let v = if sq { 128 } else { v };
                        let d = ((y * w + x) * 3) as usize;
                        rgb[d..d + 3].copy_from_slice(&[v, v, v]);
                    }
                }
                rgb
            })
        })
        .expect("Windows writes an H.264 video");
        assert_eq!(n, 40);
        let mut r = Reader::open(&path, 64, None).expect("Windows reads it back");
        assert_eq!((r.info.width, r.info.height), (320, 176));
        assert!(
            (3900..=4100).contains(&r.info.duration_ms),
            "{}",
            r.info.duration_ms
        );
        assert_eq!(r.info.fps_x100, 1000);
        assert_eq!(r.info.codec, "H.264");
        let f = r.frame_at(1000).unwrap().expect("a frame at 1 s");
        assert!(
            (f.width, f.height) == (64, 36) || (f.width, f.height) == (64, 35) || f.width <= 64
        );
        assert!((1000..1200).contains(&f.time_ms), "{}", f.time_ms);
        let at = |x: u32, y: u32| f.rgb[((y * f.width + x) * 3) as usize];
        assert!(at(5, 2) > 200, "top is bright: {}", at(5, 2));
        assert!(
            at(5, f.height - 2) < 50,
            "bottom is dark: {}",
            at(5, f.height - 2)
        );
        // Backwards and past the end.
        assert!(r.frame_at(200).unwrap().is_some());
        let last = r
            .frame_at(60_000)
            .unwrap()
            .expect("past the end gives the last frame");
        assert!(last.time_ms >= 3800, "{}", last.time_ms);
        // Exact output size for fingerprints.
        let mut r = Reader::open(&path, 0, Some((64, 64))).unwrap();
        let f = r.frame_at(0).unwrap().unwrap();
        assert_eq!((f.width, f.height), (64, 64));
        std::fs::write(dir.join("broken.mp4"), b"not a video at all").unwrap();
        assert!(Reader::open(&dir.join("broken.mp4"), 64, None).is_err());
        assert!(Reader::open(&dir.join("missing.mp4"), 64, None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
