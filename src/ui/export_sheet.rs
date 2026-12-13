// SPDX-License-Identifier: GPL-3.0-only
//! TEMPORARY stand-in for the shared export sheet (ui/ExportSheet.kt), written by the library
//! work; this file is replaced by that one. It exports with the saved export settings straight
//! away so the photo editor's Export button works meanwhile.

use crate::ui::app::App;

/// Shows the export sheet for library items `ids`.
pub fn show(app: &App, ids: Vec<String>) {
    let cat = app.catalog();
    let opts = app.settings().export.clone();
    let a = app.clone();
    app.toast(crate::i18n::t("Exporting"));
    crate::ui::editor::bg(
        move || {
            let mut n = 0;
            for id in &ids {
                let p = cat.photo(id);
                let params = cat.load_params(&p);
                let extras = crate::render::export::Extras {
                    ai_atlas: crate::ai::segmenter::build_atlas(&params.masks, &cat.load_ai_masks(&p)),
                    denoised_file: Some(crate::ai::denoiser::file_for(&p.original)),
                };
                let name = format!("Lumen_{}", crate::render::export::stamp());
                if crate::render::export::render_to_file(&p.original, &params, &opts, &crate::data::paths::gallery_dir(false), &name, &extras).is_ok() {
                    n += 1;
                }
            }
            n
        },
        move |n: usize| a.toast(&crate::i18n::f("Saved {x} to Pictures/Lumen", &[("x", &n)])),
    );
}
