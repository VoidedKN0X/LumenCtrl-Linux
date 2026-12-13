// SPDX-License-Identifier: GPL-3.0-only
//! Video facts (Catalog.readVideoMeta's MediaMetadataRetriever keys, plus what VideoExporter reads
//! from MediaExtractor's track formats): duration, coded and upright size, rotation, frame rate,
//! recording date and the audio track's format.

use std::path::Path;

use gst_pbutils::prelude::*;

use super::{Orientation, init};

#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    pub duration_ms: i64,
    /// Coded frame size (METADATA_KEY_VIDEO_WIDTH / _HEIGHT).
    pub width: u32,
    pub height: u32,
    pub orientation: Orientation,
    /// Frames per second (0 when the container doesn't say).
    pub fps: f32,
    /// When it was recorded (METADATA_KEY_DATE), ms since the epoch.
    pub taken_at_ms: Option<i64>,
    pub audio: Option<AudioInfo>,
}

/// The audio track's format: what VideoExporter.audioPlan compares between clips (mime, rate, channels).
#[derive(Clone, Debug, PartialEq)]
pub struct AudioInfo {
    /// Caps structure name, e.g. `audio/mpeg`.
    pub mime: String,
    /// Full caps (with codec_data) as text.
    pub caps: String,
    pub rate: u32,
    pub channels: u32,
}

impl VideoInfo {
    /// Size as shown (rotation applied), what Catalog stores as the video's width / height.
    pub fn upright(&self) -> (u32, u32) {
        if self.orientation.swaps_sides() { (self.height, self.width) } else { (self.width, self.height) }
    }
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }
}

fn discover(path: &Path) -> Result<gst_pbutils::DiscovererInfo, String> {
    init()?;
    let uri = gst::glib::filename_to_uri(path, None).map_err(|e| e.to_string())?;
    let d = gst_pbutils::Discoverer::new(gst::ClockTime::from_seconds(15)).map_err(|e| e.to_string())?;
    d.discover_uri(&uri).map_err(|e| e.to_string())
}

/// Reads the video's facts; None when GStreamer can't read it as a video.
pub fn probe(path: &Path) -> Option<VideoInfo> {
    let info = discover(path).ok()?;
    let v = info.video_streams().into_iter().find(|v| !v.is_image())?;
    let mut orientation = Orientation::Rotate0;
    let mut taken_at_ms = None;
    let tag_lists = [v.tags(), info.stream_info().and_then(|s| s.tags())];
    for tags in tag_lists.iter().flatten() {
        if let Some(o) = tags.get::<gst::tags::ImageOrientation>() {
            orientation = Orientation::from_tag(o.get());
        }
        if taken_at_ms.is_none() {
            if let Some(dt) = tags.get::<gst::tags::DateTime>() {
                taken_at_ms = dt.get().to_g_date_time().ok().map(|g| g.to_unix() * 1000 + g.microsecond() as i64 / 1000);
            }
        }
    }
    let fr = v.framerate();
    let fps = if fr.numer() > 0 && fr.denom() > 0 { fr.numer() as f32 / fr.denom() as f32 } else { 0.0 };
    let audio = info.audio_streams().into_iter().next().map(|a| {
        let caps = a.caps();
        AudioInfo {
            mime: caps.as_ref().and_then(|c| c.structure(0)).map(|s| s.name().to_string()).unwrap_or_default(),
            caps: caps.map(|c| c.to_string()).unwrap_or_default(),
            rate: a.sample_rate(),
            channels: a.channels(),
        }
    });
    Some(VideoInfo {
        duration_ms: info.duration().map(|d| d.mseconds() as i64).unwrap_or(0),
        width: v.width(),
        height: v.height(),
        orientation,
        fps,
        taken_at_ms,
        audio,
    })
}

/// Whether the file has a sound track GStreamer can decode (setMusic's check: "No audio in this file").
pub fn has_audio(path: &Path) -> bool {
    discover(path).map(|i| !i.audio_streams().is_empty()).unwrap_or(false)
}

/// An audio file's duration in ms (music).
pub fn audio_duration_ms(path: &Path) -> Option<i64> {
    let info = discover(path).ok()?;
    if info.audio_streams().is_empty() {
        return None;
    }
    info.duration().map(|d| d.mseconds() as i64)
}

#[cfg(test)]
mod tests {
    use super::super::testclip;
    use super::*;

    #[test]
    fn probes_a_generated_clip() {
        let d = testclip::dir();
        let f = d.join("a.mp4");
        testclip::make(&f, 1, 320, 240, true, None);
        let i = probe(&f).expect("probe");
        assert_eq!((i.width, i.height), (320, 240));
        assert!((i.duration_ms - 1000).abs() < 100, "{}", i.duration_ms);
        assert!((i.fps - 30.0).abs() < 0.5, "{}", i.fps);
        let a = i.audio.as_ref().expect("audio");
        assert_eq!(a.mime, "audio/mpeg");
        assert_eq!(a.channels, 2);
        assert!(has_audio(&f));

        let r = d.join("r.mp4");
        testclip::make(&r, 1, 320, 240, false, Some("rotate-90"));
        let i = probe(&r).expect("probe");
        assert_eq!(i.orientation, Orientation::Rotate90);
        assert_eq!(i.upright(), (240, 320));
        assert!(!i.has_audio());
        assert!(probe(&d.join("missing.mp4")).is_none());
        let _ = std::fs::remove_dir_all(d);
    }
}
