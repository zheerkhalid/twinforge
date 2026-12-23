<div align="center">

<img src="docs/assets/twinforge-icon.png" alt="TwinForge logo" width="128" height="128" />

# TwinForge

### Find duplicate files, look-alike photos and videos, and get your space back.

A duplicate finder for Windows, written in **Rust**.
Exact duplicates, similar pictures, similar videos, similar music and six clean-up finders, with keep-rules that never let you delete the last copy.
Kurdish, Arabic, Persian and Hebrew file names are shown the way File Explorer shows them.

<p>
  <img alt="Platform" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6?style=for-the-badge&logo=windows11&logoColor=white" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-stable-B7410E?style=for-the-badge&logo=rust&logoColor=white" />
  <img alt="License" src="https://img.shields.io/badge/License-MIT-FF8A1F?style=for-the-badge" />
  <img alt="EXE size" src="https://img.shields.io/badge/EXE-8.0%20MB-F0502D?style=for-the-badge" />
</p>

<p>
  <img alt="Finders" src="https://img.shields.io/badge/finders-10-FF8A1F?style=flat-square" />
  <img alt="Hash" src="https://img.shields.io/badge/hash-BLAKE3%20%7C%20XXH3-F0502D?style=flat-square" />
  <img alt="Recycle Bin" src="https://img.shields.io/badge/deletes%20to-Recycle%20Bin-10C98F?style=flat-square" />
  <img alt="Setup and portable" src="https://img.shields.io/badge/setup%20%2B%20portable-no%20runtimes-10C98F?style=flat-square" />
  <img alt="No telemetry" src="https://img.shields.io/badge/telemetry-none-10C98F?style=flat-square" />
  <img alt="Tests" src="https://img.shields.io/badge/tests-173%20passing-10C98F?style=flat-square" />
  <img alt="Made by Zheer Khalid" src="https://img.shields.io/badge/made%20by-Zheer%20Khalid-FF5A4E?style=flat-square" />
</p>

[**Features**](#-features) ·
[**Screenshots**](#%EF%B8%8F-screenshots) ·
[**Download**](#-download) ·
[**Safety**](#%EF%B8%8F-safety) ·
[**Limits**](#-good-to-know) ·
[**Changelog**](CHANGELOG.md) ·
[**Developer**](#-developer)

<img src="docs/screenshots/duplicates.png" alt="TwinForge duplicate files" width="900" />

</div>

---

## ✨ Features

<table>
<tr>
<td width="50%" valign="top">

### 📄 Exact duplicates
- Compares by size, then a quick partial hash, then a full hash (BLAKE3 or XXH3-128)
- Optional byte-by-byte confirmation
- Multi-threaded, with progress and cancel
- Knows hard links: the same file reached two ways is not a duplicate
- Remembers hashes between runs, so rescans are fast

</td>
<td width="50%" valign="top">

### 🖼️ Similar pictures
- Finds resized, recompressed, rotated and mirrored copies
- Reads JPEG, PNG, GIF, BMP, WebP and TIFF, plus HEIC, AVIF, JPEG XL and camera RAW through the Windows codecs
- Similarity slider
- Side-by-side compare with resolution, size, date and a difference hint, and a large compare window
- "Keep this one / keep the other" in one click
- **Not a match:** hide a group for good; it stays hidden in later scans

</td>
</tr>
<tr>
<td colspan="2" valign="top">

### 🎬 Similar videos
- Finds the same video at another resolution, quality or format, with black bars added or removed, mirrored, or with a few seconds trimmed off
- **Also cuts:** finds a shorter part taken from a longer video and shows where it starts; works on the picture alone, no sound needed
- Reads MP4, MOV, M4V, WMV, AVI, MKV, 3GP and MPEG-TS with the video codecs of Windows; nothing to download
- Uses an FFmpeg you already have, if you want, for WebM, FLV and other types; TwinForge does not ship it
- Shows resolution, length, codec, frame rate and bitrate side by side, with a preview frame and a plain-language difference hint
- Keep the best picture quality or the longest; remembers videos it has read, so rescans are fast
- Copies in other containers (MP4 and MKV of the same film) match even in fast action scenes, and phone videos recorded sideways are read upright
- **Optional AI matching:** also finds copies that were colour graded, cropped, or given a logo or subtitles (see below)

</td>
</tr>
<tr>
<td colspan="2" valign="top">

### 🤖 Optional AI matching for videos
- Off until you switch it on in *Settings → Videos*; TwinForge works fully without it
- A one-time download of **29 MB** (37 MB on disk): the image model **DINOv2-small** by Meta AI (Apache-2.0, the quantized ONNX export from Hugging Face) and **ONNX Runtime** 1.22 by Microsoft (MIT, from nuget.org); both are checked against a fixed SHA-256 before they are kept
- Runs on the processor, **fully offline** after the download; no picture or file name ever leaves the PC. *Remove* deletes the files again
- The model compares what the frames show, lined up in time like the frame hashes, as an extra signal with its own threshold; matches are marked "AI" and say so in the compare panel. What it saw is cached with the other video fingerprints

</td>
</tr>
<tr>
<td valign="top">

### 🎵 Similar music and clean-up
- Similar music by artist, title, album and length, with fuzzy matching (also for Kurdish, Arabic and Persian tags)
- Same name in different folders
- Empty files and empty folders
- Broken shortcuts
- Biggest files and temporary files

</td>
<td valign="top">

### ✅ Smart selection
- Keep newest, oldest, largest, smallest, highest resolution, best picture quality (videos), longest, best audio, shortest or longest path, or by folder order
- **Keep the original name:** `photo (1).jpg` and `report - Copy.docx` go, the plain name stays
- **Keep the copies in this folder**, for every group at once
- **Reference folders:** files there are never selected
- Invert, select by folder, filter and search results
- Running total of files and space selected

</td>
</tr>
<tr>
<td valign="top">

### 🗑️ Actions
- Move to the Recycle Bin (the default)
- Move to a folder, with undo
- Replace duplicates with hard links or symbolic links
- Delete permanently
- History of what was done

</td>
<td valign="top">

### 📤 Export and command line
- Export results to CSV, HTML or JSON
- `TwinForge.exe --scan <folders> --export out.csv`
- Filters by size, type, date and name
- Hidden and system files skipped by default
- Drop folders on the window to add them

</td>
</tr>
</table>

## 🖼️ Screenshots

<table>
<tr>
<td width="50%" align="center"><b>Choose what to scan</b><br><img src="docs/screenshots/scan-setup.png" alt="Scan setup" /></td>
<td width="50%" align="center"><b>Similar pictures, side by side</b><br><img src="docs/screenshots/similar-pictures.png" alt="Similar pictures" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Similar videos</b><br><img src="docs/screenshots/similar-videos.png" alt="Similar videos" /></td>
<td width="50%" align="center"><b>Video options</b><br><img src="docs/screenshots/video-setup.png" alt="Video options" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Large compare window</b><br><img src="docs/screenshots/compare-large.png" alt="Large compare window" /></td>
<td width="50%" align="center"><b>Settings: videos and AI matching</b><br><img src="docs/screenshots/settings-videos.png" alt="Settings for videos and AI matching" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Similar music</b><br><img src="docs/screenshots/similar-music.png" alt="Similar music" /></td>
<td width="50%" align="center"><b>Confirm with exact counts</b><br><img src="docs/screenshots/confirm.png" alt="Confirmation" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Biggest files</b><br><img src="docs/screenshots/biggest-files.png" alt="Biggest files" /></td>
<td width="50%" align="center"><b>Empty folders</b><br><img src="docs/screenshots/empty-folders.png" alt="Empty folders" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>History</b><br><img src="docs/screenshots/history.png" alt="History" /></td>
<td width="50%" align="center"><b>Light theme</b><br><img src="docs/screenshots/light-duplicates.png" alt="Light theme" /></td>
</tr>
</table>

<sub>Screenshots use the built-in demo mode (<code>TwinForge.exe --demo</code>), with invented files and generated pictures. Demo mode cannot change anything.</sub>

## 📥 Download

Get it from the [**latest release**](https://github.com/zheerkhalid/twinforge/releases/latest):

| File | What it is |
|---|---|
| `TwinForge-Setup.exe` | Per-user installer with shortcuts and an uninstaller |
| `TwinForge-x.y.z-portable-x64.zip` | Portable: unzip and run |
| `TwinForge.exe` | The bare 8.0 MB EXE |

## 🛡️ Safety

A duplicate finder deletes files, so the engine itself refuses unsafe actions, not just the window:

- **The last copy is never removed.** A plan that would delete every file in a group is refused.
- **Re-checked right before deleting.** If a file's size, date or content changed since the scan, or the copy being kept is missing or changed, the file is left alone.
- **Hard links are understood.** Two names for the same file on disk, or two ways to the same folder (a mapped or substituted drive, a share), are never treated as "keep one, delete one".
- **Protected locations are skipped:** Windows, Program Files and other system folders, plus your reference folders.
- **Links are not followed.** Anything reached through a junction is left alone.
- **Recycle Bin by default**, and a confirmation with exact counts and sizes. Where there is no Recycle Bin (network folders, many USB drives, files too large for it) the file is left alone instead of being deleted for good.

## 📌 Good to know

- Similar-picture matching can produce false matches, especially at lower similarity settings. Look at the compare view before removing.
- Similar music compares tags only; there is no audio fingerprinting.
- Similar videos compares pictures, not sound: two different recordings of the same song, or a video whose speed was changed, are not found. Without AI matching, a copy with a strong colour grade or heavy cropping may be missed; at low similarity settings videos with similar scenes (black slides, a fixed camera) can be matched wrongly. Look at the compare view before removing.
- AI matching looks at what a picture shows, so it can also pair two different videos of one place or one style (for example two photos from the same wallpaper series reached 0.9 in testing, close to its 0.85 threshold). Its matches are marked "AI" and come with "watch both". It reads 48 frames per video with a model on the processor, so a first scan with it takes longer.
- Smart selection never keeps a part (cut) of a video in place of the full video: whatever the rule, and also when the part is in a reference folder, the full-length copy stays.
- Videos are read with the codecs of Windows. HEVC needs the HEVC Video Extensions from the Microsoft Store, AV1 and VP9 need their extensions too; without them those videos are listed as "not read", unless FFmpeg is on the PC. Decoding runs on the processor, not the graphics card: a first scan of many long videos takes a while (later scans use the cache).
- "Also cuts" finds a part when it is at least a few seconds long and mostly not black. A video that is a mix of several others is not taken apart.
- HEIC, AVIF, JPEG XL and camera RAW pictures are read with the codecs of Windows. Some need a free extension from the Microsoft Store (HEIF Image Extensions, AV1 Video Extension, Raw Image Extension); without it those files are listed as "not read". This path is tested with the codecs every Windows has; it was not tried on real HEIC or RAW files.
- Right-to-left names are drawn on one line by Windows. Text you type into the search box, and paths inside pop-up messages, still use the plain text drawing and show such letters unjoined.
- A hidden ("not a match") group is remembered by its file paths, so it comes back when one of its files is moved or renamed. Command line scans do not use the hidden list.
- Replacing with symbolic links needs administrator rights or Windows Developer Mode.
- Files are sent to the Recycle Bin one at a time, so very large selections are slow.

## 🏗️ Build from source

Requires Rust (stable, MSVC toolchain) on Windows.

```powershell
git clone https://github.com/zheerkhalid/twinforge
cd twinforge
cargo build --release
# -> target\release\TwinForge.exe
cargo test
```

| Command | What it does |
|---|---|
| `TwinForge.exe --demo` | Invented results; nothing can be changed |
| `TwinForge.exe --scan <folders> --export out.csv` | Scan and export without the window |
| `TwinForge.exe --selftest` | Run every finder and action on a generated temp tree |

```
src/
  dupes.rs / hashing.rs / cache.rs   exact duplicates
  phash.rs / images.rs               similar pictures
  videos.rs / mf.rs / ffmpeg.rs      similar videos (Windows Media Foundation, optional FFmpeg)
  ai.rs / net.rs                     optional AI matching (DINOv2-small via ONNX Runtime) and its download
  music.rs / fuzzy.rs                similar music
  finders.rs                         the clean-up finders
  select.rs                          keep-rules
  ignore.rs                          groups marked "not a match"
  wic.rs                             HEIC, AVIF and RAW through the Windows codecs
  actions.rs                         delete, move, link, with the safety checks
  ui/                                the egui interface (ui/bidi.rs draws right-to-left names)
```

What changed in each version is in the [changelog](CHANGELOG.md).

The icon is drawn in code at build time. The C runtime is linked statically, so the EXE runs on a clean Windows install.

## 👨‍💻 Developer

<table>
<tr>
<td align="center" width="140">
  <a href="https://zheer.dev">
    <img src="docs/assets/zheer-logo.png" alt="Zheer Khalid logo" width="110" />
  </a>
</td>
<td>

**Designed and developed by [Zheer Khalid](https://zheer.dev)**

🌐 Website: **[zheer.dev](https://zheer.dev)**  
🐙 GitHub: **[@zheerkhalid](https://github.com/zheerkhalid)**  
🧩 Also by Zheer: **[SnapForge](https://github.com/zheerkhalid/snapforge)**, **[ReelForge](https://github.com/zheerkhalid/reelforge)**, **[UnForge](https://github.com/zheerkhalid/unforge)**, **[KeepForge](https://github.com/zheerkhalid/keepforge)**, **[ShredForge](https://github.com/zheerkhalid/shredforge)**, **[BootForge](https://github.com/zheerkhalid/bootforge)** and **[WireForge](https://github.com/zheerkhalid/wireforge)**

If TwinForge is useful to you, a ⭐ on the repo is appreciated.

</td>
</tr>
</table>

## 📄 License

MIT © 2026 [Zheer Khalid](https://zheer.dev). See [`LICENSE`](LICENSE).

<div align="center">
<sub>Built with 🦀 Rust and ❤️ by <a href="https://zheer.dev">zheer.dev</a></sub>
</div>
