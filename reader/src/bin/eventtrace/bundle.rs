//! The inputs a command reads: a bundle, the folder of one run holding its design's manifest and its trace, or the
//! manifest and the trace given apart.

use std::path::{Path, PathBuf};

use eventtrace_reader::{Error, Result};

/// The manifest and the trace that `paths` name: a bundle's, if `paths` is one folder, or else the two paths
/// themselves.
pub fn inputs(paths: &[PathBuf]) -> Result<(PathBuf, PathBuf)> {
    match paths {
        [bundle] => open(bundle),
        [manifest, trace] => Ok((manifest.clone(), trace.clone())),
        _ => Err(Error("give a bundle, or a manifest and a trace".to_string())),
    }
}

/// The manifest and the trace in the bundle `folder`: its one file named `*.eventtrace.json`, and its one named
/// `*.eventtrace`, `*.eventtrace.gz`, or `*.eventtrace.zst`. Fails unless it holds exactly one of each.
fn open(folder: &Path) -> Result<(PathBuf, PathBuf)> {
    // The error for a folder that cannot be listed.
    let unreadable = |e: std::io::Error| Error(format!("cannot read the bundle {}: {e}", folder.display()));
    let (mut manifests, mut traces) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(folder).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name.ends_with(".eventtrace.json") {
            manifests.push(path);
        } else if [".eventtrace", ".eventtrace.gz", ".eventtrace.zst"].iter().any(|s| name.ends_with(s)) {
            traces.push(path);
        }
    }
    // Names the files of one kind, for an error, in a stable order.
    let names = |paths: &mut Vec<PathBuf>| {
        paths.sort();
        let names: Vec<_> = paths.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy()).collect();
        if names.is_empty() { "none".to_string() } else { names.join(", ") }
    };
    match (manifests.len(), traces.len()) {
        (1, 1) => Ok((manifests.remove(0), traces.remove(0))),
        _ => Err(Error(format!(
            "the bundle {} must hold one manifest, *.eventtrace.json, and one trace, *.eventtrace[.gz|.zst]; it holds \
             manifests: {}; traces: {}",
            folder.display(),
            names(&mut manifests),
            names(&mut traces),
        ))),
    }
}
