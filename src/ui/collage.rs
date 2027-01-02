// SPDX-License-Identifier: GPL-3.0-only
//! The collage maker (ui/CollageScreen.kt): 2 to 6 selected photos with their edits, the same
//! layout templates, shapes (1:1, 4:5, 9:16, 16:9), backgrounds (black, white, accent), spacing
//! and corners. Preview at 1200 px high, saved at 3000 px high to Pictures/Lumen and added to the
//! library.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;

use crate::i18n::{f, plural, t};
use crate::img::Rgba;
use crate::ui::app::{self, App};
use crate::ui::library::{chip, icon_button, mono};
use crate::ui::widgets::*;

/// A cell in the unit square: left, top, right, bottom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell01(pub f32, pub f32, pub f32, pub f32);

/// Layout templates by photo count (CollageScreen.templates).
pub fn templates(n: usize) -> Vec<Vec<Cell01>> {
    let c = Cell01;
    match n {
        2 => vec![vec![c(0., 0., 0.5, 1.), c(0.5, 0., 1., 1.)], vec![c(0., 0., 1., 0.5), c(0., 0.5, 1., 1.)]],
        3 => vec![
            vec![c(0., 0., 0.6, 1.), c(0.6, 0., 1., 0.5), c(0.6, 0.5, 1., 1.)],
            vec![c(0., 0., 1., 0.6), c(0., 0.6, 0.5, 1.), c(0.5, 0.6, 1., 1.)],
            vec![c(0., 0., 1. / 3., 1.), c(1. / 3., 0., 2. / 3., 1.), c(2. / 3., 0., 1., 1.)],
        ],
        4 => vec![
            vec![c(0., 0., 0.5, 0.5), c(0.5, 0., 1., 0.5), c(0., 0.5, 0.5, 1.), c(0.5, 0.5, 1., 1.)],
            vec![c(0., 0., 0.65, 1.), c(0.65, 0., 1., 1. / 3.), c(0.65, 1. / 3., 1., 2. / 3.), c(0.65, 2. / 3., 1., 1.)],
        ],
        5 => vec![vec![c(0., 0., 0.5, 0.5), c(0.5, 0., 1., 0.5), c(0., 0.5, 1. / 3., 1.), c(1. / 3., 0.5, 2. / 3., 1.), c(2. / 3., 0.5, 1., 1.)]],
        _ => vec![
            (0..6).map(|i| c((i % 2) as f32 * 0.5, (i / 2) as f32 / 3., (i % 2) as f32 * 0.5 + 0.5, (i / 2 + 1) as f32 / 3.)).collect(),
            (0..6).map(|i| c((i % 3) as f32 / 3., (i / 3) as f32 * 0.5, (i % 3 + 1) as f32 / 3., (i / 3) as f32 * 0.5 + 0.5)).collect(),
        ],
    }
}

/// Shapes (CollageScreen.ASPECTS): width / height.
pub const ASPECTS: [(&str, f32); 4] = [("1:1", 1.0), ("4:5", 0.8), ("9:16", 9.0 / 16.0), ("16:9", 16.0 / 9.0)];

/// Draws the collage (CollageScreen.compose): each photo centre-cropped into its cell, inset by
/// `gap` and rounded by `radius` (both relative to the long side), on `bg`.
pub fn compose(images: &[Rgba], cells: &[Cell01], w: u32, h: u32, gap: f32, radius: f32, bg: [u8; 3]) -> Rgba {
    let mut out = Rgba::filled(w, h, [bg[0], bg[1], bg[2], 255]);
    let long = w.max(h) as f32;
    let g = gap * long;
    let r = radius * long;
    for (img, cell) in images.iter().zip(cells) {
        let (l, t, rt, b) = (cell.0 * w as f32 + g, cell.1 * h as f32 + g, cell.2 * w as f32 - g, cell.3 * h as f32 - g);
        let (dw, dh) = (rt - l, b - t);
        if dw < 1.0 || dh < 1.0 || img.w == 0 || img.h == 0 {
            continue;
        }
        // Centre-crop: the part of the photo with the cell's shape.
        let scale = (dw / img.w as f32).max(dh / img.h as f32);
        let sw = ((dw / scale) as u32).clamp(1, img.w);
        let sh = ((dh / scale) as u32).clamp(1, img.h);
        let sx = (img.w - sw) / 2;
        let sy = (img.h - sh) / 2;
        let mut crop = Rgba::new(sw, sh);
        for y in 0..sh {
            let src = ((sy + y) * img.w + sx) as usize * 4;
            let dst = (y * sw) as usize * 4;
            crop.px[dst..dst + sw as usize * 4].copy_from_slice(&img.px[src..src + sw as usize * 4]);
        }
        let (x0, y0) = (l.round().max(0.0) as u32, t.round().max(0.0) as u32);
        let (x1, y1) = ((rt.round() as u32).min(w), (b.round() as u32).min(h));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let tile = crop.resized(x1 - x0, y1 - y0);
        let (tw, th) = (tile.w as f32, tile.h as f32);
        let rr = r.min(tw / 2.0).min(th / 2.0);
        for y in 0..tile.h {
            for x in 0..tile.w {
                // Coverage of the rounded rectangle (anti-aliased corners).
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let cov = if rr > 0.0 {
                    let cx = if px < rr { rr } else if px > tw - rr { tw - rr } else { px };
                    let cy = if py < rr { rr } else if py > th - rr { th - rr } else { py };
                    let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                    (rr - d + 0.5).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if cov <= 0.0 {
                    continue;
                }
                let s = tile.get(x, y);
                let (ox, oy) = (x0 + x, y0 + y);
                let d = out.get(ox, oy);
                let a = cov * s[3] as f32 / 255.0;
                let mix = |c: usize| (s[c] as f32 * a + d[c] as f32 * (1.0 - a)).round() as u8;
                out.put(ox, oy, [mix(0), mix(1), mix(2), 255]);
            }
        }
    }
    out
}

fn hex_rgb(s: &str) -> [u8; 3] {
    let h = s.trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).unwrap_or(0);
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

struct State {
    images: RefCell<Option<Arc<Vec<Rgba>>>>,
    count: usize,
    template: Cell<usize>,
    aspect: Cell<usize>,
    gap: Cell<f32>,
    radius: Cell<f32>,
    bg: Cell<usize>,
    generation: Cell<u64>,
    bgs: Vec<(&'static str, [u8; 3])>,
}

impl State {
    fn layout(&self) -> Vec<Cell01> {
        let l = templates(self.count.clamp(2, 6));
        l[self.template.get() % l.len()].clone()
    }
    fn render(&self, height: u32) -> Option<impl FnOnce() -> Rgba + Send + 'static> {
        let images = self.images.borrow().clone()?;
        let cells = self.layout();
        let a = ASPECTS[self.aspect.get()].1;
        let w = (height as f32 * a) as u32;
        let (gap, radius, bg) = (self.gap.get(), self.radius.get(), self.bgs[self.bg.get()].1);
        Some(move || compose(&images, &cells, w, height, gap, radius, bg))
    }
}

/// A chip group's chips (weakly: see chip_group).
type Chips = Rc<RefCell<Vec<(usize, gtk::glib::WeakRef<gtk::Button>)>>>;

/// A labelled slider with its value (×1000, as Android shows it); double-tap the label resets.
fn slider(name: &str, max: f64, value: f32, reset: f32, on: impl Fn(f32) + 'static) -> gtk::Box {
    let b = vbox(2);
    let head = hbox(8);
    head.append(&gtk::Label::builder().label(name).xalign(0.0).hexpand(true).build());
    let v = gtk::Label::builder().label(((value * 1000.0) as i32).to_string()).css_classes(["mono-label"]).build();
    head.append(&v);
    let s = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, max, max / 100.0);
    s.set_value(value as f64);
    crate::ui::slider::stays(&s);
    s.update_property(&[gtk::accessible::Property::Label(name)]);
    s.connect_value_changed(move |s| {
        let x = s.value() as f32;
        v.set_label(&((x * 1000.0) as i32).to_string());
        on(x);
    });
    let dbl = gtk::GestureClick::new();
    let s2 = s.clone();
    dbl.connect_pressed(move |_, n, _, _| {
        if n == 2 {
            s2.set_value(reset as f64);
        }
    });
    head.add_controller(dbl);
    b.append(&head);
    b.append(&s);
    b
}

pub fn open(app: &App, ids: Vec<String>) {
    let ids: Vec<String> = ids.into_iter().take(6).collect();
    if ids.len() < 2 {
        return;
    }
    let accent = crate::theme::ACCENTS[app.settings().accent.min(crate::theme::ACCENTS.len() - 1)].1;
    let st = Rc::new(State {
        images: RefCell::new(None),
        count: ids.len(),
        template: Cell::new(0),
        aspect: Cell::new(0),
        gap: Cell::new(0.01),
        radius: Cell::new(0.01),
        bg: Cell::new(0),
        generation: Cell::new(0),
        bgs: vec![(t("Black"), [0, 0, 0]), (t("White"), [255, 255, 255]), (t("Accent"), hex_rgb(accent))],
    });

    let root = vbox(0);
    root.add_css_class("lumen-page");
    let head = hbox(12);
    head.add_css_class("lumen-header");
    let win = app.window();
    // (Large text: "Save" stands below, where the two together were wider than the screen.)
    let lead = hbox(12);
    lead.append(&icon_button("go-previous-symbolic", t("Back to library"), move || win.pop()));
    let titles = vbox(2);
    titles.set_hexpand(true);
    titles.append(&mono(t("Collage")));
    let how_many = gtk::Label::builder().label(plural(ids.len() as i64, "{n} photo", "{n} photos", &[])).xalign(0.0).css_classes(["lumen-title"]).build();
    crate::ui::fit::number(&how_many, 130);
    titles.append(&how_many);
    lead.append(&titles);
    head.append(&lead);
    let save = button(t("Save"), Some("folder-download-symbolic"), |_| {});
    save.add_css_class("suggested-action");
    save.add_css_class("pill");
    whole_words(&save, 130);
    save.set_halign(gtk::Align::End);
    save.set_valign(gtk::Align::Center);
    save.set_sensitive(false);
    head.append(&save);
    crate::ui::fit::row(&head);
    root.append(&head);

    let preview = gtk::Picture::builder().content_fit(gtk::ContentFit::Contain).can_shrink(true).vexpand(true).hexpand(true).build();
    preview.set_alternative_text(Some(t("Collage preview")));
    let pstack = gtk::Stack::builder().vexpand(true).margin_start(20).margin_end(20).margin_top(8).margin_bottom(8).build();
    let sp = adw::Spinner::new();
    sp.set_size_request(32, 32);
    sp.set_halign(gtk::Align::Center);
    sp.set_valign(gtk::Align::Center);
    pstack.add_named(&sp, Some("loading"));
    pstack.add_named(&preview, Some("preview"));

    let redraw: Rc<dyn Fn()> = {
        let (st, preview, pstack) = (st.clone(), preview.clone(), pstack.clone());
        Rc::new(move || {
            let Some(job) = st.render(1200) else { return };
            let g = st.generation.get() + 1;
            st.generation.set(g);
            let (st2, preview, pstack) = (st.clone(), preview.clone(), pstack.clone());
            app::spawn(job, move |pic| {
                if st2.generation.get() == g {
                    preview.set_paintable(Some(&pic.to_texture()));
                    pstack.set_visible_child_name("preview");
                }
            });
        })
    };

    let controls = vbox(8);
    controls.add_css_class("lumen-pad");
    controls.append(&mono(t("Layout")));
    let chip_group = |items: Vec<(usize, String)>, cur: usize, set: Rc<dyn Fn(usize)>| {
        let b = hbox(6);
        // Weak: each chip's handler holding the chips (and through `set` the photos) would be a cycle.
        let bs: Chips = Rc::new(RefCell::new(vec![]));
        for (i, name) in items {
            let (bs2, set) = (bs.clone(), set.clone());
            let c = chip(&name, i == cur, None, move || {
                set(i);
                for (x, b) in bs2.borrow().iter() {
                    let Some(b) = b.upgrade() else { continue };
                    if *x == i {
                        b.add_css_class("lumen-chip-on");
                    } else {
                        b.remove_css_class("lumen-chip-on");
                    }
                }
            });
            b.append(&c);
            bs.borrow_mut().push((i, c.downgrade()));
        }
        b
    };
    let n_layouts = templates(ids.len()).len();
    let (s2, r2) = (st.clone(), redraw.clone());
    let layouts = chip_group((0..n_layouts).map(|i| (i, f("Layout {x}", &[("x", &(i + 1))]))).collect(), 0, Rc::new(move |i| {
        s2.template.set(i);
        r2();
    }));
    let sideways = |row: &gtk::Box| gtk::ScrolledWindow::builder().child(row).vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).propagate_natural_height(true).build();
    controls.append(&sideways(&layouts));
    controls.append(&mono(t("Shape")));
    let shape_row = hbox(12);
    let (s2, r2) = (st.clone(), redraw.clone());
    shape_row.append(&chip_group(ASPECTS.iter().enumerate().map(|(i, (l, _))| (i, l.to_string())).collect(), 0, Rc::new(move |i| {
        s2.aspect.set(i);
        r2();
    })));
    let (s2, r2) = (st.clone(), redraw.clone());
    shape_row.append(&chip_group(st.bgs.iter().enumerate().map(|(i, (l, _))| (i, l.to_string())).collect(), 0, Rc::new(move |i| {
        s2.bg.set(i);
        r2();
    })));
    controls.append(&sideways(&shape_row));
    let (s2, r2) = (st.clone(), redraw.clone());
    controls.append(&slider(t("Spacing"), 0.03, 0.01, 0.01, move |v| {
        s2.gap.set(v);
        r2();
    }));
    let (s2, r2) = (st.clone(), redraw.clone());
    controls.append(&slider(t("Corners"), 0.05, 0.01, 0.01, move |v| {
        s2.radius.set(v);
        r2();
    }));
    let scroller = gtk::ScrolledWindow::builder().child(&controls).hscrollbar_policy(gtk::PolicyType::Never).propagate_natural_height(true).build();
    let picture = vbox(0);
    picture.append(&pstack);
    root.append(&crate::ui::beside::picture_and_controls(&picture, &scroller, 0, || {}));

    {
        let (st, a) = (st.clone(), app.clone());
        save.connect_clicked(move |_| {
            if let Some(job) = st.render(3000) {
                let a2 = a.clone();
                a.busy(Some(t("Saving collage")));
                app::spawn(job, move |pic| a2.save_collage(pic));
            }
        });
    }

    // The photos with their edits, at 1600 px.
    {
        let (cat, st, r, save) = (app.catalog(), st.clone(), redraw.clone(), save.clone());
        app::spawn(
            move || ids.iter().filter_map(|id| app::render_edited(&cat, id, 1600)).collect::<Vec<Rgba>>(),
            move |images| {
                if images.len() >= 2 {
                    let mut st_images = st.images.borrow_mut();
                    *st_images = Some(Arc::new(images));
                    drop(st_images);
                    save.set_sensitive(true);
                    r();
                }
            },
        );
    }
    let page = adw::NavigationPage::builder().title(t("Collage")).child(&root).build();
    app.window().push(&page);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_cover_counts() {
        for n in 2..=6 {
            for l in templates(n) {
                assert_eq!(l.len(), n);
                // Cells tile the square exactly.
                let area: f32 = l.iter().map(|c| (c.2 - c.0) * (c.3 - c.1)).sum();
                assert!((area - 1.0).abs() < 1e-4, "n={n} area={area}");
            }
        }
    }

    #[test]
    fn compose_places_and_rounds() {
        let red = Rgba::filled(40, 20, [255, 0, 0, 255]);
        let blue = Rgba::filled(20, 40, [0, 0, 255, 255]);
        let out = compose(&[red, blue], &templates(2)[0], 200, 100, 0.0, 0.0, [0, 0, 0]);
        assert_eq!(out.get(50, 50), [255, 0, 0, 255]);
        assert_eq!(out.get(150, 50), [0, 0, 255, 255]);
        // With spacing the background shows at the edge, with corners at a cell's corner.
        let a = Rgba::filled(10, 10, [255, 255, 255, 255]);
        let out = compose(&[a.clone(), a], &templates(2)[0], 200, 200, 0.02, 0.05, [0, 0, 0]);
        assert_eq!(out.get(1, 100), [0, 0, 0, 255]);
        assert_eq!(out.get(5, 5), [0, 0, 0, 255]);
        assert_eq!(out.get(50, 100), [255, 255, 255, 255]);
    }

    #[test]
    fn hex() {
        assert_eq!(hex_rgb("#34D399"), [0x34, 0xD3, 0x99]);
    }
}
