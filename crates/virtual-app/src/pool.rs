//! Timeline media pool: assets with stable ids, probed and postered off-thread.
//!
//! The deck clip grid stays the live-performance surface. The pool is what the
//! Session timeline edits with: a clip names an asset id, so any track can play
//! any media and relinking a file never disturbs the edit.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};

use virtual_core::MediaTime;
use virtual_io::{MAX_MEDIA_ASSETS, MediaAssetProject};
use virtual_media::{MovieMetadata, Thumbnail, generate_thumbnail};

pub(crate) struct PoolAsset {
    pub id: u64,
    pub name: String,
    /// Empty while the media is offline.
    pub path: PathBuf,
    /// Source In/Out in seconds for Insert and Overwrite.
    pub mark_in: f64,
    pub mark_out: Option<f64>,
    /// Bin (folder) this asset is filed in; empty is the top level.
    pub bin: String,
    pub movie: Option<MovieMetadata>,
    pub error: Option<String>,
    pub poster_error: Option<String>,
    pub poster: Option<egui::TextureHandle>,
    /// Waveform: peak level per `1 / PEAKS_PER_SECOND` of the file's audio.
    pub peaks: Option<std::sync::Arc<Vec<u8>>>,
    peaks_requested: bool,
    request_token: Option<u64>,
}

/// Resolution of waveform peaks.
pub(crate) const PEAKS_PER_SECOND: u32 = 50;
/// Longest audio a waveform is drawn for.
const PEAKS_MAX_SECONDS: u32 = 4 * 3600;

impl PoolAsset {
    fn new(id: u64, name: String, path: PathBuf) -> Self {
        Self {
            id,
            name,
            path,
            mark_in: 0.0,
            mark_out: None,
            bin: String::new(),
            movie: None,
            error: None,
            poster_error: None,
            poster: None,
            peaks: None,
            peaks_requested: false,
            request_token: None,
        }
    }

    /// Sound but no picture: usable on audio tracks only.
    pub fn audio_only(&self) -> bool {
        self.movie
            .as_ref()
            .is_some_and(virtual_media::is_audio_only)
    }

    pub fn install_poster(
        &mut self,
        result: Result<Thumbnail, String>,
        create: impl FnOnce(Thumbnail) -> egui::TextureHandle,
    ) {
        match result {
            Ok(thumbnail) => {
                self.poster_error = None;
                self.poster = Some(create(thumbnail));
            }
            Err(error) => {
                self.poster = None;
                self.poster_error = Some(error);
            }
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

    /// A single image: it has no source timeline and holds for any length.
    pub fn still(&self) -> bool {
        self.movie
            .as_ref()
            .is_some_and(virtual_media::is_single_image)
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
    pub fn range(&self) -> (f64, Option<f64>) {
        let duration = self.duration();
        let start = self
            .mark_in
            .clamp(0.0, duration.unwrap_or(f64::MAX).max(0.0));
        let end = [self.mark_out, duration]
            .into_iter()
            .flatten()
            .reduce(f64::min)
            .map(|end| end.max(start));
        (start, end)
    }
}

#[derive(Default)]
pub(crate) struct MediaPool {
    assets: Vec<PoolAsset>,
    pub selected: Option<u64>,
    next_request: u64,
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
        asset.poster_error = None;
        asset.poster = None;
        asset.peaks = None;
        asset.peaks_requested = false;
        asset.request_token = None;
        true
    }

    pub fn retry(&mut self, id: u64) -> bool {
        let Some(asset) = self.get_mut(id).filter(|asset| !asset.offline()) else {
            return false;
        };
        asset.movie = None;
        asset.error = None;
        asset.poster_error = None;
        asset.poster = None;
        asset.peaks = None;
        asset.peaks_requested = false;
        asset.request_token = None;
        true
    }

    /// A full queue defers this request; it can be attempted on the next poll.
    pub fn defer(&mut self, id: u64, token: u64) {
        if let Some(asset) = self
            .get_mut(id)
            .filter(|asset| asset.request_token == Some(token))
        {
            asset.request_token = None;
        }
    }

    pub fn worker_failed(&mut self) {
        for asset in &mut self.assets {
            if asset.request_token.is_some() && asset.movie.is_none() && asset.error.is_none() {
                asset.error = Some("Media worker stopped. Select Retry to try again.".into());
            }
        }
    }

    /// Whole source frames an asset holds at a sequence rate, when probed.
    /// Stills have no end: `None` leaves trims unbounded.
    pub fn source_frames(
        &self,
        id: u64,
        rate: virtual_core::sequence::SequenceRate,
    ) -> Option<u64> {
        self.get(id)
            .filter(|asset| !asset.still())?
            .duration()
            .map(|seconds| rate.frames_floor(seconds))
    }

    /// Probed files with audio whose waveform has not been asked for yet.
    /// Each is handed out once; `defer_peaks` hands one back.
    pub fn take_unwaved(&mut self) -> Vec<(u64, PathBuf)> {
        self.assets
            .iter_mut()
            .filter(|asset| {
                !asset.peaks_requested && asset.movie.as_ref().is_some_and(|movie| movie.has_audio)
            })
            .map(|asset| {
                asset.peaks_requested = true;
                (asset.id, asset.path.clone())
            })
            .collect()
    }

    pub fn defer_peaks(&mut self, id: u64) {
        if let Some(asset) = self.get_mut(id) {
            asset.peaks_requested = false;
        }
    }

    /// Install a finished waveform, unless the asset was relinked meanwhile.
    pub fn set_peaks(&mut self, id: u64, path: &Path, peaks: Vec<u8>) -> bool {
        match self.get_mut(id).filter(|asset| asset.path == path) {
            Some(asset) => {
                asset.peaks = Some(std::sync::Arc::new(peaks));
                true
            }
            None => false,
        }
    }

    /// Assets that are single images.
    pub fn stills(&self) -> Vec<u64> {
        self.assets
            .iter()
            .filter(|asset| asset.still())
            .map(|asset| asset.id)
            .collect()
    }

    /// Files that still need probing. Each is handed out once.
    pub fn take_unrequested(&mut self) -> Vec<(u64, PathBuf, u64)> {
        self.assets
            .iter_mut()
            .filter(|asset| asset.request_token.is_none() && !asset.offline())
            .map(|asset| {
                self.next_request = self.next_request.wrapping_add(1).max(1);
                asset.request_token = Some(self.next_request);
                (asset.id, asset.path.clone(), self.next_request)
            })
            .collect()
    }

    /// Install a probe result, unless the asset was relinked or removed since.
    pub fn complete(
        &mut self,
        id: u64,
        path: &Path,
        token: u64,
        metadata: Result<MovieMetadata, String>,
    ) -> bool {
        let Some(asset) = self
            .get_mut(id)
            .filter(|asset| asset.path == path && asset.request_token == Some(token))
        else {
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
                bin: asset.bin.clone(),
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
                    bin: asset.bin.clone(),
                    ..PoolAsset::new(asset.id, asset.name.clone(), asset.path.clone())
                })
                .collect(),
            selected: media.first().map(|asset| asset.id),
            next_request: 0,
        }
    }
}

pub(crate) struct PoolProbe {
    pub id: u64,
    pub path: PathBuf,
    pub epoch: u64,
    pub token: u64,
    pub metadata: Result<MovieMetadata, String>,
    /// No poster was attempted when metadata probing failed.
    pub thumbnail: Option<Result<Thumbnail, String>>,
}

/// One background thread that probes pool media and decodes a poster frame.
/// It ends when the worker is dropped.
pub(crate) struct PoolWorker {
    requests: SyncSender<(u64, PathBuf, u64, u64)>,
    results: Receiver<PoolProbe>,
}

impl PoolWorker {
    pub fn new() -> Self {
        let (requests, incoming) = mpsc::sync_channel::<(u64, PathBuf, u64, u64)>(8);
        let (outgoing, results) = mpsc::sync_channel(8);
        std::thread::Builder::new()
            .name("virtual-media-pool".to_owned())
            .spawn(move || {
                while let Ok((id, path, epoch, token)) = incoming.recv() {
                    let metadata = virtual_media::probe_media(&path);
                    // Audio-only media has no picture to make a poster from.
                    let thumbnail = metadata
                        .as_ref()
                        .is_ok_and(|movie| !virtual_media::is_audio_only(movie))
                        .then(|| generate_thumbnail(&path).map_err(|error| error.to_string()));
                    let probe = PoolProbe {
                        id,
                        path,
                        epoch,
                        token,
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

    pub fn submit(
        &self,
        id: u64,
        path: PathBuf,
        epoch: u64,
        token: u64,
    ) -> Result<(), TrySendError<(u64, PathBuf, u64, u64)>> {
        self.requests.try_send((id, path, epoch, token))
    }

    pub fn try_recv(&self) -> Result<PoolProbe, mpsc::TryRecvError> {
        self.results.try_recv()
    }
}

/// A finished waveform scan: asset, file, project epoch and its peaks.
pub(crate) type Wave = (u64, PathBuf, u64, Result<Vec<u8>, String>);

/// One background thread that scans audio for waveforms, apart from the
/// probe worker so a long file never holds up newly imported media.
pub(crate) struct WaveWorker {
    requests: SyncSender<(u64, PathBuf, u64)>,
    results: Receiver<Wave>,
}

impl WaveWorker {
    pub fn new() -> Self {
        let (requests, incoming) = mpsc::sync_channel::<(u64, PathBuf, u64)>(4);
        let (outgoing, results) = mpsc::sync_channel(4);
        std::thread::Builder::new()
            .name("virtual-media-waveform".to_owned())
            .spawn(move || {
                while let Ok((id, path, epoch)) = incoming.recv() {
                    let peaks =
                        virtual_media::audio_peaks(&path, PEAKS_PER_SECOND, PEAKS_MAX_SECONDS);
                    if outgoing.send((id, path, epoch, peaks)).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn waveform worker");
        Self { requests, results }
    }

    /// `false` when the queue is full: ask again later.
    pub fn submit(&self, id: u64, path: PathBuf, epoch: u64) -> bool {
        self.requests.try_send((id, path, epoch)).is_ok()
    }

    pub fn try_recv(&self) -> Option<Wave> {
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
        let old = pool.take_unrequested()[0].2;
        assert!(pool.take_unrequested().is_empty());
        assert_eq!(pool.get(id).unwrap().problem(), Some("loading"));
        // A result for the old path is ignored after a relink.
        assert!(pool.relink(id, "/show/new.mov".into()));
        assert!(!pool.complete(id, Path::new("/show/a.mov"), old, Err("gone".into())));
        let (_, path, token) = pool.take_unrequested().remove(0);
        assert_eq!(path, PathBuf::from("/show/new.mov"));
        assert!(pool.complete(id, &path, token, Err("unreadable".into())));
        assert_eq!(pool.get(id).unwrap().problem(), Some("unreadable"));
    }

    #[test]
    fn stale_probe_cannot_win_after_relink_or_id_reuse() {
        let mut pool = MediaPool::default();
        let path = PathBuf::from("/show/a.mov");
        let id = pool.add(path.clone()).unwrap();
        let old = pool.take_unrequested()[0].2;
        pool.relink(id, "/show/b.mov".into());
        pool.relink(id, path.clone());
        let current = pool.take_unrequested()[0].2;
        assert!(!pool.complete(id, &path, old, Err("stale".into())));
        assert!(pool.complete(id, &path, current, Err("current".into())));
        pool.remove(id);
        assert_eq!(pool.add(path.clone()), Some(id));
        let replacement = pool.take_unrequested()[0].2;
        assert!(!pool.complete(id, &path, current, Err("stale".into())));
        assert!(pool.complete(id, &path, replacement, Err("replacement".into())));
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
                bin: String::new(),
            },
            MediaAssetProject {
                id: 9,
                name: "missing".into(),
                path: PathBuf::new(),
                mark_in: 0.0,
                mark_out: None,
                bin: String::new(),
            },
        ];
        let mut pool = MediaPool::from_project(&media);
        assert_eq!(pool.to_project(), media);
        assert_eq!(pool.selected, Some(7));
        assert_eq!(pool.get(9).unwrap().problem(), Some("offline"));
        assert_eq!(pool.take_unrequested().len(), 1);
        // Marks bound the edit range even before the media length is known.
        assert_eq!(pool.get(7).unwrap().range(), (1.5, Some(4.0)));
        assert_eq!(pool.get(9).unwrap().range(), (0.0, None));
        assert_eq!(
            pool.source_frames(7, virtual_core::sequence::ShowSequence::default().rate()),
            None
        );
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
        for (id, path, token) in pool.take_unrequested() {
            worker.submit(id, path, 3, token).unwrap();
        }
        let mut posters = 0;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut pending = 2;
        while pending > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "pool worker timed out"
            );
            let Ok(probe) = worker.try_recv() else {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            };
            assert_eq!(probe.epoch, 3);
            posters += usize::from(probe.thumbnail.as_ref().is_some_and(Result::is_ok));
            assert!(pool.complete(probe.id, &probe.path, probe.token, probe.metadata));
            pending -= 1;
        }
        let _ = std::fs::remove_file(&file);
        assert_eq!(posters, 1);
        assert_eq!(pool.get(good).unwrap().problem(), None);
        // Two seconds at 30 fps; trims on the timeline stop here.
        assert!(
            (59..=60).contains(
                &pool
                    .source_frames(good, virtual_core::sequence::ShowSequence::default().rate())
                    .unwrap()
            )
        );
        pool.get_mut(good)
            .unwrap()
            .install_poster(Err("poster decode failed".into()), |_| unreachable!());
        assert_eq!(
            pool.get(good).unwrap().poster_error.as_deref(),
            Some("poster decode failed")
        );
        assert_eq!(pool.get(good).unwrap().problem(), None);
        assert!(pool.retry(good));
        assert!(pool.get(good).unwrap().poster_error.is_none());
        assert_eq!(pool.get(good).unwrap().problem(), Some("loading"));
        assert!(
            pool.take_unrequested()
                .iter()
                .any(|request| request.0 == good)
        );
        assert!(pool.get(missing).unwrap().error.is_some());
        assert_eq!(
            pool.source_frames(
                missing,
                virtual_core::sequence::ShowSequence::default().rate()
            ),
            None
        );
    }

    #[test]
    fn audio_only_files_import_without_a_poster_and_get_a_waveform() {
        let file = std::env::temp_dir().join(format!("virtual-pool-{}.wav", std::process::id()));
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg("sine=frequency=440:duration=2")
            .arg(&file)
            .status()
            .expect("FFmpeg CLI is a build prerequisite");
        assert!(status.success());
        let mut pool = MediaPool::default();
        let id = pool.add(file.clone()).unwrap();
        // Not probed yet: no waveform is asked for.
        assert!(pool.take_unwaved().is_empty());
        let worker = PoolWorker::new();
        let (_, path, token) = pool.take_unrequested().remove(0);
        worker.submit(id, path, 0, token).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let probe = loop {
            assert!(
                std::time::Instant::now() < deadline,
                "pool worker timed out"
            );
            match worker.try_recv() {
                Ok(probe) => break probe,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        };
        // No picture, so no poster is attempted and none is reported missing.
        assert!(probe.thumbnail.is_none());
        assert!(pool.complete(probe.id, &probe.path, probe.token, probe.metadata));
        let asset = pool.get(id).unwrap();
        assert!(asset.audio_only() && asset.problem().is_none() && !asset.still());
        assert!((asset.duration().unwrap() - 2.0).abs() < 0.01);
        // The waveform is requested once, scanned off-thread and installed.
        let waves = WaveWorker::new();
        let requests = pool.take_unwaved();
        assert_eq!(requests.len(), 1);
        assert!(pool.take_unwaved().is_empty());
        assert!(waves.submit(id, requests[0].1.clone(), 0));
        let (wave_id, wave_path, _, peaks) = loop {
            assert!(
                std::time::Instant::now() < deadline,
                "waveform worker timed out"
            );
            match waves.try_recv() {
                Some(result) => break result,
                None => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        };
        let peaks = peaks.unwrap();
        // Two seconds at 50 peaks a second of a steady tone.
        assert!((99..=101).contains(&peaks.len()), "{}", peaks.len());
        assert!(peaks[10] > 20 && peaks[10] == peaks[60]);
        assert!(pool.set_peaks(wave_id, &wave_path, peaks));
        assert!(pool.get(id).unwrap().peaks.is_some());
        // A relink drops the old waveform and asks again; a late result for
        // the old file is not installed on the new one.
        pool.relink(id, "/show/other.wav".into());
        assert!(pool.get(id).unwrap().peaks.is_none());
        assert!(!pool.set_peaks(id, &wave_path, vec![1]));
        pool.defer_peaks(id);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn queue_saturation_defers_work_and_worker_loss_is_retryable() {
        let (requests, incoming) = mpsc::sync_channel(1);
        let (_outgoing, results) = mpsc::sync_channel(1);
        let worker = PoolWorker { requests, results };
        let mut pool = MediaPool::default();
        let first = pool.add("/first.mov".into()).unwrap();
        let second = pool.add("/second.mov".into()).unwrap();
        let items = pool.take_unrequested();
        worker
            .submit(items[0].0, items[0].1.clone(), 0, items[0].2)
            .unwrap();
        assert!(matches!(
            worker.submit(items[1].0, items[1].1.clone(), 0, items[1].2),
            Err(TrySendError::Full(_))
        ));
        pool.defer(second, items[1].2);
        assert_eq!(pool.take_unrequested()[0].0, second);
        drop(incoming);
        assert!(matches!(
            worker.submit(first, "/first.mov".into(), 0, items[0].2),
            Err(TrySendError::Disconnected(_))
        ));
        pool.worker_failed();
        assert!(pool.get(first).unwrap().error.is_some());
        assert!(pool.retry(first));
        assert_eq!(pool.get(first).unwrap().problem(), Some("loading"));
        assert!(pool.take_unrequested().iter().any(|item| item.0 == first));
    }
}
