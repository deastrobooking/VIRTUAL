//! Exact frame lookup for isolated preview and offline rendering: "the
//! picture on screen at time T" from a file, without a deck or a scheduler.

use std::path::{Path, PathBuf};

use virtual_core::MediaTime;

use crate::{DecodedRgbaFrame, FfmpegVideoDecoder};

/// Stepping forward further than this reopens at a keyframe instead of decoding through.
const FORWARD_SECONDS: f64 = 2.0;
/// Slack when matching a requested time against decoded timestamps.
const TOLERANCE: f64 = 0.001;

struct Open {
    path: PathBuf,
    decoder: FfmpegVideoDecoder,
    /// The frame on screen, and the one after it once it has been decoded.
    held: Option<DecodedRgbaFrame>,
    ahead: Option<DecodedRgbaFrame>,
}

/// One file at a time, decoded forward or reopened at a keyframe as needed.
/// The answer depends only on the file and the time asked for, never on what
/// was asked before, so a render is repeatable.
#[derive(Default)]
pub struct SourceFrameReader {
    open: Option<Open>,
}

impl SourceFrameReader {
    /// The last frame that starts at or before `time`. `seek_to` is where to
    /// reopen when the decoder cannot continue forward: the keyframe at or
    /// before `time`, or `time` itself when no index exists. A source whose
    /// first frame is later than `time` gives that first frame; past the end
    /// it gives the last one.
    pub fn frame_at(
        &mut self,
        path: &Path,
        time: MediaTime,
        seek_to: MediaTime,
    ) -> Result<&DecodedRgbaFrame, String> {
        let seconds = time.as_seconds();
        let reuse = self.open.as_ref().is_some_and(|open| {
            open.path == path
                && open.held.as_ref().is_some_and(|held| {
                    let pts = held.pts.as_seconds();
                    pts <= seconds + TOLERANCE && seconds - pts <= FORWARD_SECONDS
                })
        });
        if !reuse {
            // Close the previous file before opening another (or the same one).
            self.open = None;
            let decoder = FfmpegVideoDecoder::open_for_preview(path, Some(seek_to))
                .map_err(|error| error.to_string())?;
            self.open = Some(Open {
                path: path.to_path_buf(),
                decoder,
                held: None,
                ahead: None,
            });
        }
        let open = self.open.as_mut().expect("decoder was opened above");
        loop {
            if open.ahead.is_none() {
                open.ahead = match open.decoder.next_frame() {
                    Ok(frame) => frame,
                    Err(error) => {
                        let message = error.to_string();
                        self.open = None;
                        return Err(message);
                    }
                };
            }
            match &open.ahead {
                Some(ahead) if ahead.pts.as_seconds() <= seconds + TOLERANCE => {
                    open.held = open.ahead.take();
                }
                // Either the next frame is later than the request or the file ended.
                _ => break,
            }
        }
        let open = self.open.as_ref().expect("still open");
        open.held
            .as_ref()
            .or(open.ahead.as_ref())
            .ok_or_else(|| "The source has no frame at this position".to_owned())
    }

    pub fn close(&mut self) {
        self.open = None;
    }
}
