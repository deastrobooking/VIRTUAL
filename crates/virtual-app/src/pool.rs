//! Timeline media pool: assets with stable ids, probed and postered off-thread.
//!
//! The deck clip grid stays the live-performance surface. The pool is what the
//! Session timeline edits with: a clip names an asset id, so any track can play
//! any media and relinking a file never disturbs the edit.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use virtual_core::MediaTime;
use virtual_io::{MAX_MEDIA_ASSETS, MediaAssetProject};
use virtual_media::{MovieMetadata, Thumbnail, generate_thumbnail, probe_movie};

pub(crate) struct PoolAsset {
    pub id: u64,
    pub name: String,
    /// Empty while the media is offline.
    pub path: PathBuf,
    /// Source In/Out in seconds for Insert and Overwrite.
    pub mark_in: f64,
    pub mark_out: Option<f64>,
    pub movie: Option<MovieMetadata>,
    pub error: Option<String>,
    pub poster: Option<egui::TextureHandle>,
    requested: bool,
}

impl PoolAsset {
    fn new(id: u64, name: String, path: PathBuf) -> Self {
        Self {
            id,
            name,
            path,
            mark_in: 0.0,
            mark_out: None,
            movie: None,
            error: None,
            poster: None,
            requested: false,
        }
    }

    pub fn offline(&self) -> bool {
        self.path.as_os_str().is_empty()
    }

    pub fn duration(&self) -> Option<f64> {
        self.movie
            .as_ref()
            .and_then(|movie| movie.duration)
            .map(MediaTime::as_seconds)
    }

    /// Why this asset cannot play yet, if it cannot.
    pub fn problem(&self) -> Option<&str> {
        if self.offline() {
            Some("offline")
        } else if let Some(error) = &self.error {
            Some(error)
        } else if self.movie.is_none() {
            Some("loading")
        } else {
            None
        }
    }

    /// Marked source range in seconds, limited to the media when it is known.
    pub fn range(&self) -> (f64, f64) {
        let duration = self.duration();
        let start = self
            .mark_in
            .clamp(0.0, duration.unwrap_or(f64::MAX).max(0.0));
        let end = [self.mark_out, duration]
            .into_iter()
            .flatten()
            .filter(|end| *end > start)
            .reduce(f64::min)
            .unwrap_or(start + 10.0);
        (start, end)
    }
}

#[derive(Default)]
pub(crate) struct MediaPool {
    assets: Vec<PoolAsset>,
    pub selected: Option<u64>,
}

impl MediaPool {
    pub fn assets(&self) -> &[PoolAsset] {
        &self.assets
    }

    pub fn get(&self, id: u64) -> Option<&PoolAsset> {
        self.assets.iter().find(|asset| asset.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut PoolAsset> {
        self.assets.iter_mut().find(|asset| asset.id == id)
    }

    pub fn selected_asset(&self) -> Option<&PoolAsset> {
        self.get(self.selected?)
    }

    /// Add a file, or return the asset that already holds it. `None` when the
    /// pool is full or the path is not a local file path.
    pub fn add(&mut self, path: PathBuf) -> Option<u64> {
        if path.as_os_str().is_empty() || path.to_str().is_some_and(|p| p.contains("://")) {
            return None;
        }
        if let Some(existing) = self.assets.iter().find(|asset| asset.path == path) {
            return Some(existing.id);
        }
        if self.assets.len() >= MAX_MEDIA_ASSETS {
            return None;
        }
        let id = (1..).find(|id| self.get(*id).is_none())?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "media".to_owned());
        self.assets
            .push(PoolAsset::new(id, name.chars().take(128).collect(), path));
        Some(id)
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.assets.len();
        self.assets.retain(|asset| asset.id != id);
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.assets.len() != before
    }

    /// Point an asset at a different file. Clips keep referring to it by id.
    pub fn relink(&mut self, id: u64, path: PathBuf) -> bool {
        let Some(asset) = self.get_mut(id) else {
            return false;
        };
        asset.path = path;
        asset.movie = None;
        asset.error = None;
        asset.poster = None;
        asset.requested = false;
        true
    }

    /// Whole source frames an asset holds at a sequence rate, when probed.
    pub fn source_frames(&self, id: u64, fps: u32) -> Option<u64> {
        self.get(id)?
            .duration()
            .map(|seconds| (seconds * f64::from(fps)).floor() as u64)
    }

    /// Files that still need probing. Each is handed out once.
    pub fn take_unrequested(&mut self) -> Vec<(u64, PathBuf)> {
        self.assets
            .iter_mut()
            .filter(|asset| !asset.requested && !asset.offline())
            .map(|asset| {
                asset.requested = true;
                (asset.id, asset.path.clone())
            })
            .collect()
    }

    /// Install a probe result, unless the asset was relinked or removed since.
    pub fn complete(
        &mut self,
        id: u64,
        path: &Path,
        metadata: Result<MovieMetadata, String>,
    ) -> bool {
        let Some(asset) = self.get_mut(id).filter(|asset| asset.path == path) else {
            return false;
        };
        match metadata {
            Ok(movie) => {
                asset.movie = Some(movie);
                asset.error = None;
            }
            Err(error) => {
                asset.movie = None;
                asset.error = Some(error);
            }
        }
        true
    }

    pub fn to_project(&self) -> Vec<MediaAssetProject> {
        self.assets
            .iter()
            .map(|asset| MediaAssetProject {
                id: asset.id,
                name: asset.name.clone(),
                path: asset.path.clone(),
                mark_in: asset.mark_in,
                mark_out: asset.mark_out,
            })
            .collect()
    }

    pub fn from_project(media: &[MediaAssetProject]) -> Self {
        Self {
            assets: media
                .iter()
                .map(|asset| PoolAsset {
                    mark_in: asset.mark_in,
                    mark_out: asset.mark_out,
                    ..PoolAsset::new(asset.id, asset.name.clone(), asset.path.clone())
                })
                .collect(),
            selected: media.first().map(|asset| asset.id),
        }
    }
}

pub(crate) struct PoolProbe {
    pub id: u64,
    pub path: PathBuf,
    pub epoch: u64,
    pub metadata: Result<MovieMetadata, String>,
    pub thumbnail: Option<Thumbnail>,
}

/// One background thread that probes pool media and decodes a poster frame.
/// It ends when the worker is dropped.
pub(crate) struct PoolWorker {
    requests: Sender<(u64, PathBuf, u64)>,
    results: Receiver<PoolProbe>,
}

impl PoolWorker {
    pub fn new() -> Self {
        let (requests, incoming) = mpsc::channel::<(u64, PathBuf, u64)>();
        let (outgoing, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("virtual-media-pool".to_owned())
            .spawn(move || {
                while let Ok((id, path, epoch)) = incoming.recv() {
                    let metadata = probe_movie(&path).map_err(|error| error.to_string());
                    let thumbnail = metadata
                        .is_ok()
                        .then(|| generate_thumbnail(&path).ok())
                        .flatten();
                    let probe = PoolProbe {
                        id,
                        path,
                        epoch,
                        metadata,
                        thumbnail,
                    };
                    if outgoing.send(probe).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn media pool worker");
        Self { requests, results }
    }

    pub fn submit(&self, id: u64, path: PathBuf, epoch: u64) {
        // A dead worker leaves the asset "loading"; relinking retries it.
        let _ = self.requests.send((id, path, epoch));
    }

    pub fn try_recv(&self) -> Option<PoolProbe> {
        self.results.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_dedupes_by_path_and_ids_stay_stable_across_removal() {
        let mut pool = MediaPool::default();
        let a = pool.add("/show/a.mov".into()).unwrap();
        let b = pool.add("/show/b.mov".into()).unwrap();
        assert_eq!(pool.add("/show/a.mov".into()), Some(a));
        assert_eq!((a, b, pool.assets().len()), (1, 2, 2));
        assert_eq!(pool.add("ndi://camera".into()), None);
        assert_eq!(pool.add(PathBuf::new()), None);
        pool.selected = Some(a);
        assert!(pool.remove(a));
        assert_eq!(pool.selected, None);
        // The surviving asset keeps its id; the freed one is reused.
        assert_eq!(pool.get(b).unwrap().name, "b.mov");
        assert_eq!(pool.add("/show/c.mov".into()), Some(1));
    }

    #[test]
    fn each_file_is_probed_once_and_relinking_asks_again() {
        let mut pool = MediaPool::default();
        let id = pool.add("/show/a.mov".into()).unwrap();
        assert_eq!(pool.take_unrequested().len(), 1);
        assert!(pool.take_unrequested().is_empty());
        assert_eq!(pool.get(id).unwrap().problem(), Some("loading"));
        // A result for the old path is ignored after a relink.
        assert!(pool.relink(id, "/show/new.mov".into()));
        assert!(!pool.complete(id, Path::new("/show/a.mov"), Err("gone".into())));
        assert_eq!(pool.take_unrequested()[0].1, PathBuf::from("/show/new.mov"));
        assert!(pool.complete(id, Path::new("/show/new.mov"), Err("unreadable".into())));
        assert_eq!(pool.get(id).unwrap().problem(), Some("unreadable"));
    }

    #[test]
    fn project_round_trip_keeps_marks_and_offline_assets_are_not_probed() {
        let media = vec![
            MediaAssetProject {
                id: 7,
                name: "take".into(),
                path: "/show/take.mov".into(),
                mark_in: 1.5,
                mark_out: Some(4.0),
            },
            MediaAssetProject {
                id: 9,
                name: "missing".into(),
                path: PathBuf::new(),
                mark_in: 0.0,
                mark_out: None,
            },
        ];
        let mut pool = MediaPool::from_project(&media);
        assert_eq!(pool.to_project(), media);
        assert_eq!(pool.selected, Some(7));
        assert_eq!(pool.get(9).unwrap().problem(), Some("offline"));
        assert_eq!(pool.take_unrequested().len(), 1);
        // Marks bound the edit range even before the media length is known.
        assert_eq!(pool.get(7).unwrap().range(), (1.5, 4.0));
        assert_eq!(pool.get(9).unwrap().range(), (0.0, 10.0));
        assert_eq!(pool.source_frames(7, 30), None);
    }

    /// Requires the FFmpeg CLI from the documented build prerequisites.
    #[test]
    fn worker_probes_a_real_file_with_a_poster_and_reports_a_missing_one() {
        let file = std::env::temp_dir().join(format!("virtual-pool-{}.mp4", std::process::id()));
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .args([
                "testsrc2=size=320x180:rate=30",
                "-t",
                "2",
                "-an",
                "-c:v",
                "mpeg4",
            ])
            .arg(&file)
            .output()
            .expect("FFmpeg CLI is a build prerequisite");
        assert!(output.status.success());

        let mut pool = MediaPool::default();
        let good = pool.add(file.clone()).unwrap();
        let missing = pool.add("/nonexistent/virtual-pool.mov".into()).unwrap();
        let worker = PoolWorker::new();
        for (id, path) in pool.take_unrequested() {
            worker.submit(id, path, 3);
        }
        let mut posters = 0;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut pending = 2;
        while pending > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "pool worker timed out"
            );
            let Some(probe) = worker.try_recv() else {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            };
            assert_eq!(probe.epoch, 3);
            posters += usize::from(probe.thumbnail.is_some());
            assert!(pool.complete(probe.id, &probe.path, probe.metadata));
            pending -= 1;
        }
        let _ = std::fs::remove_file(&file);
        assert_eq!(posters, 1);
        assert_eq!(pool.get(good).unwrap().problem(), None);
        // Two seconds at 30 fps; trims on the timeline stop here.
        assert!((59..=60).contains(&pool.source_frames(good, 30).unwrap()));
        assert!(pool.get(missing).unwrap().error.is_some());
        assert_eq!(pool.source_frames(missing, 30), None);
    }
}
