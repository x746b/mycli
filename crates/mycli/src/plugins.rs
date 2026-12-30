//! Internal skills that are a folder with several files, from `plugins/`.
//!
//! They are part of the binary and unpacked to `~/.config/mycli/plugins/`, where
//! the model can read them. A file the user has changed is never overwritten.

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

macro_rules! files {
    ($($path:literal),* $(,)?) => { &[$(($path, include_str!(concat!("../../../plugins/", $path)))),*] };
}

const FILES: &[(&str, &str)] = files![
    "skill-creator/SKILL.md",
    "skill-creator/references/writing.md",
    "skill-creator/references/checks.md",
];
/// What mycli wrote last, as path and digest.
const STAMP: &str = ".unpacked.json";

pub fn dir() -> PathBuf { crate::config::global_config_dir().join("plugins") }

fn digest(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("no folder")?;
    std::fs::create_dir_all(dir)?;
    // Another mycli may be reading it.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut file, bytes)?;
    file.persist(path)?;
    Ok(())
}

/// Bring the folder up to date. Returns the files that were left alone though
/// this version has a newer one.
pub fn unpack(dir: &Path) -> Result<Vec<String>> { unpack_files(dir, FILES) }

fn unpack_files(dir: &Path, files: &[(&str, &str)]) -> Result<Vec<String>> {
    let stamp = dir.join(STAMP);
    let old: BTreeMap<String, String> = std::fs::read(&stamp).ok().and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default();
    let mut new = BTreeMap::new();
    let mut kept = Vec::new();
    for (name, text) in files {
        let (path, ours) = (dir.join(name), digest(text.as_bytes()));
        let there = match std::fs::read(&path) {
            Ok(bytes) => Some(digest(&bytes)),
            Err(_) if path.symlink_metadata().is_err() => None,
            // There, but it cannot be read, or it is a link that leads nowhere: not ours to replace.
            Err(_) => Some(String::new()),
        };
        // Told once for each version, not at every start.
        let news = old.get(*name) != Some(&ours);
        match there {
            Some(there) if there == ours => {}
            Some(there) if old.get(*name) != Some(&there) => if news { kept.push(name.to_string()); },
            _ => if let Err(error) = write(&path, text.as_bytes()) {
                // What was written so far is ours; otherwise it would look changed next time.
                for (name, was) in old { new.entry(name).or_insert(was); }
                let _ = write(&stamp, &serde_json::to_vec_pretty(&new)?);
                return Err(error);
            },
        }
        new.insert(name.to_string(), ours);
    }
    // Files an earlier version had, if nobody changed them.
    for (name, was) in old.iter().filter(|(name, _)| !new.contains_key(*name)) {
        let path = dir.join(name);
        if Path::new(name).components().all(|part| matches!(part, std::path::Component::Normal(_)))
            && std::fs::read(&path).is_ok_and(|bytes| digest(&bytes) == *was) { let _ = std::fs::remove_file(path); }
    }
    if new != old { write(&stamp, &serde_json::to_vec_pretty(&new)?)?; }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_what_is_ours_and_keeps_what_was_changed() {
        let root = tempfile::tempdir().unwrap();
        let read = |name: &str| std::fs::read_to_string(root.path().join(name)).ok();
        assert!(unpack_files(root.path(), &[("a/one.md", "1"), ("a/two.md", "2"), ("a/gone.md", "3")]).unwrap().is_empty());
        std::fs::write(root.path().join("a/two.md"), "mine").unwrap();
        assert!(unpack_files(root.path(), &[("a/one.md", "1"), ("a/two.md", "2"), ("a/gone.md", "3")]).unwrap().is_empty(), "nothing new");
        let next = [("a/one.md", "1b"), ("a/two.md", "2b")];
        assert_eq!(unpack_files(root.path(), &next).unwrap(), ["a/two.md"]);
        assert_eq!((read("a/one.md").as_deref(), read("a/two.md").as_deref(), read("a/gone.md")), (Some("1b"), Some("mine"), None));
        assert!(unpack_files(root.path(), &next).unwrap().is_empty(), "told once");
        std::fs::remove_file(root.path().join("a/two.md")).unwrap();
        unpack_files(root.path(), &next).unwrap();
        assert_eq!(read("a/two.md").as_deref(), Some("2b"), "a deleted file comes back");
    }

    #[test]
    fn a_failed_update_does_not_make_our_files_look_changed() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        unpack_files(root.path(), &[("a/one.md", "1"), ("b/two.md", "2"), ("c/three.md", "3")]).unwrap();
        let locked = root.path().join("b");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let next = [("a/one.md", "1b"), ("b/two.md", "2b"), ("c/three.md", "3b")];
        let failed = unpack_files(root.path(), &next).is_err();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root may write anywhere.
        if !failed { return; }
        assert!(unpack_files(root.path(), &next).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(root.path().join("c/three.md")).unwrap(), "3b");
    }

    #[test]
    fn every_file_of_the_plugins_is_built_in_and_passes_the_check() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let on_disk: Vec<String> = walkdir::WalkDir::new(&source).into_iter().flatten().filter(|e| e.file_type().is_file())
            .map(|e| e.path().strip_prefix(&source).unwrap().to_string_lossy().into_owned()).filter(|name| name.contains('/')).collect();
        for name in &on_disk { assert!(FILES.iter().any(|(path, _)| path == name), "{name} is missing in FILES"); }
        for entry in std::fs::read_dir(&source).unwrap().flatten().filter(|e| e.path().is_dir()) {
            let checked = crate::skill_check::Skill::read(&entry.path()).unwrap();
            assert_eq!(checked.errors().count(), 0, "{}", checked.findings_text());
        }
    }
}
