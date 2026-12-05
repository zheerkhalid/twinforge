//! Optional help from FFmpeg for video types Windows cannot open (WebM/VP9
//! without the Store extension, FLV, old DivX, ...).
//!
//! TwinForge never downloads or ships FFmpeg. It is used only when the user
//! already has `ffmpeg.exe`, either at the place chosen in Settings or on the
//! PATH. Every call is a separate, windowless `ffmpeg.exe` process with a time
//! limit; the process is ended if it takes too long.

use crate::mf::{Frame, VideoInfo};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long one FFmpeg call may take.
const TIME_LIMIT: Duration = Duration::from_secs(30);

/// The ffmpeg.exe to use: the chosen file if it exists, else the first one on
/// the PATH. `None` when there is none.
pub fn locate(chosen: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = chosen {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("ffmpeg.exe"))
        .find(|p| p.is_file())
}

/// Runs ffmpeg and returns (stdout, stderr). Ends the process after the time
/// limit, or as soon as `stop` says so (the scan was cancelled).
fn run(exe: &Path, args: &[String], stop: &dyn Fn() -> bool) -> Result<(Vec<u8>, String), String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("FFmpeg could not be started: {e}"))?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(e) = err.as_mut() {
            // Only the start matters; a very chatty run must not fill memory.
            let _ = e.take(256 * 1024).read_to_end(&mut buf);
            let _ = std::io::copy(e, &mut std::io::sink());
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > TIME_LIMIT => {
                // Our own child process, started just above.
                let _ = child.kill();
                let _ = child.wait();
                return Err("FFmpeg took too long and was stopped".into());
            }
            Ok(None) if stop() => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(crate::mf::STOPPED.into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("FFmpeg failed: {e}"));
            }
        }
    }
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok((stdout, stderr))
}

fn secs(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// Reads "HH:MM:SS.xx" into milliseconds.
fn clock_ms(text: &str) -> Option<u64> {
    let mut parts = text.trim().split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    Some(((h * 3600.0 + m * 60.0 + s) * 1000.0).round() as u64)
}

fn codec_from(name: &str) -> String {
    match name {
        "h264" => "H.264".into(),
        "hevc" => "HEVC".into(),
        "av1" => "AV1".into(),
        "vp9" => "VP9".into(),
        "vp8" => "VP8".into(),
        "mpeg4" | "msmpeg4v3" | "msmpeg4v2" => "MPEG-4".into(),
        "mpeg1video" => "MPEG-1".into(),
        "mpeg2video" => "MPEG-2".into(),
        "wmv1" | "wmv2" | "wmv3" => "WMV".into(),
        "vc1" => "VC-1".into(),
        "mjpeg" => "MJPEG".into(),
        "flv1" => "FLV".into(),
        "theora" => "Theora".into(),
        "prores" => "ProRes".into(),
        other => other.to_uppercase(),
    }
}

/// Understands what `ffmpeg -i <file>` prints about a file.
pub fn parse_info(text: &str) -> Result<VideoInfo, String> {
    let mut info = VideoInfo::default();
    let mut video = false;
    let mut rotation = 0i32;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Duration:") {
            info.duration_ms = clock_ms(rest.split(',').next().unwrap_or("")).unwrap_or(0);
        } else if line.starts_with("Stream #") && line.contains(": Video: ") && !video {
            if line.contains("(attached pic)") {
                continue; // cover art, not the film
            }
            video = true;
            let after = line.split(": Video: ").nth(1).unwrap_or("");
            info.codec = codec_from(after.split([' ', ',']).next().unwrap_or(""));
            for token in after.split([' ', ',']) {
                if let Some((w, h)) = token.split_once('x') {
                    if let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) {
                        if info.width == 0 && w > 0 && h > 0 {
                            info.width = w;
                            info.height = h;
                        }
                    }
                }
            }
            let words: Vec<&str> = after.split([' ', ',']).filter(|w| !w.is_empty()).collect();
            for pair in words.windows(2) {
                if pair[1] == "fps" {
                    if let Ok(f) = pair[0].parse::<f64>() {
                        info.fps_x100 = (f * 100.0).round() as u32;
                    }
                }
            }
        } else if video && line.contains("rotation of") {
            if let Some(v) = line
                .split("rotation of")
                .nth(1)
                .and_then(|r| r.split_whitespace().next())
                .and_then(|r| r.parse::<f64>().ok())
            {
                rotation = v.round() as i32;
            }
        }
    }
    if !video || info.width == 0 {
        return Err("FFmpeg found no picture track in this file".into());
    }
    if info.duration_ms == 0 {
        return Err("FFmpeg could not tell how long this video is".into());
    }
    // FFmpeg turns frames upright itself; only the reported size needs it.
    if rotation.rem_euclid(180) == 90 {
        std::mem::swap(&mut info.width, &mut info.height);
    }
    Ok(info)
}

/// What FFmpeg says about a video.
pub fn probe(exe: &Path, path: &Path) -> Result<VideoInfo, String> {
    let args = vec![
        "-hide_banner".to_string(),
        "-nostdin".into(),
        "-i".into(),
        path.to_string_lossy().into_owned(),
    ];
    let (_, err) = run(exe, &args, &|| false)?;
    parse_info(&err)
}

fn frame_args(path: &Path, from_ms: u64, extra: &[String]) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".to_string(),
        "-nostdin".into(),
        "-v".into(),
        "error".into(),
        "-ss".into(),
        secs(from_ms),
        "-i".into(),
        path.to_string_lossy().into_owned(),
    ];
    args.extend_from_slice(extra);
    args.extend([
        "-an".into(),
        "-sn".into(),
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "rgb24".into(),
        "pipe:1".into(),
    ]);
    args
}

/// Up to `count` frames in a row from `ms` on, scaled to exactly `w` x `h`.
/// Only the first frame's time is known exactly; the others follow it.
pub fn frames_at(
    exe: &Path,
    path: &Path,
    ms: u64,
    count: u32,
    w: u32,
    h: u32,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<Frame>, String> {
    let extra = vec![
        "-frames:v".to_string(),
        count.max(1).to_string(),
        "-vf".into(),
        format!("scale={w}:{h}:flags=area"),
    ];
    let (out, _) = run(exe, &frame_args(path, ms, &extra), stop)?;
    let len = (w * h * 3) as usize;
    Ok(out
        .chunks_exact(len)
        .take(count.max(1) as usize)
        .map(|rgb| Frame {
            width: w,
            height: h,
            rgb: rgb.to_vec(),
            time_ms: ms,
        })
        .collect())
}

/// One frame at `ms`, scaled to exactly `w` x `h`.
pub fn frame_at(exe: &Path, path: &Path, ms: u64, w: u32, h: u32) -> Result<Option<Frame>, String> {
    Ok(frames_at(exe, path, ms, 1, w, h, &|| false)?
        .into_iter()
        .next())
}

/// Frames every `step_ms` from `from_ms` to `to_ms`, scaled to `w` x `h`,
/// in one FFmpeg run.
#[allow(clippy::too_many_arguments)]
pub fn frames_between(
    exe: &Path,
    path: &Path,
    from_ms: u64,
    to_ms: u64,
    step_ms: u64,
    w: u32,
    h: u32,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<Frame>, String> {
    let step_ms = step_ms.max(20);
    let extra = vec![
        "-t".to_string(),
        secs(to_ms.saturating_sub(from_ms) + step_ms / 2),
        "-vf".into(),
        format!("fps=1000/{step_ms},scale={w}:{h}:flags=area"),
    ];
    let (out, _) = run(exe, &frame_args(path, from_ms, &extra), stop)?;
    let len = (w * h * 3) as usize;
    Ok(out
        .chunks_exact(len)
        .enumerate()
        .map(|(k, rgb)| Frame {
            width: w,
            height: h,
            rgb: rgb.to_vec(),
            time_ms: from_ms + k as u64 * step_ms,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'x.mp4':
  Metadata:
    major_brand     : isom
  Duration: 00:01:02.50, start: 0.000000, bitrate: 1503 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), 1920x1080 [SAR 1:1 DAR 16:9], 1499 kb/s, 29.97 fps, 29.97 tbr, 30k tbn (default)
      Side data:
        displaymatrix: rotation of -90.00 degrees
  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 48000 Hz, stereo, fltp, 128 kb/s (default)
At least one output file must be specified";

    #[test]
    fn reads_what_ffmpeg_prints() {
        let info = parse_info(SAMPLE).unwrap();
        assert_eq!(info.duration_ms, 62_500);
        assert_eq!(info.codec, "H.264");
        assert_eq!(info.fps_x100, 2997);
        // Turned on its side by the rotation note.
        assert_eq!((info.width, info.height), (1080, 1920));
        let flat = SAMPLE.replace("rotation of -90.00", "rotation of 180.00");
        assert_eq!(parse_info(&flat).unwrap().width, 1920);
        assert!(
            parse_info("Input #0, mp3\n  Duration: 00:03:00.00\n  Stream #0:0: Audio: mp3")
                .unwrap_err()
                .contains("no picture track")
        );
        let art = "  Duration: 00:03:00.00\n  Stream #0:1: Video: mjpeg, yuvj420p, 600x600, 90k tbr (attached pic)";
        assert!(parse_info(art).is_err());
        let nolen = SAMPLE.replace("00:01:02.50", "N/A");
        assert!(parse_info(&nolen).unwrap_err().contains("how long"));
        assert_eq!(clock_ms("01:00:00.25"), Some(3_600_250));
        assert_eq!(secs(61_005), "61.005");
    }

    /// A cancelled scan ends a running FFmpeg at once (and kills it).
    #[test]
    fn stops_on_cancel() {
        let Some(exe) = locate(None) else {
            println!("FFmpeg is not on the PATH; skipped");
            return;
        };
        let args: Vec<String> = [
            "-hide_banner",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:duration=600",
            "-f",
            "null",
            "-",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let started = Instant::now();
        let r = run(&exe, &args, &|| {
            started.elapsed() > Duration::from_millis(300)
        });
        assert_eq!(r.unwrap_err(), crate::mf::STOPPED);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn locating() {
        assert_eq!(locate(Some(Path::new("Q:\\no\\such\\ffmpeg.exe"))), None);
        let me = std::env::current_exe().unwrap();
        assert_eq!(locate(Some(&me)), Some(me.clone()));
    }
}
