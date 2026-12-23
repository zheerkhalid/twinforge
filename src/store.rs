//! Reading and writing the small JSON files TwinForge keeps (settings, hidden
//! groups, history): written in one step, and never thrown away as a whole
//! because one value in them is damaged.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// How loading a file went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loaded {
    /// Read as it is, or not there yet.
    Fine,
    /// The file made no sense, at least in part. What could be read is kept.
    Damaged,
    /// The file is there but could not be opened: it must not be overwritten.
    Unreadable,
}

/// Writes a file so that a crash or a full disk leaves either the old or the
/// new contents, never half of them.
pub fn write(path: &Path, text: &str) -> std::io::Result<()> {
    let part = beside(path, "part");
    let run = || {
        let mut f = std::fs::File::create(&part)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&part, path)
    };
    run().inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}

/// Copies a damaged file to `<name>.damaged`, before it is overwritten.
pub fn keep_damaged(path: &Path) {
    let _ = std::fs::copy(path, beside(path, "damaged"));
}

/// Loads a JSON file. Of a damaged one, everything that still makes sense is
/// kept and the rest gets its default.
pub fn load<T: Serialize + DeserializeOwned + Default>(path: &Path) -> (T, Loaded) {
    let mut tries = 0;
    let bytes = loop {
        match std::fs::read(path) {
            Ok(b) => break b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (T::default(), Loaded::Fine)
            }
            // Another program (a backup, a virus scanner) has it open.
            Err(_) if tries < 10 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => return (T::default(), Loaded::Unreadable),
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    // Some editors add a byte order mark.
    let text = text.trim_start_matches('\u{feff}');
    match serde_json::from_str(text) {
        Ok(v) => (v, Loaded::Fine),
        Err(_) => (salvage(text), Loaded::Damaged),
    }
}

fn salvage<T: Serialize + DeserializeOwned + Default>(text: &str) -> T {
    let Ok(Value::Object(found)) = serde_json::from_str::<Value>(text) else {
        return T::default();
    };
    let Ok(good) = serde_json::to_value(T::default()) else {
        return T::default();
    };
    let understood = |v: &Value| serde_json::from_value::<T>(v.clone()).is_ok();
    let good = merge(good, found, &understood);
    serde_json::from_value(good).unwrap_or_default()
}

/// Puts every value of `found` that is understood into `good`: values one by
/// one, sections (objects) value by value, lists item by item.
fn merge(mut good: Value, found: Map<String, Value>, understood: &dyn Fn(&Value) -> bool) -> Value {
    for (key, value) in found {
        let Some(default) = good.get(&key).cloned() else {
            continue; // Not something this version knows.
        };
        good[&key] = value.clone();
        if understood(&good) {
            continue;
        }
        good[&key] = default.clone();
        match value {
            Value::Object(inner) if default.is_object() => {
                let whole = good.clone();
                let fits = |v: &Value| {
                    let mut all = whole.clone();
                    all[&key] = v.clone();
                    understood(&all)
                };
                good[&key] = merge(default, inner, &fits);
            }
            Value::Array(items) => {
                let mut one = good.clone();
                let kept: Vec<Value> = items
                    .into_iter()
                    .filter(|item| {
                        one[&key] = Value::Array(vec![item.clone()]);
                        understood(&one)
                    })
                    .collect();
                good[&key] = Value::Array(kept);
                if !understood(&good) {
                    good[&key] = default;
                }
            }
            _ => {}
        }
    }
    good
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Settings, ThemeChoice};

    /// One value that made no sense used to reset everything, the list of
    /// folders included, and the next save made that final.
    #[test]
    fn a_damaged_file_loses_only_what_is_damaged() {
        let dir = std::env::temp_dir().join(format!("twinforge-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        let load = || Settings::load_checked(&dir);
        assert_eq!(load(), (Settings::default(), Loaded::Fine));
        let text = r#"{"theme":"Purple","thumbnails":false,"scan":{"include":["X:\\A",7,"X:\\B"],"min_size":"big","similarity":80},"unknown":1}"#;
        std::fs::write(&file, text).unwrap();
        let (s, loaded) = load();
        assert_eq!(loaded, Loaded::Damaged);
        assert_eq!(s.theme, ThemeChoice::Dark);
        assert!(!s.thumbnails);
        assert_eq!(s.scan.include, [Path::new("X:\\A"), Path::new("X:\\B")]);
        assert_eq!(s.scan.min_size, Settings::default().scan.min_size);
        assert_eq!(s.scan.similarity, 80);
        // The damaged file is kept beside the new one.
        keep_damaged(&file);
        s.save(&dir).unwrap();
        assert_eq!(load(), (s, Loaded::Fine));
        assert_eq!(
            std::fs::read_to_string(dir.join("settings.json.damaged")).unwrap(),
            text
        );
        assert!(!dir.join("settings.json.part").exists());
        // Cut off in the middle: nothing to keep, but noticed.
        std::fs::write(&file, &text[..40]).unwrap();
        assert_eq!(load(), (Settings::default(), Loaded::Damaged));
        // There, but not readable as a file.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(load().1, Loaded::Unreadable);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
