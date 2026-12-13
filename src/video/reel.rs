// SPDX-License-Identifier: GPL-3.0-only
//! "Make a reel": several videos, each with its own edit (trim, speed, mute, music, look, crop),
//! one after the other in one MP4 (LumenViewModel.exportVideos with reel = true, rendered by
//! VideoExporter.export with all clips). The reel takes the first clip's shape; clips of another
//! shape are letterboxed in black; one frame of black / silence sits between clips. The original
//! sound is copied only when every clip has it in the same format at normal speed.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::export::{self, Clip};
use crate::model::params::EditParams;

/// The library needs at least this many selected videos to offer "Make reel".
pub const MIN_CLIPS: usize = 2;

/// Renders the reel of `videos` (file and its saved edit, in order) to `out`; Ok(false) when the
/// sound had to be left out. Files that can't be read as video are skipped, like Android's filter
/// on isVideo; Err when none is left.
pub fn make_reel(videos: &[(PathBuf, EditParams)], out: &Path, max_edge: u32, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<bool, String> {
    let clips: Vec<Clip> = videos.iter().filter_map(|(f, p)| Clip::open(f, p.clone()).ok()).collect();
    if clips.is_empty() {
        return Err(crate::i18n::t("Can't read a frame from this video").to_string());
    }
    export::export(&clips, out, max_edge, progress, cancel)
}

/// File name for a reel (`Lumen_reel_<stamp>_1.mp4`).
pub fn reel_name() -> String {
    export::output_name(true, 1)
}

#[cfg(test)]
mod tests {
    use super::super::{probe::probe, testclip};
    use super::*;

    #[test]
    fn two_clips_make_one_reel() {
        let d = testclip::dir();
        let a = d.join("a.mp4");
        let b = d.join("b.mp4");
        testclip::make(&a, 1, 320, 240, true, None);
        testclip::make(&b, 1, 240, 320, true, None);
        let mut pb = EditParams::default();
        pb.video.trim_end_ms = 500;
        let out = d.join("reel.mp4");
        let audio_ok = make_reel(&[(a, EditParams::default()), (b, pb)], &out, 1280, &|_| {}, &AtomicBool::new(false)).expect("reel");
        assert!(audio_ok);
        let i = probe(&out).unwrap();
        // First clip's shape; 1 s + gap + 0.5 s.
        assert_eq!((i.width, i.height), (320, 240));
        assert!((i.duration_ms - 1533).abs() <= 150, "{}", i.duration_ms);
        assert!(i.has_audio());
        let _ = std::fs::remove_dir_all(d);
    }
}
