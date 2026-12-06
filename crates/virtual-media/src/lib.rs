//! Clip decode: demux, HAP, ffmpeg fallbacks, frame ring buffers.
//!
//! Deliberately separate from `virtual-render` so the decode side can hand
//! over block-compressed bytes without knowing what a `wgpu::Device` is.
//! HAP packet decoding itself lives in `virtual-hap`; container demux and
//! timestamped scheduling will be assembled here.

mod audio_decode;
mod audvis_stream;
mod capture;
mod capture_interrupt;
mod clips;
mod decode_ffmpeg;
mod demux;
mod folder;
mod frame;
mod frame_reader;
mod keyframe;
mod mixer;
mod movie_export;
mod probe;
mod record;
mod schedule;
mod sequence_check;
mod thumbnail;
mod transport;
mod worker;

pub use audio_decode::{
    AudioFileDecoder, FileAudioSources, audio_peaks, export_sequence_wav, is_audio_only,
    probe_media,
};
pub use audvis_stream::{AudvisFrame, AudvisStreamReceiver, AudvisStreamStats};
pub use capture::{
    CAMERA_SCHEME, CameraConfig, CameraDevice, CameraDiscoveryError, CapturePixelFormat,
    camera_pts, default_camera_id, discover_cameras, native_camera_backend,
};
pub use clips::{
    CLIPS_PER_DECK, ClipAddress, ClipBank, ClipLaunchMode, ClipPlayback, ClipRestoreRequest,
    ClipRestoreResult, ClipRestorer, ClipSlot, LaunchQueue,
};
pub use decode_ffmpeg::{DecodedRgbaFrame, FfmpegDecodeError, FfmpegVideoDecoder};
pub use demux::{
    DemuxError, DemuxedHapFrame, EncodedHapPacket, FrameRate, HapDemuxer, HapStreamMetadata,
};
pub use folder::{FolderScanRequest, FolderScanResult, FolderScanner, is_supported_media_path};
pub use frame::{
    FrameBufferPool, FrameData, FramePoolStats, RgbaFrame, VideoFrame, VideoFramePayload,
};
pub use frame_reader::SourceFrameReader;
pub use keyframe::{KeyframeIndex, MAX_KEYFRAME_ENTRIES};
pub use mixer::{
    CrossfadeBus, Deck, DeckId, DeckState, FourDeckMixer, ImportRequest, ImportResult,
    MediaImporter, SubmitError, crossfade_gains,
};
pub use movie_export::{MoviePreset, MovieWriter};
pub use probe::{AlphaMode, DecodePath, MediaHealth, MovieMetadata, ProbeError, probe_movie};
pub use record::{CameraRecorder, CameraRecordingResult};
pub use schedule::{
    DiscontinuityPolicy, EnqueueError, FrameScheduler, FrameSelection, ScheduledFrame,
    SchedulerError, SchedulerStats,
};
pub use sequence_check::{is_single_image, validate_clip_source, validate_sequence_sources};
pub use thumbnail::{
    PRELOAD_MAX_BYTES_PER_FRAME, PRELOAD_MAX_EXTENT, THUMBNAIL_MAX_EXTENT, Thumbnail,
    ThumbnailRequest, ThumbnailResult, ThumbnailWorker, generate_thumbnail, scale_rgba_to_fit,
};
pub use transport::{DeckTransport, EndMode, TransportEvent};
pub use worker::{DeckDecoder, DecoderEvent, DecoderFailureInjection};
