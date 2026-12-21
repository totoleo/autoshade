//! The default workspace. The full gallery tools and professional column
//! remain reachable without putting either in the browsing path.
use super::*;
use crate::logic::{Action, gallery::GalleryAction};
use crate::view::Key;

fn composing(ui: &Ui, focused: bool, ime: &mut bool) -> bool {
    if !focused {
        *ime = false;
        return false;
    }
    ui.input(|i| {
        let mut block = *ime;
        for e in &i.events {
            if let Event::Ime(event) = e {
                block = true;
                *ime = matches!(event, ImeEvent::Preedit(s) if !s.is_empty());
            }
        }
        block
    })
}

fn photo_label(path: &std::path::Path, root: Option<&std::path::Path>) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if let Some(parent) = path.parent()
        && root.is_some_and(|r| r != parent && parent.starts_with(r))
        && let Some(folder) = parent.file_name()
    {
        return format!("{} / {name}", folder.to_string_lossy());
    }
    name.into_owned()
}

fn targets(lang: Lang) -> [(Option<&'static str>, &'static str); 7] {
    [
        (None, tr(lang, K_PHOTO_AUTO)),
        (Some("global"), tr(lang, K_PHOTO_WHOLE)),
        (Some("face"), tr(lang, K_PHOTO_FACE)),
        (Some("eyes"), tr(lang, K_PHOTO_EYES)),
        (Some("subject"), tr(lang, K_PHOTO_SUBJECT)),
        (Some("sky"), tr(lang, K_PHOTO_SKY)),
        (Some("background"), tr(lang, K_PHOTO_BACKGROUND)),
    ]
}

fn parameter(lang: Lang, dial: &str) -> String {
    if let Some(c) = crate::controls::find(dial) {
        let label = tr(lang, c.label());
        let primary = match dial.split('_').nth(1) {
            Some("red") => Some(K_DEVELOP_RED_PRIMARY),
            Some("green") => Some(K_DEVELOP_GREEN_PRIMARY),
            Some("blue") => Some(K_DEVELOP_BLUE_PRIMARY),
            _ => None,
        };
        if dial.starts_with("cal_")
            && let Some(primary) = primary
        {
            return format!("{} {label}", tr(lang, primary));
        }
        return label.into();
    }
    match dial {
        "warmth" => tr(lang, K_NORMAL_WARMTH).into(),
        "sharpening" => tr(lang, K_DEVELOP_SHARPENING).into(),
        "grain" => tr(lang, K_DEVELOP_GRAIN).into(),
        "sharpness" => tr(lang, K_DEVELOP_SHARPNESS).into(),
        "hue" => tr(lang, K_DEVELOP_HUE_SHIFT).into(),
        "toning_hue" => tr(lang, K_DEVELOP_COLOR_TINT_HUE).into(),
        "toning_amount" => tr(lang, K_DEVELOP_COLOR_TINT).into(),
        _ => {
            if let Some((axis, band)) = dial.split_once('_')
                && let Some(name) = HSL_BANDS.iter().find(|b| b.eq_ignore_ascii_case(band))
            {
                let axis = match axis {
                    "gray" => tr(lang, K_DEVELOP_B_W_MIX),
                    "hue" => tr(lang, K_DEVELOP_HUE),
                    "saturation" => tr(lang, K_DEVELOP_SATURATION),
                    "luminance" => tr(lang, K_DEVELOP_LUMINANCE),
                    _ => return dial.into(),
                };
                format!("{} {axis}", tr(lang, *name))
            } else {
                dial.into()
            }
        }
    }
}

fn grade_summary(lang: Lang, value: &serde_json::Value) -> String {
    let mut items = vec![tr(lang, K_DEVELOP_COLOR_GRADING).to_string()];
    for field in &autoshade::advisor::catalogue::COLOR_GRADE_FIELDS {
        let key = field.field();
        let Some(v) = value[key].as_f64() else { continue };
        let label = match key.split_once('_') {
            Some((wheel, component)) => {
                let wheel = match wheel {
                    "shadow" => K_DEVELOP_SHADOWS,
                    "midtone" => K_DEVELOP_MIDTONES,
                    "highlight" => K_DEVELOP_HIGHLIGHTS,
                    _ => K_DEVELOP_GLOBAL,
                };
                let component = match component {
                    "hue" => K_DEVELOP_HUE,
                    "sat" => K_DEVELOP_SATURATION,
                    _ => K_DEVELOP_LUMINANCE,
                };
                format!("{} {}", tr(lang, wheel), tr(lang, component))
            }
            None => parameter(lang, field.name),
        };
        let unit = if key.ends_with("_hue") { "°" } else { "" };
        let amount = format!("{v:.2}");
        let amount = amount.trim_end_matches('0').trim_end_matches('.');
        items.push(format!("{label} {amount}{unit}"));
    }
    items.join("  ·  ")
}

pub(super) fn adjustment_summary(lang: Lang, turn: &Turn) -> String {
    let areas = targets(lang);
    let area_name = |target: &str| {
        let (area, suffix) =
            target.split_once(' ').map_or((target, String::new()), |(area, n)| (area, format!(" {n}")));
        let name = match area {
            "linear" => format!("{}{suffix}", tr(lang, K_DEVELOP_LINEAR)),
            "radial" => format!("{}{suffix}", tr(lang, K_DEVELOP_RADIAL)),
            "layer" => format!("{}{suffix}", tr(lang, K_DEVELOP_MASK)),
            _ => areas.iter().find(|(key, _)| *key == Some(target)).map_or(target, |(_, name)| *name).to_owned(),
        };
        if turn.inverted(target) { format!("{} {name}", tr(lang, K_DEVELOP_INVERT)) } else { name }
    };
    let mut previous = None;
    let mut lines = Vec::new();
    if let Some((index, before)) = turn.restored {
        let key = if before { K_PHOTO_RESTORED_BEFORE } else { K_PHOTO_RESTORED_AFTER };
        lines.push(trf(lang, key, &[("turn", &index.to_string())]));
    }
    if let Some(name) = &turn.preset {
        lines.push(format!("{}  {name}", tr(lang, K_PHOTO_PRESETS)));
    }
    if let Some(aspect) = &turn.aspect {
        lines.push(format!("{}  {aspect}", tr(lang, K_DEVELOP_CROP)));
    }
    if let Some(rect) = turn.crop {
        let w = (rect.right - rect.left) * 100.;
        let h = (rect.bottom - rect.top) * 100.;
        lines.push(format!("{}  {w:.1}% × {h:.1}%", tr(lang, K_DEVELOP_CROP)));
    }
    if let Some(angle) = turn.straighten_deg {
        lines.push(format!("{}  {angle:+.2}°", tr(lang, K_DEVELOP_STRAIGHTEN)));
    }
    if turn.repair_count() > 0 {
        lines.push(format!("{}  ×{}", tr(lang, K_RETOUCH_HEAL_PIXEL), turn.repair_count()));
    }
    for (target, key, value) in turn.settings() {
        let area = area_name(target);
        let item = match key {
            "color_grade" => grade_summary(lang, value),
            "geometry" => {
                tr(lang, if value["kind"] == "linear" { K_DEVELOP_LINEAR } else { K_DEVELOP_RADIAL }).into()
            }
            "enabled" => tr(lang, if value == true { K_ACTIONS_ON } else { K_ACTIONS_OFF }).into(),
            "range" => match value["kind"].as_str() {
                Some("luminance") => tr(lang, K_DEVELOP_LUMINANCE_RANGE).into(),
                Some("color") => tr(lang, K_DEVELOP_COLOR_RANGE).into(),
                _ => format!("{} {}", tr(lang, K_DEVELOP_RANGE), tr(lang, K_DEVELOP_NONE)),
            },
            "convert_to_grayscale" => {
                tr(lang, if value == true { K_DEVELOP_BLACK_WHITE } else { K_DEVELOP_COLOR }).into()
            }
            "post_crop_vignette_style" => format!("{} {value}", parameter(lang, key)),
            _ => {
                let channel = match key {
                    "red_curve" => "R ",
                    "green_curve" => "G ",
                    "blue_curve" => "B ",
                    _ => "",
                };
                let n = value.as_array().map_or(0, Vec::len);
                let points = trf(lang, K_RECIPES_POINTS, &[("n", &n.to_string())]);
                format!("{channel}{} {points}", tr(lang, K_DEVELOP_CURVE))
            }
        };
        lines.push(format!("{area}   {item}"));
    }
    let mut summary = lines.join("\n");
    for (target, dial, v) in turn.adjustments() {
        if previous != Some(target) {
            if !summary.is_empty() {
                summary.push('\n');
            }
            summary.push_str(&area_name(target));
            summary.push_str("   ");
            previous = Some(target);
        } else {
            summary.push_str("  ·  ");
        }
        let amount = if dial == "exposure_ev" {
            format!("{v:+.2} EV")
        } else if dial == "toning_hue" {
            format!("{v:+.1}°")
        } else if (v.round() - v).abs() < 0.005 {
            format!("{v:+.0}")
        } else {
            format!("{v:+.2}")
        };
        summary.push_str(&format!("{} {amount}", parameter(lang, dial)));
    }
    summary
}

impl Commands<'_> {
    pub(crate) fn show_grid(&self) -> bool {
        !self.workspace.gal().gallery.is_empty()
            && (self.workspace.ui().photo_editor.grid || self.editor.photo().src_path.is_none())
    }

    pub(crate) fn photo_menu(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let present = self.editor.photo().src_path.is_some();
        ui.menu_button(Text::new("···").strong().size(18.), |ui| {
            ui.set_min_width(156.);
            let state = &mut self.workspace.ui_mut().photo_editor;
            if ui.selectable_label(state.manual, tr(lang, K_PHOTO_MANUAL)).clicked() {
                state.manual = !state.manual;
                ui.close();
            }
            if present && ui.selectable_label(state.variants, tr(lang, K_PHOTO_VERSIONS)).clicked() {
                state.variants = !state.variants;
                ui.close();
            }
            if ui.selectable_label(state.library_tools, tr(lang, K_PHOTO_GALLERY_TOOLS)).clicked() {
                state.library_tools = !state.library_tools;
                state.grid = false;
                ui.close();
            }
            if ui.button(tr(lang, K_PHOTO_LIBRARY)).clicked() {
                self.open_recipe_library();
                ui.close();
            }
            ui.rule();
            for (label, action) in [
                (tr(lang, K_APP_OPEN_PHOTO), GalleryAction::OpenPhotoFile),
                (tr(lang, K_APP_OPEN_FOLDER), GalleryAction::OpenFolder),
            ] {
                if ui.add_enabled(!self.workspace.busy(), Button::new(label)).clicked() {
                    ui.close();
                    if matches!(action, GalleryAction::OpenPhotoFile) {
                        self.workspace.gal_mut().selected = None;
                    }
                    self.apply_actions(vec![Action::Gallery(action)]);
                }
            }
            ui.rule();
            if ui.button(tr(lang, K_APP_SETTINGS)).clicked() {
                self.load_settings_form();
                self.workspace.ui_mut().show_settings = true;
                ui.close();
            }
            if ui.button(tr(lang, K_APP_KEYBOARD_SHORTCUTS_F1)).clicked() {
                self.workspace.ui_mut().show_shortcuts = true;
                ui.close();
            }
        })
        .response
        .on_hover_text(tr(lang, K_PHOTO_MORE));
    }

    pub(crate) fn photo_toolbar(&mut self, ui: &mut Ui, ready: bool) {
        let lang = self.lang;
        let open = self.editor.photo().src_path.is_some();
        let folder = !self.workspace.gal().gallery.is_empty();
        let grid = self.show_grid();
        ui.label(Text::new("AutoShade").strong().size(16.));
        ui.gap(10.);
        if action(ui, !self.workspace.busy(), tr(lang, K_PHOTO_GALLERY)).clicked() {
            if folder && open {
                self.workspace.ui_mut().photo_editor.grid = !grid;
            } else {
                self.apply_actions(vec![Action::Gallery(GalleryAction::OpenFolder)]);
            }
        }
        if grid {
            if open && action(ui, true, tr(lang, K_PHOTO_EDIT)).clicked() {
                self.workspace.ui_mut().photo_editor.grid = false;
            }
            if action(ui, !self.workspace.busy(), tr(lang, K_APP_OPEN_FOLDER)).clicked() {
                self.apply_actions(vec![Action::Gallery(GalleryAction::OpenFolder)]);
            }
        } else if let Some(path) = self.editor.photo().src_path.as_ref() {
            let name = photo_label(path, self.workspace.gal().gallery_dir.as_deref());
            let undo = [tr(lang, K_APP_UNDO), tr(lang, K_APP_REDO)];
            let export = [tr(lang, K_PHOTO_EXPORT), "▾"];
            let controls = group_width(ui, &undo, 0)
                + group_width(ui, &export, 0)
                + group_width(ui, &[tr(lang, K_PHOTO_COMPARE), tr(lang, K_PHOTO_SAVE), "···"], 0)
                + ui.spacing().item_spacing.x * 5.;
            let w = ui.available_rect_before_wrap().width() - controls;
            if w > 88. {
                ui.add_sized([w, row_h(ui)], Label::new(Text::new(name).weak()).truncate())
                    .on_hover_text(path.display().to_string());
            }
            let ctx = Ctx::from_ref(ui.ctx());
            group(ui, &undo, 0, |ui| {
                if action(ui, ready && !self.editor.session().hist.undo_stack.is_empty(), tr(lang, K_APP_UNDO))
                    .on_hover_text(tr(lang, K_APP_CTRL_Z_UNDO_THE_LAST_EDIT))
                    .clicked()
                {
                    self.editor.undo(self.workspace, lang, &ctx);
                }
                if action(ui, ready && !self.editor.session().hist.redo_stack.is_empty(), tr(lang, K_APP_REDO))
                    .on_hover_text(tr(lang, K_APP_CTRL_Y_REDO_THE_UNDONE_EDIT))
                    .clicked()
                {
                    self.editor.redo(self.workspace, lang, &ctx);
                }
            });
            let pair = self.workspace.view().mode == ViewMode::SideBySide;
            if ui
                .selectable_label(pair, tr(lang, K_PHOTO_COMPARE))
                .on_hover_text(tr(lang, K_APP_BEFORE_AFTER_SIDE_BY_SIDE))
                .clicked()
            {
                self.workspace.view_mut().mode = if pair { ViewMode::AfterOnly } else { ViewMode::SideBySide };
            }
            if action(ui, ready, tr(lang, K_PHOTO_SAVE))
                .on_hover_text(tr(lang, K_APP_CTRL_S_SAVE_THIS_PHOTO_S_DEVELOP_RECIPE_A_LIGHTR))
                .clicked()
            {
                self.save_xmp();
            }
            group(ui, &export, 0, |ui| {
                self.export_button(ui, ready, tr(lang, K_PHOTO_EXPORT));
            });
        }
        self.photo_menu(ui);
    }

    /// Same decoder queue and eviction window for the grid and one-column filmstrip.
    pub(crate) fn photo_grid(&mut self, ui: &mut Ui, large: bool) {
        let count = self.workspace.gal().gallery.len();
        if count == 0 {
            return;
        }
        let width = ui.avail_width();
        let gap = 8.;
        let cols = if large { ((width / 190.) as usize).max(1) } else { 1 };
        let tile = ((width - gap * (cols as f32 - 1.)) / cols as f32).floor().min(265.);
        let height = (tile * 0.72).round() + if large { 22. } else { 34. };
        let colors = self.workspace.ui().theme.colors();
        let mut scroll = ScrollArea::vertical().id_salt(("photos", large)).auto_shrink([false, false]);
        if let Some(i) = self.workspace.gal_mut().gallery_scroll_to.take() {
            scroll = scroll.vertical_scroll_offset(
                ((i / cols) as f32 * (height + gap) - ui.available_height() * 0.4).max(0.),
            );
        }
        let mut commands = Vec::new();
        let mut visible = 0..0;
        let gal = self.workspace.gal();
        let ready = !self.workspace.busy();
        let mut open = None;
        ui.spacing_mut().item_spacing = vec2(gap, gap);
        scroll.show_rows(ui, height, count.div_ceil(cols), |ui, rows| {
            visible = rows.start * cols..(rows.end * cols).min(count);
            for row in rows {
                ui.row(|ui| {
                    for i in row * cols..((row + 1) * cols).min(count) {
                        let path = &gal.gallery[i];
                        let selected = self.editor.photo().src_path.as_ref() == Some(path);
                        let (rect, resp) = ui.allocate_exact_size(vec2(tile, height), Sense::click());
                        let rect = rect.shrink(1.);
                        let marked = gal.multi_sel.contains(&i);
                        if marked || selected || resp.hovered() || resp.has_focus() {
                            ui.painter().rect_filled(
                                rect,
                                5.,
                                if selected { colors.sel_bg } else { colors.sel_bg_dim },
                            );
                        }
                        if marked || selected || resp.has_focus() {
                            ui.painter().rect_stroke(
                                rect,
                                5.,
                                Stroke::new(if marked { 3. } else { 1.3 }, colors.accent_text),
                                StrokeKind::Inside,
                            );
                        }
                        let name = photo_label(path, gal.gallery_dir.as_deref());
                        let name = if large { name } else { name.replace(" / ", "\n") };
                        let label = ui.painter().layout(
                            name,
                            FontId::proportional(11.),
                            ui.visuals().text_color(),
                            f32::INFINITY,
                        );
                        if let Some(tex) = gal.thumbs.get(&i) {
                            let caption = label.size().y + 7.;
                            let size = fit_in(tex.size_vec2(), rect.width() - 10., rect.height() - caption - 9.);
                            let art = Rect::from_center_size(rect.center() - vec2(0., caption * 0.5), size);
                            ui.painter().image(
                                tex.id(),
                                art,
                                Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
                                Color32::WHITE,
                            );
                        } else {
                            commands.push(Action::Gallery(GalleryAction::ThumbNeeded(i)));
                        }
                        let pos = pos2(
                            (rect.center().x - label.size().x * 0.5).max(rect.left() + 4.),
                            rect.bottom() - label.size().y - 6.,
                        );
                        ui.painter_at(rect.shrink(4.)).galley(pos, label, ui.visuals().text_color());
                        if marked {
                            ui.painter().circle_filled(rect.left_top() + vec2(11., 11.), 5., colors.accent_text);
                        }
                        if resp
                            .on_hover_text(format!("{}\n{}", path.display(), tr(self.lang, K_PHOTO_MULTI_TIP)))
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                            && ready
                        {
                            if ui.input(|input| input.modifiers.command || input.modifiers.ctrl) {
                                commands.push(Action::Gallery(GalleryAction::Click { index: i, multi: true }));
                            } else {
                                open = Some(i);
                            }
                        }
                    }
                });
            }
        });
        if let Some(keep) = logic::gallery::trim_window(visible, gal.thumbs.len(), logic::gallery::THUMB_TEX_CAP) {
            commands.push(Action::Gallery(GalleryAction::Trim { start: keep.start, end: keep.end }));
        }
        if let Some(index) = open {
            self.workspace.ui_mut().photo_editor.grid = false;
            if self.editor.photo().src_path.as_ref() != self.workspace.gal().gallery.get(index) {
                commands.push(Action::Gallery(GalleryAction::Click { index, multi: false }));
            }
        }
        self.apply_actions(commands);
    }

    fn save_preset_button(&mut self, ui: &mut Ui) {
        if action(ui, self.can_edit_photo(), tr(self.lang, K_PHOTO_SAVE_PRESET))
            .on_hover_text(tr(self.lang, K_PHOTO_SAVE_PRESET_TIP))
            .clicked()
        {
            self.begin_save_preset("", false);
        }
    }

    pub(crate) fn save_preset_dialog(&mut self, ctx: &Ctx) {
        if self.workspace.ui().confirm_quit {
            return;
        }
        let Some(mut form) = self.workspace.ui_mut().photo_editor.naming.take() else {
            return;
        };
        let lang = self.lang;
        let id = Id::new("photo_preset_name");
        let mut save = false;
        let mut cancel = false;
        let dialog = Modal::new(Id::new("save_photo_preset")).show(ctx, |ui| {
            ui.set_width(334.);
            ui.label(Text::new(tr(lang, K_PHOTO_SAVE_PRESET)).strong().size(16.));
            ui.gap(6.);
            let focused = ui.memory(|m| m.has_focus(id));
            let block = composing(ui, focused, &mut form.ime);
            let enter = focused && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            let mut edit = TextEdit::singleline(&mut form.name)
                .id(id)
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(9, 7))
                .hint_text(tr(lang, K_PHOTO_PRESET_NAME))
                .show(ui);
            if std::mem::take(&mut form.focus) {
                edit.response.request_focus();
                if form.error.is_none() && !form.name.is_empty() {
                    edit.state.cursor.set_char_range(Some(CCursorRange::select_all(&edit.galley)));
                    edit.state.store(ctx, id);
                }
            } else if enter && block {
                edit.response.request_focus();
            }
            if edit.response.changed() {
                form.error = None;
            }
            let local = crate::persist::unresolved_develop_masks(&form.entry);
            if local > 0 {
                ui.weak(trf(lang, K_PHOTO_PRESET_AREAS, &[("n", &local.to_string())]));
            }
            if form.omitted_masks > 0 {
                let omitted = trf(lang, K_DEVELOP_LOCAL_MASKS, &[("n", &form.omitted_masks.to_string())]);
                ui.weak(trf(lang, K_PHOTO_PRESET_SKIP, &[("items", &omitted)]));
            }
            if !form.losses.is_empty() {
                let omitted = crate::recipe_actions::recipe_losses(lang, form.losses);
                ui.weak(trf(lang, K_PHOTO_PRESET_SKIP, &[("items", &omitted)]));
            }
            let empty = form.entry.is_noop();
            if empty {
                ui.weak(tr(lang, K_PHOTO_PRESET_EMPTY));
            }
            if let Some(error) = &form.error {
                ui.colored_label(self.workspace.ui().theme.colors().toast_err_fg, error);
            }
            ui.gap(8.);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ready = !empty && !block && !form.name.trim().is_empty() && !self.workspace.busy();
                save = primary(ui, ready, tr(lang, K_PHOTO_CREATE_PRESET)).clicked() || (ready && enter);
                cancel = ui.button(tr(lang, K_ACTIONS_CANCEL)).clicked();
            });
        });
        if cancel || dialog.should_close() {
            ctx.memory_mut(|m| m.surrender_focus(id));
            return;
        }
        if save {
            match self.create_preset(&form.name, &form.entry) {
                Ok(name) => {
                    ctx.memory_mut(|m| m.surrender_focus(id));
                    self.workspace.set_status(trf(lang, K_PHOTO_PRESET_SAVED, &[("name", &name)]));
                    return;
                }
                Err(e) => {
                    form.error = Some(e);
                    form.focus = true;
                }
            }
        }
        self.workspace.ui_mut().photo_editor.naming = Some(form);
    }

    fn preset_header(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let count = self.workspace.rlib().recipes.len();
        ui.row(|ui| {
            ui.label(Text::new(tr(lang, K_PHOTO_PRESETS)).strong());
            if self.workspace.ui().photo_editor.preparing_presets() {
                ui.spinner();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("···").on_hover_text(tr(lang, K_PHOTO_LIBRARY)).clicked() {
                    self.open_recipe_library();
                }
            });
        });
        self.save_preset_button(ui);
        if count == 0 {
            return;
        }
        let state = &mut self.workspace.ui_mut().photo_editor;
        let mut personal = state.personal(count);
        ui.row(|ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            ui.selectable_value(&mut personal, true, tr(lang, K_PHOTO_MY_PRESETS));
            ui.selectable_value(&mut personal, false, tr(lang, K_PHOTO_BUILT_IN));
        });
        if personal != state.personal(count) {
            state.personal = Some(personal);
            state.tiles.invalidate();
        }
        let pages = count.div_ceil(Preset::PAGE);
        if personal && pages > 1 {
            state.page = state.page.min(pages - 1);
            ui.row(|ui| {
                if action(ui, state.page > 0, "←").clicked() {
                    state.page -= 1;
                    state.tiles.invalidate();
                }
                ui.label(format!("{} / {pages}", state.page + 1));
                if action(ui, state.page + 1 < pages, "→").clicked() {
                    state.page += 1;
                    state.tiles.invalidate();
                }
            });
        }
    }

    fn preset_row(&mut self, ui: &mut Ui, horizontal: bool) {
        let lang = self.lang;
        self.refresh_presets();
        if self.workspace.ui().photo_editor.catalogue_loading {
            return;
        }
        let choices = self.preset_choices();
        let ready = self.can_edit_photo();
        let active = self.editor.session().hist.committed.preset.as_ref();
        let state = &mut self.workspace.ui_mut().photo_editor;
        if state.tiles.failed {
            ui.label(tr(lang, K_PHOTO_CANCEL_PREVIEW));
            if ui.button(tr(lang, K_PHOTO_RETRY)).clicked() {
                state.tiles.invalidate();
            }
            return;
        }
        let wide =
            if horizontal { ((ui.avail_width() - 40.) / 5.).clamp(84., 146.) } else { ui.avail_width() - 4. };
        let height = if horizontal { 94. } else { (ui.available_height() / 5. - 8.).clamp(96., 146.) };
        let mut selected = None;
        let uv = match &self.editor.doc().recipe.crop {
            Some(c) => Rect::from_two_pos(pos2(c.left, c.top), pos2(c.right, c.bottom)),
            None => Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
        };
        let accent = ui.visuals().selection.stroke.color;
        for (i, choice) in choices.into_iter().enumerate() {
            let (rect, resp) = ui.allocate_exact_size(vec2(wide, height), Sense::click());
            let name = choice.name(lang);
            let hovered = resp.hovered() && ui.input(|i| i.pointer.hover_pos().is_some_and(|p| rect.contains(p)));
            let is_active = active == Some(&choice);
            if is_active || hovered || resp.has_focus() {
                ui.painter().rect_filled(rect, 6., ui.visuals().widgets.hovered.weak_bg_fill);
                ui.painter().rect_stroke(rect, 6., Stroke::new(1., accent), StrokeKind::Inside);
            }
            let mut needs_area = false;
            if let Some(Some((tex, local))) = state.tiles.textures.get(i) {
                let size = fit_in(tex.size_vec2() * uv.size(), wide - 10., height - 29.);
                let art = Rect::from_center_size(rect.center() - vec2(0., 10.), size);
                ui.painter().image(tex.id(), art, uv, Color32::WHITE);
                needs_area = *local;
                if needs_area {
                    let tag = Rect::from_min_size(rect.min + vec2(5., 5.), vec2(44., 18.));
                    ui.painter().rect_filled(tag, 4., Color32::from_black_alpha(200));
                    ui.painter().text(
                        tag.center(),
                        Align2::CENTER_CENTER,
                        tr(lang, K_PHOTO_PRESET_LOCAL),
                        FontId::proportional(11.),
                        Color32::WHITE,
                    );
                }
                if ready && hovered && !is_active {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    state.preview = Some(tex.clone());
                }
            }
            let font = FontId::proportional(13.);
            let shown = crate::panels::recipes::truncate_to(ui, name, font.clone(), wide - 10.);
            ui.painter().text(
                rect.center_bottom() - vec2(0., 13.),
                Align2::CENTER_CENTER,
                &shown,
                font,
                if is_active { accent } else { ui.visuals().text_color() },
            );
            if needs_area {
                resp.clone().on_hover_text(format!("{name}\n{}", tr(lang, K_PHOTO_PRESET_LOCAL_TIP)));
            } else if shown != name {
                resp.clone().on_hover_text(name);
            }
            if ready && resp.clicked() {
                selected = Some(choice);
            }
        }
        if let Some(preset) = selected {
            self.apply_preset(preset);
        }
    }

    fn preset_panel(&mut self, ctx: &Ctx, bottom: bool) {
        if bottom {
            let many = self.workspace.rlib().recipes.len() > Preset::PAGE;
            TopBottomPanel::bottom("preset_footer").exact_height(if many { 132. } else { 106. }).show(ctx, |ui| {
                ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                    ui.column(|ui| {
                        ui.set_width(146.);
                        self.preset_header(ui);
                    });
                    ScrollArea::horizontal().id_salt("film_looks").show(ui, |ui| {
                        ui.horizontal_top(|ui| self.preset_row(ui, true));
                    });
                });
            });
        } else {
            SidePanel::right("preset_side").exact_width(154.).resizable(false).show(ctx, |ui| {
                self.preset_header(ui);
                ui.gap(6.);
                ScrollArea::vertical()
                    .id_salt("preset_list")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.preset_row(ui, false));
            });
        }
    }

    fn edit_history(&mut self, ui: &mut Ui) {
        let hist = &self.editor.session().hist;
        if hist.undo_stack.is_empty() {
            ui.weak(tr(self.lang, K_PHOTO_NO_TURNS));
        } else {
            ScrollArea::vertical()
                .id_salt("edit_steps")
                .max_height(ui.available_height())
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for (prev, step) in
                        hist.undo_stack.iter().zip(hist.undo_stack.iter().skip(1).chain([&hist.committed]))
                    {
                        if let Some(turn) = &step.turn {
                            ui.label(Text::new(&turn.request).strong());
                            ui.label(Text::new(adjustment_summary(self.lang, turn)).weak());
                        } else if let Some(preset) = &step.preset {
                            ui.label(preset.name(self.lang));
                        } else {
                            let changed = crate::controls::tables()
                                .into_iter()
                                .flatten()
                                .filter_map(|c| {
                                    let value = c.read(&step.recipe);
                                    (value != c.read(&prev.recipe))
                                        .then(|| format!("{} {value}", tr(self.lang, c.label())))
                                })
                                .collect::<Vec<_>>();
                            let label = tr(self.lang, K_PHOTO_MANUAL_STEP);
                            if changed.is_empty() {
                                ui.weak(label);
                            } else {
                                ui.weak(format!("{label} · {}", changed.join("    ")));
                            }
                        }
                    }
                });
        }
    }

    fn conversation_history(&mut self, ui: &mut Ui, ready: bool) {
        use session::Operation;
        let lang = self.lang;
        let mut action = None;
        let mut remember = false;
        let state = &mut self.workspace.ui_mut().photo_editor;
        let chat = &mut state.conversation;
        if chat.visible {
            ui.row_wrapped(|ui| {
                if let Some(op) = &chat.retry {
                    if ui.add_enabled(ready, Button::new(tr(lang, K_PHOTO_RETRY_SESSION))).clicked() {
                        action = Some(op.clone());
                    }
                } else {
                    ui.enabled(ready, |ui| {
                        if ui.button(tr(lang, K_PHOTO_NEW_SESSION)).clicked() {
                            chat.fresh();
                            state.series = None;
                            state.reply = None;
                            state.retry = false;
                        }
                        ui.menu_button(tr(lang, K_PHOTO_SESSIONS), |ui| {
                            if let Some(view) = &chat.view
                                && let Some(sessions) = &view.sessions
                                && !sessions.is_empty()
                            {
                                ui.set_max_width(380.);
                                ScrollArea::vertical().max_height(240.).show(ui, |ui| {
                                    for item in sessions {
                                        let label =
                                            format!("{} · {}", item.time.get(..10).unwrap_or(""), item.title);
                                        ui.push_id(&item.id, |ui| {
                                            if ui.selectable_label(item.id == view.id, label).clicked() {
                                                action = Some(Operation::Select { id: item.id.clone() });
                                                ui.close();
                                            }
                                        });
                                    }
                                });
                            } else {
                                ui.weak(tr(lang, K_PHOTO_EMPTY_SESSION));
                            }
                        });
                        remember = ui
                            .button(tr(lang, K_PHOTO_APPROVE_CURRENT))
                            .on_hover_text(tr(lang, K_PHOTO_REFERENCE_TIP))
                            .clicked();
                    });
                }
            });
            if let Some(view) = &chat.view {
                if view.lines.is_empty() {
                    ui.weak(tr(lang, K_PHOTO_EMPTY_SESSION));
                } else {
                    ScrollArea::vertical()
                        .id_salt(("chat", &view.id))
                        .max_height(148.)
                        .auto_shrink([false, true])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in &view.lines {
                                ui.push_id(&line.id, |ui| {
                                    ui.row_wrapped(|ui| {
                                        ui.weak(&line.photo.label);
                                        ui.label(Text::new(&line.request).strong());
                                        if let Some(frame) = &line.frame
                                            && ui
                                                .add_enabled(ready, Button::new(tr(lang, K_PHOTO_REFERENCE)))
                                                .clicked()
                                        {
                                            chat.pinned = Some((frame.clone(), line.photo.label.clone()));
                                            chat.visible = false;
                                        }
                                    });
                                    if line.kind == "cancelled" {
                                        ui.weak(tr(lang, K_PHOTO_STOPPED));
                                    } else if line.interrupted() {
                                        ui.weak(&line.reply);
                                    } else {
                                        ui.label(&line.reply);
                                    }
                                });
                            }
                        });
                }
            }
        }
        if let Some((_, name)) = &chat.pinned {
            let mut clear = false;
            ui.row_wrapped(|ui| {
                ui.label(trf(lang, K_PHOTO_REFERENCE_LABEL, &[("name", name)]));
                clear = ui.add_enabled(ready, Button::new(tr(lang, K_PHOTO_NO_REFERENCE))).clicked();
            });
            if clear {
                chat.pinned = None;
            }
        }
        if remember {
            self.workspace.ui_mut().photo_editor.reply = None;
            self.record_turn(
                "approved",
                tr(lang, K_PHOTO_APPROVE_CURRENT).into(),
                tr(lang, K_PHOTO_APPROVED).into(),
                None,
                None,
            );
        } else if let Some(op) = action {
            self.session_command(op);
        }
    }

    fn conversation_bar(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let editable = self.can_edit_photo();
        let ready = editable && !self.workspace.ui().photo_editor.session_pending();
        let selected = self.workspace.gal().multi_sel.len();
        let running = self.workspace.ui().photo_editor.dialogue_running();
        let local = self.services.local_model.borrow().settings.enabled
            || std::env::var_os("AUTOSHADE_DIALOGUE_PORT").is_some();
        let w = ui.avail_width().min(850.);
        let mut send = false;
        let mut list = false;
        let mut stop = false;
        ui.vertical_centered(|ui| {
            ui.set_width(w);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if self.workspace.ui().photo_editor.series.is_some() {
                    self.series_panel(ui);
                    if self.workspace.ui().photo_editor.series.as_ref().is_some_and(|s| !s.finished()) {
                        return;
                    }
                }
                self.conversation_history(ui, ready);
                if selected > 0 {
                    ui.row(|ui| {
                        ui.weak(trf(lang, K_PHOTO_MARKED, &[("n", &selected.to_string())]));
                        if ui.add_enabled(ready, Button::new(tr(lang, K_GALLERY_CLEAR_SELECTION))).clicked() {
                            self.apply_actions(vec![Action::Gallery(GalleryAction::ClearSelection)]);
                        }
                    });
                }
                if !self.workspace.ui().photo_editor.conversation.visible
                    && let Some(text) = self.workspace.ui().photo_editor.reply()
                {
                    ScrollArea::vertical().id_salt("photo_reply").max_height(92.).auto_shrink([false, true]).show(
                        ui,
                        |ui| {
                            ui.label(text);
                        },
                    );
                }
                if self.workspace.ui().photo_editor.conflict.is_some() {
                    ui.row_wrapped(|ui| {
                        let state = &mut self.workspace.ui_mut().photo_editor;
                        if ui.button(tr(lang, K_PHOTO_PREVIOUS)).is_pointer_button_down_on() {
                            state.preview = state.conflict.as_ref().map(|(texture, _)| texture.clone());
                        }
                        if ui.button(tr(lang, K_PHOTO_DISCARD)).clicked() {
                            state.conflict = None;
                            state.retry = false;
                        }
                    });
                }
                ui.row(|ui| {
                    let state = &mut self.workspace.ui_mut().photo_editor;
                    if ui.selectable_label(state.conversation.visible, tr(lang, K_PHOTO_CONVERSATION)).clicked() {
                        state.conversation.visible = !state.conversation.visible;
                        list = state.conversation.visible && ready && state.conversation.retry.is_none();
                        state.history = false;
                    }
                    if ui.selectable_label(state.history, tr(lang, K_PHOTO_HISTORY)).clicked() {
                        state.conversation.visible = false;
                        state.history = !state.history;
                    }
                    let scopes = targets(lang);
                    let label = scopes.iter().find(|(k, _)| *k == state.target).unwrap_or(&scopes[0]).1;
                    ui.enabled(!running, |ui| {
                        ui.menu_button(format!("{label} ▾"), |ui| {
                            for (key, name) in scopes {
                                if ui.selectable_value(&mut state.target, key, name).clicked() {
                                    ui.close();
                                }
                            }
                        });
                    });
                    let id = Id::new(("photo_dialogue", &state.card));
                    let focused = ui.memory(|m| m.has_focus(id));
                    let composing = composing(ui, focused, &mut state.ime);
                    let enter =
                        focused && !composing && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
                    let button = if running {
                        tr(lang, K_PHOTO_SEND_CANCEL)
                    } else if state.retry {
                        tr(lang, K_PHOTO_RETRY)
                    } else {
                        tr(lang, K_PHOTO_SEND)
                    };
                    let bw = if lang == Lang::Zh { 72. } else { 82. };
                    let width = (ui.avail_width() - bw - ui.spacing().item_spacing.x).max(72.);
                    let edit = ui
                        .column(|ui| {
                            ui.set_width(width);
                            ScrollArea::vertical()
                                .id_salt(id.with("lines"))
                                .min_scrolled_height(0.)
                                .max_height(86.)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.add_enabled(
                                        !running,
                                        TextEdit::multiline(&mut state.draft)
                                            .id(id)
                                            .desired_width(f32::INFINITY)
                                            .desired_rows(1)
                                            .margin(Margin::symmetric(9, 7))
                                            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                                            .hint_text(tr(lang, K_PHOTO_MESSAGE)),
                                    )
                                })
                                .inner
                        })
                        .inner;
                    if edit.changed() {
                        state.retry = false;
                    }
                    let enabled = editable
                        && state.conversation.accepts_request()
                        && !state.draft.trim().is_empty()
                        && !composing;
                    if running {
                        stop = action_in(ui, vec2(bw, 32.), true, button).clicked();
                    } else {
                        let tip = if local { K_PHOTO_OFFLINE } else { K_PHOTO_PRIVATE };
                        let response = primary_in(ui, vec2(bw, 32.), enabled, button).on_hover_text(trf(
                            lang,
                            tip,
                            &[("calls", &dialogue::MAX_CALLS.to_string())],
                        ));
                        send = enabled && (enter || response.clicked());
                        if send {
                            edit.surrender_focus();
                        }
                    }
                });
            });
        });
        if list {
            let id = self.workspace.ui().photo_editor.conversation.id();
            self.session_command(session::Operation::List { id });
        }
        if stop {
            let state = &mut self.workspace.ui_mut().photo_editor;
            if state.conversation.resume.take().is_some() {
                state.retry = true;
            } else {
                self.cancel_generative();
            }
        }
        if send {
            self.send_dialogue();
        }
    }

    pub(crate) fn photo_panels(&mut self, ctx: &Ctx) {
        let open = self.editor.photo().src_path.is_some();
        let card = self.editor.preview_card();
        self.workspace.ui_mut().photo_editor.sync(card);
        self.flush_photo_history();
        self.advance_series();
        self.workspace.view_mut().controls_rect = None;
        if self.workspace.ui().panels_hidden {
            return;
        }
        if self.workspace.ui().photo_editor.library_tools {
            library_side_panel(ctx, |ui| self.with_panel(|v| v.gallery_panel(ui)));
        }
        if !open || self.show_grid() {
            return;
        }
        let state = &self.workspace.ui().photo_editor;
        if state.variants {
            TopBottomPanel::bottom("variants")
                .exact_height(AutoShadeApp::VARIANT_STRIP_H)
                .show(ctx, |ui| self.variant_strip(ui));
        }
        let manual = self.workspace.ui().photo_editor.manual;
        let width = ctx.available_rect().width();
        let bottom = width < 1190. || self.workspace.view().mode == ViewMode::SideBySide;
        if !self.workspace.ui().photo_editor.library_tools
            && !self.workspace.gal().gallery.is_empty()
            && width > if manual { 940. } else { 760. }
        {
            SidePanel::left("photo_film").exact_width(154.).resizable(false).show(ctx, |ui| {
                ui.row(|ui| {
                    if ui.button(tr(self.lang, K_PHOTO_BROWSE)).clicked() {
                        self.workspace.ui_mut().photo_editor.grid = true;
                    }
                    ui.weak(self.workspace.gal().gallery.len().to_string());
                });
                ui.gap(6.);
                self.photo_grid(ui, false);
            });
        }
        if manual {
            let panel = controls_side_panel(ctx, |ui| {
                ui.row(|ui| {
                    let state = &mut self.workspace.ui_mut().photo_editor;
                    ui.checkbox(&mut state.manual_default, tr(self.lang, K_PHOTO_PIN));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(tr(self.lang, K_PHOTO_HIDE)).clicked() {
                            state.manual = false;
                        }
                    });
                });
                ui.row(|ui| {
                    let state = &mut self.workspace.ui_mut().photo_editor;
                    ui.selectable_value(&mut state.all_tools, false, tr(self.lang, K_PHOTO_ADJUST));
                    ui.selectable_value(&mut state.all_tools, true, tr(self.lang, K_PHOTO_MORE));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.save_preset_button(ui));
                });
                ui.rule();
                self.controls_column(ui);
            });
            self.workspace.view_mut().controls_rect = Some(panel.response.rect);
        } else if !bottom {
            self.preset_panel(ctx, false);
        }
        if self
            .workspace
            .ui()
            .photo_editor
            .reply
            .as_ref()
            .is_some_and(|(start, _)| !start.matches(self.editor, self.workspace))
        {
            self.workspace.ui_mut().photo_editor.reply = None;
        }
        TopBottomPanel::bottom("photo_conversation")
            .resizable(false)
            .frame(Frame::side_top_panel(&ctx.style()).inner_margin(Margin::symmetric(12, 10)))
            .show(ctx, |ui| self.conversation_bar(ui));
        if self.workspace.ui().photo_editor.history {
            let hist = &self.editor.session().hist;
            let max = (ctx.available_rect().height() * 0.25).clamp(80., 158.);
            let line_height = 22.;
            let lines = hist
                .undo_stack
                .iter()
                .skip(1)
                .chain([&hist.committed])
                .take((max / line_height).ceil() as usize)
                .map(|s| s.turn.as_ref().map_or(1, |turn| 1 + adjustment_summary(self.lang, turn).lines().count()))
                .sum::<usize>();
            let h = (18. + line_height * lines as f32).min(max);
            TopBottomPanel::bottom("photo_history").exact_height(h).show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.set_width(ui.avail_width().min(850.));
                    ui.column(|ui| self.edit_history(ui));
                });
            });
        }
        if !manual && bottom {
            self.preset_panel(ctx, true);
        }
    }
}
