// SPDX-License-Identifier: GPL-3.0-only
//! The photo editor (ui/editor/EditorScreen.kt and the editor half of LumenViewModel.kt): a top
//! bar (back, undo, redo, more actions, export), the live picture with its on-image tools, the
//! panel of the chosen tool, and the floating tool bar: Presets, Edit, Masks, Heal, Text & draw,
//! Crop. Every change is non-destructive: the edit is the sidecar `<id>.json`, saved after each
//! step, and the original is never touched.
//!
//! Layout of this module: `vm` (the editing session: history, saving, the auto tools, AI, object
//! removal, versions), `image_area` (preview + overlays + gestures), the panels (`presets`,
//! `edit_panel`, `curve`, `masks`, `heal`, `layers`, `crop`), `sheets` (versions, history, info),
//! `shake` (the easter egg), `geom` (handle math) and `controls` (sliders, chips).

mod controls;
mod crop;
mod curve;
mod edit_panel;
pub mod geom;
mod heal;
mod image_area;
mod keeps_page;
mod layers;
mod masks;
mod presets;
pub mod shake;
mod sheets;
mod vm;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::data::catalog::Photo;
use crate::i18n::{f, t};
use crate::model::params::{EditParams, Group};
use crate::ui::app::App;
use crate::ui::preview::Preview;

pub use vm::Vm;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Presets,
    Edit,
    Masks,
    Heal,
    Layers,
    Crop,
}

impl Tool {
    pub const ALL: [Tool; 6] = [Tool::Presets, Tool::Edit, Tool::Masks, Tool::Heal, Tool::Layers, Tool::Crop];
    fn label(self) -> &'static str {
        match self {
            Tool::Presets => t("Presets"),
            Tool::Edit => t("Edit"),
            Tool::Masks => t("Masks"),
            Tool::Heal => t("Heal"),
            Tool::Layers => t("Text & draw"),
            Tool::Crop => t("Crop"),
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Tool::Presets => "lumenctrl-presets-symbolic",
            Tool::Edit => "lumenctrl-tune-symbolic",
            Tool::Masks => "lumenctrl-layers-symbolic",
            Tool::Heal => "lumenctrl-heal-symbolic",
            Tool::Layers => "lumenctrl-text-symbolic",
            Tool::Crop => "lumenctrl-crop-symbolic",
        }
    }
}

/// What a drag on the photo does in Text & draw.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayerMode {
    Text,
    Draw,
}

/// Heal: single spots, or brushing over a whole object to remove it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HealMode {
    Spot,
    Remove,
}

/// UI-only editor state (EditorState): which tool, selections, pick modes. Edit data lives in [Vm].
#[derive(Clone, Debug)]
pub struct UiState {
    pub tool: Tool,
    pub group: Group,
    pub selected_mask: i32,
    pub selected_spot: i32,
    pub show_mask_overlay: bool,
    pub pick_white_balance: bool,
    pub pick_focus: bool,
    pub curve_channel: usize,
    pub mix_band: usize,
    pub heal_radius: f32,
    pub show_before: bool,
    pub viz_hdr: bool,
    pub layer_mode: LayerMode,
    /// Id of the text layer being edited, or None.
    pub selected_layer: Option<String>,
    pub draw_color: u32,
    pub draw_width: f32,
    pub heal_mode: HealMode,
    /// Brush strokes over the object to remove (x, y pairs in source uv), not yet applied.
    pub remove_strokes: Vec<Vec<f32>>,
    pub remove_radius: f32,
}

impl Default for UiState {
    fn default() -> Self {
        UiState {
            tool: Tool::Edit,
            group: Group::Light,
            selected_mask: -1,
            selected_spot: -1,
            show_mask_overlay: true,
            pick_white_balance: false,
            pick_focus: false,
            curve_channel: 0,
            mix_band: 0,
            heal_radius: 0.04,
            show_before: false,
            viz_hdr: false,
            layer_mode: LayerMode::Text,
            selected_layer: None,
            draw_color: crate::model::overlay::Overlay::WHITE,
            draw_width: 0.008,
            heal_mode: HealMode::Spot,
            remove_strokes: vec![],
            remove_radius: 0.03,
        }
    }
}

/// A built panel: its widget, the layout key it was built for, and the closures that bring its
/// sliders up to date when only values changed (so a slider being dragged is never rebuilt).
pub struct Panel {
    pub root: gtk::Widget,
    pub syncs: Vec<Box<dyn Fn(&Editor, &EditParams)>>,
    pub scroll: Option<gtk::ScrolledWindow>,
}

impl Panel {
    pub fn new(root: &impl IsA<gtk::Widget>) -> Panel {
        Panel { root: root.clone().upcast(), syncs: vec![], scroll: None }
    }
    pub fn sync(&mut self, f: impl Fn(&Editor, &EditParams) + 'static) {
        self.syncs.push(Box::new(f));
    }
}

struct Built {
    tool: Tool,
    key: String,
    panel: Panel,
}

pub(crate) struct Inner {
    pub app: App,
    pub photo: Photo,
    pub st: RefCell<UiState>,
    pub vm: RefCell<Vm>,
    pub preview: Preview,
    pub closed: Cell<bool>,
    area: RefCell<Option<image_area::Area>>,
    page: adw::NavigationPage,
    panel_host: gtk::Box,
    built: RefCell<Option<Built>>,
    undo: gtk::Button,
    redo: gtk::Button,
    export: gtk::Button,
    paste: gio::SimpleAction,
    shake_bar: gtk::Revealer,
    tools: RefCell<Vec<(Tool, gtk::ToggleButton, gtk::Label)>>,
    egg: RefCell<Option<Rc<dyn Fn(&str)>>>,
    shake: RefCell<Option<Rc<shake::ShakeDetector>>>,
    popped: RefCell<Option<glib::SignalHandlerId>>,
    refreshing: Cell<bool>,
}

/// The open editor. Cheap to clone; all of it lives on the main thread.
#[derive(Clone)]
pub struct Editor(pub(crate) Rc<Inner>);

/// What changed: `Live` is a slider or handle being dragged (picture and overlay only), `Full`
/// is everything else (panels, top bar).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Live,
    Full,
}

/// Opens library photo `id` in the editor (pushes the editor page). Videos go to the video editor.
pub fn open(app: &App, id: &str) {
    let photo = app.catalog().photo(id);
    if photo.is_video() {
        crate::ui::video_editor::open(app, id);
        return;
    }
    open_editor(app, photo);
}

thread_local! {
    /// The open editors own themselves here until they close (widgets only hold weak references).
    static OPEN: RefCell<Vec<Editor>> = const { RefCell::new(Vec::new()) };
}

fn open_editor(app: &App, photo: Photo) -> Editor {
    let ed = Editor::new(app, photo);
    OPEN.with(|o| o.borrow_mut().push(ed.clone()));
    app.window().push(&ed.0.page);
    ed.load();
    ed
}

/// A step of the walk through the pages (LUMENCTRL_TEST_SOAK): the first photo in tool `tool` (for Edit: in `group`),
/// with a mask, a spot and a text layer in it.
#[cfg(feature = "testhooks")]
pub fn walk(app: &App, tool: Tool, group: Group, layer_mode: LayerMode) {
    let Some(photo) = app.photos().into_iter().find(|p| !p.is_video()) else { return };
    let ed = open_editor(app, photo);
    ed.set_st(|s| {
        s.group = group;
        s.layer_mode = layer_mode;
        s.tool = tool;
    });
    let w = ed.downgrade();
    gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || {
        let Some(ed) = w.upgrade() else { return };
        match tool {
            Tool::Masks => {
                let i = if ed.params().masks.is_empty() { ed.add_mask(crate::model::params::MaskType::Radial) } else { 0 };
                ed.set_st(|s| s.selected_mask = i);
            }
            // (Remove an object, with something brushed over.)
            Tool::Heal if layer_mode == LayerMode::Draw => ed.set_st(|s| {
                s.heal_mode = HealMode::Remove;
                s.remove_strokes = vec![vec![0.3, 0.85, 0.45, 0.85]];
            }),
            Tool::Heal => ed.add_spot(0.4, 0.4, 0.05),
            Tool::Layers if layer_mode == LayerMode::Text => {
                ed.set_st_quiet(|s| s.selected_layer = Some("walk".into()));
                ed.edit("walk", |e| {
                    let mut n = e.clone();
                    n.layers = vec![crate::model::overlay::Overlay::new_text("walk".into(), "A text of an ordinary length".into())];
                    n
                });
            }
            _ => {}
        }
    });
}

/// For checking the editor on a device: LUMENCTRL_PAGE=editor LUMENCTRL_OPEN=<library id> opens
/// that photo once the library shows. Returns whether it opened something.
pub fn open_from_env(app: &App) -> bool {
    if crate::hook!("LUMENCTRL_PAGE").as_deref() != Ok("editor") {
        return false;
    }
    let Ok(mut id) = crate::hook!("LUMENCTRL_OPEN") else { return false };
    if id == "first-photo" {
        id = app.photos().into_iter().find(|p| !p.is_video()).map(|p| p.id).unwrap_or_default();
    }
    if !crate::data::catalog::is_photo_id(&id) {
        return false;
    }
    let photo = app.catalog().photo(&id);
    if photo.is_video() {
        crate::ui::video_editor::open(app, &id);
        return true;
    }
    let ed = open_editor(app, photo);
    // Optional: LUMENCTRL_TOOL=presets|edit|masks|heal|layers|crop starts in that tool; for Edit,
    // a group may follow ("edit:curve").
    if let Ok(name) = crate::hook!("LUMENCTRL_TOOL") {
        let (name, group) = name.split_once(':').unwrap_or((name.as_str(), ""));
        if let Some(g) = Group::ALL.into_iter().find(|g| g.label().eq_ignore_ascii_case(group)) {
            ed.set_st(|s| s.group = g);
        }
        let tool = match name {
            "presets" => Some(Tool::Presets),
            "masks" => Some(Tool::Masks),
            "heal" => Some(Tool::Heal),
            "layers" => Some(Tool::Layers),
            "crop" => Some(Tool::Crop),
            "edit" => Some(Tool::Edit),
            _ => None,
        };
        if let Some(tool) = tool {
            ed.set_st(|s| s.tool = tool);
        }
    }
    // Optional: LUMENCTRL_DO=auto|ai:<KIND>|denoise:fast|denoise:quality|remove runs one action after
    // the photo loaded, for checking the heavy work on a device (timings go to stderr).
    if let Ok(action) = crate::hook!("LUMENCTRL_DO") {
        let ed = ed.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || {
            let t0 = std::time::Instant::now();
            eprintln!("lumenctrl: test action {action}");
            match action.split_once(':').unwrap_or((action.as_str(), "")) {
                ("auto", _) => ed.auto_tone(),
                ("ai", k) => {
                    if let Some(kind) = crate::model::params::AiKind::from_name(k) {
                        ed.add_ai_mask(kind, move |_, i| eprintln!("lumenctrl: AI mask {i} after {:?}", t0.elapsed()));
                    }
                }
                // A mask of every kind and a spot (their names in History); "masks:9" goes over the limit.
                ("masks", n) => {
                    use crate::model::params::MaskType::*;
                    for i in 0..n.parse::<usize>().unwrap_or(4) {
                        ed.add_mask([Linear, Radial, Luma, Color][i % 4]);
                    }
                }
                ("spot", _) => ed.add_spot(0.4, 0.4, 0.05),
                ("denoise", m) => ed.run_denoise(if m == "quality" { crate::ai::denoiser::Model::Quality } else { crate::ai::denoiser::Model::Fast }),
                ("remove", _) => ed.remove_object(vec![vec![0.3, 0.85, 0.45, 0.85]], 0.05, move |_| eprintln!("lumenctrl: removal after {:?}", t0.elapsed())),
                _ => {}
            }
        });
    }
    true
}

impl Editor {
    fn new(app: &App, photo: Photo) -> Editor {
        let preview = Preview::new();
        let page = adw::NavigationPage::builder().title(t("Edit")).build();
        let undo = gtk::Button::from_icon_name("edit-undo-symbolic");
        undo.set_tooltip_text(Some(t("Undo")));
        let redo = gtk::Button::from_icon_name("edit-redo-symbolic");
        redo.set_tooltip_text(Some(t("Redo")));
        let export = gtk::Button::from_icon_name("document-save-symbolic");
        let paste = gio::SimpleAction::new("paste", None);
        let inner = Inner {
            app: app.clone(),
            photo,
            st: RefCell::new(UiState::default()),
            vm: RefCell::new(Vm::new(EditParams::default())),
            preview,
            closed: Cell::new(false),
            area: RefCell::new(None),
            page,
            panel_host: gtk::Box::new(gtk::Orientation::Vertical, 0),
            built: RefCell::new(None),
            undo,
            redo,
            export,
            paste,
            shake_bar: gtk::Revealer::new(),
            tools: RefCell::new(vec![]),
            egg: RefCell::new(None),
            shake: RefCell::new(None),
            popped: RefCell::new(None),
            refreshing: Cell::new(false),
        };
        let ed = Editor(Rc::new(inner));
        ed.build();
        ed
    }

    pub fn app(&self) -> &App {
        &self.0.app
    }
    pub fn photo(&self) -> &Photo {
        &self.0.photo
    }
    pub fn preview(&self) -> &Preview {
        &self.0.preview
    }
    pub fn st(&self) -> std::cell::Ref<'_, UiState> {
        self.0.st.borrow()
    }
    /// Changes the UI state and refreshes what depends on it.
    pub fn set_st(&self, f: impl FnOnce(&mut UiState)) {
        f(&mut self.0.st.borrow_mut());
        self.changed(Change::Full);
    }
    /// Changes the UI state without a refresh (the caller redraws what it needs).
    pub fn set_st_quiet(&self, f: impl FnOnce(&mut UiState)) {
        f(&mut self.0.st.borrow_mut());
    }
    pub fn widget(&self) -> gtk::Widget {
        self.0.page.clone().upcast()
    }
    pub fn toast(&self, text: &str) {
        self.0.app.toast(text);
    }

    // ---------------------------------------------------------------- page

    fn build(&self) {
        let me = &self.0;
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("editor");
        root.append(&self.top_bar());

        let area = image_area::Area::new(self);
        area.root.set_vexpand(true);
        area.root.set_margin_top(8);
        let picture = gtk::Box::new(gtk::Orientation::Vertical, 0);
        picture.append(&area.root);
        me.area.replace(Some(area));

        // Keep or Discard for the shake egg's preview look.
        // The text above its two buttons when they don't fit beside it (large text, long words).
        let outer = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).max_children_per_line(2).column_spacing(8).row_spacing(4).build();
        outer.set_margin_start(20);
        outer.set_margin_end(20);
        outer.set_margin_top(8);
        let l = gtk::Label::new(Some(t("Surprise look: only a preview")));
        l.set_hexpand(true);
        l.set_xalign(0.0);
        l.set_wrap(true);
        outer.append(&l);
        let bar = controls::hbox(8);
        bar.set_halign(gtk::Align::End);
        outer.append(&bar);
        let w = self.downgrade();
        bar.append(&controls::button(t("Discard"), None, false, true, move || {
            if let Some(ed) = w.upgrade() {
                ed.discard_shake_look();
            }
        }));
        let w = self.downgrade();
        bar.append(&controls::button(t("Keep"), None, true, false, move || {
            if let Some(ed) = w.upgrade() {
                ed.keep_shake_look(t("Shaken, not stirred 🍸"));
            }
        }));
        me.shake_bar.set_child(Some(&outer));
        me.shake_bar.set_reveal_child(false);
        picture.append(&me.shake_bar);

        me.panel_host.set_vexpand(false);
        me.panel_host.add_css_class("ed-panel");
        let w = self.downgrade();
        root.append(&crate::ui::beside::picture_and_controls(&picture, &me.panel_host, 262, move || {
            if let Some(ed) = w.upgrade() {
                let live = ed.0.vm.borrow().hist.is_live();
                if live {
                    ed.commit();
                }
            }
        }));
        root.append(&self.tool_bar());

        // The egg plays over everything and takes no input.
        let ov = gtk::Overlay::new();
        ov.set_child(Some(&root));
        let (egg, fire) = shake::egg_overlay();
        ov.add_overlay(&egg);
        me.egg.replace(Some(fire));
        me.page.set_child(Some(&ov));

        // Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y for keyboards.
        let keys = gtk::ShortcutController::new();
        keys.set_scope(gtk::ShortcutScope::Managed);
        for (accel, redo) in [("<Control>z", false), ("<Control><Shift>z", true), ("<Control>y", true)] {
            let w = self.downgrade();
            keys.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(accel),
                Some(gtk::CallbackAction::new(move |_, _| {
                    if let Some(ed) = w.upgrade() {
                        if redo { ed.redo() } else { ed.undo() }
                    }
                    glib::Propagation::Stop
                })),
            ));
        }
        me.page.add_controller(keys);

        let w = self.downgrade();
        let nav = me.app.window().nav().clone();
        let id = nav.connect_popped(move |nav, page| {
            let Some(ed) = w.upgrade() else { return };
            if page == &ed.0.page {
                if let Some(id) = ed.0.popped.take() {
                    nav.disconnect(id);
                }
                ed.close();
                OPEN.with(|o| o.borrow_mut().retain(|e| !Rc::ptr_eq(&e.0, &ed.0)));
            }
        });
        me.popped.replace(Some(id));

        // The easter egg: shake the phone while editing for a surprise look.
        let w = self.downgrade();
        let det = shake::ShakeDetector::start(move || {
            let Some(ed) = w.upgrade() else { return };
            if ed.0.closed.get() || ed.0.app.window().nav().visible_page().as_ref() != Some(&ed.0.page) {
                return;
            }
            ed.preview_shake_look();
            let fire_now = ed.0.egg.borrow().clone();
            if let Some(fire) = fire_now {
                fire(t("Shaken, not stirred 🍸"));
            }
        });
        det.follow(&me.page);
        me.shake.replace(Some(det));
        self.changed(Change::Full);
    }

    pub fn downgrade(&self) -> WeakEditor {
        WeakEditor(Rc::downgrade(&self.0))
    }

    fn top_bar(&self) -> gtk::Box {
        let me = &self.0;
        let bar = controls::hbox(2);
        bar.add_css_class("ed-topbar");
        bar.set_margin_start(20);
        bar.set_margin_end(20);
        bar.set_margin_top(8);
        let back = gtk::Button::from_icon_name("go-previous-symbolic");
        back.set_tooltip_text(Some(t("Back to library")));
        back.add_css_class("ed-icon");
        let w = self.downgrade();
        back.connect_clicked(move |_| {
            if let Some(ed) = w.upgrade() {
                ed.0.app.window().pop();
            }
        });
        bar.append(&back);
        let name: String = me.photo.meta.name.chars().take(18).collect();
        let title = controls::mono(&name, false);
        title.set_wrap(false);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_hexpand(true);
        title.set_margin_start(10);
        bar.append(&title);

        for (b, tip, redo) in [(&me.undo, t("Undo"), false), (&me.redo, t("Redo"), true)] {
            b.set_tooltip_text(Some(tip));
            b.add_css_class("flat");
            b.add_css_class("ed-icon");
            let w = self.downgrade();
            b.connect_clicked(move |_| {
                if let Some(ed) = w.upgrade() {
                    if redo { ed.redo() } else { ed.undo() }
                }
            });
            bar.append(b);
        }

        // More actions: copy / paste settings, versions, history, info, reset all.
        let group = gio::SimpleActionGroup::new();
        let add = |name: &str, f: Box<dyn Fn(&Editor)>| {
            let a = gio::SimpleAction::new(name, None);
            let w = self.downgrade();
            a.connect_activate(move |_, _| {
                if let Some(ed) = w.upgrade() {
                    f(&ed);
                }
            });
            group.add_action(&a);
        };
        add("copy", Box::new(|ed| ed.copy_settings()));
        add("versions", Box::new(|ed| sheets::versions(ed)));
        add("history", Box::new(|ed| sheets::history(ed)));
        add("info", Box::new(|ed| sheets::info(ed)));
        add("reset", Box::new(|ed| ed.edit(t("Reset all"), |_| EditParams::default())));
        let w = self.downgrade();
        me.paste.connect_activate(move |_, _| {
            if let Some(ed) = w.upgrade() {
                ed.paste_settings();
            }
        });
        group.add_action(&me.paste);
        me.page.insert_action_group("ed", Some(&group));
        let menu = gio::Menu::new();
        for (label, action, icon) in [
            (t("Copy settings"), "ed.copy", "edit-copy-symbolic"),
            (t("Paste settings"), "ed.paste", "edit-paste-symbolic"),
            (t("Versions"), "ed.versions", "view-paged-symbolic"),
            (t("History"), "ed.history", "document-open-recent-symbolic"),
            (t("Info"), "ed.info", "help-about-symbolic"),
            (t("Reset all"), "ed.reset", "view-refresh-symbolic"),
        ] {
            let item = gio::MenuItem::new(Some(label), Some(action));
            item.set_attribute_value("verb-icon", Some(&icon.to_variant()));
            menu.append_item(&item);
        }
        let more = gtk::MenuButton::builder().icon_name("view-more-symbolic").menu_model(&menu).tooltip_text(t("More actions")).build();
        more.add_css_class("flat");
        more.add_css_class("ed-icon");
        // Ghost, as on Android: the inner button flat too (no tile fill).
        if let Some(inner) = more.first_child() {
            inner.add_css_class("flat");
        }
        bar.append(&more);

        me.export.set_tooltip_text(Some(t("Export or share")));
        me.export.add_css_class("suggested-action");
        me.export.add_css_class("ed-icon");
        me.export.set_margin_start(8);
        let w = self.downgrade();
        me.export.connect_clicked(move |_| {
            if let Some(ed) = w.upgrade() {
                ed.export_current();
            }
        });
        bar.append(&me.export);
        bar
    }

    /// The floating flat glass tool bar (CtrlNavPill): the chosen tool shows its name.
    fn tool_bar(&self) -> gtk::Box {
        let bar = controls::hbox(0);
        bar.add_css_class("ctrl-tabbar");
        bar.add_css_class("ed-tools");
        bar.set_margin_top(6);
        let mut first: Option<gtk::ToggleButton> = None;
        let mut list = vec![];
        for tool in Tool::ALL {
            let b = gtk::ToggleButton::new();
            b.add_css_class("ed-tool");
            b.set_tooltip_text(Some(tool.label()));
            let c = controls::hbox(8);
            c.set_halign(gtk::Align::Center);
            let img = gtk::Image::from_icon_name(tool.icon());
            c.append(&img);
            let l = gtk::Label::new(Some(tool.label()));
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            c.append(&l);
            b.set_child(Some(&c));
            if let Some(f) = &first {
                b.set_group(Some(f));
            } else {
                first = Some(b.clone());
            }
            let w = self.downgrade();
            b.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                if let Some(ed) = w.upgrade() {
                    if ed.0.refreshing.get() {
                        return;
                    }
                    ed.set_st(|s| {
                        s.tool = tool;
                        s.pick_white_balance = false;
                        s.pick_focus = false;
                    });
                }
            });
            bar.append(&b);
            crate::ui::widgets::tab_fits(&bar, &l);
            list.push((tool, b, l));
        }
        self.0.tools.replace(list);
        bar
    }

    /// Brings the screen up to date after a change.
    pub fn changed(&self, what: Change) {
        if self.0.closed.get() {
            return;
        }
        let shown = {
            let vm = self.0.vm.borrow();
            let p = vm.params();
            vm.shake.as_ref().map(|s| s.shown_for(p)).unwrap_or_else(|| p.clone())
        };
        self.0.preview.set_params(&shown);
        if let Some(a) = self.0.area.borrow().as_ref() {
            a.update(self);
        }
        if what == Change::Live {
            return;
        }
        // The shake look no longer applies once the edit changed in another way.
        let stale = {
            let vm = self.0.vm.borrow();
            vm.shake.as_ref().is_some_and(|s| !s.applies_to(vm.params()))
        };
        if stale {
            self.0.vm.borrow_mut().shake = None;
        }
        self.sync_atlas();
        let (can_undo, can_redo, has_preview, shake) = {
            let vm = self.0.vm.borrow();
            (vm.hist.can_undo(), vm.hist.can_redo(), vm.preview.is_some(), vm.shake.is_some())
        };
        self.0.undo.set_sensitive(can_undo);
        self.0.redo.set_sensitive(can_redo);
        self.0.export.set_sensitive(has_preview);
        self.0.paste.set_enabled(self.0.app.clipboard().is_some());
        self.0.shake_bar.set_reveal_child(shake);
        let tool = self.st().tool;
        self.0.refreshing.set(true);
        for (t, b, l) in self.0.tools.borrow().iter() {
            b.set_active(*t == tool);
            l.set_visible(*t == tool);
            b.set_hexpand(*t != tool);
        }
        self.0.refreshing.set(false);
        self.refresh_panel();
    }

    fn refresh_panel(&self) {
        let (tool, key) = {
            let st = self.st();
            let vm = self.0.vm.borrow();
            let key = match st.tool {
                Tool::Presets => presets::key(self, &st, &vm),
                Tool::Edit => edit_panel::key(self, &st, &vm),
                Tool::Masks => masks::key(&st, &vm),
                Tool::Heal => heal::key(&st, &vm),
                Tool::Layers => layers::key(&st, &vm),
                Tool::Crop => crop::key(&vm),
            };
            (st.tool, key)
        };
        let same = self.0.built.borrow().as_ref().is_some_and(|b| b.tool == tool && b.key == key);
        let p = self.0.vm.borrow().params().clone();
        if same {
            let b = self.0.built.borrow();
            for s in &b.as_ref().unwrap().panel.syncs {
                s(self, &p);
            }
            return;
        }
        // Rebuild; keep the scroll position when it's the same tool.
        let old = self.0.built.borrow_mut().take();
        let keep_scroll = old.as_ref().filter(|b| b.tool == tool).and_then(|b| b.panel.scroll.as_ref().map(|s| s.vadjustment().value()));
        if let Some(b) = old {
            self.0.panel_host.remove(&b.panel.root);
        }
        let panel = match tool {
            Tool::Presets => presets::build(self),
            Tool::Edit => edit_panel::build(self),
            Tool::Masks => masks::build(self),
            Tool::Heal => heal::build(self),
            Tool::Layers => layers::build(self),
            Tool::Crop => crop::build(self),
        };
        panel.root.set_vexpand(true);
        self.0.panel_host.append(&panel.root);
        for s in &panel.syncs {
            s(self, &p);
        }
        if let (Some(v), Some(sc)) = (keep_scroll, panel.scroll.clone()) {
            let adj = sc.vadjustment();
            adj.set_value(v);
            // The new content gets its size on the next layout.
            glib::idle_add_local_once(move || adj.set_value(v));
        }
        self.0.built.replace(Some(Built { tool, key, panel }));
    }

    /// Redraws the overlays on the picture (handles, strokes) without touching the edit.
    pub fn redraw_overlay(&self) {
        if let Some(a) = self.0.area.borrow().as_ref() {
            a.update(self);
        }
    }

    /// The editor-wide busy line over the picture ("Removing object on this phone…"), or None.
    pub fn set_busy(&self, text: Option<&str>) {
        self.0.vm.borrow_mut().busy = text.map(|s| s.to_string());
        self.redraw_overlay();
    }

    pub fn histogram_changed(&self) {
        if let Some(a) = self.0.area.borrow().as_ref() {
            a.histogram_changed();
        }
        if self.st().tool == Tool::Edit && self.st().group == Group::Curve {
            if let Some(b) = self.0.built.borrow().as_ref() {
                let p = self.0.vm.borrow().params().clone();
                for s in &b.panel.syncs {
                    s(self, &p);
                }
            }
        }
    }

    /// The text of a step: Android's labels are sentence parts ("Add radial mask").
    pub fn in_sentence(label: &str) -> String {
        if crate::i18n::lang() == "de" { label.to_string() } else { label.to_lowercase() }
    }

    /// Formats "Up to {x} …" style limits.
    pub fn limit(template: &'static str, n: usize) -> String {
        f(template, &[("x", &n)])
    }
}

#[derive(Clone)]
pub struct WeakEditor(std::rc::Weak<Inner>);

impl WeakEditor {
    pub fn upgrade(&self) -> Option<Editor> {
        self.0.upgrade().map(Editor).filter(|e| !e.0.closed.get())
    }
}
