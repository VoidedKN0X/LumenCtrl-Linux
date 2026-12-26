// SPDX-License-Identifier: GPL-3.0-only
//! VideoExportSheet (resolution, save to the gallery or share) and LumenViewModel.exportVideos:
//! each clip with its own edit through [`crate::video::export`] (or all of them in one reel) on a
//! worker thread with progress and cancel, then into Videos/Lumen or handed to another app.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adw::prelude::*;
use gtk::{gio, glib};

use super::Ed;
use super::controls::{button, chip, mono};
use crate::data::paths;
use crate::i18n::{f, t};
use crate::model::params::EditParams;
use crate::ui::app::App;
use crate::video::export::{Clip, DEFAULT_EDGE, RESOLUTIONS};

/// The export sheet of the open clip.
pub fn sheet(ed: &Ed) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_start(20);
    content.set_margin_end(20);
    content.set_margin_bottom(24);
    content.set_margin_top(8);
    content.append(&mono(t("Resolution")));
    let edge = Rc::new(Cell::new(DEFAULT_EDGE));
    let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let mut buttons: Vec<gtk::Button> = vec![];
    for (label, e) in RESOLUTIONS {
        let edge = edge.clone();
        let c = chip(label, e == DEFAULT_EDGE, None, None, move || edge.set(e));
        buttons.push(c.clone());
        chips.append(&c);
    }
    // One selected at a time.
    for (i, b) in buttons.iter().enumerate() {
        let all = buttons.clone();
        b.connect_clicked(move |_| {
            for (k, o) in all.iter().enumerate() {
                if k == i {
                    o.add_css_class("vid-chip-on");
                } else {
                    o.remove_css_class("vid-chip-on");
                }
            }
        });
    }
    content.append(&chips);
    content.append(&mono(t("Frame rate")));
    content.append(&crate::ui::export_sheet::fps_row(&ed.0.app));
    let note = gtk::Label::new(Some(t("H.264 MP4. Edits, trim and speed are applied; original audio is copied when the speed is normal.")));
    note.set_wrap(true);
    // A narrow natural width, so the sheet's height counts the wrapped lines.
    note.set_max_width_chars(40);
    note.set_natural_wrap_mode(gtk::NaturalWrapMode::Word);
    note.set_xalign(0.0);
    note.add_css_class("dim-label");
    content.append(&note);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.append(&row);
    // Wraps: in German this line alone was wider than the phone and pushed the sheet off the screen.
    content.append(&super::controls::mono_wrap(t("Rendered on this device · nothing is uploaded")));
    // CtrlSheet: short enough to need no scrolling, so the dialog takes the content's height.
    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    hb.set_title_widget(Some(&adw::WindowTitle::new(t("Export video"), "")));
    tv.add_top_bar(&hb);
    tv.set_content(Some(&content));
    let d = adw::Dialog::builder().child(&tv).content_width(480).build();
    d.present(Some(&ed.win()));
    for (share, b) in [(false, button(t("Save to gallery"), Some("folder-download-symbolic"), "accent", || {})), (true, button(t("Share"), Some("send-to-symbolic"), "", || {}))] {
        if !share {
            b.set_hexpand(true);
        }
        let (w, d, edge) = (ed.weak(), d.clone(), edge.clone());
        b.connect_clicked(move |_| {
            d.close();
            if let Some(ed) = w.up() {
                export_open(&ed, edge.get(), share);
            }
        });
        row.append(&b);
    }
}

/// Exports the open clip with its current edit (saved first, as Android does).
fn export_open(ed: &Ed, edge: u32, share: bool) {
    crate::saved::tell(ed.0.app.catalog().save_params(&ed.0.photo, &ed.params()));
    let cancel = Arc::new(AtomicBool::new(false));
    let w = ed.weak();
    let c2 = cancel.clone();
    export_videos(&ed.0.app, vec![ed.0.photo.id.clone()], edge, share, false, cancel, move |text, frac| {
        if let Some(ed) = w.up() {
            ed.set_busy(text, frac, text.map(|_| c2.clone()));
        }
    });
}

/// Exports videos (each with its saved edit) to Videos/Lumen, or shares them; with `reel`, all of
/// them in one MP4, which also joins the library (LumenViewModel.exportVideos). Runs on a worker
/// thread; `progress` gets the busy text and fraction (None when done), on the main thread. (Not
/// the library's own indicator: it covers the whole window, the editor's Cancel button with it.)
/// Setting `cancel` stops the export.
pub fn export_videos(app: &App, ids: Vec<String>, max_edge: u32, share: bool, reel: bool, cancel: Arc<AtomicBool>, progress: impl Fn(Option<&str>, Option<f64>) + 'static) {
    let catalog = app.catalog();
    let (tx, rx) = async_channel::unbounded::<Msg>();
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        let clips: Vec<(PathBuf, EditParams)> = ids
            .iter()
            .map(|id| catalog.photo(id))
            .filter(|p| p.is_video())
            .map(|p| {
                let params = catalog.load_params(&p);
                (p.original, params)
            })
            .collect();
        let r = run_export(&clips, max_edge, share, reel, &c2, &|text, frac| {
            let _ = tx.send_blocking(Msg::Progress(text, frac));
        });
        if let Ok((files, _)) = &r {
            if reel && !share {
                catalog.import(files);
            }
        }
        let _ = tx.send_blocking(Msg::Done(r));
    });
    let app = app.clone();
    glib::spawn_future_local(async move {
        while let Ok(m) = rx.recv().await {
            match m {
                Msg::Progress(text, frac) => {
                    let s = format!("{text} · {}%", (frac * 100.0) as i32);
                    progress(Some(&s), Some(frac as f64));
                }
                Msg::Done(r) => {
                    progress(None, None);
                    match r {
                        Ok((files, audio_dropped)) if !files.is_empty() => {
                            if share {
                                share_files(&app, &files);
                            } else {
                                let mut msg = if reel { t("Reel saved to Videos/Lumen and your library").to_string() } else { f("Saved {x} video(s) to Videos/Lumen", &[("x", &files.len())]) };
                                if audio_dropped {
                                    msg += t(" · audio left out (speed change or mixed formats)");
                                }
                                app.toast(&msg);
                            }
                        }
                        Ok(_) => {}
                        Err(_) if cancel.load(Ordering::Relaxed) => {}
                        Err(e) => app.toast(&f("Video export failed: {x}", &[("x", &e)])),
                    }
                    app.refresh();
                    break;
                }
            }
        }
    });
}

enum Msg {
    Progress(String, f32),
    Done(Result<(Vec<PathBuf>, bool), String>),
}

/// The blocking part of [`export_videos`]: renders each job into the cache, then moves it into
/// the gallery (or keeps it in the share folder). Returns the finished files and whether audio
/// had to be left out anywhere. Nothing is left behind on failure or cancel.
fn run_export(clips: &[(PathBuf, EditParams)], max_edge: u32, share: bool, reel: bool, cancel: &AtomicBool, progress: &dyn Fn(String, f32)) -> Result<(Vec<PathBuf>, bool), String> {
    if clips.is_empty() {
        return Ok((vec![], false));
    }
    let jobs: Vec<Vec<(PathBuf, EditParams)>> = if reel { vec![clips.to_vec()] } else { clips.iter().map(|c| vec![c.clone()]).collect() };
    let out_dir = paths::cache_dir().join(if share { "share" } else { "export" });
    if share {
        // A file handed to the share sheet stays until the next share.
        let _ = std::fs::remove_dir_all(&out_dir);
    }
    std::fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let mut done = vec![];
    let mut audio_dropped = false;
    let n = jobs.len();
    for (j, job) in jobs.iter().enumerate() {
        let label = if reel { t("Rendering reel").to_string() } else { f("Exporting video {x} of {y}", &[("x", &(j + 1)), ("y", &n)]) };
        progress(label.clone(), 0.0);
        let out = out_dir.join(crate::video::export::output_name(reel, j + 1));
        let r = if reel {
            crate::video::reel::make_reel(job, &out, max_edge, &|x| progress(label.clone(), x), cancel)
        } else {
            let clip = Clip::open(&job[0].0, job[0].1.clone())?;
            crate::video::export::export(&[clip], &out, max_edge, &|x| progress(label.clone(), x), cancel)
        };
        let audio_ok = match r {
            Ok(a) => a,
            Err(e) => {
                let _ = std::fs::remove_file(&out);
                for f in &done {
                    if share {
                        let _ = std::fs::remove_file(f);
                    }
                }
                return Err(e);
            }
        };
        if !audio_ok {
            audio_dropped = true;
        }
        if share {
            done.push(out);
        } else {
            done.push(into_gallery(&out)?);
        }
    }
    Ok((done, audio_dropped))
}

/// Moves a finished video to Videos/Lumen; returns where it is now.
pub fn into_gallery(out: &Path) -> Result<PathBuf, String> {
    let dst = unique(&paths::gallery_dir(true), out);
    let moved = std::fs::rename(out, &dst).or_else(|_| std::fs::copy(out, &dst).map(|_| ()));
    let _ = std::fs::remove_file(out);
    if let Err(e) = moved {
        let _ = std::fs::remove_file(&dst);
        return Err(e.to_string());
    }
    Ok(dst)
}

/// `dir/<name of file>`, numbered when it already exists.
fn unique(dir: &Path, file: &Path) -> PathBuf {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Lumen_video.mp4".into());
    let first = dir.join(&name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, "mp4"));
    (2..).map(|i| dir.join(format!("{stem}-{i}.{ext}"))).find(|p| !p.exists()).unwrap()
}

/// Hands the files to another app (Android's share sheet): one file opens the "Open with"
/// chooser; several show their folder.
fn share_files(app: &App, files: &[PathBuf]) {
    let win = app.window().widget().clone();
    let file = gio::File::for_path(&files[0]);
    let launcher = gtk::FileLauncher::new(Some(&file));
    let app2 = app.clone();
    let cb = move |r: Result<(), glib::Error>| {
        if let Err(e) = r {
            if !e.matches(gtk::DialogError::Dismissed) && !e.matches(gtk::DialogError::Cancelled) {
                app2.toast(&e.to_string());
            }
        }
    };
    if files.len() == 1 {
        launcher.set_always_ask(true);
        launcher.launch(Some(&win), None::<&gio::Cancellable>, cb);
    } else {
        launcher.open_containing_folder(Some(&win), None::<&gio::Cancellable>, cb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_into_the_gallery_and_cancels_cleanly() {
        let _g = crate::data::catalog::TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let d = crate::video::testclip::dir();
        unsafe { std::env::set_var("LUMENCTRL_DATA", d.join("data")) };
        let clip = d.join("a.vid");
        crate::video::testclip::make(&clip, 1, 320, 240, true, None);
        let mut p = EditParams::default();
        p.video.trim_start_ms = 200;
        let gallery = d.join("gallery");
        std::fs::create_dir_all(&gallery).unwrap();
        // Share: stays in the share folder.
        let cancel = AtomicBool::new(false);
        let seen = std::cell::RefCell::new(vec![]);
        let (files, dropped) = run_export(&[(clip.clone(), p.clone())], 1280, true, false, &cancel, &|l, x| seen.borrow_mut().push((l, x))).expect("export");
        assert_eq!(files.len(), 1);
        assert!(!dropped);
        assert!(files[0].starts_with(paths::cache_dir().join("share")));
        assert!(std::fs::metadata(&files[0]).unwrap().len() > 1000);
        assert!(seen.borrow().iter().any(|(l, _)| l == "Exporting video 1 of 1"));
        // Cancelled before it starts: an error and no file.
        cancel.store(true, Ordering::Relaxed);
        assert!(run_export(&[(clip.clone(), p)], 1280, false, false, &cancel, &|_, _| {}).is_err());
        let left = std::fs::read_dir(paths::cache_dir().join("export")).map(|r| r.count()).unwrap_or(0);
        assert_eq!(left, 0);
        // Names never overwrite.
        let a = gallery.join("x.mp4");
        std::fs::write(&a, b"1").unwrap();
        assert_eq!(unique(&gallery, &a), gallery.join("x-2.mp4"));
        crate::unhook!("LUMENCTRL_DATA");
        let _ = std::fs::remove_dir_all(d);
    }
}
