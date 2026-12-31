// SPDX-License-Identifier: GPL-3.0-only
//! One video frame, upright, long edge at most `max_dim` (ImageLoader.videoFrame, Android's
//! MediaMetadataRetriever.getFrameAtTime with OPTION_CLOSEST_SYNC): library thumbnails, the
//! editor's still frame (Auto, WB eyedropper, crop), slideshow and the trim strip.

use std::path::Path;

use gst::prelude::*;

use super::probe::{VideoInfo, probe};
use super::{decodebin, link_dynamic, ms, preroll, sample_to_rgba, upright_rgba_chain};
use crate::img::Rgba;

/// Number of frames on the editor's trim strip (Timeline).
pub const STRIP_FRAMES: usize = 8;
/// Their long edge.
pub const STRIP_EDGE: u32 = 160;

/// A paused decoding pipeline that can be seeked to grab several frames from one file.
pub struct FrameGrabber {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
    pub info: VideoInfo,
}

impl FrameGrabber {
    pub fn open(path: &Path, max_dim: u32) -> Result<FrameGrabber, String> {
        let info = probe(path).ok_or_else(|| crate::i18n::t("Can't read a frame from this video").to_string())?;
        let (uw, uh) = info.upright();
        let s = (max_dim as f32 / uw.max(uh).max(1) as f32).min(1.0);
        let (w, h) = (((uw as f32 * s).round() as u32).max(1), ((uh as f32 * s).round() as u32).max(1));
        let pipeline = gst::Pipeline::new();
        let src = gst::ElementFactory::make("filesrc").property("location", path.to_string_lossy().as_ref()).build().map_err(|e| e.to_string())?;
        // (In software: it's one picture at a time, and the phone's hardware has no room for this next to the player.)
        let dec = decodebin(true)?;
        let chain = upright_rgba_chain(info.orientation, w, h)?;
        let sink = gst_app::AppSink::builder().sync(false).max_buffers(1).build();
        pipeline.add_many([&src, &dec]).map_err(|e| e.to_string())?;
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        pipeline.add(&sink).map_err(|e| e.to_string())?;
        src.link(&dec).map_err(|e| e.to_string())?;
        let mut all = chain.clone();
        all.push(sink.clone().upcast());
        gst::Element::link_many(&all).map_err(|e| e.to_string())?;
        let first = chain[0].clone();
        link_dynamic(&pipeline, &dec, |n| n.starts_with("video/"), move |_| {
            let sink = first.static_pad("sink")?;
            (!sink.is_linked()).then(|| first.clone())
        });
        preroll(&pipeline)?;
        Ok(FrameGrabber { pipeline, sink, info })
    }

    /// The frame at the sync point at or before `time_ms`.
    pub fn at(&self, time_ms: i64) -> Option<Rgba> {
        let t = time_ms.clamp(0, (self.info.duration_ms - 1).max(0));
        self.pipeline.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT | gst::SeekFlags::SNAP_BEFORE, ms(t)).ok()?;
        let (res, _, _) = self.pipeline.state(gst::ClockTime::from_seconds(10));
        res.ok()?;
        let sample = self.sink.try_pull_preroll(gst::ClockTime::from_seconds(5))?;
        sample_to_rgba(&sample)
    }
}

impl Drop for FrameGrabber {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// One frame at `time_ms`, upright, long edge ≤ `max_dim`; None when it can't be read.
pub fn frame_at(path: &Path, time_ms: i64, max_dim: u32) -> Option<Rgba> {
    FrameGrabber::open(path, max_dim).ok()?.at(time_ms)
}

/// The trim strip: [`STRIP_FRAMES`] frames at the middles of equal slices of the clip, long edge
/// [`STRIP_EDGE`] (VideoEditorScreen Timeline). Frames that can't be read are left out.
pub fn strip(path: &Path, duration_ms: i64) -> Vec<Rgba> {
    let Ok(g) = FrameGrabber::open(path, STRIP_EDGE) else { return Vec::new() };
    (0..STRIP_FRAMES as i64).filter_map(|i| g.at(duration_ms * (2 * i + 1) / (2 * STRIP_FRAMES as i64))).collect()
}

#[cfg(test)]
mod tests {
    use super::super::testclip;
    use super::*;

    #[test]
    fn grabs_upright_frames() {
        let d = testclip::dir();
        let f = d.join("a.mp4");
        testclip::make(&f, 1, 320, 240, false, None);
        let t0 = std::time::Instant::now();
        let img = frame_at(&f, 500, 160).expect("frame");
        eprintln!("frame_at: {:?}", t0.elapsed());
        assert_eq!((img.w, img.h), (160, 120));
        // SMPTE bars: the top-left bar is light grey/white-ish, opaque.
        let p = img.get(5, 5);
        assert!(p[0] > 150 && p[1] > 150 && p[3] == 255, "{p:?}");

        let r = d.join("r.mp4");
        testclip::make(&r, 1, 320, 240, false, Some("rotate-90"));
        let img = frame_at(&r, 0, 1000).expect("frame");
        assert_eq!((img.w, img.h), (240, 320));
        // Rotated clockwise: the bars' top-left (light) is now at the top-right.
        let p = img.get(235, 5);
        assert!(p[0] > 150 && p[1] > 150, "{p:?}");

        let s = strip(&f, 1000);
        assert_eq!(s.len(), STRIP_FRAMES);
        assert_eq!((s[0].w, s[0].h), (160, 120));
        let _ = std::fs::remove_dir_all(d);
    }
}
