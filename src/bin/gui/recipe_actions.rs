//! The recipe library's business: listing, saving, applying, renaming and
//! deleting library entries, and the words those outcomes say.
//!
//! The window (`panels/recipes.rs`) draws and emits verbs; the import dialog
//! lives in `actions.rs` beside this file.

use crate::*;

impl Commands<'_> {


    /// The name a blank field saves under: the open photo's stem.
    fn recipe_default_name(&self) -> String {
        match self.editor.photo().src_path.as_deref() {
            Some(p) => autoshade::pipeline::stem(p).to_string(),
            None => tr(self.lang, K_ACTIONS_RECIPE).to_string(),
        }
    }

    pub(crate) fn create_preset(&mut self, name: &str, entry: &EditRecipe) -> Result<String, String> {
        use autoshade::recipe_library as library;
        if entry.is_noop() {
            return Err(tr(self.lang, K_PHOTO_PRESET_EMPTY).into());
        }
        let name = library::check_name(name).map_err(|e| recipe_name_error(self.lang, e))?;
        if library::exists(&name) {
            return Err(trf(self.lang, K_ACTIONS_A_RECIPE_NAMED_ALREADY_EXISTS, &[("name", &name)]));
        }
        library::create(&name, entry).map_err(|e| {
            trf(self.lang, K_ACTIONS_RECIPE_COULD_NOT_BE_SAVED, &[("name", &name), ("err", &e.to_string())])
        })?;
        self.workspace.refresh_recipes();
        self.workspace.rlib_mut().recipe_sel = Some(name.clone());
        if let Some(index) = self.workspace.rlib().recipes.iter().position(|r| r.name == name) {
            self.workspace.ui_mut().photo_editor.reveal_preset(index);
        }
        Ok(name)
    }

    pub(crate) fn save_current_recipe(&mut self) {
        if self.workspace.busy() || self.editor.photo().src_path.is_none() {
            return;
        }
        self.commit_pending_names();
        let typed = self.workspace.rlib().recipe_name_buf.trim();
        let name = if typed.is_empty() { self.recipe_default_name() } else { typed.to_string() };
        let (entry, losses) = autoshade::recipe_library::preset(&self.editor.doc().recipe);
        match self.create_preset(&name, &entry) {
            Ok(name) => {
                self.workspace.rlib_mut().recipe_name_buf.clear();
                self.report_recipe_saved(K_ACTIONS_SAVED_RECIPE, &name, losses);
            }
            Err(e) => self.workspace.recipe_status(false, e),
        }
    }

    fn report_recipe_saved(&mut self, key: autoshade::text::Key, name: &str, losses: autoshade::recipe_library::Losses) {
        let mut text = trf(self.lang, key, &[("name", name)]);
        if !losses.is_empty() {
            text.push_str(&format!(
                " — {} {}",
                tr(self.lang, K_ACTIONS_LEFT_OUT_WHAT_BELONGS_TO_THE_SOURCE_PHOTO),
                recipe_losses(self.lang, losses)
            ));
        }
        self.workspace.recipe_status(true, text);
    }

    pub(crate) fn apply_recipe_to_open(&mut self, name: &str) {
        if !self.workspace.busy() && self.editor.photo().src_path.is_some() {
            self.place_preset(crate::photo_editor::Preset::Saved(name.to_owned()));
        }
    }

    /// Write a library entry into the selected photos' develops (the paste
    /// path: recipe.json per photo, XMP for RAWs, nothing rendered).
    pub(crate) fn apply_recipe_to_selection(&mut self, name: &str) {
        if self.workspace.busy() {
            return;
        }
        let targets: Vec<PathBuf> = {
            let mut idx: Vec<usize> = self.workspace.gal().multi_sel.iter().copied().collect();
            idx.sort_unstable();
            idx.into_iter().filter_map(|i| self.workspace.gal().gallery.get(i).cloned()).collect()
        };
        if targets.is_empty() {
            return;
        }
        let entry = match autoshade::recipe_library::read(name) {
            Ok(r) => r,
            Err(e) => {
                let text = trf(self.lang, K_ACTIONS_RECIPE_COULD_NOT_BE_READ, &[("name", name), ("err", &e.to_string())]);
                self.workspace.recipe_status(false, text);
                return;
            }
        };
        self.commit_pending_names();
        self.start_paste_to(entry, None, targets, false);
    }

    /// Replace a library entry's content with the open photo's current look.
    pub(crate) fn update_recipe_from_open(&mut self, name: &str) {
        if self.workspace.busy() || self.editor.photo().src_path.is_none() {
            return;
        }
        self.commit_pending_names();
        let (entry, losses) = autoshade::recipe_library::preset(&self.editor.doc().recipe);
        if entry.is_noop() {
            self.workspace.recipe_status(false, tr(self.lang, K_PHOTO_PRESET_EMPTY).into());
            return;
        }
        match autoshade::recipe_library::replace(name, &entry) {
            Ok(()) => {
                self.workspace.refresh_recipes();
                self.report_recipe_saved(K_ACTIONS_UPDATED_RECIPE, name, losses);
            }
            Err(e) => {
                let text = trf(self.lang, K_ACTIONS_RECIPE_COULD_NOT_BE_SAVED, &[("name", name), ("err", &e.to_string())]);
                self.workspace.recipe_status(false, text);
            }
        }
    }

    /// Rename an entry (`from` -> `to`; the file moves with it).
    pub(crate) fn rename_recipe(&mut self, from: &str, to: &str) {
        let to = match autoshade::recipe_library::check_name(to) {
            Ok(name) => name,
            Err(e) => {
                let text = recipe_name_error(self.lang, e);
                self.workspace.recipe_status(false, text);
                return;
            }
        };
        if to == from {
            return;
        }
        if autoshade::recipe_library::exists(&to) {
            let text = trf(self.lang, K_ACTIONS_A_RECIPE_NAMED_ALREADY_EXISTS, &[("name", &to)]);
            self.workspace.recipe_status(false, text);
            return;
        }
        match autoshade::recipe_library::rename(from, &to) {
            Ok(()) => {
                self.workspace.refresh_recipes();
                self.workspace.rlib_mut().recipe_sel = Some(to.clone());
                let text = trf(self.lang, K_ACTIONS_RENAMED_TO, &[("name", &to)]);
                self.workspace.recipe_status(true, text);
            }
            Err(e) => {
                let text = trf(self.lang, K_ACTIONS_RECIPE_COULD_NOT_BE_RENAMED, &[("name", from), ("err", &e.to_string())]);
                self.workspace.recipe_status(false, text);
            }
        }
    }

    /// Delete an entry's file. The photos it was applied to keep their own
    /// saved develops — this removes the library copy only.
    pub(crate) fn delete_recipe(&mut self, name: &str) {
        match autoshade::recipe_library::delete(name) {
            Ok(()) => {
                self.workspace.refresh_recipes();
                self.workspace.rlib_mut().recipe_sel = None;
                self.workspace.rlib_mut().recipe_delete_armed = None;
                let text = trf(self.lang, K_ACTIONS_DELETED_RECIPE, &[("name", name)]);
                self.workspace.recipe_status(true, text);
            }
            Err(e) => {
                let text = trf(self.lang, K_ACTIONS_RECIPE_COULD_NOT_BE_DELETED, &[("name", name), ("err", &e.to_string())]);
                self.workspace.recipe_status(false, text);
            }
        }
    }
}

pub(crate) fn recipe_name_error(lang: Lang, e: autoshade::recipe_library::NameError) -> String {
    use autoshade::recipe_library::NameError as N;
    match e {
        N::Empty => tr(lang, K_ACTIONS_A_RECIPE_NEEDS_A_NAME).to_string(),
        N::TooLong => trf(
            lang,
            K_ACTIONS_THE_NAME_IS_LONGER_THAN_CHARACTERS,
            &[("n", &autoshade::store::MAX_STORE_NAME.to_string())],
        ),
        N::Illegal(c) => trf(lang, K_ACTIONS_THE_NAME_CANNOT_CONTAIN, &[("char", &c.to_string())]),
    }
}

pub(crate) fn recipe_losses(lang: Lang, losses: autoshade::recipe_library::Losses) -> String {
    let mut parts: Vec<String> = Vec::new();
    if losses.masks > 0 {
        parts.push(trf(lang, K_ACTIONS_BITMAP_MASK_S, &[("n", &losses.masks.to_string())]));
    }
    if losses.colour_field {
        parts.push(tr(lang, K_ACTIONS_THE_COLOUR_FIELD).to_string());
    }
    if losses.layers > 0 {
        parts.push(trf(lang, K_ACTIONS_FILL_LAYER_S, &[("n", &losses.layers.to_string())]));
    }
    if losses.lens_blur {
        parts.push(tr(lang, K_ACTIONS_THE_LENS_BLUR).to_string());
    }
    if losses.geometry {
        parts.push(tr(lang, K_ACTIONS_CROP_STRAIGHTEN).to_string());
    }
    if losses.repairs > 0 {
        parts.push(trf(lang, K_PHOTO_REPAIRS, &[("n", &losses.repairs.to_string())]));
    }
    parts.join(", ")
}
