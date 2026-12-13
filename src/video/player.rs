// SPDX-License-Identifier: GPL-3.0-only
//! The video editor's preview player (VideoEditorScreen's MediaPlayer + music MediaPlayer, and
//! VideoGl's VideoRenderer): plays the trimmed span in a loop with the clip's sound (muted or not,
//! at 0.5×/1×/2× with the pitch kept, as Android's PlaybackParams does), the music along with it
//! from the clip's start at its volume, fading out at the clip's end like in the export, and hands
//! every decoded frame (upright RGBA, ≤ 1280 px like VideoRenderer) to a callback on the GTK main
//! thread, where the editor draws it through the develop shader.
//!
//! Lives on the GTK main thread (uses the default main context for its timer and frame delivery).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gst::glib;
use gst::prelude::*;

use super::audio_mix::music_gain;
use super::probe::{VideoInfo, probe};
use super::{has_element, make, ms, sample_to_rgba, upright_rgba_chain, work_size};
use crate::img::Rgba;
use crate::model::params::VideoEdit;

/// The preview grades a ≤ 1280 px copy (VideoRenderer); export uses full size.
pub const PREVIEW_EDGE: u32 = 1280;
/// How often the trim loop and the music are kept in step (Android: 40 ms).
const TICK: Duration = Duration::from_millis(40);

pub struct Player {
    inner: Rc<RefCell<Inner>>,
    tick: Option<glib::SourceId>,
    alive: Rc<Cell<bool>>,
}

struct Inner {
    path: PathBuf,
    info: VideoInfo,
    video: gst::Element,
    music: Option<(String, gst::Element)>,
    audio_sink: Option<&'static str>,
    edit: VideoEdit,
    playing: bool,
    /// Rate the video pipeline was last seeked with.
    rate: f64,
    error: Option<String>,
    on_tick: Option<Box<dyn Fn(i64)>>,
}

impl Player {
    /// Opens `path` for preview; frames (upright, long edge ≤ `max_edge`) go to `on_frame` on the
    /// main thread. Starts paused at the beginning; call [`Player::set_edit`] with the clip's edit.
    pub fn new(path: &Path, max_edge: u32, on_frame: impl Fn(Rgba) + 'static) -> Result<Player, String> {
        Self::with_audio_sink(path, max_edge, on_frame, None)
    }

    /// `audio_sink`: element name for sound output (None = autoaudiosink; tests use fakesink).
    pub(crate) fn with_audio_sink(path: &Path, max_edge: u32, on_frame: impl Fn(Rgba) + 'static, audio_sink: Option<&'static str>) -> Result<Player, String> {
        super::init()?;
        let info = probe(path).ok_or_else(|| crate::i18n::t("Can't read a frame from this video").to_string())?;
        let (uw, uh) = info.upright();
        let (w, h) = work_size(uw, uh, max_edge);

        // Video sink: upright RGBA of the working size into an appsink, latest frame wins.
        let bin = gst::Bin::new();
        let chain = upright_rgba_chain(info.orientation, w, h)?;
        let sink = gst_app::AppSink::builder().sync(true).max_buffers(1).drop(true).enable_last_sample(false).build();
        bin.add_many(&chain).map_err(|e| e.to_string())?;
        bin.add(&sink).map_err(|e| e.to_string())?;
        let mut all = chain.clone();
        all.push(sink.clone().upcast());
        gst::Element::link_many(&all).map_err(|e| e.to_string())?;
        let ghost = gst::GhostPad::with_target(&chain[0].static_pad("sink").unwrap()).map_err(|e| e.to_string())?;
        bin.add_pad(&ghost).map_err(|e| e.to_string())?;

        let slot: Arc<Mutex<Option<Rgba>>> = Arc::default();
        let (tx, rx) = async_channel::bounded::<()>(1);
        let deliver = {
            let slot = slot.clone();
            move |sample: gst::Sample| {
                if let Some(img) = sample_to_rgba(&sample) {
                    *slot.lock().unwrap() = Some(img);
                    let _ = tx.try_send(());
                }
            }
        };
        let d2 = deliver.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    deliver(s.pull_sample().map_err(|_| gst::FlowError::Eos)?);
                    Ok(gst::FlowSuccess::Ok)
                })
                .new_preroll(move |s| {
                    d2(s.pull_preroll().map_err(|_| gst::FlowError::Eos)?);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let alive = Rc::new(Cell::new(true));
        let alive2 = alive.clone();
        glib::MainContext::default().spawn_local(async move {
            while rx.recv().await.is_ok() {
                if !alive2.get() {
                    break;
                }
                let f = slot.lock().unwrap().take();
                if let Some(f) = f {
                    on_frame(f);
                }
            }
        });

        let video = make_first_playbin()?;
        let uri = glib::filename_to_uri(path, None).map_err(|e| e.to_string())?;
        video.set_property("uri", uri.as_str());
        video.set_property("video-sink", &bin);
        if has_element("scaletempo") {
            // Other speeds keep the pitch, like PlaybackParams.setSpeed.
            video.set_property("audio-filter", make("scaletempo")?);
        }
        if let Some(s) = audio_sink {
            video.set_property("audio-sink", audio_sink_element(s)?);
        }
        video.set_state(gst::State::Paused).map_err(|_| "Can't play this video".to_string())?;

        let inner = Rc::new(RefCell::new(Inner {
            path: path.to_path_buf(),
            info,
            video,
            music: None,
            audio_sink,
            edit: VideoEdit::default(),
            playing: false,
            rate: 1.0,
            error: None,
            on_tick: None,
        }));
        let weak: Weak<RefCell<Inner>> = Rc::downgrade(&inner);
        let tick = glib::timeout_add_local(TICK, move || match weak.upgrade() {
            Some(i) => {
                i.borrow_mut().tick();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        Ok(Player { inner, tick: Some(tick), alive })
    }

    pub fn info(&self) -> VideoInfo {
        self.inner.borrow().info.clone()
    }
    pub fn duration_ms(&self) -> i64 {
        self.inner.borrow().info.duration_ms.max(1)
    }
    pub fn position_ms(&self) -> i64 {
        self.inner.borrow().position_ms()
    }
    pub fn is_playing(&self) -> bool {
        self.inner.borrow().playing
    }
    /// The last playback error, if any.
    pub fn error(&self) -> Option<String> {
        self.inner.borrow().error.clone()
    }
    /// Called every 40 ms while playing with the position (ms), for the playhead.
    pub fn set_on_tick(&self, f: impl Fn(i64) + 'static) {
        self.inner.borrow_mut().on_tick = Some(Box::new(f));
    }

    /// Applies the clip's edit: trim, mute, speed, music and its volume (live while playing).
    pub fn set_edit(&self, edit: &VideoEdit) {
        let mut i = self.inner.borrow_mut();
        let old = std::mem::replace(&mut i.edit, edit.clone());
        i.video.set_property("mute", edit.mute);
        i.load_music();
        if old.trim_start_ms != edit.trim_start_ms || old.trim_end_ms != edit.trim_end_ms || old.speed != edit.speed || old.music_id != edit.music_id {
            let pos = i.position_ms();
            let to = if pos >= i.trim_end() || pos < edit.trim_start_ms { edit.trim_start_ms } else { pos };
            i.seek_video(to);
            if i.playing {
                i.start_music();
            }
        }
        i.update_music_volume();
    }

    pub fn play(&self) {
        let mut i = self.inner.borrow_mut();
        if i.playing {
            return;
        }
        i.playing = true;
        let pos = i.position_ms();
        if pos >= i.trim_end() - 100 || pos < i.edit.trim_start_ms {
            let to = i.edit.trim_start_ms;
            i.seek_video(to);
        } else {
            i.seek_video(pos);
        }
        let _ = i.video.set_state(gst::State::Playing);
        i.start_music();
    }

    pub fn pause(&self) {
        let mut i = self.inner.borrow_mut();
        i.playing = false;
        let _ = i.video.set_state(gst::State::Paused);
        if let Some((_, m)) = &i.music {
            let _ = m.set_state(gst::State::Paused);
        }
    }

    /// Seeks to `ms` (exact frame), keeping play / pause.
    pub fn seek(&self, ms: i64) {
        let mut i = self.inner.borrow_mut();
        i.seek_video(ms);
        if i.playing {
            i.start_music();
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.alive.set(false);
        if let Some(t) = self.tick.take() {
            t.remove();
        }
        let i = self.inner.borrow();
        let _ = i.video.set_state(gst::State::Null);
        if let Some((_, m)) = &i.music {
            let _ = m.set_state(gst::State::Null);
        }
    }
}

fn make_first_playbin() -> Result<gst::Element, String> {
    super::make_first(&["playbin", "playbin3"])
}

fn audio_sink_element(name: &str) -> Result<gst::Element, String> {
    let s = make(name)?;
    if s.has_property("sync") {
        s.set_property("sync", true);
    }
    Ok(s)
}

impl Inner {
    fn trim_end(&self) -> i64 {
        self.edit.end(self.info.duration_ms.max(1))
    }

    fn position_ms(&self) -> i64 {
        self.video.query_position::<gst::ClockTime>().map(|t| t.mseconds() as i64).unwrap_or(self.edit.trim_start_ms)
    }

    /// Exact seek to `ms` at the edit's speed, stopping at the trim end.
    fn seek_video(&mut self, ms_pos: i64) {
        let rate = self.edit.speed as f64;
        let end = self.trim_end();
        let pos = ms_pos.clamp(0, (end - 1).max(0));
        let _ = self.video.seek(rate, gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, gst::SeekType::Set, ms(pos), gst::SeekType::Set, ms(end));
        self.rate = rate;
    }

    /// Music position for a video position: it starts with the clip (trim) and plays at normal speed.
    fn music_at_ms(&self, video_ms: i64) -> i64 {
        ((video_ms - self.edit.trim_start_ms).max(0) as f64 / self.edit.speed as f64) as i64
    }

    fn load_music(&mut self) {
        let want = self.edit.music_id.clone().filter(|id| super::music_file(&self.path, id).exists());
        if self.music.as_ref().map(|(id, _)| Some(id)) == Some(want.as_ref()) {
            return;
        }
        if let Some((_, m)) = self.music.take() {
            let _ = m.set_state(gst::State::Null);
        }
        let Some(id) = want else { return };
        let Ok(m) = make_first_playbin() else { return };
        let Ok(uri) = glib::filename_to_uri(super::music_file(&self.path, &id), None) else { return };
        m.set_property("uri", uri.as_str());
        m.set_property_from_str("flags", "audio+soft-volume");
        if let Some(s) = self.audio_sink.and_then(|s| audio_sink_element(s).ok()) {
            m.set_property("audio-sink", s);
        }
        let _ = m.set_state(gst::State::Paused);
        self.music = Some((id, m));
    }

    /// Music follows the video: seek to where the clip is, play when inside the song.
    fn start_music(&mut self) {
        let at = self.music_at_ms(self.position_ms());
        let Some((_, m)) = &self.music else { return };
        let _ = m.state(gst::ClockTime::from_mseconds(500));
        let dur = m.query_duration::<gst::ClockTime>().map(|d| d.mseconds() as i64).unwrap_or(i64::MAX);
        if at < dur {
            let _ = m.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, ms(at));
            let _ = m.set_state(gst::State::Playing);
        } else {
            let _ = m.set_state(gst::State::Paused);
        }
        self.update_music_volume();
    }

    fn update_music_volume(&self) {
        let Some((_, m)) = &self.music else { return };
        let out_us = ((self.trim_end() - self.edit.trim_start_ms) as f64 * 1000.0 / self.edit.speed as f64) as i64;
        let t_us = self.music_at_ms(self.position_ms()) * 1000;
        let g = (self.edit.music_volume * music_gain(t_us, out_us).max(if self.playing { 0.0 } else { 1.0 })) as f64;
        m.set_property("volume", g.clamp(0.0, 1.0));
    }

    fn restart_loop(&mut self) {
        self.seek_video(self.edit.trim_start_ms);
        if let Some((_, m)) = &self.music {
            let _ = m.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, gst::ClockTime::ZERO);
            let _ = m.set_state(gst::State::Playing);
        }
    }

    fn tick(&mut self) {
        let mut eos = false;
        if let Some(bus) = self.video.bus() {
            while let Some(msg) = bus.pop() {
                match msg.view() {
                    gst::MessageView::Eos(_) => eos = true,
                    gst::MessageView::Error(e) => {
                        self.error = Some(e.error().to_string());
                        self.playing = false;
                    }
                    _ => {}
                }
            }
        }
        if let Some((_, m)) = &self.music {
            if let Some(bus) = m.bus() {
                while bus.pop().is_some() {}
            }
        }
        if !self.playing {
            return;
        }
        // Keep playback inside the trim range: loop back to its start.
        let pos = self.position_ms();
        if eos || pos >= self.trim_end() || pos < self.edit.trim_start_ms - 50 {
            self.restart_loop();
        }
        self.update_music_volume();
        if let Some(cb) = &self.on_tick {
            cb(self.position_ms());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testclip;
    use super::*;

    #[test]
    fn plays_trimmed_span_and_delivers_frames() {
        let d = testclip::dir();
        let f = d.join("a.mp4");
        testclip::make(&f, 2, 320, 240, true, None);
        let id = "aaaabbbb";
        testclip::make_music(&super::super::music_file(&f, id), 2);
        let ctx = glib::MainContext::default();
        let _g = ctx.acquire().unwrap();
        let frames = Rc::new(RefCell::new(Vec::<(u32, u32)>::new()));
        let fr = frames.clone();
        let p = Player::with_audio_sink(&f, 160, move |img| fr.borrow_mut().push((img.w, img.h)), Some("fakesink")).expect("player");
        let edit = VideoEdit { trim_start_ms: 1000, speed: 2.0, music_id: Some(id.into()), ..Default::default() };
        p.set_edit(&edit);
        p.play();
        let t0 = std::time::Instant::now();
        let mut max_pos = 0;
        // At 2x the 1 s span takes 0.5 s; wait (at most 3 s on a slow phone) until it got near its end.
        while t0.elapsed() < Duration::from_millis(700) || (max_pos <= 1300 && t0.elapsed() < Duration::from_secs(3)) {
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(5));
            max_pos = max_pos.max(p.position_ms());
        }
        assert!(p.error().is_none(), "{:?}", p.error());
        assert!(!frames.borrow().is_empty());
        assert_eq!(frames.borrow()[0], (160, 120));
        // Never before the trim start, and it got through the span.
        let pos = p.position_ms();
        assert!(pos >= 950, "{pos}");
        assert!(max_pos > 1300, "{max_pos}");
        p.pause();
        assert!(!p.is_playing());
        p.seek(1500);
        let t0 = std::time::Instant::now();
        while t0.elapsed() < Duration::from_millis(200) {
            ctx.iteration(false);
        }
        assert!((p.position_ms() - 1500).abs() < 100, "{}", p.position_ms());
        drop(p);
        let _ = std::fs::remove_dir_all(d);
    }
}
