//! Export/import ZIP (pl-cli `export::zip::ZipReader`): read the central directory and extract like
//! `document_importer` – with a check that nothing lands outside the target folder (zip slip).
//!
//! Layout per input (PR-128): the target folder lies three levels deep, with canary files on every
//! level above it, so that `../`, `../../` and `../../../` escapes all land inside the observed tree:
//!
//! ```text
//! <tmp>/canary.txt
//! <tmp>/jail/canary.txt
//! <tmp>/jail/work/canary.txt
//! <tmp>/jail/work/in.zip        the fuzz input
//! <tmp>/jail/work/out/          extraction target (the only place that may change)
//! ```
//!
//! Before and after the extraction the whole tree outside `out/` is recorded recursively (every
//! path, and the content of every file). Any difference – a new name on any level, a missing entry,
//! or changed content of an existing file such as a canary or `in.zip` – fails the run.
#![no_main]
use libfuzzer_sys::fuzz_target;
include!("sancov_coff.rs");
use pl_cli::export::zip::ZipReader;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const CANARY: &[u8] = b"paperrust zip-slip canary - must stay unchanged\n";

/// Everything below `root` except the content of `skip`: relative path -> file content
/// (`None` for directories, symlinks and anything unreadable). `skip` itself is recorded as an entry.
fn snapshot(root: &Path, skip: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let rel = p.strip_prefix(root).unwrap_or(&p).to_path_buf();
            // symlink_metadata: a link is recorded as an entry, never followed
            let is_dir = std::fs::symlink_metadata(&p).map(|m| m.is_dir()).unwrap_or(false);
            if is_dir {
                out.insert(rel, None);
                if p != skip {
                    stack.push(p);
                }
            } else {
                let is_file = std::fs::symlink_metadata(&p).map(|m| m.is_file()).unwrap_or(false);
                out.insert(rel, if is_file { std::fs::read(&p).ok() } else { None });
            }
        }
    }
    out
}

fuzz_target!(|data: &[u8]| {
    let Ok(tmp) = tempfile::tempdir() else { return };
    let root = tmp.path();
    let work = root.join("jail").join("work");
    let out = work.join("out");
    if std::fs::create_dir_all(&out).is_err() {
        return;
    }
    for dir in [root, &root.join("jail"), &work] {
        if std::fs::write(dir.join("canary.txt"), CANARY).is_err() {
            return;
        }
    }
    let src = work.join("in.zip");
    if std::fs::write(&src, data).is_err() {
        return;
    }
    let before = snapshot(root, &out);

    if let Ok(mut z) = ZipReader::open(&src) {
        let _ = z.unsupported_methods();
        let _ = z.extract_all_limited(&out, 4 << 20);
    }

    // Zip slip: outside out/ no path may appear or vanish and no existing file may change.
    let after = snapshot(root, &out);
    if before != after {
        let changed: Vec<&PathBuf> = after
            .iter()
            .filter(|(k, v)| before.get(*k) != Some(*v))
            .map(|(k, _)| k)
            .chain(before.keys().filter(|k| !after.contains_key(*k)))
            .collect();
        panic!("zip-slip: changes outside the target folder: {changed:?}");
    }
});
