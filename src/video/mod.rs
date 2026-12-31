// SPDX-License-Identifier: GPL-3.0-only
//! Video on GStreamer: what Android does with MediaExtractor / MediaCodec / MediaPlayer /
//! MediaMetadataRetriever (render/VideoGl.kt, render/VideoExporter.kt, render/AudioMix.kt and the
//! video parts of LumenViewModel.kt and ui/editor/VideoEditorScreen.kt).
//!
//! - [`probe`]: duration, size, rotation, frame rate, audio (Catalog.readVideoMeta).
//! - [`frames`]: one upright frame at a time (ImageLoader.videoFrame).
//! - [`player`]: the editor's preview player (MediaPlayer + VideoRenderer).
//! - [`export`]: every frame through the develop shader into an H.264 MP4 (VideoExporter).
//! - [`audio_mix`]: music mixed with the clip's sound, encoded once to AAC (AudioMix).
//! - [`reel`]: several clips, each with its own edit, in one MP4.
//!
//! Everything here is a plain blocking call for a worker thread, except the player, which lives on
//! the GTK main thread.

pub mod audio_mix;
pub mod export;
pub mod frames;
pub mod hwseek;
pub mod player;
pub mod probe;
pub mod reel;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gst::prelude::*;

use crate::img::Rgba;

/// Initialises GStreamer once; every entry point calls it.
pub fn init() -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| gst::init().map_err(|e| e.to_string())).clone()
}

pub(crate) fn has_element(name: &str) -> bool {
    init().is_ok() && gst::ElementFactory::find(name).is_some()
}

pub(crate) fn make(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(name).build().map_err(|_| format!("GStreamer element {name} is missing"))
}

/// The first of `names` that is installed.
pub(crate) fn make_first(names: &[&str]) -> Result<gst::Element, String> {
    names.iter().find(|n| has_element(n)).map(|n| make(n)).unwrap_or_else(|| Err(format!("none of {} is installed", names.join(", "))))
}

/// Sets a property from text when the element has it (encoder options differ between versions;
/// a missing one must not abort the export).
pub(crate) fn set_opt(e: &gst::Element, name: &str, value: &str) {
    if e.has_property(name) {
        e.set_property_from_str(name, value);
    }
}

/// decodebin, with no hardware decoder for a film it would hang on, or none at all (hwseek.rs; decodebin3 lets nobody
/// choose).
pub(crate) fn decodebin(software: bool) -> Result<gst::Element, String> {
    let d = make_first(&["decodebin", "decodebin3"])?;
    hwseek::watch(&d, software);
    Ok(d)
}

/// Where a video's music copy is stored: `<video name without extension>.music-<musicId>` beside it
/// (VideoEdit.musicFile).
pub fn music_file(video: &Path, music_id: &str) -> PathBuf {
    let stem = video.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    video.with_file_name(format!("{stem}.music-{music_id}"))
}

/// Even working size for a frame: upright dims scaled to `max_edge` (VideoBlit.workSize).
pub fn work_size(upright_w: u32, upright_h: u32, max_edge: u32) -> (u32, u32) {
    let s = (max_edge as f32 / upright_w.max(upright_h).max(1) as f32).min(1.0);
    let w = ((upright_w as f32 * s / 2.0).round() as u32 * 2).max(2);
    let h = ((upright_h as f32 * s / 2.0).round() as u32 * 2).max(2);
    (w, h)
}

/// Largest rect of `aspect` centred in the view, (x, y, w, h) (EditorRenderer.fitRect).
pub fn fit_rect(view_w: u32, view_h: u32, aspect: f32) -> (i32, i32, u32, u32) {
    let scale = (view_w as f32 / aspect).min(view_h as f32);
    let w = ((scale * aspect).round() as i32).max(1);
    let h = (scale.round() as i32).max(1);
    ((view_w as i32 - w) / 2, (view_h as i32 - h) / 2, w as u32, h as u32)
}

/// How a video's frames must be turned to stand upright (the container's rotation matrix, as
/// GStreamer's `image-orientation` tag gives it).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Orientation {
    #[default]
    Rotate0,
    Rotate90,
    Rotate180,
    Rotate270,
    FlipRotate0,
    FlipRotate90,
    FlipRotate180,
    FlipRotate270,
}

impl Orientation {
    pub fn from_tag(s: &str) -> Orientation {
        match s {
            "rotate-90" => Orientation::Rotate90,
            "rotate-180" => Orientation::Rotate180,
            "rotate-270" => Orientation::Rotate270,
            "flip-rotate-0" => Orientation::FlipRotate0,
            "flip-rotate-90" => Orientation::FlipRotate90,
            "flip-rotate-180" => Orientation::FlipRotate180,
            "flip-rotate-270" => Orientation::FlipRotate270,
            _ => Orientation::Rotate0,
        }
    }
    /// Clockwise degrees (MediaMetadataRetriever's METADATA_KEY_VIDEO_ROTATION).
    pub fn degrees(self) -> u32 {
        match self {
            Orientation::Rotate0 | Orientation::FlipRotate0 => 0,
            Orientation::Rotate90 | Orientation::FlipRotate90 => 90,
            Orientation::Rotate180 | Orientation::FlipRotate180 => 180,
            Orientation::Rotate270 | Orientation::FlipRotate270 => 270,
        }
    }
    pub fn swaps_sides(self) -> bool {
        self.degrees() % 180 != 0
    }
    /// videoflip's `method` (same mapping as videoflip's own automatic mode).
    fn videoflip_method(self) -> &'static str {
        match self {
            Orientation::Rotate0 => "none",
            Orientation::Rotate90 => "clockwise",
            Orientation::Rotate180 => "rotate-180",
            Orientation::Rotate270 => "counterclockwise",
            Orientation::FlipRotate0 => "horizontal-flip",
            Orientation::FlipRotate90 => "upper-left-diagonal",
            Orientation::FlipRotate180 => "vertical-flip",
            Orientation::FlipRotate270 => "upper-right-diagonal",
        }
    }
}

/// videoconvertscale ! RGBA ! videoflip (fixed method): the chain that turns decoded frames into upright RGBA of w x h
/// (VideoBlit's job on Android). Scaled first and turned last: playbin puts a scaler of its own before the chain, which
/// takes the size it finds there, and with the upright one it squeezed a film that lies on its side into black edges.
pub(crate) fn upright_rgba_chain(orientation: Orientation, w: u32, h: u32) -> Result<Vec<gst::Element>, String> {
    let mut chain = vec![make_first(&["videoconvertscale", "videoconvert"])?];
    if !has_element("videoconvertscale") {
        chain.push(make("videoscale")?);
    }
    let (sw, sh) = if orientation.swaps_sides() { (h, w) } else { (w, h) };
    let caps = gst::Caps::builder("video/x-raw").field("format", "RGBA").field("width", sw as i32).field("height", sh as i32).field("pixel-aspect-ratio", gst::Fraction::new(1, 1)).build();
    chain.push(gst::ElementFactory::make("capsfilter").property("caps", &caps).build().map_err(|e| e.to_string())?);
    let flip = make("videoflip")?;
    flip.set_property_from_str("method", orientation.videoflip_method());
    chain.push(flip);
    Ok(chain)
}

/// An RGBA sample as a tightly packed [`Rgba`] (drops row padding).
pub(crate) fn sample_to_rgba(sample: &gst::Sample) -> Option<Rgba> {
    let caps = sample.caps()?;
    let info = gst_video::VideoInfo::from_caps(caps).ok()?;
    let buf = sample.buffer()?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buf, &info).ok()?;
    let (w, h) = (info.width(), info.height());
    let stride = gst_video::prelude::VideoFrameExt::plane_stride(&frame)[0] as usize;
    let data = frame.plane_data(0).ok()?;
    let row = w as usize * 4;
    let mut px = Vec::with_capacity(row * h as usize);
    for y in 0..h as usize {
        px.extend_from_slice(&data[y * stride..y * stride + row]);
    }
    Some(Rgba { w, h, px })
}

/// GStreamer's error in words. A format it has no reader for: with the package that has the most of them, or as it is.
pub(crate) fn error_text(e: &gst::glib::Error) -> String {
    if is_missing(e) { no_reader() } else { e.to_string() }
}

pub(crate) fn is_missing(e: &gst::glib::Error) -> bool {
    e.matches(gst::CoreError::MissingPlugin) || e.matches(gst::StreamError::CodecNotFound)
}

/// A video format there is nothing here to read with.
pub(crate) fn no_reader() -> String {
    use crate::i18n::t;
    if has_element("avdec_h264") { t("LumenCtrl can't read this video's format").into() } else { crate::needs::package(t("This video"), "gst-libav") }
}

/// The first error on the bus, if any.
pub(crate) fn bus_error(pipeline: &gst::Pipeline) -> Option<String> {
    let bus = pipeline.bus()?;
    while let Some(msg) = bus.pop_filtered(&[gst::MessageType::Error]) {
        if let gst::MessageView::Error(e) = msg.view() {
            return Some(error_text(&e.error()));
        }
    }
    None
}

/// Takes the pipeline to PAUSED and waits for it to preroll.
pub(crate) fn preroll(pipeline: &gst::Pipeline) -> Result<(), String> {
    pipeline.set_state(gst::State::Paused).map_err(|_| bus_error(pipeline).unwrap_or_else(|| crate::i18n::t("Can't open the video").into()))?;
    let (res, _, _) = pipeline.state(gst::ClockTime::from_seconds(20));
    match res {
        Ok(gst::StateChangeSuccess::Async) => Err(crate::i18n::t("The video took too long to open").into()),
        Ok(_) => Ok(()),
        Err(_) => Err(bus_error(pipeline).unwrap_or_else(|| crate::i18n::t("Can't open the video").into())),
    }
}

/// Links every pad of a decodebin/parsebin: pads `want` accepts go to `sink_for(pad)` (returns the
/// element to link to); the data of all others is dropped right at the pad. (Not a fakesink: in
/// PAUSED a sink holds the first buffer it gets, and parsebin has no queues, so a fakesink on the
/// video pad would stall the one demuxer thread before the first audio buffer and the pipeline
/// would never preroll.)
pub(crate) fn link_dynamic(
    pipeline: &gst::Pipeline,
    src: &gst::Element,
    want: impl Fn(&str) -> bool + Send + Sync + 'static,
    sink_for: impl Fn(&gst::Pad) -> Option<gst::Element> + Send + Sync + 'static,
) {
    let _ = pipeline;
    src.connect_pad_added(move |_, pad| {
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        let name = caps.structure(0).map(|s| s.name().to_string()).unwrap_or_default();
        let target = if want(&name) { sink_for(pad) } else { None };
        if let Some(sink) = target.and_then(|t| t.static_pad("sink")).filter(|s| !s.is_linked()) {
            if pad.link(&sink).is_ok() {
                return;
            }
        }
        pad.add_probe(gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST, |_, _| gst::PadProbeReturn::Drop);
    });
}

pub(crate) fn ms(t: i64) -> gst::ClockTime {
    gst::ClockTime::from_mseconds(t.max(0) as u64)
}

pub(crate) fn us(t: i64) -> gst::ClockTime {
    gst::ClockTime::from_useconds(t.max(0) as u64)
}

/// A decoder that gives nothing for this long is stuck (gives up instead of hanging the export).
pub(crate) const STALL: std::time::Duration = std::time::Duration::from_secs(20);

pub(crate) const PULL_TIMEOUT: gst::ClockTime = gst::ClockTime::from_mseconds(100);

#[cfg(test)]
pub(crate) mod testclip {
    //! Test clips made on the spot with videotestsrc / audiotestsrc.
    use super::*;

    pub fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumen-video-test-{}-{}", std::process::id(), crate::data::paths::hex_id(6)));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn h264_or_mpeg4() -> &'static str {
        if has_element("x264enc") {
            "x264enc speed-preset=ultrafast key-int-max=15"
        } else if has_element("openh264enc") {
            "openh264enc"
        } else {
            "avenc_mpeg4 bitrate=2000000"
        }
    }

    fn aac() -> &'static str {
        ["voaacenc", "fdkaacenc", "avenc_aac"].into_iter().find(|e| has_element(e)).unwrap()
    }

    /// An MP4 of `secs` seconds, w x h at 30 fps, with a 440 Hz tone when `audio`; `orientation`
    /// is written as the track's rotation.
    pub fn make(path: &Path, secs: u32, w: u32, h: u32, audio: bool, orientation: Option<&str>) {
        make_with(path, secs, w, h, audio, orientation, "smpte");
    }

    /// Same with another videotestsrc pattern (and its properties).
    pub fn make_with(path: &Path, secs: u32, w: u32, h: u32, audio: bool, orientation: Option<&str>, pattern: &str) {
        init().unwrap();
        let frames = secs * 30;
        let tag = orientation.map(|o| format!("! taginject tags=\"image-orientation={o}\" ")).unwrap_or_default();
        let mut desc = format!(
            "videotestsrc num-buffers={frames} pattern={pattern} ! video/x-raw,width={w},height={h},framerate=30/1 ! videoconvert ! video/x-raw,format=I420 ! {} {tag}! queue ! mp4mux name=m ! filesink location=\"{}\"",
            h264_or_mpeg4(),
            path.display()
        );
        if audio {
            let samples = secs * 48000;
            desc += &format!(" audiotestsrc num-buffers={} samplesperbuffer=1024 freq=440 ! audio/x-raw,rate=48000,channels=2 ! audioconvert ! {} ! queue ! m.", samples / 1024, aac());
        }
        run(&desc);
    }

    /// A WAV of a 660 Hz tone (music).
    pub fn make_music(path: &Path, secs: u32) {
        init().unwrap();
        let n = secs * 48000 / 1024;
        run(&format!("audiotestsrc num-buffers={n} samplesperbuffer=1024 freq=660 ! audio/x-raw,rate=44100,channels=1 ! wavenc ! filesink location=\"{}\"", path.display()));
    }

    pub fn run(desc: &str) {
        let p = gst::parse::launch(desc).unwrap().downcast::<gst::Pipeline>().unwrap();
        p.set_state(gst::State::Playing).unwrap();
        let bus = p.bus().unwrap();
        for msg in bus.iter_timed(gst::ClockTime::from_seconds(30)) {
            match msg.view() {
                gst::MessageView::Eos(_) => break,
                gst::MessageView::Error(e) => panic!("{} {:?}", e.error(), e.debug()),
                _ => {}
            }
        }
        p.set_state(gst::State::Null).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_size_and_fit_rect() {
        assert_eq!(work_size(1920, 1080, 1280), (1280, 720));
        assert_eq!(work_size(640, 360, 1280), (640, 360));
        assert_eq!(work_size(1081, 1921, 1920), (1080, 1920));
        assert_eq!(fit_rect(100, 100, 2.0), (0, 25, 100, 50));
        assert_eq!(fit_rect(100, 100, 0.5), (25, 0, 50, 100));
    }

    #[test]
    fn music_file_name() {
        assert_eq!(music_file(Path::new("/l/abc.vid"), "0123abcd"), PathBuf::from("/l/abc.music-0123abcd"));
    }
}
