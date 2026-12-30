// SPDX-License-Identifier: GPL-3.0-only
//! Video export (render/VideoExporter.kt), all on-device: decode → every frame upright through the
//! develop shader off-screen (the edit's adjustments, looks, LUT, crop / rotate / flip) → H.264 →
//! MP4, with the original audio copied (trimmed, not re-encoded) when it can be, or the music mix
//! (audio_mix) when there is music. Several clips make a reel (see reel.rs).
//!
//! Like on Android, text and drawing layers are not drawn on video, AI masks are not used on video
//! (the video renderer has no mask atlas), and the sound is left out at other speeds unless there is
//! music.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use glow::HasContext;
use gst::prelude::*;

use super::audio_mix::{self, Encoded, Part};
use super::probe::{VideoInfo, probe};
use super::{bus_error, decodebin, fit_rect, has_element, link_dynamic, make, preroll, set_opt, sample_to_rgba, upright_rgba_chain, us, work_size};
use crate::img::Rgba;
use crate::model::params::EditParams;
use crate::render::geometry;
use crate::render::offscreen;
use crate::render::program::{DrawOptions, upload_texture};

/// Output frame rate (the export sheet: "H.264 MP4 · 30 fps").
pub const FPS: i32 = 30;

/// "Keep the source frame rate" (the export sheets' choice; Settings::video_keep_fps).
pub static KEEP_SOURCE_FPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The output frame rate: 30, or with `keep` what the fastest clip shows per second at its speed
/// (a 60 fps clip stays 60, at half speed 30; faster than normal never needs more than the source
/// has), from 24 up to 60. Below 24 the usual 30 is kept.
pub fn out_fps(clips: &[(f64, f64)], keep: bool) -> i32 {
    if !keep {
        return FPS;
    }
    let top = clips.iter().map(|(fps, speed)| fps * speed.min(1.0)).filter(|f| f.is_finite()).fold(0.0, f64::max);
    if top < 23.5 { FPS } else { (top.round() as i32).min(60) }
}
/// Silence between the clips of a reel, in µs (one frame).
pub const GAP_US: i64 = 33_333;
/// The export sheet's choices: 720p, 1080p, 4K (long edge).
pub const RESOLUTIONS: [(&str, u32); 3] = [("720p", 1280), ("1080p", 1920), ("4K", 3840)];
/// Long edge of the library's quick video export (Export in the library's selection menu).
pub const DEFAULT_EDGE: u32 = 1920;

/// H.264 encoders, best first. avenc_mpeg4 (MPEG-4 part 2, still a valid MP4) is only a last resort
/// for systems without any H.264 encoder (some desktop distributions ship without x264).
pub const VIDEO_ENCODERS: [&str; 3] = ["x264enc", "openh264enc", "avenc_mpeg4"];

/// One clip of an export: the file, its edit and its facts.
#[derive(Clone, Debug)]
pub struct Clip {
    pub file: PathBuf,
    pub params: EditParams,
    pub info: VideoInfo,
}

impl Clip {
    /// Probes `file`; Err when it can't be read as a video.
    pub fn open(file: &Path, params: EditParams) -> Result<Clip, String> {
        let info = probe(file).ok_or_else(|| crate::i18n::t("Can't read a frame from this video").to_string())?;
        Ok(Clip { file: file.to_path_buf(), params, info })
    }
    fn span_us(&self) -> (i64, i64) {
        let v = &self.params.video;
        (v.trim_start_ms * 1000, v.end(self.info.duration_ms) * 1000)
    }
    fn out_us(&self) -> i64 {
        let (s, e) = self.span_us();
        ((e - s) as f64 / self.params.video.speed as f64) as i64
    }
}

/// Output size: the first clip's cropped aspect, long edge ≤ `max_edge`, multiples of 16.
pub fn output_size(first: &Clip, max_edge: u32) -> (u32, u32) {
    let (uw, uh) = first.info.upright();
    let (fw, fh) = work_size(uw, uh, max_edge);
    let aspect = geometry::output_aspect(&first.params, fw, fh, false);
    let long = max_edge.min(fw.max(fh)) as f32;
    let (ow, oh) = if aspect >= 1.0 { (long.round() as u32, (long / aspect).round() as u32) } else { ((long * aspect).round() as u32, long.round() as u32) };
    ((ow / 16).max(1) * 16, (oh / 16).max(1) * 16)
}

/// The encoder's bit rate (Android: at least 4 Mbit/s, 0.13 bit per pixel per frame at 30 fps).
pub fn bitrate(ow: u32, oh: u32, fps: i32) -> u32 {
    4_000_000u32.max((ow as f64 * oh as f64 * fps as f64 * 0.13) as u32)
}

/// Renders `clips` into an MP4 at `out`. Returns Ok(false) when the audio had to be left out
/// (speed change, mute with sound elsewhere, or clips with different audio formats).
/// `progress` gets 0..1; setting `cancel` stops it (Err, and no file is left behind).
pub fn export(clips: &[Clip], out: &Path, max_edge: u32, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<bool, String> {
    let r = export_inner(clips, out, max_edge, progress, cancel);
    if r.is_err() {
        let _ = std::fs::remove_file(out);
    }
    r
}

fn export_inner(clips: &[Clip], out: &Path, max_edge: u32, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<bool, String> {
    super::init()?;
    let first = clips.first().ok_or("No clips")?;
    let (ow, oh) = output_size(first, max_edge);

    // With music, the sound is mixed and encoded first (it's short); otherwise the original audio is copied as is.
    let parts: Vec<Part> = clips
        .iter()
        .map(|c| {
            let (s, e) = c.span_us();
            Part { video: c.file.clone(), edit: c.params.video.clone(), start_us: s, end_us: e, out_us: c.out_us() }
        })
        .collect();
    let mixed = if audio_mix::has_music(&parts) {
        match audio_mix::render(&parts, GAP_US, cancel) {
            Ok(m) => Some(m),
            Err(_) if cancel.load(Ordering::Relaxed) => return Err("cancelled".into()),
            Err(_) => None,
        }
    } else {
        None
    };
    let audio = match mixed {
        Some(m) => Some(m),
        None if audio_plan(clips) => copy_audio(clips, cancel).ok(),
        None => None,
    };
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let total_us = clips.iter().map(|c| c.out_us()).sum::<i64>().max(1);

    let rates: Vec<(f64, f64)> = clips.iter().map(|c| (c.info.fps as f64, c.params.video.speed as f64)).collect();
    let fps = out_fps(&rates, KEEP_SOURCE_FPS.load(Ordering::Relaxed));
    let mux = Muxer::new(out, ow, oh, fps, audio.as_ref())?;
    let audio_kept = mux.has_audio;
    let mut offset_us = 0i64;
    let mut last_slot = -1i64;
    for clip in clips {
        let (start_us, end_us) = clip.span_us();
        let speed = clip.params.video.speed as f64;
        let (uw, uh) = clip.info.upright();
        let (cw, ch) = work_size(uw, uh, max_edge);
        let params = Arc::new(clip.params.clone());
        let dec = ClipDecoder::open(clip, cw, ch, start_us, end_us)?;
        while let Some(frame) = dec.next(cancel)? {
            let (pts, img) = frame;
            if pts < start_us || pts > end_us {
                continue;
            }
            let out_pts = offset_us + ((pts - start_us) as f64 / speed) as i64;
            // A frame that lands in the same output slot (1/30 s, or the kept rate's) as the previous one is never shown.
            let slot = out_pts * fps as i64 / 1_000_000;
            if slot <= last_slot {
                continue;
            }
            last_slot = slot;
            let px = render_frame(img, params.clone(), ow, oh)?;
            mux.push_video(px, out_pts)?;
            progress((out_pts as f32 / total_us as f32).clamp(0.0, 0.97));
        }
        offset_us += clip.out_us() + GAP_US;
    }
    mux.finish(cancel)?;
    progress(1.0);
    Ok(audio_kept || clips.iter().all(|c| c.params.video.mute || !c.info.has_audio()))
}

/// One frame through the develop shader into an ow x oh RGBA picture, letterboxed in black when
/// the clip's shape differs from the output (reels).
fn render_frame(img: Rgba, params: Arc<EditParams>, ow: u32, oh: u32) -> Result<Vec<u8>, String> {
    offscreen::run(move |g| {
        let tex = upload_texture(&g.gl, &img);
        let aspect = geometry::output_aspect(&params, img.w, img.h, false);
        let (x, y, w, h) = fit_rect(ow, oh, aspect);
        let px = offscreen::render_to_pixels(g, ow, oh, |g| {
            unsafe {
                g.gl.clear_color(0.0, 0.0, 0.0, 1.0);
                g.gl.clear(glow::COLOR_BUFFER_BIT);
                g.gl.viewport(x, y, w as i32, h as i32);
            }
            g.program.draw(&g.gl, tex, w, h, &params, &DrawOptions { flip_y: true, ..Default::default() }, None, None, None);
        });
        tex.delete(&g.gl);
        px
    })?
}

/// Audio is copied only when it can be done losslessly: normal speed, nothing muted, and (for
/// reels) every clip has the same audio codec, rate and channels.
fn audio_plan(clips: &[Clip]) -> bool {
    if clips.iter().any(|c| c.params.video.mute || c.params.video.speed != 1.0) {
        return false;
    }
    let Some(sigs) = clips.iter().map(|c| c.info.audio.as_ref().map(|a| (a.mime.clone(), a.rate, a.channels))).collect::<Option<Vec<_>>>() else { return false };
    sigs.iter().all(|s| *s == sigs[0])
}

/// The original compressed audio samples of every clip, trimmed and retimed onto the export's
/// timeline (with the gap between clips), without decoding them.
fn copy_audio(clips: &[Clip], cancel: &AtomicBool) -> Result<Encoded, String> {
    let mut caps: Option<gst::Caps> = None;
    let mut samples = Vec::new();
    let mut a_offset = 0i64;
    for clip in clips {
        let (start_us, end_us) = clip.span_us();
        let pipeline = gst::Pipeline::new();
        let src = gst::ElementFactory::make("filesrc").property("location", clip.file.to_string_lossy().as_ref()).build().map_err(|e| e.to_string())?;
        let parse = make("parsebin")?;
        let sink = gst_app::AppSink::builder().sync(false).max_buffers(64).build();
        pipeline.add_many([&src, &parse, sink.upcast_ref()]).map_err(|e| e.to_string())?;
        src.link(&parse).map_err(|e| e.to_string())?;
        let s = sink.clone();
        link_dynamic(&pipeline, &parse, |n| n.starts_with("audio/"), move |_| {
            let pad = s.static_pad("sink")?;
            (!pad.is_linked()).then(|| s.clone().upcast())
        });
        let guard = NullOnDrop(pipeline.clone());
        preroll(&pipeline)?;
        pipeline.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT | gst::SeekFlags::SNAP_BEFORE, us(start_us)).map_err(|e| e.to_string())?;
        pipeline.set_state(gst::State::Playing).map_err(|e| e.to_string())?;
        let mut last = std::time::Instant::now();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let Some(sample) = sink.try_pull_sample(super::PULL_TIMEOUT) else {
                if sink.is_eos() {
                    break;
                }
                if let Some(e) = bus_error(&pipeline) {
                    return Err(e);
                }
                if last.elapsed() > super::STALL {
                    return Err("audio copy stalled".into());
                }
                continue;
            };
            last = std::time::Instant::now();
            if caps.is_none() {
                caps = sample.caps_owned();
            }
            let Some(buf) = sample.buffer() else { continue };
            let Some(t) = buf.pts().and_then(|p| sample.segment().and_then(|s| s.downcast_ref::<gst::ClockTime>()).and_then(|s| s.to_stream_time(p))) else {
                continue;
            };
            let t = t.useconds() as i64;
            if t > end_us {
                break;
            }
            if t >= start_us {
                let mut b = buf.copy();
                let m = b.make_mut();
                m.set_pts(us(a_offset + (t - start_us)));
                m.set_dts(gst::ClockTime::NONE);
                samples.push(b);
            }
        }
        drop(guard);
        a_offset += (end_us - start_us) + GAP_US;
    }
    Ok(Encoded { caps: caps.ok_or("no audio")?, samples })
}

struct NullOnDrop(gst::Pipeline);

impl Drop for NullOnDrop {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

/// Decodes one clip's frames in the trim span, upright and scaled to cw x ch.
struct ClipDecoder {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
}

impl ClipDecoder {
    fn open(clip: &Clip, cw: u32, ch: u32, start_us: i64, end_us: i64) -> Result<ClipDecoder, String> {
        let pipeline = gst::Pipeline::new();
        let src = gst::ElementFactory::make("filesrc").property("location", clip.file.to_string_lossy().as_ref()).build().map_err(|e| e.to_string())?;
        let dec = decodebin()?;
        let chain = upright_rgba_chain(clip.info.orientation, cw, ch)?;
        let sink = gst_app::AppSink::builder().sync(false).max_buffers(2).build();
        pipeline.add_many([&src, &dec]).map_err(|e| e.to_string())?;
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        pipeline.add(&sink).map_err(|e| e.to_string())?;
        src.link(&dec).map_err(|e| e.to_string())?;
        let mut all = chain.clone();
        all.push(sink.clone().upcast());
        gst::Element::link_many(&all).map_err(|e| e.to_string())?;
        let first = chain[0].clone();
        link_dynamic(&pipeline, &dec, |n| n.starts_with("video/"), move |_| {
            let pad = first.static_pad("sink")?;
            (!pad.is_linked()).then(|| first.clone())
        });
        let d = ClipDecoder { pipeline, sink };
        preroll(&d.pipeline)?;
        d.pipeline
            .seek(1.0, gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, gst::SeekType::Set, us(start_us), gst::SeekType::Set, us(end_us + 1))
            .map_err(|e| e.to_string())?;
        d.pipeline.set_state(gst::State::Playing).map_err(|e| e.to_string())?;
        Ok(d)
    }

    /// The next frame (source µs, picture), None at the end of the span.
    fn next(&self, cancel: &AtomicBool) -> Result<Option<(i64, Rgba)>, String> {
        let start = std::time::Instant::now();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let Some(sample) = self.sink.try_pull_sample(super::PULL_TIMEOUT) else {
                if self.sink.is_eos() {
                    return Ok(None);
                }
                if let Some(e) = bus_error(&self.pipeline) {
                    return Err(e);
                }
                if start.elapsed() > super::STALL {
                    return Err(crate::i18n::t("The video couldn't be read any further").into());
                }
                continue;
            };
            let Some(pts) = sample.buffer().and_then(|b| b.pts()) else { continue };
            let t = sample.segment().and_then(|s| s.downcast_ref::<gst::ClockTime>()).and_then(|s| s.to_stream_time(pts)).unwrap_or(pts);
            let Some(img) = sample_to_rgba(&sample) else { continue };
            return Ok(Some((t.useconds() as i64, img)));
        }
    }
}

impl Drop for ClipDecoder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// appsrc (RGBA) ! videorate (30 fps) ! videoconvertscale ! H.264 ! mp4mux ! file, plus the
/// audio track pushed whole from an appsrc.
struct Muxer {
    pipeline: gst::Pipeline,
    vsrc: gst_app::AppSrc,
    has_audio: bool,
}

impl Muxer {
    fn new(out: &Path, ow: u32, oh: u32, fps: i32, audio: Option<&Encoded>) -> Result<Muxer, String> {
        let pipeline = gst::Pipeline::new();
        let vcaps = gst::Caps::builder("video/x-raw")
            .field("format", "RGBA")
            .field("width", ow as i32)
            .field("height", oh as i32)
            .field("framerate", gst::Fraction::new(0, 1))
            .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
            .build();
        let frame_bytes = ow as u64 * oh as u64 * 4;
        let vsrc = gst_app::AppSrc::builder().caps(&vcaps).format(gst::Format::Time).block(true).max_bytes(frame_bytes * 3).build();
        let rate = make("videorate")?;
        let rate_caps = gst::ElementFactory::make("capsfilter").property("caps", gst::Caps::builder("video/x-raw").field("framerate", gst::Fraction::new(fps, 1)).build()).build().map_err(|e| e.to_string())?;
        let conv = super::make_first(&["videoconvertscale", "videoconvert"])?;
        let yuv = gst::ElementFactory::make("capsfilter").property("caps", gst::Caps::builder("video/x-raw").field("format", "I420").build()).build().map_err(|e| e.to_string())?;
        let (enc, h264) = video_encoder(ow, oh, fps)?;
        let queue = make("queue")?;
        let mux = make("mp4mux")?;
        let file = gst::ElementFactory::make("filesink").property("location", out.to_string_lossy().as_ref()).build().map_err(|e| e.to_string())?;
        let mut chain: Vec<gst::Element> = vec![vsrc.clone().upcast(), rate, rate_caps, conv, yuv, enc];
        if h264 && has_element("h264parse") {
            chain.push(make("h264parse")?);
        }
        chain.push(queue);
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        pipeline.add_many([&mux, &file]).map_err(|e| e.to_string())?;
        gst::Element::link_many(&chain).map_err(|e| e.to_string())?;
        chain.last().unwrap().link(&mux).map_err(|e| e.to_string())?;
        mux.link(&file).map_err(|e| e.to_string())?;

        let mut has_audio = false;
        if let Some(a) = audio.filter(|a| !a.samples.is_empty()) {
            let asrc = gst_app::AppSrc::builder().caps(&a.caps).format(gst::Format::Time).max_bytes(0).block(false).build();
            let aq = make("queue")?;
            pipeline.add_many([asrc.upcast_ref(), &aq]).map_err(|e| e.to_string())?;
            let linked = asrc.link(&aq).is_ok() && aq.link(&mux).is_ok();
            if linked {
                for b in &a.samples {
                    asrc.push_buffer(b.clone()).map_err(|e| format!("{e:?}"))?;
                }
                let _ = asrc.end_of_stream();
                has_audio = true;
            } else {
                // An audio codec mp4mux can't take: the video goes out without it.
                let _ = pipeline.remove_many([asrc.upcast_ref(), &aq]);
            }
        }
        pipeline.set_state(gst::State::Playing).map_err(|_| bus_error(&pipeline).unwrap_or_else(|| crate::i18n::t("Can't start the video encoder").into()))?;
        Ok(Muxer { pipeline, vsrc, has_audio })
    }

    fn push_video(&self, px: Vec<u8>, pts_us: i64) -> Result<(), String> {
        let mut buf = gst::Buffer::from_mut_slice(px);
        buf.get_mut().unwrap().set_pts(us(pts_us));
        self.vsrc.push_buffer(buf).map_err(|_| bus_error(&self.pipeline).unwrap_or_else(|| crate::i18n::t("The video encoder stopped").into()))?;
        Ok(())
    }

    fn finish(self, cancel: &AtomicBool) -> Result<(), String> {
        let _ = self.vsrc.end_of_stream();
        let bus = self.pipeline.bus().unwrap();
        let t0 = std::time::Instant::now();
        let r = loop {
            if t0.elapsed() > super::STALL * 3 {
                break Err(crate::i18n::t("The video encoder didn't finish").to_string());
            }
            if cancel.load(Ordering::Relaxed) {
                break Err("cancelled".to_string());
            }
            let Some(msg) = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(200), &[gst::MessageType::Eos, gst::MessageType::Error]) else { continue };
            match msg.view() {
                gst::MessageView::Eos(_) => break Ok(()),
                gst::MessageView::Error(e) => break Err(super::error_text(&e.error())),
                _ => {}
            }
        };
        let _ = self.pipeline.set_state(gst::State::Null);
        r
    }
}

impl Drop for Muxer {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// The first available encoder, set up for Android's bit rate and a key frame every second.
/// Returns it and whether it makes H.264.
fn video_encoder(ow: u32, oh: u32, fps: i32) -> Result<(gst::Element, bool), String> {
    let br = bitrate(ow, oh, fps);
    let name = VIDEO_ENCODERS.iter().find(|n| has_element(n)).ok_or_else(|| crate::needs::package(crate::i18n::t("Saving a video"), "gst-plugins-ugly"))?;
    let enc = make(name)?;
    match *name {
        "x264enc" => {
            set_opt(&enc, "bitrate", &(br / 1000).to_string());
            set_opt(&enc, "speed-preset", "veryfast");
            set_opt(&enc, "key-int-max", &fps.to_string());
        }
        "openh264enc" => {
            set_opt(&enc, "rate-control", "bitrate");
            set_opt(&enc, "bitrate", &br.to_string());
            set_opt(&enc, "gop-size", &fps.to_string());
        }
        _ => {
            set_opt(&enc, "bitrate", &br.to_string());
            set_opt(&enc, "gop-size", &fps.to_string());
        }
    }
    Ok((enc, *name != "avenc_mpeg4"))
}

/// A gallery / share file name: `Lumen_video_<yyyyMMdd_HHmmss>_<n>.mp4` or `Lumen_reel_…`.
pub fn output_name(reel: bool, n: usize) -> String {
    let stamp = gst::glib::DateTime::now_local().ok().and_then(|d| d.format("%Y%m%d_%H%M%S").ok()).map(|s| s.to_string()).unwrap_or_default();
    format!("Lumen_{}_{stamp}_{n}.mp4", if reel { "reel" } else { "video" })
}

#[cfg(test)]
mod tests {
    use super::super::testclip;
    use super::*;
    use crate::model::params::{CropRect, Param};

    #[test]
    fn sizes() {
        let mut p = EditParams::default();
        let info = VideoInfo { duration_ms: 1000, width: 1920, height: 1080, orientation: Default::default(), fps: 30.0, taken_at_ms: None, audio: None };
        let c = Clip { file: "x".into(), params: p.clone(), info: info.clone() };
        assert_eq!(output_size(&c, 1280), (1280, 720));
        p.crop = CropRect { l: 0.0, t: 0.0, r: 0.5, b: 1.0 };
        let c = Clip { file: "x".into(), params: p, info };
        // Android's rule: the cropped 960 x 1080 shape at the work size's long edge (1280), to multiples of 16.
        assert_eq!(output_size(&c, 1280), (1136, 1280));
        assert_eq!(bitrate(1280, 720, 30), 4_000_000);
        assert_eq!(bitrate(3840, 2160, 30), 32_348_160);
        assert_eq!(bitrate(1920, 1080, 60), 16_174_080);
    }

    /// The frame rate of the output file for the export sheets' two choices.
    #[test]
    fn frame_rate_choice() {
        // The usual 30, whatever the clips are.
        assert_eq!(out_fps(&[(60.0, 1.0), (24.0, 1.0)], false), 30);
        // Kept: the camera's 59.94 is 60, film stays 24 or 25, a reel takes its fastest clip.
        assert_eq!(out_fps(&[(59.94, 1.0)], true), 60);
        assert_eq!(out_fps(&[(23.976, 1.0)], true), 24);
        assert_eq!(out_fps(&[(25.0, 1.0)], true), 25);
        assert_eq!(out_fps(&[(25.0, 1.0), (50.0, 1.0), (30.0, 1.0)], true), 50);
        // Slow motion shows fewer of the source's frames a second; faster needs no more than it has.
        assert_eq!(out_fps(&[(60.0, 0.5)], true), 30);
        assert_eq!(out_fps(&[(30.0, 2.0)], true), 30);
        // Never above 60; a rate that is unknown or very low gives the usual 30.
        assert_eq!(out_fps(&[(240.0, 1.0)], true), 60);
        assert_eq!(out_fps(&[(0.0, 1.0)], true), 30);
        assert_eq!(out_fps(&[(f64::NAN, 1.0)], true), 30);
        assert_eq!(out_fps(&[(30.0, 0.25)], true), 30);
        assert_eq!(out_fps(&[], true), 30);
        assert!(output_name(true, 1).starts_with("Lumen_reel_"));
    }

    #[test]
    fn exports_trimmed_with_exposure_and_audio_copy() {
        let d = testclip::dir();
        let f = d.join("in.mp4");
        testclip::make_with(&f, 2, 320, 240, true, None, "solid-color foreground-color=0xff505050");
        let mut p = EditParams::default();
        p.set(Param::Exposure, 1.0);
        p.video.trim_start_ms = 500;
        p.video.trim_end_ms = 1500;
        let clip = Clip::open(&f, p).unwrap();
        let out = d.join("out.mp4");
        let last = std::sync::Mutex::new(0f32);
        let t0 = std::time::Instant::now();
        let audio_ok = export(&[clip.clone()], &out, 1280, &|x| *last.lock().unwrap() = x, &AtomicBool::new(false)).expect("export");
        eprintln!("export 1 s 320x240: {:?}", t0.elapsed());
        assert!(audio_ok);
        assert_eq!(*last.lock().unwrap(), 1.0);
        let i = probe(&out).expect("probe out");
        assert_eq!((i.width, i.height), (320, 240));
        assert!((i.duration_ms - 1000).abs() <= 120, "{}", i.duration_ms);
        assert!(i.has_audio());
        // Exposure +1: the grey comes out about a stop brighter (78 → ~104 in sRGB).
        let src = super::super::frames::frame_at(&f, 1000, 320).unwrap();
        let dst = super::super::frames::frame_at(&out, 500, 320).unwrap();
        let (a, b) = (src.get(160, 120), dst.get(160, 120));
        assert!(b[1] as i32 > a[1] as i32 + 18, "{a:?} {b:?}");

        // 2x speed without music: half as long, sound left out.
        let mut c2 = clip.clone();
        c2.params.video.speed = 2.0;
        let out2 = d.join("fast.mp4");
        let audio_ok = export(&[c2], &out2, 1280, &|_| {}, &AtomicBool::new(false)).expect("export");
        assert!(!audio_ok);
        let i = probe(&out2).unwrap();
        assert!((i.duration_ms - 500).abs() <= 120, "{}", i.duration_ms);
        assert!(!i.has_audio());

        // Cancelled: error and no file.
        let out3 = d.join("cancel.mp4");
        assert!(export(&[clip], &out3, 1280, &|_| {}, &AtomicBool::new(true)).is_err());
        assert!(!out3.exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn exports_with_music() {
        let d = testclip::dir();
        let f = d.join("in.mp4");
        testclip::make(&f, 1, 160, 120, false, None);
        let id = "89abcdef";
        testclip::make_music(&super::super::music_file(&f, id), 3);
        let mut p = EditParams::default();
        p.video.music_id = Some(id.into());
        p.video.speed = 0.5;
        let clip = Clip::open(&f, p).unwrap();
        let out = d.join("out.mp4");
        let audio_ok = export(&[clip], &out, 1280, &|_| {}, &AtomicBool::new(false)).expect("export");
        assert!(audio_ok);
        let i = probe(&out).unwrap();
        assert_eq!((i.width, i.height), (160, 112));
        assert!((i.duration_ms - 2000).abs() <= 150, "{}", i.duration_ms);
        let a = i.audio.expect("music track");
        assert_eq!((a.rate, a.channels), (48000, 2));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn exports_mpeg4_with_mp3_audio() {
        if !has_element("lamemp3enc") {
            return;
        }
        let d = testclip::dir();
        let f = d.join("in.mp4");
        testclip::run(&format!(
            "videotestsrc num-buffers=60 ! video/x-raw,width=640,height=360,framerate=30/1 ! videoconvert ! avenc_mpeg4 ! queue ! mp4mux name=m ! filesink location=\"{}\" \
             audiotestsrc num-buffers=94 samplesperbuffer=1024 ! audio/x-raw,rate=48000,channels=2 ! audioconvert ! lamemp3enc ! queue ! m.",
            f.display()
        ));
        let clip = Clip::open(&f, EditParams::default()).unwrap();
        let out = d.join("out.mp4");
        assert!(export(&[clip], &out, 1920, &|_| {}, &AtomicBool::new(false)).expect("export"));
        let i = probe(&out).unwrap();
        assert_eq!((i.width, i.height), (640, 352));
        assert_eq!(i.audio.expect("mp3 copied").mime, "audio/mpeg");
        let _ = std::fs::remove_dir_all(d);
    }

    /// Speed check on real hardware: `cargo test export_speed_1080p -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn export_speed_1080p() {
        let d = testclip::dir();
        let f = d.join("in.mp4");
        testclip::make(&f, 5, 1920, 1080, true, None);
        let mut p = EditParams::default();
        p.set(Param::Exposure, 0.5);
        p.set(Param::Contrast, 20.0);
        let clip = Clip::open(&f, p).unwrap();
        let out = d.join("out.mp4");
        let t0 = std::time::Instant::now();
        export(&[clip], &out, 1920, &|_| {}, &AtomicBool::new(false)).expect("export");
        let el = t0.elapsed();
        let i = probe(&out).unwrap();
        eprintln!("1080p export of 5 s ({}x{}, {} ms): {el:?} = {:.1} fps", i.width, i.height, i.duration_ms, 150.0 / el.as_secs_f64());
        let _ = std::fs::remove_dir_all(d);
    }
}
