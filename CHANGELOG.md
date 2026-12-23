# Changelog

All notable changes to TwinForge are listed here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the version numbers follow [Semantic Versioning](https://semver.org/).

## [1.3.2] - 2026-12-23

### Fixed

- **Files could be deleted for good instead of going to the Recycle Bin** where there is none: network folders, many USB drives, and files too large for the bin. Windows did that without a word. Such files are now left alone, and the report says why.
- **One file reached in two ways was listed as two copies** (a folder and the drive letter mapped or substituted for it, or a share). TwinForge already refused to delete those when Windows gave both the same identity; it now also makes sure over the network, where the identities can differ, and exact duplicates no longer list them.
- Similar pictures, videos, music and equal names: when the copy being kept had been changed since the scan, the other one was still removed. It is now left alone, as for exact duplicates. The kept copy is also looked at again before every single file, not only once per group.
- **Undo for moves can be tried again.** When some files could not be put back (their old place was taken, or a drive was not connected), the whole action was marked as undone and those files had to be moved by hand. They now stay undoable. An undo runs in the background with progress and a Stop button, checks copies between drives before it removes anything, and also covers moves of more than 20,000 files completely.
- **Closing the window during an action** could end TwinForge in the middle of a file and lose the History entry, and with it the undo. TwinForge now finishes the file at hand, writes the entry, and then closes.
- **A damaged settings file no longer resets everything.** What can still be read is kept (your folders included), the damaged file is saved as `settings.json.damaged`, and TwinForge says so. The same goes for the list of hidden groups. Settings, hidden groups and History are written in one step, so a crash cannot leave half a file.
- The confirmation now says when some of the selected files are not in the list at the moment because of the search text or the filter.
- With *Look inside subfolders* off, a chosen folder (or reference folder) inside another chosen folder was never scanned. The same happened when a folder on the way to it was hidden.
- *Changed from* and *Changed until* used days in Greenwich time, so files changed within a few hours of midnight fell on the wrong side.
- Old shortcuts to places with Kurdish, Arabic or other non-English letters could be reported as broken although their target was there.
- Folders given on the command line, and `--light`, replaced the remembered folders and theme. They now count for that run only.
- A file that could not be looked at (no access, a drive that does not answer) was treated as already gone and left the list. A read-only file that could not be deleted lost its read-only mark.

## [1.3.1] - 2026-12-19

### Changed
- Updated dependencies: security fixes (serde_json, url) and replacements for yanked crates (serde, serde_derive, serde_core, pin-project-lite, owned_ttf_parser). No change in how the app works.

## [1.3.0] - 2026-12-05

### Added

- **AI matching for similar videos (optional).** A picture-recognition model also compares what the frames show, so copies that were colour graded, cropped, or given a logo or subtitles are found too. It is an extra signal next to the frame hashes, lined up in time the same way, with its own threshold; its matches are marked "AI" and the compare panel says so.
  - Off until it is switched on in *Settings → Videos* (or *Also match with AI* in the scan options, or `--ai` on the command line).
  - Nothing AI ships with TwinForge. The first time, *Download* fetches 29 MB: the DINOv2-small model by Meta AI (Apache-2.0, quantized ONNX export from Hugging Face) and ONNX Runtime 1.22 by Microsoft (MIT, only the one DLL out of the official nuget.org package). Size and progress are shown, the download can be cancelled, and each file is checked against a fixed SHA-256 before it is kept in `%LOCALAPPDATA%\TwinForge\ai`. *Remove* deletes them.
  - After that it runs on the processor, fully offline. What the model saw is cached with the other video fingerprints.

### Changed

- Every sampled frame is now compared together with the two frames after it, so copies whose frames are a frame or two apart at "the same" moment (a common result of putting a film in another container) match in fast scenes too. In a test with fast camera moves, a copy one frame apart went from 80% to 100% alike.
- Smart selection never keeps a part of a video in place of the full video. Before, *Keep the best picture quality* (the automatic choice for videos), *Newest*, *Largest* and the other rules could keep a sharper or newer cut and select the full-length video for removal; a cut in a reference folder did the same. Now the full-length copy always stays.
- Reading a video stops after 3 minutes (a damaged file, or a key frame only every few minutes); it is listed as not read instead of holding up the scan.
- The video cache has a new format, so videos are read once more after the update. It also notices a file that was rewritten within the same second with the same size.
- When there are more possible matches than can be checked frame by frame, the most promising ones are checked first.

### Fixed

- **MKV copies of MP4 videos were missed in fast scenes.** Windows reports half the real frame rate for many Matroska files, and its video processor then dropped every other frame. That is switched off now: an MP4 and an MKV of the same fast film went from 80% alike (not found) to 100%, and the list shows the real frame rate.
- **Phone videos recorded sideways did not match an upright copy.** Windows already turns such videos upright, and TwinForge turned them once more. A rotated video and its upright copy went from 55% to the same match as any re-encode.
- Cancelling a scan now also ends a running FFmpeg at once (it could keep going for up to 30 seconds per worker), and a long seek inside a video stops on cancel.

## [1.2.0] - 2026-12-05

### Added

- **Similar videos**, a new finder. It finds the same video at another resolution, quality or format, a copy with black bars added or removed, a mirrored copy, and a copy with a few seconds trimmed off.
  - Up to 48 frames per video are read and compared at the moments that should show the same picture. Black, white and one-colour frames are left out.
  - Frames are read with the video codecs that come with Windows: MP4, MOV, M4V, WMV, AVI, MKV, 3GP and MPEG-TS, wherever Windows has the codec. Nothing extra is downloaded.
  - **Also cuts:** with *Lengths may differ → Also cuts*, a shorter part taken from a longer video is found too, even in long videos. The list shows where the part starts. This works on the picture alone, so it needs no sound.
  - The list shows resolution, length, codec, frames per second and bitrate. There is a preview frame, and the compare panel and the large compare window say how two videos differ, for example "Lower resolution (1280 x 720 instead of 1920 x 1080)".
  - Videos that were read once are remembered, so a second scan only reads new or changed videos.
- **FFmpeg, if you have it.** Video types Windows cannot open (WebM, FLV, old DivX, ...) can be read by an `ffmpeg.exe` that is already on the PC, either one on the PATH or one chosen in *Settings → Videos*. TwinForge does not ship or download FFmpeg, and works without it.
- **New keep-rules:** *Keep the best picture quality* (resolution, then bitrate, then frame rate) and *Keep the longest* (the shorter cuts get selected).
- **Command line:**
  - `--finder videos`
  - `--lengths <percent>|any`
  - `--no-mirror`
  - `--ffmpeg <file>|off`
  - `--keep best-video` and `--keep longest`
  - `--similarity` now also applies to videos.

### Changed

- The "Enlarge" compare window and the group notes speak of videos or pictures, depending on what is compared.

### Fixed

- *Settings → Clear cache* removed only the cache of exact duplicates. The remembered picture fingerprints stayed on disk, and the size shown did not count them. It now clears and counts all caches.

## [1.1.0] - 2026-11-24

### Added

- **Kurdish, Arabic, Persian and Hebrew names are shown correctly.** File and folder names in right-to-left scripts are now drawn joined and in the right order, the same way File Explorer shows them: in the results, the compare panel, the folder list, the confirmation, the report and the history.
- **"Not a match": hide a group for good.** Right-click a group (or use the button in the compare panel) to hide it. The group leaves the list and stays hidden in later scans, until a new file joins it. Nothing is deleted. *Settings → Hidden groups → Show them again* brings everything back.
- **Large compare window for pictures.** *Enlarge* in the compare panel opens the two pictures side by side at a size where differences can be seen, with *Keep this one*, *Keep the other* and *Not a match*. Up and Down move through the list while it is open.
- **iPhone and camera pictures.** Similar pictures now also reads HEIC/HEIF, AVIF, JPEG XL and camera RAW files (DNG, CR2, CR3, NEF, ARW, ORF, RW2, RAF, PEF, SRW, NRW), using the picture codecs of Windows. Some of these need a free extension from the Microsoft Store (HEIF Image Extensions, AV1 Video Extension, Raw Image Extension); without it the file is listed as "not read".
- **New keep-rule: "Keep the original name".** Keeps the file whose name does not look like a copy, such as `photo (1).jpg`, `report - Copy.docx` or `Copy of budget.xlsx`, and selects the others. Also on the command line: `--keep original-name`.
- **"Keep the copies in this folder".** Right-click a file: in every group that has a copy in that folder, that copy stays and the others are selected.
- **Right-click menu for groups:** *Select all but the first*, *Clear this group*, *Hide this group from now on*.
- **Drag and drop:** drop folders on the window to add them to the places to scan (a dropped file stands for its folder).
- **Keyboard:** Left and Right close and open the highlighted group.

### Changed

- Similar music treats Kurdish, Arabic and Persian tags as the same text when they only differ in how they were typed (ي / ی, ك / ک, ە / ه, with or without vowel marks), and reads Arabic and Persian digits as numbers.
- A picture in a variant the built-in decoder does not support gets a second try with the Windows codecs before it is reported as unreadable. Damaged files are still reported, never half-read.
- The "Everything in a folder" menu and the "scanning now" line show right-to-left paths correctly too.
- `scripts\package.ps1` and the installer script build from `CARGO_TARGET_DIR` when it is set.

### Fixed

- With the "With selection" or "Without selection" filter on, the list did not follow Ctrl+A, Ctrl+I, Ctrl+D or "Keep this one"; groups that no longer fitted the filter stayed visible until something else refreshed the list.
- Keyboard shortcuts no longer reach the list behind an open dialog. Before, pressing Enter while the confirmation was showing opened the highlighted file, and Space or Ctrl+A changed the selection behind it.

## [1.0.0] - 2026-11-16

First release.

- Nine finders: exact duplicates (size, partial hash, full BLAKE3 or XXH3 hash, optional byte-by-byte check), similar pictures, similar music by tags, same name, empty files, empty folders, broken shortcuts, biggest files and temporary files.
- Keep-rules (newest, oldest, largest, smallest, highest resolution, best audio, shortest or longest path, folder order), reference folders, and the rule that one file of every group always stays.
- Actions: Recycle Bin, move to a folder with undo, replace with hard or symbolic links, delete permanently; every file is checked again right before it is touched.
- Side-by-side picture compare, fingerprint cache for fast rescans, history, export to CSV, HTML and JSON, command line scan, demo mode, dark and light themes.
- Setup program and portable ZIP.

[1.2.0]: https://github.com/zheerkhalid/twinforge/releases/tag/v1.2.0
[1.1.0]: https://github.com/zheerkhalid/twinforge/releases/tag/v1.1.0
[1.0.0]: https://github.com/zheerkhalid/twinforge/releases/tag/v1.0.0
