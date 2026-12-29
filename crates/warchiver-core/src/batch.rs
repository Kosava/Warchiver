//! Planning for "several things passed together" (`file1 file2 file3`).
//!
//! 1. Volumes of one multipart set collapse into **one** job, whichever volume
//!    the user selected (selecting `x.7z.001` *and* `x.7z.002` is still one job).
//! 2. Independent archives become independent jobs with predictable layout:
//!    * `SeparateFolders` → `dest/file1/`, `dest/file2/`, `dest/file3/`
//!      (names are made unique, also against folders already on disk, so
//!      nothing is ever merged by accident: `file1`, `file1 (2)`, …)
//!    * `SingleFolder` → everything into `dest/`; file-level collisions follow
//!      the `OverwritePolicy` (default: rename to `name (1).ext`).

use crate::error::{Error, IoContext, Result};
use crate::extract::{extract, ExtractOptions, ExtractSummary, Selection, SubfolderMode};
use crate::multipart::{self, archive_stem};
use crate::progress::{CancelToken, ProgressSink};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchMode {
    SeparateFolders,
    SingleFolder,
}

#[derive(Debug, Clone)]
pub struct Job {
    /// Entry point handed to `extract` (first volume for multipart sets).
    pub archive: PathBuf,
    pub dest: PathBuf,
    pub volumes: usize,
    /// Missing volumes; the job will fail with `MissingPart` unless this is empty.
    pub missing: Vec<String>,
}

pub fn plan(inputs: &[PathBuf], dest: &Path, mode: BatchMode) -> Result<Vec<Job>> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut used: HashSet<String> = HashSet::new();
    let mut jobs = Vec::new();
    for input in inputs {
        let meta = std::fs::metadata(input).ctx(|| format!("stat {}", input.display()))?;
        if meta.is_dir() {
            return Err(Error::InvalidInput(format!("{} is a directory, not an archive", input.display())));
        }
        let (archive, volumes, missing) = match multipart::detect(input)? {
            Some(set) => (set.parts.first().cloned().unwrap_or_else(|| input.clone()), set.parts.len(), set.missing),
            None => (input.clone(), 1, Vec::new()),
        };
        let key = archive.canonicalize().unwrap_or_else(|_| archive.clone());
        if !seen.insert(key) {
            continue; // another volume of a set we already planned
        }
        let target = match mode {
            BatchMode::SingleFolder => dest.to_path_buf(),
            BatchMode::SeparateFolders => {
                let stem = archive_stem(&archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                let mut name = stem.clone();
                let mut i = 2;
                while used.contains(&name.to_lowercase()) || dest.join(&name).exists() {
                    name = format!("{stem} ({i})");
                    i += 1;
                }
                used.insert(name.to_lowercase());
                dest.join(name)
            }
        };
        jobs.push(Job { archive, dest: target, volumes, missing });
    }
    Ok(jobs)
}

/// Run jobs sequentially. A failing job does not stop the others; cancellation does.
pub fn run(
    jobs: &[Job],
    base: &ExtractOptions,
    sink: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Vec<(Job, Result<ExtractSummary>)> {
    let opts = ExtractOptions { subfolder: SubfolderMode::Never, ..base.clone() };
    let mut out = Vec::with_capacity(jobs.len());
    for job in jobs {
        let r = extract(&job.archive, &job.dest, &Selection::All, &opts, sink, cancel);
        let stop = matches!(r, Err(Error::Cancelled));
        out.push((job.clone(), r));
        if stop {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn separate_folders_dedupes_and_never_merges() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        fs::create_dir(&src).unwrap();
        for n in ["a.zip", "a.tar.gz", "b.zip", "m.7z.001", "m.7z.002"] {
            fs::write(src.join(n), b"x").unwrap();
        }
        let dest = d.path().join("out");
        fs::create_dir_all(dest.join("b")).unwrap(); // pre-existing folder must not be reused
        let inputs: Vec<PathBuf> = ["a.zip", "a.tar.gz", "b.zip", "m.7z.002", "m.7z.001"].iter().map(|n| src.join(n)).collect();
        let jobs = plan(&inputs, &dest, BatchMode::SeparateFolders).unwrap();
        let names: Vec<_> = jobs.iter().map(|j| j.dest.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["a", "a (2)", "b (2)", "m"]);
        assert_eq!(jobs[3].volumes, 2);
        let single = plan(&inputs, &dest, BatchMode::SingleFolder).unwrap();
        assert!(single.iter().all(|j| j.dest == dest));
    }
}
