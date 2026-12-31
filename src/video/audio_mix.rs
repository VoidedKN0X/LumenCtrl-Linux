// SPDX-License-Identifier: GPL-3.0-only
//! The sound of a video export with music (render/AudioMix.kt): for every clip, its own sound
//! (when it's kept: not muted, normal speed) mixed with its music, starting at the clip's start, at
//! the music volume and fading out at the clip's end. Decoded with GStreamer's decoders, mixed here
//! at 48 kHz stereo exactly like Android (same linear resampler, same gains) and encoded once to AAC.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gst::prelude::*;

use super::{bus_error, decodebin, link_dynamic, make, make_first, us};
use crate::model::params::VideoEdit;

pub const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const CHUNK: usize = 2048;
const FADE_OUT_US: i64 = 1_500_000;
const FADE_IN_US: i64 = 20_000;
pub const AAC_BITRATE: u32 = 192_000;

/// AAC encoders, best first (the phone has all three; the PC usually only avenc_aac).
pub const AAC_ENCODERS: [&str; 3] = ["fdkaacenc", "voaacenc", "avenc_aac"];
/// One AAC packet, in frames.
const PACKET: u64 = 1024;

/// How many frames late an encoder's sound comes out (measured; none of them says so, and an MP4 of GStreamer's has
/// no room to tell): up to 43 ms behind the picture.
fn late(encoder: &str) -> u64 {
    match encoder {
        "fdkaacenc" => 2048,
        "voaacenc" => 1600,
        _ => 1024,
    }
}

/// An encoded audio track: its caps for the muxer and its samples (data and timing), in order.
pub struct Encoded {
    pub caps: gst::Caps,
    pub samples: Vec<gst::Buffer>,
    /// False when a clip's own sound couldn't be read: there is silence, or only the music, in its place.
    pub whole: bool,
}

/// One clip of the export: its sound span (source µs) and its music. `out_us` is how long the clip
/// lasts in the export.
#[derive(Clone, Debug)]
pub struct Part {
    pub video: PathBuf,
    pub edit: VideoEdit,
    pub start_us: i64,
    pub end_us: i64,
    pub out_us: i64,
}

fn music_of(p: &Part) -> Option<PathBuf> {
    p.edit.music_id.as_ref().map(|id| super::music_file(&p.video, id)).filter(|f| f.exists())
}

/// Whether any part has music whose file is here.
pub fn has_music(parts: &[Part]) -> bool {
    parts.iter().any(|p| music_of(p).is_some())
}

/// Mixes and encodes all `parts` one after the other, with `gap_us` of silence between them
/// (matching the video timeline). `cancel` is checked between chunks.
pub fn render(parts: &[Part], gap_us: i64, cancel: &AtomicBool) -> Result<Encoded, String> {
    let mut enc = AacEncoder::new()?;
    let mut pcm = vec![0i16; CHUNK * CHANNELS];
    let mut mix = vec![0f32; CHUNK * CHANNELS];
    let mut tmp = vec![0f32; CHUNK * CHANNELS];
    let mut whole = true;
    for (index, part) in parts.iter().enumerate() {
        let total = (part.out_us * RATE as i64 / 1_000_000).max(0);
        let keep_original = !part.edit.mute && part.edit.speed == 1.0;
        let mut original = if keep_original { PcmReader::open(&part.video, part.start_us, part.end_us) } else { None };
        whole &= !keep_original || original.is_some() || !super::probe::has_audio(&part.video);
        let mut music = music_of(part).and_then(|f| PcmReader::open(&f, 0, i64::MAX));
        let vol = part.edit.music_volume;
        let mut done = 0i64;
        while done < total {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let n = (CHUNK as i64).min(total - done) as usize;
            mix[..n * CHANNELS].fill(0.0);
            if let Some(r) = original.as_mut() {
                let got = r.read(&mut tmp, n);
                for i in 0..got * CHANNELS {
                    mix[i] += tmp[i];
                }
            }
            if let Some(r) = music.as_mut() {
                let got = r.read(&mut tmp, n);
                for f in 0..got {
                    let t_us = (done + f as i64) * 1_000_000 / RATE as i64;
                    let g = vol * music_gain(t_us, part.out_us);
                    mix[f * 2] += tmp[f * 2] * g;
                    mix[f * 2 + 1] += tmp[f * 2 + 1] * g;
                }
            }
            for i in 0..n * CHANNELS {
                pcm[i] = (mix[i].clamp(-1.0, 1.0) * 32767.0) as i16;
            }
            enc.feed(&pcm[..n * CHANNELS])?;
            done += n as i64;
        }
        if index + 1 < parts.len() {
            let mut gap = (gap_us * RATE as i64 / 1_000_000) as usize;
            while gap > 0 {
                let n = CHUNK.min(gap);
                pcm[..n * CHANNELS].fill(0);
                enc.feed(&pcm[..n * CHANNELS])?;
                gap -= n;
            }
        }
    }
    // End of stream (Android ends with one silent frame).
    pcm[..CHANNELS].fill(0);
    enc.feed(&pcm[..CHANNELS])?;
    Ok(Encoded { whole, ..enc.finish()? })
}

/// The music's gain at `t_us` into a clip lasting `out_us` (before the volume): a 20 ms fade-in
/// against clicks and a 1.5 s fade-out at the clip's end. Shared with the preview player.
pub fn music_gain(t_us: i64, out_us: i64) -> f32 {
    let fade_in = (t_us as f32 / FADE_IN_US as f32).min(1.0);
    let fade_out = ((out_us - t_us) as f32 / FADE_OUT_US as f32).clamp(0.0, 1.0);
    fade_in * fade_out
}

/// appsrc (S16 48 kHz stereo) ! audioconvert ! AAC encoder ! appsink, collecting the encoded samples.
struct AacEncoder {
    pipeline: gst::Pipeline,
    src: gst_app::AppSrc,
    frames_in: u64,
    /// Packets at the start that hold only the encoder's delay (filled up to whole ones).
    skip: u64,
    out: Arc<Mutex<(Option<gst::Caps>, Vec<gst::Buffer>)>>,
}

impl AacEncoder {
    fn new() -> Result<AacEncoder, String> {
        Self::one_of(&AAC_ENCODERS)
    }

    fn one_of(names: &[&str]) -> Result<AacEncoder, String> {
        super::init()?;
        let pipeline = gst::Pipeline::new();
        let caps = gst::Caps::builder("audio/x-raw").field("format", "S16LE").field("rate", RATE as i32).field("channels", CHANNELS as i32).field("layout", "interleaved").build();
        let src = gst_app::AppSrc::builder().caps(&caps).format(gst::Format::Time).max_bytes(1 << 20).block(true).build();
        let conv = make("audioconvert")?;
        let enc = make_first(names).map_err(|_| crate::needs::package(crate::i18n::t("The sound of a saved video"), "gst-plugins-bad"))?;
        super::set_opt(&enc, "bitrate", &AAC_BITRATE.to_string());
        let late = late(&enc.factory().map(|f| f.name().to_string()).unwrap_or_default());
        let raw = gst::Caps::builder("audio/mpeg").field("mpegversion", 4).field("stream-format", "raw").build();
        let filter = gst::ElementFactory::make("capsfilter").property("caps", &raw).build().map_err(|e| e.to_string())?;
        let sink = gst_app::AppSink::builder().sync(false).build();
        let out: Arc<Mutex<(Option<gst::Caps>, Vec<gst::Buffer>)>> = Arc::default();
        let o = out.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let mut o = o.lock().unwrap();
                    if o.0.is_none() {
                        o.0 = sample.caps_owned();
                    }
                    if let Some(b) = sample.buffer_owned() {
                        o.1.push(b);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        pipeline.add_many([src.upcast_ref(), &conv, &enc, &filter, sink.upcast_ref()]).map_err(|e| e.to_string())?;
        gst::Element::link_many([src.upcast_ref(), &conv, &enc, &filter, sink.upcast_ref()]).map_err(|e| e.to_string())?;
        pipeline.set_state(gst::State::Playing).map_err(|_| bus_error(&pipeline).unwrap_or_else(|| "AAC encoder failed".into()))?;
        let skip = late.div_ceil(PACKET);
        let mut e = AacEncoder { pipeline, src, frames_in: 0, skip, out };
        e.feed(&vec![0; (skip * PACKET - late) as usize * CHANNELS])?;
        Ok(e)
    }

    fn feed(&mut self, pcm: &[i16]) -> Result<(), String> {
        if pcm.is_empty() {
            return Ok(());
        }
        let frames = (pcm.len() / CHANNELS) as u64;
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let mut buf = gst::Buffer::from_mut_slice(bytes);
        {
            let b = buf.get_mut().unwrap();
            b.set_pts(gst::ClockTime::from_nseconds(self.frames_in * 1_000_000_000 / RATE as u64));
            b.set_duration(gst::ClockTime::from_nseconds(frames * 1_000_000_000 / RATE as u64));
        }
        self.frames_in += frames;
        self.src.push_buffer(buf).map_err(|_| bus_error(&self.pipeline).unwrap_or_else(|| "AAC encoder stopped".into()))?;
        Ok(())
    }

    /// The packets with the sound, each at its own time: without the delay at the start, and to the last frame.
    fn finish(mut self) -> Result<Encoded, String> {
        let packets = self.frames_in.div_ceil(PACKET);
        self.feed(&vec![0; (self.skip * PACKET) as usize * CHANNELS])?;
        let _ = self.src.end_of_stream();
        let bus = self.pipeline.bus().unwrap();
        let mut err = None;
        for msg in bus.iter_timed(gst::ClockTime::from_seconds(60)) {
            match msg.view() {
                gst::MessageView::Eos(_) => break,
                gst::MessageView::Error(e) => {
                    err = Some(e.error().to_string());
                    break;
                }
                _ => {}
            }
        }
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Some(e) = err {
            return Err(e);
        }
        let mut o = self.out.lock().unwrap();
        let caps = o.0.take().ok_or("AAC encoder gave no format")?;
        let at = |n: usize| gst::ClockTime::from_nseconds(n as u64 * PACKET * 1_000_000_000 / RATE as u64);
        let own = std::mem::take(&mut o.1).into_iter().skip(self.skip as usize).take(packets as usize);
        let samples = own.enumerate().map(|(n, mut b)| {
            let m = b.make_mut();
            m.set_pts(at(n));
            m.set_dts(gst::ClockTime::NONE);
            b
        });
        Ok(Encoded { caps, samples: samples.collect(), whole: true })
    }
}

/// Decodes an audio file from `start_us` to `end_us` and hands it out as 48 kHz stereo floats
/// (linear resampling; mono is doubled, extra channels dropped), like AudioMix.PcmReader.
pub struct PcmReader {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
    start_us: i64,
    end_us: i64,
    rate: u32,
    /// Decoded source frames not yet used (stereo floats) and the read position in them.
    buf: Vec<f32>,
    buf_frames: usize,
    pos: f64,
    done: bool,
}

impl PcmReader {
    /// None when the file has no audio GStreamer can decode.
    pub fn open(file: &Path, start_us: i64, end_us: i64) -> Option<PcmReader> {
        if !super::probe::has_audio(file) {
            return None;
        }
        let pipeline = gst::Pipeline::new();
        let src = gst::ElementFactory::make("filesrc").property("location", file.to_string_lossy().as_ref()).build().ok()?;
        let dec = decodebin(true).ok()?;
        let conv = make("audioconvert").ok()?;
        let caps = gst::Caps::builder("audio/x-raw").field("format", "F32LE").field("layout", "interleaved").build();
        let sink = gst_app::AppSink::builder().caps(&caps).sync(false).max_buffers(16).build();
        pipeline.add_many([&src, &dec, &conv, sink.upcast_ref()]).ok()?;
        src.link(&dec).ok()?;
        conv.link(&sink).ok()?;
        let c = conv.clone();
        link_dynamic(&pipeline, &dec, |n| n.starts_with("audio/"), move |_| {
            let sink = c.static_pad("sink")?;
            (!sink.is_linked()).then(|| c.clone())
        });
        // Looks between short waits: without a decoder for this sound nothing ever comes, and that is told at once.
        let ready = (|| {
            pipeline.set_state(gst::State::Paused).ok()?;
            for _ in 0..100 {
                match pipeline.state(gst::ClockTime::from_mseconds(200)).0 {
                    Ok(gst::StateChangeSuccess::Async) => {}
                    r => return r.ok(),
                }
                let missing = pipeline.bus()?.pop_filtered(&[gst::MessageType::Element]).is_some_and(|m| m.structure().is_some_and(|s| s.name() == "missing-plugin"));
                if missing && !conv.static_pad("sink")?.is_linked() {
                    return None;
                }
            }
            None
        })();
        if ready.is_none() {
            let _ = pipeline.set_state(gst::State::Null);
            return None;
        }
        let stop = if end_us == i64::MAX { gst::ClockTime::NONE } else { Some(us(end_us)) };
        if start_us > 0 || stop.is_some() {
            pipeline
                .seek(1.0, gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, gst::SeekType::Set, us(start_us), gst::SeekType::Set, stop)
                .ok()?;
        }
        pipeline.set_state(gst::State::Playing).ok()?;
        Some(PcmReader { pipeline, sink, start_us, end_us, rate: RATE, buf: Vec::new(), buf_frames: 0, pos: 0.0, done: false })
    }

    /// Fills `dst` with up to `frames` stereo frames; returns how many (fewer only at the end).
    pub fn read(&mut self, dst: &mut [f32], frames: usize) -> usize {
        let mut n = 0;
        while n < frames {
            let step = self.rate as f64 / RATE as f64;
            let i0 = self.pos as usize;
            if i0 + 1 >= self.buf_frames {
                if !self.decode_more() {
                    // Last frame: hold it, then stop.
                    let j = self.pos as usize;
                    if j < self.buf_frames {
                        dst[n * 2] = self.buf[j * 2];
                        dst[n * 2 + 1] = self.buf[j * 2 + 1];
                        n += 1;
                        self.pos += step;
                        continue;
                    }
                    break;
                }
                continue;
            }
            let t = (self.pos - i0 as f64) as f32;
            dst[n * 2] = self.buf[i0 * 2] * (1.0 - t) + self.buf[i0 * 2 + 2] * t;
            dst[n * 2 + 1] = self.buf[i0 * 2 + 1] * (1.0 - t) + self.buf[i0 * 2 + 3] * t;
            n += 1;
            self.pos += step;
        }
        n
    }

    /// Decodes the next buffer into `buf`; false at the end of the span.
    fn decode_more(&mut self) -> bool {
        // Keep the frame under the read position (needed for interpolation), drop the rest before it.
        let keep = (self.pos as usize).min(self.buf_frames);
        if keep > 0 {
            self.buf.copy_within(keep * 2..self.buf_frames * 2, 0);
            self.buf_frames -= keep;
            self.pos -= keep as f64;
        }
        while !self.done {
            let Some(sample) = self.sink.try_pull_sample(gst::ClockTime::from_seconds(10)) else {
                self.done = true;
                break;
            };
            let Some((rate, channels)) = sample.caps().and_then(|c| c.structure(0)).and_then(|s| Some((s.get::<i32>("rate").ok()?, s.get::<i32>("channels").ok()?))) else {
                continue;
            };
            let Some(buffer) = sample.buffer() else { continue };
            // Source time of this buffer (the decoder's segment says where the seek put it).
            let pts_us = buffer
                .pts()
                .and_then(|p| sample.segment().and_then(|s| s.downcast_ref::<gst::ClockTime>()).and_then(|s| s.to_stream_time(p)))
                .map(|t| t.useconds() as i64)
                .unwrap_or(self.start_us);
            if pts_us > self.end_us {
                self.done = true;
                break;
            }
            self.rate = rate.max(1) as u32;
            let ch = (channels as usize).max(1);
            let Ok(map) = buffer.map_readable() else { continue };
            let fl: Vec<f32> = map.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            let frames = fl.len() / ch;
            // Drop what lies before the span's start.
            let skip = if pts_us < self.start_us { (((self.start_us - pts_us) * self.rate as i64 / 1_000_000) as usize).min(frames) } else { 0 };
            let usable = frames - skip;
            if usable == 0 {
                continue;
            }
            let need = (self.buf_frames + usable) * 2;
            if self.buf.len() < need {
                self.buf.resize((need * 3 / 2).max(4096), 0.0);
            }
            for f in skip..frames {
                let l = fl[f * ch];
                let r = if ch > 1 { fl[f * ch + 1] } else { l };
                self.buf[self.buf_frames * 2] = l;
                self.buf[self.buf_frames * 2 + 1] = r;
                self.buf_frames += 1;
            }
            return true;
        }
        false
    }
}

impl Drop for PcmReader {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::super::testclip;
    use super::*;

    #[test]
    fn gains() {
        assert_eq!(music_gain(0, 5_000_000), 0.0);
        assert_eq!(music_gain(1_000_000, 5_000_000), 1.0);
        assert!((music_gain(4_250_000, 5_000_000) - 0.5).abs() < 1e-6);
        assert_eq!(music_gain(5_000_000, 5_000_000), 0.0);
    }

    #[test]
    fn reads_and_mixes() {
        let d = testclip::dir();
        let m = d.join("song.wav");
        testclip::make_music(&m, 2);
        // 44.1 kHz mono in, 48 kHz stereo out: 0.5 s of it is 24000 frames.
        let mut r = PcmReader::open(&m, 500_000, 1_000_000).expect("reader");
        let mut buf = vec![0f32; 4096 * 2];
        let mut total = 0;
        let mut peak = 0f32;
        loop {
            let n = r.read(&mut buf, 4096);
            for i in 0..n {
                assert_eq!(buf[i * 2], buf[i * 2 + 1]);
                peak = peak.max(buf[i * 2].abs());
            }
            total += n;
            if n < 4096 {
                break;
            }
        }
        assert!((total as i64 - 24000).abs() < 1200, "{total}");
        assert!(peak > 0.3, "{peak}");
        drop(r);

        let v = d.join("clip.mp4");
        testclip::make(&v, 1, 160, 120, true, None);
        let id = "0123abcd";
        std::fs::copy(&m, super::super::music_file(&v, id)).unwrap();
        let edit = VideoEdit { music_id: Some(id.into()), ..Default::default() };
        let parts = vec![Part { video: v.clone(), edit, start_us: 0, end_us: 1_000_000, out_us: 1_000_000 }];
        assert!(has_music(&parts));
        let t0 = std::time::Instant::now();
        let enc = render(&parts, 33_333, &AtomicBool::new(false)).expect("mix");
        eprintln!("mix 1 s: {:?}", t0.elapsed());
        let s = enc.caps.structure(0).unwrap();
        assert_eq!(s.name(), "audio/mpeg");
        assert_eq!(s.get::<i32>("rate").unwrap(), 48000);
        // ~1 s of AAC at 1024 frames per packet.
        assert!((45..=52).contains(&enc.samples.len()), "{}", enc.samples.len());
        let _ = std::fs::remove_dir_all(d);
    }

    /// The sound stays where it was: a click half a second in comes out half a second in, with every encoder.
    #[test]
    fn encoders_keep_the_time() {
        let d = testclip::dir();
        let mut late = vec![];
        for name in AAC_ENCODERS.into_iter().filter(|e| super::super::has_element(e)) {
            let mut enc = AacEncoder::one_of(&[name]).unwrap();
            let mut pcm = vec![0i16; RATE as usize * CHANNELS];
            for (i, s) in pcm[24000 * CHANNELS..24010 * CHANNELS].iter_mut().enumerate() {
                *s = if i % 4 < 2 { 20000 } else { -20000 };
            }
            for c in pcm.chunks(CHUNK * CHANNELS) {
                enc.feed(c).unwrap();
            }
            let e = enc.finish().unwrap();
            let f = d.join(format!("{name}.mp4"));
            let p = gst::parse::launch(&format!("appsrc name=a format=time ! mp4mux ! filesink location=\"{}\"", f.display())).unwrap().downcast::<gst::Pipeline>().unwrap();
            let a = p.by_name("a").unwrap().downcast::<gst_app::AppSrc>().unwrap();
            a.set_caps(Some(&e.caps));
            p.set_state(gst::State::Playing).unwrap();
            for b in e.samples {
                a.push_buffer(b).unwrap();
            }
            a.end_of_stream().unwrap();
            p.bus().unwrap().timed_pop_filtered(gst::ClockTime::from_seconds(20), &[gst::MessageType::Eos]).unwrap();
            p.set_state(gst::State::Null).unwrap();
            let mut r = PcmReader::open(&f, 0, i64::MAX).unwrap();
            let mut buf = vec![0f32; 60000 * 2];
            let n = r.read(&mut buf, 60000);
            let at = (0..n).max_by(|&a, &b| buf[a * 2].abs().total_cmp(&buf[b * 2].abs())).unwrap() as i64;
            eprintln!("{name}: {} samples late", at - 24005);
            late.push((name, at - 24005));
        }
        assert!(late.iter().all(|(_, n)| n.abs() < 48), "{late:?}");
        let _ = std::fs::remove_dir_all(d);
    }
}
