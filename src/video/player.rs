// SPDX-License-Identifier: GPL-3.0-only
//! The video editor's preview player (VideoEditorScreen's MediaPlayer + music MediaPlayer, and
//! VideoGl's VideoRenderer): plays the trimmed span in a loop with the clip's sound (muted or not,
//! at 0.5×/1×/2× with the pitch kept, as Android's PlaybackParams does), the music along with it
//! from the clip's start at its volume, fading out at the clip's end like in the export, and hands
//! every decoded frame (upright RGBA, ≤ 1280 px like VideoRenderer) to a callback on the GTK main
//! thread, where the editor draws it through the develop shader.
//!
//! [`Player`] lives on the GTK main thread; GStreamer is only told things on a thread of its own. Opening, pausing
//! and closing the phone's sound output is part of that, and a sound service that doesn't answer (just restarted, or
//! stuck) holds such a call for as long as it likes: the editor and its Close button may not wait for it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gst::glib;
use gst::prelude::*;

use super::audio_mix::music_gain;
use super::probe::{VideoInfo, probe};
use super::hwseek::{self, let_go};
use super::{has_element, make, ms, sample_to_rgba, upright_rgba_chain, work_size};
use crate::img::Rgba;
use crate::model::params::VideoEdit;

/// The preview grades a ≤ 1280 px copy (VideoRenderer); export uses full size.
pub const PREVIEW_EDGE: u32 = 1280;
/// How often the trim loop and the music are kept in step (Android: 40 ms).
const TICK: Duration = Duration::from_millis(40);

/// How long the first frame may take before the sound output is left out.
const PATIENCE: gst::ClockTime = gst::ClockTime::from_seconds(if cfg!(test) { 2 } else { 8 });

pub struct Player {
    tx: Sender<Do>,
    shared: Arc<Shared>,
    info: VideoInfo,
}

enum Do {
    Edit(Box<VideoEdit>),
    Play,
    Pause,
    Seek(i64),
}

/// What reaches the main thread.
pub enum Say {
    /// The position (ms), every 40 ms while playing.
    At(i64),
    /// The sound service doesn't answer: the video plays without sound.
    NoSound,
}

#[derive(Default)]
struct Shared {
    playing: AtomicBool,
    pos: AtomicI64,
    /// Things asked that aren't done yet: until then the position is what was asked for.
    waiting: AtomicU32,
    /// The player is closed: no more frames.
    closed: AtomicBool,
    error: Mutex<Option<String>>,
}

/// The pipelines, on the player's thread.
struct Inner {
    path: PathBuf,
    info: VideoInfo,
    video: gst::Element,
    music: Option<(String, gst::Element)>,
    audio_sink: Option<&'static str>,
    /// To open the film again: the pictures' size and where they go.
    size: (u32, u32),
    deliver: Deliver,
    edit: VideoEdit,
    playing: bool,
    /// Rate the video pipeline was last seeked with.
    rate: f64,
    shared: Arc<Shared>,
    say: async_channel::Sender<Say>,
}

type Deliver = Arc<dyn Fn(gst::Sample) + Send + Sync>;

impl Player {
    /// Opens `path` for preview; frames (upright, long edge ≤ `max_edge`) go to `on_frame` on the
    /// main thread, and [`Say`] to `on_say`. Starts paused at the beginning; call [`Player::set_edit`] with the edit.
    pub fn new(path: &Path, max_edge: u32, on_frame: impl Fn(Rgba) + 'static, on_say: impl Fn(Say) + 'static) -> Result<Player, String> {
        Self::with_audio_sink(path, max_edge, on_frame, on_say, None)
    }

    /// `audio_sink`: element name for sound output (None = autoaudiosink; tests use fakesink).
    pub(crate) fn with_audio_sink(path: &Path, max_edge: u32, on_frame: impl Fn(Rgba) + 'static, on_say: impl Fn(Say) + 'static, audio_sink: Option<&'static str>) -> Result<Player, String> {
        super::init()?;
        let info = probe(path).ok_or_else(|| crate::i18n::t("Can't read a frame from this video").to_string())?;
        let (uw, uh) = info.upright();
        let (w, h) = work_size(uw, uh, max_edge);

        let slot: Arc<Mutex<Option<Rgba>>> = Arc::default();
        let (tx, rx) = async_channel::bounded::<()>(1);
        let deliver: Deliver = {
            let slot = slot.clone();
            Arc::new(move |sample: gst::Sample| {
                if let Some(img) = sample_to_rgba(&sample) {
                    *slot.lock().unwrap() = Some(img);
                    let _ = tx.try_send(());
                }
            })
        };
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        glib::MainContext::default().spawn_local(async move {
            while rx.recv().await.is_ok() {
                if s.closed.load(SeqCst) {
                    break;
                }
                let f = slot.lock().unwrap().take();
                if let Some(f) = f {
                    on_frame(f);
                }
            }
        });
        let (say, says) = async_channel::bounded::<Say>(4);
        let s = shared.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Ok(m) = says.recv().await {
                if s.closed.load(SeqCst) {
                    break;
                }
                on_say(m);
            }
        });

        let video = pipeline(path, &info, (w, h), &deliver, audio_sink, false)?;
        let (tx, rx) = channel::<Do>();
        let mut inner = Inner { path: path.to_path_buf(), info: info.clone(), video, music: None, audio_sink, size: (w, h), deliver, edit: VideoEdit::default(), playing: false, rate: 1.0, shared: shared.clone(), say };
        std::thread::Builder::new()
            .name("player".into())
            .spawn(move || {
                inner.open();
                inner.follow(&rx);
                inner.close();
            })
            .map_err(|e| e.to_string())?;
        Ok(Player { tx, shared, info })
    }

    fn tell(&self, d: Do) {
        self.shared.waiting.fetch_add(1, SeqCst);
        let _ = self.tx.send(d);
    }

    pub fn info(&self) -> VideoInfo {
        self.info.clone()
    }
    pub fn position_ms(&self) -> i64 {
        self.shared.pos.load(SeqCst)
    }
    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(SeqCst)
    }
    #[cfg(test)]
    /// The last playback error, if any.
    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap().clone()
    }

    /// Applies the clip's edit: trim, mute, speed, music and its volume (live while playing).
    pub fn set_edit(&self, edit: &VideoEdit) {
        self.tell(Do::Edit(Box::new(edit.clone())));
    }

    pub fn play(&self) {
        if !self.shared.playing.swap(true, SeqCst) {
            self.tell(Do::Play);
        }
    }

    pub fn pause(&self) {
        self.shared.playing.store(false, SeqCst);
        self.tell(Do::Pause);
    }

    /// Seeks to `ms` (exact frame), keeping play / pause.
    pub fn seek(&self, ms: i64) {
        self.tell(Do::Seek(ms));
        self.shared.pos.store(ms, SeqCst);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // (The thread sees that nobody asks any more, and closes the pipelines.)
        self.shared.closed.store(true, SeqCst);
    }
}

/// The video's playbin: frames to [deliver], sound to the phone or to [audio_sink], decoded in `software` only or in
/// hardware where that works.
fn pipeline(path: &Path, info: &VideoInfo, (w, h): (u32, u32), deliver: &Deliver, audio_sink: Option<&str>, software: bool) -> Result<gst::Element, String> {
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

    let (d, d2) = (deliver.clone(), deliver.clone());
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                d(s.pull_sample().map_err(|_| gst::FlowError::Eos)?);
                Ok(gst::FlowSuccess::Ok)
            })
            .new_preroll(move |s| {
                d2(s.pull_preroll().map_err(|_| gst::FlowError::Eos)?);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    let video = make_first_playbin()?;
    hwseek::watch(&video, software);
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
    Ok(video)
}

/// Brings [e] to its first frame: an error, or None when none came in time. (Opening the sound output may hold
/// set_state itself, so that too is asked on a thread that nobody waits for longer.)
fn first_frame(e: &gst::Element) -> Option<Result<(), gst::StateChangeError>> {
    let (tx, rx) = channel();
    let e = e.clone();
    std::thread::spawn(move || {
        let _ = tx.send(e.set_state(gst::State::Paused).and_then(|_| e.state(PATIENCE).0));
    });
    rx.recv_timeout(PATIENCE.into()).ok().filter(|r| *r != Ok(gst::StateChangeSuccess::Async)).map(|r| r.map(|_| ()))
}

fn make_first_playbin() -> Result<gst::Element, String> {
    super::make_first(&["playbin", "playbin3"])
}

fn audio_sink_element(name: &str) -> Result<gst::Element, String> {
    #[cfg(test)]
    if name == "hangs" {
        let s = make("fakesink")?;
        s.static_pad("sink").unwrap().add_probe(gst::PadProbeType::BUFFER, |_, _| {
            std::thread::sleep(Duration::from_secs(20));
            gst::PadProbeReturn::Ok
        });
        return Ok(s);
    }
    #[cfg(test)]
    if name == "never opens" {
        let s = make("fakesink")?;
        // (Called inside set_state.)
        unsafe {
            s.static_pad("sink").unwrap().set_activate_function(|_, _| {
                std::thread::sleep(Duration::from_secs(20));
                Ok(())
            });
        }
        return Ok(s);
    }
    let s = make(name)?;
    if s.has_property("sync") {
        s.set_property("sync", true);
    }
    Ok(s)
}

impl Inner {
    /// The first frame. When the hardware doesn't open the film it's software; when the sound output hangs, the video
    /// goes on without it. (An error isn't the sound service: the second one is told.)
    fn open(&mut self) {
        let mut came = first_frame(&self.video);
        if matches!(came, Some(Err(_))) && !self.shared.closed.load(SeqCst) && self.again(self.audio_sink) {
            came = first_frame(&self.video);
        }
        if came.is_none() && !self.shared.closed.load(SeqCst) && self.again(Some("fakesink")) {
            self.audio_sink = Some("fakesink");
            first_frame(&self.video);
            let _ = self.say.try_send(Say::NoSound);
        }
    }

    /// The film in a new pipeline, in software.
    fn again(&mut self, audio_sink: Option<&'static str>) -> bool {
        let Ok(v) = pipeline(&self.path, &self.info, self.size, &self.deliver, audio_sink, true) else { return false };
        v.set_property("mute", self.edit.mute);
        let_go(std::mem::replace(&mut self.video, v));
        true
    }

    /// Does what it's told until the player is gone. Of the same thing asked several times in a row only the last.
    fn follow(&mut self, rx: &Receiver<Do>) {
        loop {
            let first = if self.playing {
                match rx.recv_timeout(TICK) {
                    Ok(d) => Some(d),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match rx.recv() {
                    Ok(d) => Some(d),
                    Err(_) => return,
                }
            };
            let mut next = first;
            while let Some(d) = next {
                next = rx.try_recv().ok();
                if self.shared.closed.load(SeqCst) {
                    return;
                }
                if !matches!((&d, &next), (Do::Seek(_), Some(Do::Seek(_))) | (Do::Edit(_), Some(Do::Edit(_)))) {
                    self.told(d);
                }
                self.shared.waiting.fetch_sub(1, SeqCst);
            }
            self.tick();
        }
    }

    fn told(&mut self, d: Do) {
        match d {
            Do::Edit(e) => self.set_edit(*e),
            Do::Play => self.play(),
            Do::Pause => self.pause(),
            Do::Seek(ms) => {
                self.seek_video(ms);
                if self.playing {
                    self.start_music();
                }
            }
        }
    }

    fn close(&mut self) {
        if let Some((_, m)) = self.music.take() {
            let_go(m);
        }
        let _ = self.video.set_state(gst::State::Null);
    }

    fn set_edit(&mut self, edit: VideoEdit) {
        let old = std::mem::replace(&mut self.edit, edit);
        self.video.set_property("mute", self.edit.mute);
        self.load_music();
        let e = &self.edit;
        if old.trim_start_ms != e.trim_start_ms || old.trim_end_ms != e.trim_end_ms || old.speed != e.speed || old.music_id != e.music_id {
            let (pos, start) = (self.position_ms(), e.trim_start_ms);
            self.seek_video(if pos >= self.trim_end() || pos < start { start } else { pos });
            if self.playing {
                self.start_music();
            }
        }
        self.update_music_volume();
    }

    fn play(&mut self) {
        if self.playing {
            return;
        }
        self.playing = true;
        let pos = self.position_ms();
        self.seek_video(if pos >= self.trim_end() - 100 || pos < self.edit.trim_start_ms { self.edit.trim_start_ms } else { pos });
        let _ = self.video.set_state(gst::State::Playing);
        self.start_music();
    }

    fn pause(&mut self) {
        self.playing = false;
        let _ = self.video.set_state(gst::State::Paused);
        self.tell_position(self.position_ms(), 1);
        if let Some((_, m)) = &self.music {
            let _ = m.set_state(gst::State::Paused);
        }
    }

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
        let jump = |v: &gst::Element| hwseek::seek(v, rate, gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, ms(pos), Some(ms(end)));
        // (The decoder hangs: the film is opened again and goes on there.)
        if jump(&self.video).is_err() && self.again(self.audio_sink) {
            first_frame(&self.video);
            let _ = jump(&self.video);
            if self.playing {
                let _ = self.video.set_state(gst::State::Playing);
            }
        }
        self.rate = rate;
        self.tell_position(pos, 1);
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
            let_go(m);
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

    /// What's asked and not done yet has its own place already. ([`Self::told`] still counts what it's doing.)
    fn tell_position(&self, pos: i64, doing: u32) {
        if self.shared.waiting.load(SeqCst) <= doing {
            self.shared.pos.store(pos, SeqCst);
        }
    }

    fn tick(&mut self) {
        let mut eos = false;
        if let Some(bus) = self.video.bus() {
            while let Some(msg) = bus.pop() {
                match msg.view() {
                    gst::MessageView::Eos(_) => eos = true,
                    gst::MessageView::Error(e) => {
                        *self.shared.error.lock().unwrap() = Some(super::error_text(&e.error()));
                        self.playing = false;
                        self.shared.playing.store(false, SeqCst);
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
        self.tell_position(self.position_ms(), 0);
        let _ = self.say.try_send(Say::At(self.shared.pos.load(SeqCst)));
    }
}

#[cfg(test)]
mod tests {
    use super::super::testclip;
    use super::*;

    /// One test for both: the player's frames arrive on the main thread, which is one and the same for good (GTK's in
    /// the app). Two tests are two threads, and what the first left there would run on the second.
    #[test]
    fn plays() {
        let ctx = glib::MainContext::default();
        let _g = ctx.acquire().unwrap();
        a_turned_film_has_no_black_edges(&ctx);
        plays_trimmed_span_and_delivers_frames(&ctx);
    }

    /// A film the camera held on its side fills the whole picture: no black edges, whatever way it's turned.
    fn a_turned_film_has_no_black_edges(ctx: &glib::MainContext) {
        let d = testclip::dir();
        for (o, size) in [("rotate-90", (120, 160)), ("rotate-270", (120, 160)), ("rotate-180", (160, 120))] {
            let f = d.join(format!("{o}.mp4"));
            testclip::make_with(&f, 1, 320, 240, false, Some(o), "white");
            let got = std::rc::Rc::new(std::cell::RefCell::new(None::<Rgba>));
            let g = got.clone();
            let p = Player::with_audio_sink(&f, 160, move |img| *g.borrow_mut() = Some(img), |_| {}, Some("fakesink")).expect("player");
            let t0 = std::time::Instant::now();
            while got.borrow().is_none() && t0.elapsed() < Duration::from_secs(10) {
                ctx.iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
            let img = got.borrow_mut().take().expect(o);
            assert_eq!((img.w, img.h), size, "{o}");
            for (x, y) in [(2, 2), (img.w - 3, 2), (2, img.h - 3), (img.w - 3, img.h - 3)] {
                assert!(img.get(x, y)[0] > 200, "{o} {x} {y} {:?}", img.get(x, y));
            }
            drop(p);
        }
        let _ = std::fs::remove_dir_all(d);
    }

    fn plays_trimmed_span_and_delivers_frames(ctx: &glib::MainContext) {
        let d = testclip::dir();
        let f = d.join("a.mp4");
        testclip::make(&f, 2, 320, 240, true, None);
        let id = "aaaabbbb";
        testclip::make_music(&super::super::music_file(&f, id), 2);
        use std::cell::RefCell;
        use std::rc::Rc;
        let frames = Rc::new(RefCell::new(Vec::<(u32, u32)>::new()));
        let fr = frames.clone();
        let p = Player::with_audio_sink(&f, 160, move |img| fr.borrow_mut().push((img.w, img.h)), |_| {}, Some("fakesink")).expect("player");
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
        // A sound output that hangs: the video goes on without sound, and closing doesn't wait.
        for sink in ["hangs", "never opens"] {
            let said = Rc::new(std::cell::Cell::new(false));
            let (s2, fr) = (said.clone(), frames.clone());
            frames.borrow_mut().clear();
            let p = Player::with_audio_sink(&f, 160, move |img| fr.borrow_mut().push((img.w, img.h)), move |m| if matches!(m, Say::NoSound) { s2.set(true) }, Some(sink)).expect("player");
            p.set_edit(&edit);
            let t0 = std::time::Instant::now();
            p.play();
            p.pause();
            p.play();
            assert!(t0.elapsed() < Duration::from_millis(100));
            while !(said.get() && p.position_ms() > 1300) && t0.elapsed() < Duration::from_secs(15) {
                ctx.iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(said.get() && !frames.borrow().is_empty() && p.position_ms() > 1300, "{sink}: {} {}", said.get(), p.position_ms());
            let t0 = std::time::Instant::now();
            drop(p);
            assert!(t0.elapsed() < Duration::from_millis(100));
        }
        let _ = std::fs::remove_dir_all(d);
    }
}
