// SPDX-License-Identifier: GPL-3.0-only
//! The editing session (the editor half of LumenViewModel.kt): opening a photo (preview picture
//! with its removed objects filled in, Ultra HDR source gain, denoised base, AI masks), live
//! changes and history steps (data::catalog::EditHistory), saving the sidecar after each step,
//! copy / paste of settings, presets and LUTs, the on-device auto tools, heal spots, masks and AI
//! masks, AI Denoise, object removal, versions, export, and closing (pruning side files and
//! refreshing the thumbnail).
//!
//! Heavy work runs on worker threads ([bg]); results come back to the main loop and are dropped
//! when the editor was closed meanwhile.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::glib;
use gtk::prelude::*;

use super::shake::ShakePreview;
use super::{Change, Editor};
use crate::ai::denoiser::{self, Model};
use crate::ai::segmenter;
use crate::data::catalog::{Catalog, EditHistory, Version};
use crate::data::luts::LutInfo;
use crate::edit::{auto_tools, removals};
use crate::i18n::{f, t};
use crate::img::{Gray, Rgba};
use crate::model::params::{AiKind, EditParams, LocalMask, MAX_MASKS, MAX_REMOVALS, MAX_SPOTS, MaskType, Param, Removal, Spot};
use crate::model::presets::UserPreset;
use crate::render::program::SourceGain;
use crate::ui::preview::Histogram;

/// The preview is decoded at up to this long edge: sharp enough for the loupe, light on the GPU.
pub const PREVIEW_DIM: u32 = 2048;
/// A 96³ .cube file is about 25 MB of text; anything bigger isn't a LUT LumenCtrl can use.
const MAX_LUT_BYTES: u64 = 32 * 1024 * 1024;

/// Runs `work` on a worker thread and `done` with its result on the main loop.
pub fn bg<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(work());
    });
    glib::spawn_future_local(async move {
        if let Ok(v) = rx.recv().await {
            done(v);
        }
    });
}

/// The session's data. Read it through `Editor::vm()`; change it through the Editor's methods.
pub struct Vm {
    pub hist: EditHistory,
    pub versions: Vec<Version>,
    /// AI mask images of the open photo, by mask id.
    pub ai_masks: HashMap<String, Gray>,
    /// The open photo's own Ultra HDR gain map (None for SDR photos).
    pub source_gain: Option<SourceGain>,
    /// The picture without removals, and as shown (removals filled in).
    pub base_preview: Option<Arc<Rgba>>,
    pub preview: Option<Arc<Rgba>>,
    pub base_denoised: Option<Arc<Rgba>>,
    pub denoised: Option<Arc<Rgba>>,
    /// The removals `preview` and `denoised` were made with.
    pub applied_removals: Vec<Removal>,
    /// 0..1 while a denoise runs.
    pub denoise_progress: Option<f32>,
    pub denoise_model: Option<Model>,
    denoise_cancel: Arc<AtomicBool>,
    pub removing: bool,
    remove_cancel: Arc<AtomicBool>,
    pub shake: Option<ShakePreview<EditParams>>,
    pub histogram: Option<Histogram>,
    pub luts: Vec<LutInfo>,
    pub busy: Option<String>,
    pub loading: bool,
    atlas_key: Option<(Vec<String>, usize)>,
}

impl Vm {
    pub fn new(p: EditParams) -> Vm {
        Vm {
            hist: EditHistory::new(p),
            versions: vec![],
            ai_masks: HashMap::new(),
            source_gain: None,
            base_preview: None,
            preview: None,
            base_denoised: None,
            denoised: None,
            applied_removals: vec![],
            denoise_progress: None,
            denoise_model: None,
            denoise_cancel: Arc::new(AtomicBool::new(false)),
            removing: false,
            remove_cancel: Arc::new(AtomicBool::new(false)),
            shake: None,
            histogram: None,
            luts: vec![],
            busy: None,
            loading: true,
            atlas_key: None,
        }
    }
    pub fn params(&self) -> &EditParams {
        self.hist.params()
    }
}

struct Loaded {
    ai: HashMap<String, Gray>,
    gain: Option<SourceGain>,
    base: Result<Rgba, String>,
    pic: Option<Rgba>,
    base_dn: Option<Rgba>,
    dn: Option<Rgba>,
}

fn short_id() -> String {
    crate::data::paths::uuid().chars().take(8).collect()
}

impl Editor {
    pub fn vm(&self) -> std::cell::Ref<'_, Vm> {
        self.0.vm.borrow()
    }
    pub fn params(&self) -> EditParams {
        self.0.vm.borrow().params().clone()
    }
    fn catalog(&self) -> Arc<Catalog> {
        self.0.app.catalog()
    }

    // ---------------------------------------------------------------- open

    pub(super) fn load(&self) {
        let cat = self.catalog();
        let photo = self.0.photo.clone();
        let params = cat.load_params(&photo);
        {
            let mut vm = self.0.vm.borrow_mut();
            vm.hist = EditHistory::new(params.clone());
            vm.versions = cat.versions(&photo);
            vm.luts = crate::data::luts::list();
            vm.applied_removals = params.removals.clone();
        }
        self.changed(Change::Full);
        let w = self.downgrade();
        let removals_list = params.removals.clone();
        bg(
            move || {
                let orig = &photo.original;
                let ai = cat.load_ai_masks(&photo);
                let gain = crate::media::ultrahdr::read_source_gain(orig);
                let base_dn = denoiser::load(orig, PREVIEW_DIM);
                let dn = base_dn.as_ref().map(|b| removals::apply(b, orig, &removals_list));
                let base = crate::media::decode::decode(orig, PREVIEW_DIM);
                let pic = base.as_ref().ok().map(|b| removals::apply(b, orig, &removals_list));
                Loaded { ai, gain, base, pic, base_dn, dn }
            },
            move |l| {
                let Some(ed) = w.upgrade() else { return };
                let base = match l.base {
                    Ok(b) => b,
                    Err(e) => {
                        ed.toast(&f("Can't open this photo: {x}", &[("x", &e)]));
                        ed.0.app.window().pop();
                        return;
                    }
                };
                let pic = l.pic.unwrap_or_else(|| base.clone());
                ed.0.preview.set_image(Some(pic.clone()));
                ed.0.preview.set_source_gain(l.gain.clone());
                ed.0.preview.set_denoised(l.dn.clone());
                {
                    let mut vm = ed.0.vm.borrow_mut();
                    vm.ai_masks = l.ai;
                    vm.atlas_key = None;
                    vm.source_gain = l.gain;
                    vm.base_preview = Some(Arc::new(base));
                    vm.preview = Some(Arc::new(pic));
                    vm.base_denoised = l.base_dn.map(Arc::new);
                    vm.denoised = l.dn.map(Arc::new);
                    vm.loading = false;
                }
                ed.changed(Change::Full);
                ed.sync_removals();
            },
        );
    }

    /// Uploads the AI mask atlas when the set or order of AI masks or their images changed.
    pub(super) fn sync_atlas(&self) {
        let (key, atlas) = {
            let vm = self.0.vm.borrow();
            let ids: Vec<String> = vm.params().masks.iter().filter(|m| m.kind == MaskType::Ai).map(|m| m.id.clone()).collect();
            let key = (ids, vm.ai_masks.len());
            if vm.atlas_key.as_ref() == Some(&key) {
                return;
            }
            let atlas = segmenter::build_atlas(&vm.params().masks, &vm.ai_masks);
            (key, atlas)
        };
        self.0.vm.borrow_mut().atlas_key = Some(key);
        self.0.preview.set_ai_atlas(atlas);
    }

    /// After undo, redo or a restored version: rebuilds the picture when the set of removals changed.
    pub(super) fn sync_removals(&self) {
        let (want, base, dn_base) = {
            let vm = self.0.vm.borrow();
            let want = vm.params().removals.clone();
            if want == vm.applied_removals {
                return;
            }
            let Some(base) = vm.base_preview.clone() else { return };
            (want, base, vm.base_denoised.clone())
        };
        self.0.vm.borrow_mut().applied_removals = want.clone();
        let orig = self.0.photo.original.clone();
        let w = self.downgrade();
        let w2 = want.clone();
        bg(
            move || (removals::apply(&base, &orig, &w2), dn_base.as_ref().map(|d| (d.clone(), removals::apply(d, &orig, &w2)))),
            move |(pic, dn)| {
                let Some(ed) = w.upgrade() else { return };
                // Only if nothing changed meanwhile.
                if ed.0.vm.borrow().applied_removals != want {
                    return;
                }
                ed.0.preview.set_image(Some(pic.clone()));
                let mut vm = ed.0.vm.borrow_mut();
                vm.preview = Some(Arc::new(pic));
                if let Some((from, d)) = dn {
                    if vm.base_denoised.as_ref().is_some_and(|b| Arc::ptr_eq(b, &from)) {
                        ed.0.preview.set_denoised(Some(d.clone()));
                        vm.denoised = Some(Arc::new(d));
                    }
                }
                drop(vm);
                ed.changed(Change::Full);
            },
        );
    }

    // ---------------------------------------------------------------- editing & history

    /// A live slider move: re-renders, no history entry until `commit`.
    pub fn set_live(&self, p: Param, v: f32) {
        {
            let mut vm = self.0.vm.borrow_mut();
            let next = vm.params().with(p, v);
            vm.hist.set_live(next, t(p.info().label));
        }
        self.changed(Change::Live);
    }

    /// A live change from an on-image handle (crop, mask, spot) or a panel control.
    pub fn set_live_params(&self, p: EditParams, label: &str) {
        self.0.vm.borrow_mut().hist.set_live(p, label);
        self.changed(Change::Live);
    }

    pub fn commit(&self) {
        let changed = self.0.vm.borrow_mut().hist.commit();
        if changed {
            self.persist();
            self.sync_removals();
        }
        self.changed(Change::Full);
    }

    /// A discrete edit with its own history step.
    pub fn edit(&self, label: &str, transform: impl FnOnce(&EditParams) -> EditParams) {
        let changed = self.0.vm.borrow_mut().hist.edit(label, transform);
        if changed {
            self.persist();
            self.sync_removals();
        }
        self.changed(Change::Full);
    }

    pub fn reset(&self, p: Param) {
        let label = f("Reset {x}", &[("x", &t(p.info().label))]);
        self.edit(&label, |e| e.with(p, p.default()));
    }

    pub fn undo(&self) {
        if self.0.vm.borrow_mut().hist.undo() {
            self.persist();
            self.sync_removals();
            self.changed(Change::Full);
        }
    }

    pub fn redo(&self) {
        if self.0.vm.borrow_mut().hist.redo() {
            self.persist();
            self.sync_removals();
            self.changed(Change::Full);
        }
    }

    /// Steps back until `count` history entries remain.
    pub fn undo_to(&self, count: usize) {
        self.0.vm.borrow_mut().hist.undo_to(count);
        self.persist();
        self.sync_removals();
        self.changed(Change::Full);
    }

    /// Saves the sidecar (a small atomic write: done right away, so steps can't land out of order).
    fn persist(&self) {
        let p = self.params();
        if let Err(e) = self.catalog().save_params(&self.0.photo, &p) {
            eprintln!("lumenctrl: saving the edit: {e}");
        }
    }

    pub fn copy_settings(&self) {
        self.0.app.set_clipboard(Some(self.params()));
        self.toast(t("Settings copied"));
        self.changed(Change::Full);
    }

    pub fn paste_settings(&self) {
        let Some(c) = self.0.app.clipboard() else { return };
        let changed = self.0.vm.borrow_mut().hist.paste(&c);
        if changed {
            self.persist();
            self.sync_removals();
        }
        self.changed(Change::Full);
    }

    // ---------------------------------------------------------------- shake egg

    /// Shows a random look over the current edit, without changing the edit.
    pub fn preview_shake_look(&self) {
        let base = self.params();
        let look = super::shake::random_look(&base);
        self.0.vm.borrow_mut().shake = Some(ShakePreview { base, look });
        self.changed(Change::Full);
    }

    /// Keep: the look becomes one normal edit step (undo takes it back).
    pub fn keep_shake_look(&self, label: &str) {
        let Some(sp) = self.0.vm.borrow_mut().shake.take() else { return };
        if sp.applies_to(&self.params()) {
            self.edit(label, |p| sp.kept(p));
        } else {
            self.changed(Change::Full);
        }
    }

    /// Discard: the preview goes away; the edit was never touched.
    pub fn discard_shake_look(&self) {
        self.0.vm.borrow_mut().shake = None;
        self.changed(Change::Full);
    }

    // ---------------------------------------------------------------- auto tools

    fn picture(&self) -> Option<Arc<Rgba>> {
        self.0.vm.borrow().preview.clone()
    }

    pub fn auto_tone(&self) {
        let Some(img) = self.picture() else { return };
        let w = self.downgrade();
        bg(
            move || auto_tools::auto_tone(&img),
            move |vals| {
                if let Some(ed) = w.upgrade() {
                    ed.edit(t("Auto"), |p| auto_tools::apply_values(p, &vals));
                }
            },
        );
    }

    pub fn pick_white_balance(&self, u: f32, v: f32) {
        let Some(img) = self.picture() else { return };
        let w = self.downgrade();
        bg(
            move || auto_tools::neutral_white_balance(&img, u, v),
            move |(temp, tint)| {
                if let Some(ed) = w.upgrade() {
                    ed.edit(t("White balance"), |p| p.with(Param::Temperature, temp).with(Param::Tint, tint));
                }
            },
        );
    }

    pub fn auto_straighten(&self) {
        let Some(img) = self.picture() else { return };
        let p = self.params();
        let w = self.downgrade();
        bg(
            move || auto_tools::auto_straighten(&img, &p),
            move |angle| {
                let Some(ed) = w.upgrade() else { return };
                match angle {
                    None => ed.toast(t("No clear horizon or verticals found")),
                    Some(a) => ed.edit(t("Auto straighten"), |p| p.with(Param::Straighten, a)),
                }
            },
        );
    }

    // ---------------------------------------------------------------- heal spots

    pub fn add_spot(&self, u: f32, v: f32, radius: f32) {
        let Some(img) = self.picture() else { return };
        if self.params().spots.len() >= MAX_SPOTS {
            self.toast(&Self::limit("Up to {x} spots per photo", MAX_SPOTS));
            return;
        }
        let w = self.downgrade();
        bg(
            move || auto_tools::find_heal_source(&img, u, v, radius),
            move |(sx, sy)| {
                if let Some(ed) = w.upgrade() {
                    ed.edit(t("Heal spot"), |p| {
                        let mut n = p.clone();
                        n.spots.push(Spot { tx: u, ty: v, sx, sy, radius, feather: 0.5, opacity: 1.0, clone: false });
                        n
                    });
                }
            },
        );
    }

    // ---------------------------------------------------------------- masks

    /// Adds a mask of `kind` and returns its index (or the last index when full).
    pub fn add_mask(&self, kind: MaskType) -> i32 {
        let n = self.params().masks.len();
        if n >= MAX_MASKS {
            self.toast(&Self::limit("Up to {x} masks per photo", MAX_MASKS));
            return n as i32 - 1;
        }
        let id = short_id();
        let mk = |kind, x1, y1, x2, y2, feather| LocalMask { id: id.clone(), kind, x1, y1, x2, y2, feather, invert: false, adj: Default::default(), ai: None };
        let m = match kind {
            MaskType::Linear => mk(kind, 0.5, 0.15, 0.5, 0.55, 0.5),
            MaskType::Radial | MaskType::Ai => mk(MaskType::Radial, 0.5, 0.5, 0.25, 0.25, 0.6),
            MaskType::Luma => mk(kind, 0.6, 0.0, 1.0, 0.0, 0.4),
            MaskType::Color => mk(kind, 0.6, 0.0, 0.08, 0.0, 0.5),
        };
        let label = f("Add {x} mask", &[("x", &Self::in_sentence(t(kind.label())))]);
        self.edit(&label, |p| {
            let mut n = p.clone();
            n.masks.push(m);
            n
        });
        self.params().masks.len() as i32 - 1
    }

    /// Offline AI mask: runs the bundled segmentation model on the preview, stores the mask beside
    /// the photo and adds it as a local mask; `on_added` gets its index.
    pub fn add_ai_mask(&self, kind: AiKind, on_added: impl FnOnce(&Editor, i32) + 'static) {
        let Some(img) = self.picture() else { return };
        let p = self.params();
        if p.masks.len() >= MAX_MASKS {
            self.toast(&Self::limit("Up to {x} masks per photo", MAX_MASKS));
            return;
        }
        if p.masks.iter().filter(|m| m.kind == MaskType::Ai).count() >= segmenter::MAX_AI {
            self.toast(&Self::limit("Up to {x} AI masks per photo", segmenter::MAX_AI));
            return;
        }
        let label = Self::in_sentence(t(kind.label()));
        self.set_busy(Some(&f("Finding {x} on device", &[("x", &label)])));
        let cat = self.catalog();
        let photo = self.0.photo.clone();
        let w = self.downgrade();
        bg(
            move || -> Result<(String, Gray), String> {
                let mask = segmenter::segment(&img, kind).map_err(|e| e.to_string())?;
                let id = short_id();
                cat.save_ai_mask(&photo, &id, &mask).map_err(|e| f("AI mask failed: {x}", &[("x", &e)]))?;
                Ok((id, mask))
            },
            move |r| {
                let Some(ed) = w.upgrade() else { return };
                ed.set_busy(None);
                match r {
                    Ok((id, mask)) => {
                        ed.0.vm.borrow_mut().ai_masks.insert(id.clone(), mask);
                        ed.edit(&f("Select {x}", &[("x", &label)]), |p| {
                            let mut n = p.clone();
                            n.masks.push(LocalMask { id, kind: MaskType::Ai, x1: 0.0, y1: 0.0, x2: 0.0, y2: 0.0, feather: 0.3, invert: false, adj: Default::default(), ai: Some(kind) });
                            n
                        });
                        let i = ed.params().masks.len() as i32 - 1;
                        on_added(&ed, i);
                    }
                    Err(e) => ed.toast(&e),
                }
            },
        );
    }

    // ---------------------------------------------------------------- AI Denoise

    /// Runs the bundled denoise model over the photo (up to 4096 px) on device, stores the result
    /// beside the original, and turns AI Denoise on.
    pub fn run_denoise(&self, model: Model) {
        if self.0.vm.borrow().denoise_progress.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut vm = self.0.vm.borrow_mut();
            vm.denoise_progress = Some(0.0);
            vm.denoise_model = Some(model);
            vm.denoise_cancel = cancel.clone();
        }
        self.changed(Change::Full);
        let orig = self.0.photo.original.clone();
        let removals_list = self.params().removals;
        let (ptx, prx) = async_channel::unbounded::<f32>();
        let w = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(p) = prx.recv().await {
                let Some(ed) = w.upgrade() else { return };
                let running = ed.0.vm.borrow().denoise_progress.is_some();
                if running {
                    ed.0.vm.borrow_mut().denoise_progress = Some(p);
                    ed.changed(Change::Full);
                }
            }
        });
        let t0 = std::time::Instant::now();
        let w = self.downgrade();
        bg(
            move || -> Result<Rgba, denoiser::DenoiseError> {
                // Denoise the picture with removed objects already filled in.
                let src = crate::media::decode::decode(&orig, denoiser::MAX_EDGE).map_err(denoiser::DenoiseError::Failed)?;
                let src = removals::apply_owned(src, &orig, &removals_list);
                let out = denoiser::denoise(&src, model, &|p| {
                    let _ = ptx.try_send(p);
                }, &cancel)?;
                drop(src);
                denoiser::save(&orig, &out).map_err(|e| denoiser::DenoiseError::Failed(e.to_string()))?;
                Ok(out.fit(PREVIEW_DIM))
            },
            move |r| {
                if crate::hook!("LUMENCTRL_DO").ok().is_some() {
                    eprintln!("lumenctrl: denoise finished after {:?}", t0.elapsed());
                }
                let Some(ed) = w.upgrade() else { return };
                {
                    let mut vm = ed.0.vm.borrow_mut();
                    vm.denoise_progress = None;
                    vm.denoise_model = None;
                }
                match r {
                    Ok(base) => {
                        let base = Arc::new(base);
                        {
                            let mut vm = ed.0.vm.borrow_mut();
                            vm.base_denoised = Some(base.clone());
                        }
                        let orig = ed.0.photo.original.clone();
                        let removals_now = ed.params().removals;
                        let w = ed.downgrade();
                        bg(
                            move || removals::apply(&base, &orig, &removals_now),
                            move |dn| {
                                let Some(ed) = w.upgrade() else { return };
                                ed.0.preview.set_denoised(Some(dn.clone()));
                                ed.0.vm.borrow_mut().denoised = Some(Arc::new(dn));
                                let amt = ed.params().get(Param::AiDenoise);
                                ed.edit(&f("AI Denoise · {x}", &[("x", &model.label())]), |p| p.with(Param::AiDenoise, if amt > 0.0 { amt } else { 0.8 }));
                                ed.toast(&f("AI Denoise done · {x} s on device", &[("x", &t0.elapsed().as_secs())]));
                            },
                        );
                    }
                    Err(denoiser::DenoiseError::Cancelled) => {}
                    Err(denoiser::DenoiseError::Failed(e)) => ed.toast(&f("AI Denoise failed: {x}", &[("x", &e)])),
                }
                ed.changed(Change::Full);
            },
        );
    }

    pub fn cancel_denoise(&self) {
        self.0.vm.borrow().denoise_cancel.store(true, Ordering::Relaxed);
    }

    /// Removes the denoised base and sets the amount to 0.
    pub fn remove_denoise(&self) {
        {
            let mut vm = self.0.vm.borrow_mut();
            vm.denoised = None;
            vm.base_denoised = None;
        }
        self.0.preview.set_denoised(None);
        self.edit(t("Remove AI Denoise"), |p| p.with(Param::AiDenoise, 0.0));
        let orig = self.0.photo.original.clone();
        std::thread::spawn(move || denoiser::delete(&orig));
    }

    // ---------------------------------------------------------------- object removal

    /// Removes what the strokes (x, y pairs in source uv) brushed over, filling it from the rest of
    /// the photo on the phone. `radius` is the brush radius in picture heights.
    pub fn remove_object(&self, strokes: Vec<Vec<f32>>, radius: f32, on_done: impl FnOnce(&Editor) + 'static) {
        let Some(pic) = self.picture() else { return };
        if self.0.vm.borrow().removing {
            return;
        }
        if self.params().removals.len() >= MAX_REMOVALS {
            self.toast(&f("Up to {x} removals per photo", &[("x", &MAX_REMOVALS)]));
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut vm = self.0.vm.borrow_mut();
            vm.removing = true;
            vm.remove_cancel = cancel.clone();
        }
        self.set_busy(Some(t("Removing object on this phone…")));
        let orig = self.0.photo.original.clone();
        let w = self.downgrade();
        bg(
            move || -> Result<Removal, Option<String>> {
                let (removal, patch) = removals::compute(&pic, &strokes, radius, &cancel).map_err(|e| e.message().map(|s| s.to_string()))?;
                removals::save(&orig, &removal.id, &patch).map_err(|e| Some(f("Couldn't remove it: {x}", &[("x", &e)])))?;
                Ok(removal)
            },
            move |r| {
                let Some(ed) = w.upgrade() else { return };
                ed.0.vm.borrow_mut().removing = false;
                ed.set_busy(None);
                match r {
                    Ok(removal) => {
                        ed.edit(t("Remove object"), |p| {
                            let mut n = p.clone();
                            n.removals.push(removal);
                            n
                        });
                        on_done(&ed);
                    }
                    Err(Some(msg)) => ed.toast(&msg),
                    Err(None) => {}
                }
                ed.changed(Change::Full);
            },
        );
    }

    // ---------------------------------------------------------------- versions

    pub fn save_version(&self) {
        let v = {
            let vm = self.0.vm.borrow();
            Catalog::new_version(&vm.versions, vm.params())
        };
        let list = {
            let mut vm = self.0.vm.borrow_mut();
            vm.versions.push(v.clone());
            vm.versions.clone()
        };
        let _ = self.catalog().save_versions(&self.0.photo, &list);
        self.toast(&f("Saved {x}", &[("x", &v.name)]));
    }

    pub fn restore_version(&self, v: &Version) {
        let changed = self.0.vm.borrow_mut().hist.restore(v);
        if changed {
            self.persist();
            self.sync_removals();
        }
        self.changed(Change::Full);
    }

    pub fn delete_version(&self, v: &Version) {
        let list = {
            let mut vm = self.0.vm.borrow_mut();
            if let Some(i) = vm.versions.iter().position(|x| x == v) {
                vm.versions.remove(i);
            }
            vm.versions.clone()
        };
        let _ = self.catalog().save_versions(&self.0.photo, &list);
    }

    // ---------------------------------------------------------------- presets and LUTs

    pub fn user_preset_for(&self, key: Option<&str>) -> Option<UserPreset> {
        let key = key?;
        if !key.starts_with(crate::model::presets::USER_PREFIX) {
            return None;
        }
        self.0.app.user_presets().into_iter().find(|p| p.key() == key)
    }

    /// Saves the photo's global look (sliders, curves, LUT; not crop, masks or spots) as a preset.
    pub fn save_user_preset(&self, name: &str) {
        let n = name.trim();
        let n: String = (if n.is_empty() { t("My preset") } else { n }).chars().take(40).collect();
        let preset = UserPreset::from_edit(crate::data::paths::uuid(), n, &self.params());
        let mut list = self.0.app.user_presets();
        list.push(preset.clone());
        self.0.app.set_user_presets(list);
        self.toast(&f("Saved preset \"{x}\"", &[("x", &preset.name)]));
        // The open photo now wears exactly this preset.
        let key = preset.key();
        self.edit(&f("Preset {x}", &[("x", &preset.name)]), |p| {
            let mut e = p.clone();
            e.preset = Some(key);
            e.preset_amount = 1.0;
            e
        });
    }

    pub fn rename_user_preset(&self, id: &str, name: &str) {
        let list = self
            .0
            .app
            .user_presets()
            .into_iter()
            .map(|mut p| {
                if p.id == id && !name.trim().is_empty() {
                    p.name = name.trim().chars().take(40).collect();
                }
                p
            })
            .collect();
        self.0.app.set_user_presets(list);
        self.changed(Change::Full);
    }

    /// Deletes a preset. Photos that used it keep their look; only the preset's name disappears from them.
    pub fn delete_user_preset(&self, id: &str) {
        let list = self.0.app.user_presets().into_iter().filter(|p| p.id != id).collect();
        self.0.app.set_user_presets(list);
        self.changed(Change::Full);
    }

    /// Reads a `.cube` file, stores it and puts it on the open photo.
    pub fn import_lut(&self, file: gtk::gio::File) {
        self.set_busy(Some(t("Importing LUT…")));
        let w = self.downgrade();
        let name = file.basename().map(|b| b.to_string_lossy().into_owned()).unwrap_or_default();
        let path = file.path();
        bg(
            move || -> Result<LutInfo, String> {
                let Some(path) = path else { return Err(f("Couldn't import the LUT: {x}", &[("x", &"not a local file")])) };
                let read = || -> std::io::Result<Vec<u8>> {
                    use std::io::Read;
                    let mut fh = std::fs::File::open(&path)?;
                    let mut buf = vec![];
                    (&mut fh).take(MAX_LUT_BYTES + 1).read_to_end(&mut buf)?;
                    Ok(buf)
                };
                let bytes = read().map_err(|e| f("Couldn't import the LUT: {x}", &[("x", &e)]))?;
                if bytes.len() as u64 > MAX_LUT_BYTES {
                    return Err(f("Not a usable 3D LUT ({x})", &[("x", &t("the file is too large"))]));
                }
                let text = String::from_utf8_lossy(&bytes);
                let lut = crate::model::cube_lut::parse(&text).map_err(|e| f("Not a usable 3D LUT ({x})", &[("x", &e)]))?;
                let stem = match name.rfind('.') {
                    Some(i) => name[..i].to_string(),
                    None => name.clone(),
                };
                let title = lut.title.clone().filter(|s| !s.trim().is_empty()).unwrap_or(if stem.is_empty() { "LUT".into() } else { stem });
                crate::data::luts::add(lut, &title).map_err(|e| f("Couldn't import the LUT: {x}", &[("x", &e)]))
            },
            move |r| {
                let Some(ed) = w.upgrade() else { return };
                ed.set_busy(None);
                match r {
                    Ok(info) => {
                        ed.0.vm.borrow_mut().luts.push(info.clone());
                        ed.set_lut(Some(&info.id));
                        ed.toast(&f("Imported LUT \"{x}\"", &[("x", &info.name)]));
                    }
                    Err(e) => ed.toast(&e),
                }
            },
        );
    }

    /// Puts a LUT on the open photo (None takes it off).
    pub fn set_lut(&self, id: Option<&str>) {
        let label = id.and_then(|i| self.vm().luts.iter().find(|l| l.id == i).map(|l| l.name.clone())).unwrap_or_else(|| t("none").to_string());
        let id = id.map(|s| s.to_string());
        self.edit(&f("LUT: {x}", &[("x", &label)]), |p| {
            let mut e = p.with(Param::LutAmount, 1.0);
            e.lut = id;
            e
        });
    }

    pub fn rename_lut(&self, id: &str, name: &str) {
        crate::data::luts::rename(id, name);
        self.0.vm.borrow_mut().luts = crate::data::luts::list();
        self.changed(Change::Full);
    }

    /// Deletes an imported LUT. Edits that used it render without it from now on.
    pub fn delete_lut(&self, id: &str) {
        if self.params().lut.as_deref() == Some(id) {
            self.edit(&f("LUT: {x}", &[("x", &t("none"))]), |p| {
                let mut e = p.clone();
                e.lut = None;
                e
            });
        }
        crate::data::luts::delete(id);
        self.0.vm.borrow_mut().luts = crate::data::luts::list();
        self.changed(Change::Full);
        self.0.app.refresh();
    }

    // ---------------------------------------------------------------- export and close

    pub fn export_current(&self) {
        // The shake egg's preview is not part of the edit: it goes, so what you see is what is exported.
        self.0.vm.borrow_mut().shake = None;
        self.persist();
        self.changed(Change::Full);
        crate::ui::export_sheet::show(&self.0.app, vec![self.0.photo.id.clone()]);
    }

    /// Leaving the editor: saves the edit, removes side files no version uses, refreshes the thumbnail.
    pub(super) fn close(&self) {
        if self.0.closed.replace(true) {
            return;
        }
        if let Some(d) = self.0.shake.take() {
            d.stop();
        }
        let (params, versions) = {
            let mut vm = self.0.vm.borrow_mut();
            vm.shake = None;
            vm.denoise_cancel.store(true, Ordering::Relaxed);
            vm.remove_cancel.store(true, Ordering::Relaxed);
            vm.preview = None;
            vm.base_preview = None;
            vm.denoised = None;
            vm.base_denoised = None;
            vm.ai_masks.clear();
            (vm.params().clone(), vm.versions.clone())
        };
        self.0.preview.set_image(None);
        let all: Vec<&EditParams> = std::iter::once(&params).chain(versions.iter().map(|v| &v.params)).collect();
        let keep_ai: HashSet<String> = all.iter().flat_map(|p| p.masks.iter().map(|m| m.id.clone())).collect();
        let keep_rm: HashSet<String> = all.iter().flat_map(|p| p.removals.iter().map(|r| r.id.clone())).collect();
        let keep_music: HashSet<String> = all.iter().filter_map(|p| p.video.music_id.clone()).collect();
        let cat = self.catalog();
        let photo = self.0.photo.clone();
        let app = self.0.app.clone();
        let _ = cat.save_params(&photo, &params);
        bg(
            move || {
                cat.prune_ai_masks(&photo, &keep_ai);
                cat.prune_removals(&photo, &keep_rm);
                cat.prune_music(&photo, &keep_music);
                cat.refresh_thumb(&photo, &params, &|ph, p| {
                    let atlas = segmenter::build_atlas(&p.masks, &cat.load_ai_masks(ph));
                    let extras = crate::render::export::Extras { ai_atlas: atlas, denoised_file: Some(denoiser::file_for(&ph.original)) };
                    crate::render::export::render_photo(&ph.original, p, 512, &extras).ok()
                });
            },
            move |_| app.refresh(),
        );
        self.0.app.refresh();
    }
}
