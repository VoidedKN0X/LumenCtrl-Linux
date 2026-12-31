// SPDX-License-Identifier: GPL-3.0-only
//! Films the phone's hardware (V4L2) video decoder can't jump in are decoded in software (the same file in every
//! app that shows or cuts films). Seen on the Fairphone 6 (iris) with GStreamer 1.28.9; two faults:
//!
//! - [jump_hangs]: GStreamer flushes a V4L2 decoder with its buffer pool locked. A picture whose memory isn't the size
//!   the pool asked for is thrown away during that, which asks for the same lock again: the jump never comes back.
//!   Memory comes in whole pages, so it happens when the driver's picture isn't a whole number of them.
//! - [jump_fails]: the driver gives an error ("Resource busy") at the first picture after a jump, or none comes (VP9).
//!
//! AV1, VP8, MPEG-4 and MPEG-2 films aren't given to the hardware on that phone. The sizes seen are in the test
//! `the_sizes_as_seen`. When a newer GStreamer or driver no longer has the faults, [jump_hangs] and [jump_fails] can go.
//!
//! Use: [watch] on every playbin, decodebin or pipeline around them before it starts, and [seek] for every jump in a
//! film. `decodebin3` and `playbin3` don't let anybody choose the decoder: take `decodebin` and `playbin`.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gst::glib;
use gst::prelude::*;

/// Films of these sizes went wrong in hardware all the same: software for them until the app starts again.
static WENT_WRONG: Mutex<Vec<(i32, i32)>> = Mutex::new(Vec::new());

/// How long a jump itself may take (it takes well under a second, also in a 4K film), and the first picture after it.
const PATIENCE: Duration = Duration::from_secs(3);
const PICTURE: gst::ClockTime = gst::ClockTime::from_seconds(8);

/// The jump never came back, or no picture came after it. The pipeline can't be stopped any more either: [let_go] of
/// it and open the film again, which is then decoded in software.
#[derive(Debug, PartialEq)]
pub struct Hangs;

/// Whether the hardware decoder hangs at a jump in a film of this size. The driver rounds a line up to 128 bytes and
/// the height to 32 lines. One and a half bytes a pixel (8 bit) is then a whole number of 4096-byte pages, unless both
/// counts are odd: 640 x 352, 640 x 480, 854 x 480 and 1920 x 800 hang; 640 x 360, 1280 x 720, 1920 x 1080 and
/// 3840 x 2160 don't. With 10 bit it always is one.
pub fn jump_hangs(width: i32, height: i32, ten_bit: bool) -> bool {
    !ten_bit && width.max(1).unsigned_abs().div_ceil(128) % 2 == 1 && height.max(1).unsigned_abs().div_ceil(32) % 2 == 1
}

/// Whether no picture comes from the hardware decoder after a jump in a film with these caps:
/// - any VP9 film (seen from 640 x 360 to 3840 x 2160);
/// - an HEVC film (8 and 10 bit) bigger than Full HD with a side that isn't a multiple of 32. 3840 x 2160, 2160 x 3840,
///   4096 x 2160, 3840 x 1680 and 2704 x 1520 fail; 3840 x 1600, 3840 x 1632, 3840 x 2048 and 2560 x 1440 don't, and
///   neither do 1920 x 1080 and less;
/// - an H.264 film of the baseline or constrained baseline profile that says level 3, of any size (seen from 176 x 144 to
///   1280 x 720). It is what many small films from the web and from chats are. The same films with another level (1 to
///   2.2, 3.1 to 5.1) don't fail, and neither do main and high with level 3.
pub fn jump_fails(film: &gst::StructureRef, width: i32, height: i32) -> bool {
    let is = |field: &str, what: &[&str]| film.get::<&str>(field).is_ok_and(|v| what.contains(&v));
    let big = i64::from(width) * i64::from(height) > 1920 * 1088 || width.max(height) > 1920;
    match film.name().as_str() {
        "video/x-vp9" => true,
        "video/x-h265" => big && (width % 32 != 0 || height % 32 != 0),
        "video/x-h264" => is("level", &["3"]) && is("profile", &["baseline", "constrained-baseline"]),
        _ => false,
    }
}

/// Keeps `factory` away from a film with these caps? A size that isn't known is taken as one that hangs.
fn skip(factory: &str, caps: &gst::CapsRef) -> bool {
    if !factory.starts_with("v4l2") {
        return false;
    }
    let Some(s) = caps.structure(0).filter(|s| s.name().starts_with("video/")) else { return false };
    let (Ok(w), Ok(h)) = (s.get::<i32>("width"), s.get::<i32>("height")) else { return true };
    let deep = s.get::<u32>("bit-depth-luma").is_ok_and(|b| b > 8) || s.get::<&str>("profile").is_ok_and(|p| p.contains("10"));
    let wrong = WENT_WRONG.lock().unwrap_or_else(|e| e.into_inner()).contains(&(w, h));
    wrong || jump_hangs(w, h, deep) || jump_fails(s, w, h)
}

fn is_hardware(el: &gst::Element) -> bool {
    el.factory().is_some_and(|f| f.name().starts_with("v4l2") && f.has_type(gst::ElementFactoryType::DECODER))
}

/// The size of the film the hardware decodes in `el`, if it does.
fn in_hardware(el: &gst::Element) -> Option<(i32, i32)> {
    let all = el.downcast_ref::<gst::Bin>()?.iterate_recurse().into_iter().filter_map(Result::ok);
    let caps = all.filter(is_hardware).find_map(|e| e.static_pad("sink")?.current_caps())?;
    let s = caps.structure(0)?;
    Some((s.get("width").ok()?, s.get("height").ok()?))
}

/// `el` (playbin, decodebin or a pipeline with one in it) takes no hardware decoder for a film it would hang on, and
/// with `software` for none: for a single small picture, and for a film the hardware didn't open (it has room for a
/// few at a time only, seen with three 4K films).
pub fn watch(el: &gst::Element, software: bool) {
    choose(el, software);
    let playbin = el.factory().is_some_and(|f| f.name().starts_with("playbin"));
    if let Some(bin) = el.downcast_ref::<gst::Bin>() {
        bin.connect_deep_element_added(move |_, _, el| {
            choose(el, software);
            if !playbin && is_hardware(el) && let Some(pad) = el.static_pad("src") {
                plain_memory(&pad);
            }
        });
        // (A pipeline made from a line of text has its decodebin already.)
        for el in bin.iterate_recurse().into_iter().filter_map(Result::ok) {
            choose(&el, software);
        }
    }
}

/// A decodebin by itself shows its pads only when the decoder has chosen, and with nobody there to ask the hardware
/// takes the graphics chip's memory (DMABuf), which videoconvert & co can't read: the film didn't open at all. (Playbin
/// asks its sink itself.)
fn plain_memory(pad: &gst::Pad) {
    pad.add_probe(gst::PadProbeType::QUERY_DOWNSTREAM | gst::PadProbeType::PUSH, |_, info| {
        let Some(gst::PadProbeData::Query(q)) = &mut info.data else { return gst::PadProbeReturn::Ok };
        let gst::QueryViewMut::Caps(c) = q.view_mut() else { return gst::PadProbeReturn::Ok };
        let plain = gst::Caps::new_empty_simple("video/x-raw");
        let plain = c.filter_owned().map_or(plain.clone(), |f| f.intersect_with_mode(&plain, gst::CapsIntersectMode::First));
        c.set_result(&plain);
        gst::PadProbeReturn::Handled
    });
}

fn choose(el: &gst::Element, software: bool) {
    // (Playbin and uridecodebin have the signal too, but only pass on what the decodebin in them asks.)
    if el.factory().is_none_or(|f| f.name() != "decodebin") {
        return;
    }
    el.connect("autoplug-select", false, move |v| {
        let caps = v[2].get::<gst::Caps>().ok()?;
        let factory = v[3].get::<gst::ElementFactory>().ok()?;
        let kind = glib::Type::from_name("GstAutoplugSelectResult")?;
        let no = software && factory.name().starts_with("v4l2") || skip(&factory.name(), &caps);
        let nick = if no { "skip" } else { "try" };
        glib::EnumClass::with_type(kind)?.to_value_by_nick(nick)
    });
}

/// A jump that says so when it hangs or when no picture comes after it. Holds the thread that asks until the picture
/// is there (in hardware) or the jump is made: not for the thread that draws.
pub fn seek(el: &gst::Element, rate: f64, flags: gst::SeekFlags, start: gst::ClockTime, stop: Option<gst::ClockTime>) -> Result<bool, Hangs> {
    let film = in_hardware(el);
    let wrong = Arc::new(AtomicBool::new(false));
    let bus = el.bus().filter(|_| film.is_some());
    let told = bus.as_ref().map(|b| {
        b.enable_sync_message_emission();
        let w = wrong.clone();
        b.connect_sync_message(Some("error"), move |_, _| w.store(true, SeqCst))
    });
    let e = el.clone();
    let kind = if stop.is_some() { gst::SeekType::Set } else { gst::SeekType::None };
    // (On a thread of its own: it would hold this one for ever.)
    let mut there = in_time(PATIENCE, move || e.seek(rate, flags, gst::SeekType::Set, start, kind, stop).is_ok());
    if film.is_some() && there.is_ok() {
        // An error also ends the film, which counts as having come to the picture.
        let came = matches!(el.state(PICTURE).0, Ok(gst::StateChangeSuccess::Success | gst::StateChangeSuccess::NoPreroll));
        if !came || wrong.load(SeqCst) {
            there = Err(Hangs);
        }
    }
    if let (Some(b), Some(id)) = (bus, told) {
        b.disconnect(id);
        b.disable_sync_message_emission();
    }
    if let (Err(_), Some(size)) = (&there, film) {
        WENT_WRONG.lock().unwrap_or_else(|e| e.into_inner()).push(size);
    }
    there
}

fn in_time(patience: Duration, jump: impl FnOnce() -> bool + Send + 'static) -> Result<bool, Hangs> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(jump());
    });
    rx.recv_timeout(patience).map_err(|_| Hangs)
}

/// Stops `el` on a thread of its own: one that hangs would hold this one for ever.
pub fn let_go(el: gst::Element) {
    std::thread::spawn(move || {
        let _ = el.set_state(gst::State::Null);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As seen on the Fairphone 6, 31 Dec 2026, six to fifty jumps each.
    #[test]
    fn the_sizes_as_seen() {
        gst::init().unwrap();
        let film = |kind: &str| gst::Structure::new_empty(kind);
        let (h264, h265, vp9) = (film("video/x-h264"), film("video/x-h265"), film("video/x-vp9"));
        for (w, h) in [(640, 352), (640, 480), (854, 480), (1920, 800), (1920, 1440), (2880, 1620), (2944, 2208), (3200, 1800)] {
            assert!(jump_hangs(w, h, false) && !jump_hangs(w, h, true), "{w}x{h}");
        }
        for (w, h) in [(3840, 2160), (2160, 3840), (4096, 2160), (3840, 1744), (3840, 1680), (2704, 1520)] {
            assert!(jump_fails(&h265, w, h) && !jump_fails(&h264, w, h) && !jump_hangs(w, h, false), "{w}x{h}");
        }
        for (w, h) in [
            (640, 360), (1280, 720), (720, 1280), (1920, 1080), (1080, 1920), (2048, 1152), (2560, 1440), (1440, 2560), (2560, 1600),
            (3072, 1728), (3840, 1600), (3840, 1632), (3840, 1856), (3840, 1920), (3840, 2048), (4096, 1920),
        ] {
            assert!(!jump_hangs(w, h, false) && !jump_fails(&h265, w, h) && jump_fails(&vp9, w, h), "{w}x{h}");
        }
    }

    /// As the parser writes them: H.264 films at sizes that don't hang.
    #[test]
    fn small_baseline_films_go_to_software() {
        gst::init().unwrap();
        let caps = |profile: &str, level: &str, w: i32, h: i32| {
            gst::Caps::builder("video/x-h264").field("profile", profile).field("level", level).field("width", w).field("height", h).build()
        };
        for profile in ["baseline", "constrained-baseline"] {
            for (w, h) in [(176, 144), (320, 240), (480, 272), (640, 360), (360, 640), (720, 480), (1280, 720)] {
                assert!(skip("v4l2h264dec", &caps(profile, "3", w, h)) && !skip("avdec_h264", &caps(profile, "3", w, h)), "{profile} {w}x{h}");
            }
            for (level, w, h) in [("1.3", 320, 240), ("2.1", 480, 272), ("2.2", 640, 360), ("3.1", 640, 360), ("3.1", 1280, 720), ("4", 1920, 1080)] {
                assert!(!skip("v4l2h264dec", &caps(profile, level, w, h)), "{profile} {level} {w}x{h}");
            }
        }
        for profile in ["main", "high"] {
            for (level, w, h) in [("3", 320, 240), ("3", 640, 360), ("3.1", 1280, 720), ("4", 1920, 1080)] {
                assert!(!skip("v4l2h264dec", &caps(profile, level, w, h)), "{profile} {level} {w}x{h}");
            }
        }
    }

    #[test]
    fn only_the_hardware_decoder_is_kept_away() {
        gst::init().unwrap();
        let caps = |w: i32, h: i32, profile: &str| gst::Caps::builder("video/x-h265").field("width", w).field("height", h).field("profile", profile).build();
        assert!(skip("v4l2h265dec", &caps(640, 352, "main")));
        assert!(!skip("v4l2h265dec", &caps(640, 352, "main-10")) && !skip("v4l2h265dec", &caps(1920, 1080, "main")));
        assert!(!skip("avdec_h265", &caps(640, 352, "main")));
        assert!(skip("v4l2h265dec", &caps(3840, 2160, "main-10")) && skip("v4l2h265dec", &caps(3840, 2160, "main")));
        assert!(!skip("v4l2h264dec", &gst::Caps::builder("video/x-h264").field("width", 3840).field("height", 2160).build()));
        WENT_WRONG.lock().unwrap().push((1234, 32));
        assert!(skip("v4l2h265dec", &caps(1234, 32, "main-10")) && !skip("v4l2h265dec", &caps(1236, 32, "main-10")));
        assert!(skip("v4l2h265dec", &gst::Caps::builder("video/x-h265").build()));
        assert!(!skip("v4l2radio", &gst::Caps::builder("audio/x-raw").build()));
    }

    #[test]
    fn a_decodebin_alone_gets_plain_memory() {
        gst::init().unwrap();
        let pad = gst::Pad::new(gst::PadDirection::Src);
        plain_memory(&pad);
        let gpu = "video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=NV12,width=1280";
        let can: gst::Caps = format!("{gpu}; video/x-raw,format=NV12,width=1280").parse().unwrap();
        assert_eq!(pad.peer_query_caps(Some(&can)), "video/x-raw,format=NV12,width=1280".parse::<gst::Caps>().unwrap());
        assert_eq!(pad.peer_query_caps(None), "video/x-raw".parse::<gst::Caps>().unwrap());
    }

    #[test]
    fn a_jump_that_hangs_is_told() {
        assert_eq!(in_time(Duration::from_secs(60), || true), Ok(true));
        assert_eq!(in_time(Duration::from_secs(60), || false), Ok(false));
        let hangs = in_time(Duration::from_millis(50), || loop {
            std::thread::park();
        });
        assert_eq!(hangs, Err(Hangs));
    }

    /// The signal is there and is answered in its own type: the film opens.
    #[test]
    fn a_watched_decodebin_opens_a_film() {
        gst::init().unwrap();
        let Ok(p) = gst::parse::launch("videotestsrc num-buffers=5 ! decodebin ! fakesink") else { return };
        watch(&p, true);
        p.set_state(gst::State::Paused).unwrap();
        assert!(p.state(gst::ClockTime::from_seconds(60)).0.is_ok());
        p.set_state(gst::State::Null).unwrap();
    }

    /// Whoever is watched, the decodebin asks: also when it was in the pipeline before.
    #[test]
    fn every_decodebin_is_asked() {
        gst::init().unwrap();
        gst::Element::register(None, "v4l2standin", gst::Rank::NONE, gst::ElementFactory::make("identity").build().unwrap().type_()).unwrap();
        let film = |w: i32| gst::Caps::builder("video/x-h264").field("width", w).field("height", 352).build();
        let answer = |d: &gst::Element, w: i32| {
            let pad = gst::Pad::new(gst::PadDirection::Src);
            let hw = gst::ElementFactory::find("v4l2standin").unwrap();
            let v = d.emit_by_name_with_values("autoplug-select", &[pad.to_value(), film(w).to_value(), hw.to_value()]).unwrap();
            glib::EnumValue::from_value(&v).unwrap().1.nick().to_string()
        };
        let Ok(d) = gst::ElementFactory::make("decodebin").build() else { return };
        assert_eq!(answer(&d, 640), "try");
        watch(&d, false);
        assert_eq!((answer(&d, 640), answer(&d, 1280)), ("skip".to_string(), "try".to_string()));
        for software in [false, true] {
            let p = gst::parse::launch("fakesrc ! decodebin name=d ! fakesink").unwrap();
            watch(&p, software);
            let d = p.downcast_ref::<gst::Bin>().unwrap().by_name("d").unwrap();
            assert_eq!((answer(&d, 640), answer(&d, 1280)), ("skip".to_string(), if software { "skip" } else { "try" }.to_string()));
            let later = gst::ElementFactory::make("decodebin").build().unwrap();
            p.downcast_ref::<gst::Bin>().unwrap().add(&later).unwrap();
            assert_eq!(answer(&later, 640), "skip");
        }
    }
}
