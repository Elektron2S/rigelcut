//! egui widgets for the material library: the i18n::t("presets.apply") combo, the
//! i18n::t("presets.save_title") name prompt (with overwrite confirmation) and the
//! "Manage presets" window. Kept apart from `app.rs` so the main window only
//! needs a few call sites.

use eframe::egui::{self, RichText};

use crate::i18n;
use crate::materials::{ImportPlan, LaserPower, MaterialStore, Preset};
use crate::model::LayerMode;
use crate::uiutil::{self, Tone, BLUE};

/// What the caller should show in the status bar.
pub enum Notice {
    Info(String),
    Error(String),
}

struct SaveDialog {
    preset: Preset,
    name: String,
    /// Set when the name is taken: ask before replacing.
    confirm_overwrite: bool,
    focus: bool,
}

/// An import with conflicts, waiting for the user's choices.
struct PendingImport {
    source: String,
    plan: ImportPlan,
    /// Per conflict: replace the existing preset (true) or keep it.
    replace: Vec<bool>,
}

/// `Preset::summary` with the mode name translated.
fn summary(preset: &Preset) -> String {
    let mode = preset.mode.label();
    preset.summary().replacen(mode, &i18n::core(mode), 1)
}

pub struct PresetsUi {
    pending: Option<PendingImport>,
    pub store: MaterialStore,
    save: Option<SaveDialog>,
    starter: Option<LaserPower>,
    manage_open: bool,
    /// (preset being renamed, edit buffer)
    renaming: Option<(String, String)>,
    confirm_delete: Option<String>,
    /// Cell picked in the material test dialog (row, column), 1-based.
    pub test_cell: (usize, usize),
}

impl PresetsUi {
    pub fn new(store: MaterialStore) -> Self {
        PresetsUi { store, pending: None, save: None, starter: None, manage_open: false, renaming: None, confirm_delete: None, test_cell: (1, 1) }
    }

    /// Open the name prompt for saving `preset` (its name is the suggestion).
    pub fn begin_save(&mut self, preset: Preset) {
        let name = preset.name.clone();
        self.save = Some(SaveDialog { preset, name, confirm_overwrite: false, focus: true });
    }

    /// i18n::t("presets.apply") combo for a layer of `mode`. Presets of that mode are listed
    /// first. Returns the preset the user picked.
    pub fn apply_combo(&mut self, ui: &mut egui::Ui, mode: LayerMode) -> Option<Preset> {
        let mut picked = None;
        let mut manage = false;
        let mut starter = false;
        egui::ComboBox::from_id_salt("apply_preset").selected_text(i18n::t("presets.apply")).width(130.0).show_ui(ui, |ui| {
            ui.set_min_width(260.0);
            let list = self.store.ordered_for(mode);
            if list.is_empty() {
                ui.weak(i18n::t("presets.none_hint"));
            }
            let mut others_header = false;
            for p in list {
                if p.mode != mode && !others_header {
                    others_header = true;
                    ui.separator();
                    ui.weak(i18n::t("presets.other_modes"));
                }
                if ui.selectable_label(false, &p.name).on_hover_text(summary(p)).clicked() {
                    picked = Some(p.clone());
                }
            }
            ui.separator();
            if ui.selectable_label(false, i18n::t("menu.materials.starter")).clicked() {
                starter = true;
            }
            if ui.selectable_label(false, i18n::t("presets.manage")).clicked() {
                manage = true;
            }
        });
        if manage {
            self.manage_open = true;
        }
        if starter {
            self.open_starter();
        }
        picked
    }

    /// Open the "Manage presets" window.
    pub fn open_manager(&mut self) {
        self.manage_open = true;
    }

    pub fn open_starter(&mut self) {
        self.starter = Some(LaserPower::Diode5W);
    }

    /// Merge presets read from `source` into the library. Without conflicts
    /// (same name, different settings) this happens now and the notice is
    /// returned; otherwise a dialog asks first and the notice comes later from
    /// [`PresetsUi::windows`].
    pub fn import(&mut self, presets: Vec<Preset>, source: &str) -> Option<Notice> {
        let plan = self.store.plan_import(presets);
        if plan.conflicts.is_empty() {
            return Some(self.finish_import(plan, &[], source));
        }
        let replace = vec![false; plan.conflicts.len()];
        self.pending = Some(PendingImport { source: source.to_string(), plan, replace });
        None
    }

    fn finish_import(&mut self, plan: ImportPlan, replace: &[bool], source: &str) -> Notice {
        let r = self.store.apply_import(plan, replace);
        let mut parts = Vec::new();
        for (n, key) in [(r.added, "presets.n_added"), (r.replaced, "presets.n_replaced"), (r.kept, "presets.n_kept"), (r.unchanged, "presets.n_unchanged")] {
            if n > 0 {
                parts.push(i18n::tf(key, &[("count", &n.to_string())]));
            }
        }
        if r.added + r.replaced == 0 {
            return Notice::Info(i18n::tf("presets.no_changes", &[("source", source), ("summary", &parts.join(", "))]));
        }
        self.persist(i18n::tf("presets.loaded", &[("source", source), ("summary", &parts.join(", "))]))
    }

    fn import_window(&mut self, ctx: &egui::Context) -> Option<Notice> {
        let p = self.pending.as_mut()?;
        let (mut apply, mut cancel) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("import_conflicts")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.heading(i18n::t("presets.conflict_title"));
            let n = p.plan.conflicts.len();
            ui.label(i18n::tf("presets.conflict_text", &[("count", &n.to_string()), ("source", &p.source)]));
            let mut extra = Vec::new();
            if !p.plan.added.is_empty() {
                extra.push(i18n::tf("presets.will_add", &[("count", &p.plan.added.len().to_string())]));
            }
            if p.plan.unchanged > 0 {
                extra.push(i18n::tf("presets.identical", &[("count", &p.plan.unchanged.to_string())]));
            }
            if !extra.is_empty() {
                ui.weak(extra.join("; "));
            }
            ui.horizontal(|ui| {
                if ui.button(i18n::t("presets.keep_all")).clicked() {
                    p.replace.iter_mut().for_each(|r| *r = false);
                }
                if ui.button(i18n::t("presets.replace_all")).clicked() {
                    p.replace.iter_mut().for_each(|r| *r = true);
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]).show(ui, |ui| {
                for (i, c) in p.plan.conflicts.iter().enumerate() {
                    ui.group(|ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(&c.existing.name).strong());
                        for d in &c.diffs {
                            ui.label(format!("{}: {} → {}", i18n::core(d.field), i18n::core(&d.from), i18n::core(&d.to)));
                        }
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut p.replace[i], false, i18n::t("presets.keep_existing"));
                            ui.radio_value(&mut p.replace[i], true, i18n::t("presets.replace_imported"));
                        });
                    });
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.add(uiutil::primary_button(i18n::t("presets.apply_btn"), BLUE)).clicked() {
                    apply = true;
                }
                if ui.button(i18n::t("dialog.cancel")).clicked() {
                    cancel = true;
                }
            });
        });
        if modal.should_close() {
            cancel = true;
        }
        if apply && let Some(p) = self.pending.take() {
            return Some(self.finish_import(p.plan, &p.replace, &p.source));
        }
        if cancel {
            self.pending = None;
            return Some(Notice::Info(i18n::t("presets.import_cancelled")));
        }
        None
    }

    fn persist(&self, ok: String) -> Notice {
        match self.store.save() {
            Ok(()) => Notice::Info(ok),
            Err(e) => Notice::Error(i18n::tf("presets.save_library_failed", &[("error", &e.to_string())])),
        }
    }

    /// Draw the material library windows if open.
    pub fn windows(&mut self, ctx: &egui::Context, below_menu: egui::Rect) -> Option<Notice> {
        let mut notice = None;
        if self.save.is_some() {
            notice = self.save_window(ctx);
        }
        if self.manage_open {
            notice = self.manage_window(ctx, below_menu).or(notice);
        }
        if self.pending.is_some() {
            notice = self.import_window(ctx).or(notice);
        } else if self.starter.is_some() {
            notice = self.starter_window(ctx, below_menu).or(notice);
        }
        notice
    }

    fn starter_window(&mut self, ctx: &egui::Context, below_menu: egui::Rect) -> Option<Notice> {
        let laser = self.starter.as_mut()?;
        let mut load = None;
        let mut cancel = false;
        let mut open = true;
        egui::Window::new(i18n::t("presets.starter.title"))
            .id(egui::Id::unique("starter_presets"))
            .default_size([460.0, 420.0])
            .collapsible(false)
            .resizable(false)
            .constrain_to(below_menu)
            .vscroll(true)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(i18n::t("presets.starter.power"));
                    egui::ComboBox::from_id_salt("starter_laser_power").selected_text(i18n::t(laser.label_key())).show_ui(ui, |ui| {
                        for &power in LaserPower::ALL {
                            ui.selectable_value(laser, power, i18n::t(power.label_key()));
                        }
                    });
                });
                ui.label(i18n::t("presets.starter.note"));
                ui.separator();
                let presets = laser.starter_presets();
                for p in &presets {
                    ui.label(&p.name);
                    ui.weak(summary(p));
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button(RichText::new(i18n::t("presets.starter.load")).strong()).clicked() {
                        let source = i18n::tf("presets.starter.source", &[("laser", &i18n::t(laser.label_key()))]);
                        load = Some((presets, source));
                    }
                    cancel = ui.button(i18n::t("dialog.cancel")).clicked();
                });
            });
        if let Some((presets, source)) = load {
            self.starter = None;
            return self.import(presets, &source);
        }
        if cancel || !open {
            self.starter = None;
        }
        None
    }

    fn save_window(&mut self, ctx: &egui::Context) -> Option<Notice> {
        let mut commit = false;
        let mut cancel = false;
        let d = self.save.as_mut()?;
        let modal = egui::Modal::new(egui::Id::unique("save_preset")).show(ctx, |ui| {
            ui.heading(i18n::t("presets.save_title"));
            ui.label(RichText::new(summary(&d.preset)).weak());
            let r = ui.horizontal(|ui| {
                ui.label(i18n::t("layer.name"));
                ui.add(egui::TextEdit::singleline(&mut d.name).hint_text(i18n::t("presets.name_hint")).desired_width(260.0))
            });
            let edit = r.inner;
            if d.focus {
                edit.request_focus();
                d.focus = false;
            }
            if edit.changed() {
                d.confirm_overwrite = false;
            }
            let name = d.name.trim().to_string();
            let taken = self.store.find(&name).map(|i| self.store.presets[i].name.clone());
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if d.confirm_overwrite {
                ui.label(
                    RichText::new(i18n::tf("presets.overwrite", &[("name", taken.as_deref().unwrap_or(&name))]))
                        .color(uiutil::tone(ui.visuals(), Tone::Warning)),
                );
                ui.horizontal(|ui| {
                    if ui.add(uiutil::primary_button(i18n::t("presets.replace"), BLUE)).clicked() || enter {
                        commit = true;
                    }
                    if ui.button(i18n::t("dialog.cancel")).clicked() {
                        cancel = true;
                    }
                });
            } else {
                ui.horizontal(|ui| {
                    let ok = ui.add_enabled(!name.is_empty(), uiutil::primary_button(i18n::t("dialog.save"), BLUE)).clicked()
                        || (enter && !name.is_empty());
                    if ok {
                        if taken.is_some() { d.confirm_overwrite = true } else { commit = true }
                    }
                    if ui.button(i18n::t("dialog.cancel")).clicked() {
                        cancel = true;
                    }
                });
            }
        });
        if cancel || (modal.should_close() && !commit) {
            self.save = None;
            return None;
        }
        if commit {
            let d = self.save.take()?;
            let mut p = d.preset;
            p.name = d.name.trim().to_string();
            let name = p.name.clone();
            let replaced = self.store.upsert(p);
            return Some(self.persist(i18n::tf(if replaced { "presets.saved_replaced" } else { "presets.saved" }, &[("name", &name)])));
        }
        None
    }

    fn manage_window(&mut self, ctx: &egui::Context, below_menu: egui::Rect) -> Option<Notice> {
        let mut open = true;
        let mut notice = None;
        let mut start_rename: Option<String> = None;
        let mut finish_rename = false;
        let mut cancel_rename = false;
        let mut ask_delete: Option<String> = None;
        let mut do_delete = false;
        let mut cancel_delete = false;
        egui::Window::new(i18n::t("dialog.material_presets")).id(egui::Id::unique("material_presets")).resizable(true).default_width(420.0).default_height(240.0).constrain_to(below_menu).vscroll(true).open(&mut open).show(ctx, |ui| {
            if let Some(path) = &self.store.path {
                ui.weak(i18n::tf("presets.stored_in", &[("path", &path.display().to_string())]));
            }
            if self.store.presets.is_empty() {
                ui.label(i18n::t("presets.empty"));
            }
            if ui.button(i18n::t("menu.materials.starter")).clicked() {
                self.open_starter();
            }
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                egui::Grid::new("presets_grid").striped(true).num_columns(3).show(ui, |ui| {
                    let mut names: Vec<String> = self.store.presets.iter().map(|p| p.name.clone()).collect();
                    names.sort_by_key(|n| n.to_lowercase());
                    for name in names {
                        let Some(i) = self.store.find(&name) else { continue };
                        let p = &self.store.presets[i];
                        match &mut self.renaming {
                            Some((old, buf)) if *old == name => {
                                let r = ui.text_edit_singleline(buf);
                                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                    finish_rename = true;
                                }
                                ui.weak(summary(p));
                                ui.horizontal(|ui| {
                                    if ui.small_button(i18n::t("presets.ok")).clicked() {
                                        finish_rename = true;
                                    }
                                    if ui.small_button(i18n::t("dialog.cancel")).clicked() {
                                        cancel_rename = true;
                                    }
                                });
                            }
                            _ => {
                                ui.label(&p.name);
                                ui.weak(summary(p));
                                ui.horizontal(|ui| {
                                    if self.confirm_delete.as_deref() == Some(name.as_str()) {
                                        if ui.small_button(RichText::new(i18n::t("presets.delete_confirm")).color(uiutil::tone(ui.visuals(), Tone::Error))).clicked() {
                                            do_delete = true;
                                        }
                                        if ui.small_button(i18n::t("presets.keep")).clicked() {
                                            cancel_delete = true;
                                        }
                                    } else {
                                        if ui.small_button(i18n::t("presets.rename")).clicked() {
                                            start_rename = Some(name.clone());
                                        }
                                        if ui.small_button(i18n::t("presets.delete")).clicked() {
                                            ask_delete = Some(name.clone());
                                        }
                                    }
                                });
                            }
                        }
                        ui.end_row();
                    }
                });
            });
        });
        if let Some(n) = start_rename {
            self.renaming = Some((n.clone(), n));
            self.confirm_delete = None;
        }
        if cancel_rename {
            self.renaming = None;
        }
        if finish_rename && let Some((old, new)) = self.renaming.clone() {
            match self.store.rename(&old, &new) {
                Ok(()) => {
                    self.renaming = None;
                    notice = Some(self.persist(i18n::tf("presets.renamed", &[("old", &old), ("new", new.trim())])));
                }
                Err(e) => notice = Some(Notice::Error(i18n::tf("presets.rename_failed", &[("error", &i18n::core(&e))]))),
            }
        }
        if let Some(n) = ask_delete {
            self.confirm_delete = Some(n);
            self.renaming = None;
        }
        if cancel_delete {
            self.confirm_delete = None;
        }
        if do_delete && let Some(n) = self.confirm_delete.take() {
            self.store.delete(&n);
            notice = Some(self.persist(i18n::tf("presets.deleted", &[("name", &n)])));
        }
        if !open {
            self.manage_open = false;
            self.renaming = None;
            self.confirm_delete = None;
        }
        notice
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_rect(shape: &egui::Shape, label: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == label => Some(text.visual_bounding_rect()),
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| text_rect(s, label)),
            _ => None,
        }
    }

    fn starter_frame(presets: &mut PresetsUi, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        ctx.run_ui(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(720.0, 640.0))),
            events,
            ..Default::default()
        }, |ui| {
            egui::Panel::top("test_menu").show(ui, |ui| ui.set_min_height(64.0));
            presets.windows(ui.ctx(), ui.available_rect_before_wrap());
        })
    }

    fn click_label(presets: &mut PresetsUi, ctx: &egui::Context, label: &str) {
        let output = starter_frame(presets, ctx, vec![]);
        let rect = output.shapes.iter().find_map(|s| text_rect(&s.shape, label).filter(|rect| s.clip_rect.contains(rect.center())));
        output.drop_without_applying_deltas();
        let rect = rect.unwrap_or_else(|| panic!("Missing {label:?}"));
        assert!(rect.top() > 64.0, "{label:?} overlaps the menu bar");
        let pos = rect.center();
        starter_frame(presets, ctx, vec![egui::Event::PointerMoved(pos)]).drop_without_applying_deltas();
        for pressed in [true, false] {
            starter_frame(presets, ctx, vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]).drop_without_applying_deltas();
        }
        starter_frame(presets, ctx, vec![]).drop_without_applying_deltas();
    }

    #[test]
    fn starter_wattage_picker_works_after_import_and_conflicts() {
        let ctx = egui::Context::default();
        let mut presets = PresetsUi::new(MaterialStore::default());
        let pick = |presets: &mut PresetsUi, laser: LaserPower| {
            presets.open_starter();
            starter_frame(presets, &ctx, vec![]).drop_without_applying_deltas();
            click_label(presets, &ctx, &i18n::t(LaserPower::Diode5W.label_key()));
            click_label(presets, &ctx, &i18n::t(laser.label_key()));
            assert_eq!(presets.starter, Some(laser));
        };

        pick(&mut presets, LaserPower::Diode10W);
        click_label(&mut presets, &ctx, &i18n::t("presets.starter.load"));
        assert_eq!(presets.store.presets, LaserPower::Diode10W.starter_presets());
        assert!(presets.starter.is_none());

        pick(&mut presets, LaserPower::Diode20W);
        click_label(&mut presets, &ctx, &i18n::t("presets.starter.load"));
        assert!(presets.pending.is_some());
        starter_frame(&mut presets, &ctx, vec![]).drop_without_applying_deltas();
        click_label(&mut presets, &ctx, &i18n::t("presets.replace_all"));
        assert!(presets.pending.as_ref().unwrap().replace.iter().all(|&replace| replace));
        click_label(&mut presets, &ctx, &i18n::t("presets.apply_btn"));
        assert_eq!(presets.store.presets, LaserPower::Diode20W.starter_presets());
        assert!(presets.pending.is_none());

        pick(&mut presets, LaserPower::Co2_40W);
        click_label(&mut presets, &ctx, &i18n::t("dialog.cancel"));
        assert!(presets.starter.is_none());
        assert_eq!(presets.store.presets, LaserPower::Diode20W.starter_presets());
    }
}
