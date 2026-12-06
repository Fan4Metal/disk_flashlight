//! Background scanning: spawns a worker thread and reports progress.
//!
//! Paths on local NTFS volumes are scanned through the MFT when the process
//! has administrator rights (a folder is cut out of the whole volume's
//! table); everything else (other file systems, network paths, no elevation)
//! falls back to a parallel directory walk.

pub mod mft;
pub mod walk;
pub mod win;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use crossbeam_channel::{Receiver, bounded};

use crate::model::Model;
pub use walk::Progress;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Mft,
    Walk,
}

#[derive(Debug)]
pub struct ScanInfo {
    pub method: Method,
    /// Why the MFT scanner was not used, if it was attempted.
    pub fallback_reason: Option<String>,
    /// The folder rescanned by [`start_folder`] no longer exists: the
    /// result is the model without it.
    pub gone: bool,
}

pub type ScanResult = anyhow::Result<(Model, ScanInfo)>;

/// Scan `path` with the fastest available method.
pub fn scan(path: &Path, progress: &Progress, allow_mft: bool) -> ScanResult {
    let mut fallback_reason = None;
    if allow_mft && mft::drive_letter(path).is_some() {
        match mft::scan(path, progress) {
            Ok(m) => {
                return Ok((
                    m,
                    ScanInfo {
                        method: Method::Mft,
                        fallback_reason: None,
                        gone: false,
                    },
                ));
            }
            Err(e) => {
                if progress.cancel.load(Relaxed) {
                    return Err(e);
                }
                log::info!("MFT scan unavailable, walking directories: {e:#}");
                fallback_reason = Some(format!("{e:#}"));
                progress.reset_counters();
            }
        }
    }
    let m = walk::scan(path, progress)?;
    Ok((
        m,
        ScanInfo {
            method: Method::Walk,
            fallback_reason,
            gone: false,
        },
    ))
}

/// Folder `id` of `base`, at `path`, scanned again (by the same method as
/// a whole scan, so that the figures agree) and put in its place; if it is
/// gone, `base` without it.
fn rescan_folder(base: &Model, id: u32, path: &Path, progress: &Progress) -> ScanResult {
    if let Err(e) = std::fs::metadata(path)
        && e.kind() == std::io::ErrorKind::NotFound
    {
        let info = ScanInfo {
            method: Method::Walk,
            fallback_reason: None,
            gone: true,
        };
        return Ok((base.without(id), info));
    }
    let (sub, info) = scan(path, progress, true)?;
    if progress.cancel.load(Relaxed) {
        anyhow::bail!("scan cancelled");
    }
    Ok((base.with_subtree(id, &sub), info))
}

pub struct ScanHandle {
    pub path: PathBuf,
    pub progress: Arc<Progress>,
    pub started: Instant,
    /// For [`start_folder`]: the model and its folder rescanned.
    pub base: Option<(Arc<Model>, u32)>,
    rx: Receiver<ScanResult>,
}

impl ScanHandle {
    /// Non-blocking poll; `Some` exactly once when the scan finishes.
    pub fn try_result(&self) -> Option<ScanResult> {
        self.rx.try_recv().ok()
    }

    pub fn cancel(&self) {
        self.progress.cancel.store(true, Relaxed);
    }
}

pub fn start(path: PathBuf) -> ScanHandle {
    let progress = Arc::new(Progress::default());
    let (tx, rx) = bounded(1);
    let p2 = progress.clone();
    let path2 = path.clone();
    std::thread::Builder::new()
        .name("scan".into())
        .spawn(move || {
            let res = scan(&path2, &p2, true);
            let _ = tx.send(res);
        })
        .expect("spawn scan thread");
    ScanHandle {
        path,
        progress,
        started: Instant::now(),
        base: None,
        rx,
    }
}

/// Scan folder `id` of `base` (not the root) again in the background; the
/// result is the whole model with the folder brought up to date.
pub fn start_folder(base: Arc<Model>, id: u32) -> ScanHandle {
    let path = PathBuf::from(base.path(id));
    let progress = Arc::new(Progress::default());
    let (tx, rx) = bounded(1);
    let (p2, path2, base2) = (progress.clone(), path.clone(), base.clone());
    std::thread::Builder::new()
        .name("rescan".into())
        .spawn(move || {
            let res = rescan_folder(&base2, id, &path2, &p2);
            let _ = tx.send(res);
        })
        .expect("spawn scan thread");
    ScanHandle {
        path,
        progress,
        started: Instant::now(),
        base: Some((base, id)),
        rx,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of a real scan (the temporary folder) rescanned after
    /// changes on disk, then after it is gone.
    #[test]
    fn rescan_folder_follows_the_disk() {
        let root = std::env::temp_dir().join(format!("df_rescan_{}", std::process::id()));
        let sub = root.join("sub");
        std::fs::create_dir_all(sub.join("old")).unwrap();
        std::fs::write(root.join("keep"), vec![0u8; 1000]).unwrap();
        std::fs::write(sub.join("a"), vec![0u8; 2000]).unwrap();
        std::fs::write(sub.join("old").join("b"), vec![0u8; 3000]).unwrap();
        let (base, _) = scan(&root, &Progress::default(), false).unwrap();
        assert_eq!(base.node(0).size, 6000);
        let id = base.find_dir(&["sub"]);

        std::fs::remove_dir_all(sub.join("old")).unwrap();
        std::fs::create_dir(sub.join("new")).unwrap();
        std::fs::write(sub.join("new").join("c"), vec![0u8; 500]).unwrap();
        let (m, info) = rescan_folder(&base, id, &sub, &Progress::default()).unwrap();
        assert!(!info.gone);
        assert_eq!((m.node(0).size, m.node(0).files, m.node(0).dirs), (3500, 3, 2));
        assert_eq!(m.find_item(&["sub", "old"]), None);
        assert!(m.find_item(&["sub", "new", "c"]).is_some());
        assert_eq!(m.root_path, base.root_path);

        std::fs::remove_dir_all(&sub).unwrap();
        let id = m.find_dir(&["sub"]);
        let (n, info) = rescan_folder(&m, id, &sub, &Progress::default()).unwrap();
        assert!(info.gone);
        assert_eq!((n.node(0).size, n.node(0).files, n.node(0).dirs), (1000, 1, 0));
        std::fs::remove_dir_all(&root).unwrap();
    }
}