//! Single-photo commands. A preview has no write path; an accepted adjustment
//! is an ordinary editor step, subject to the same save and close guards.
use crate::*;
use autoshade::harness::dialogue::{self, Turn};
use autoshade::recipe::Crop;
use autoshade::recipe_library;
use autoshade::render::{Plate, SourceFrame};
use std::sync::Weak;

use autoshade::harness::session;
mod conversation;
mod panels;
mod series;

type Card = (PathBuf, usize, String);

#[derive(Clone)]
pub(crate) struct Snapshot {
    card: Option<Card>,
    revision: u64,
    source_stamp: FileStamp,
    step: UndoStep,
}

impl Snapshot {
    pub(crate) fn capture(editor: &Editor, workspace: &WorkspaceView) -> Self {
        let step = editor.current_step(workspace);
        let source = step.origin.as_deref().or(editor.photo().src_path.as_deref());
        Self {
            card: editor.preview_card(),
            revision: editor.session().hist.revision,
            source_stamp: source.and_then(file_stamp),
            step,
        }
    }

    fn photo(&self) -> session::Photo {
        self.photo_with(&self.step.recipe)
    }

    fn source_id(&self) -> String {
        let r = EditRecipe { quarter_turns: self.step.recipe.quarter_turns, ..Default::default() };
        self.photo_with(&r).look
    }

    fn photo_with(&self, recipe: &EditRecipe) -> session::Photo {
        let (path, _, version) = self.card.as_ref().expect("open photo");
        session::Photo::of(path, version, self.step.origin.as_deref(), self.source_stamp, recipe)
    }

    pub(crate) fn session_recipe(
        &self,
        view: &session::View,
        turn: usize,
        before: bool,
    ) -> anyhow::Result<EditRecipe> {
        let raw = &self.card.as_ref().ok_or(dialogue::Refusal::Reference)?.0;
        view.recipe(raw, &self.photo(), turn, before, |r| self.photo_with(r))
    }

    pub(crate) fn matches(&self, editor: &Editor, workspace: &WorkspaceView) -> bool {
        let current = editor.current_step(workspace);
        self.card == editor.preview_card()
            && self.revision == editor.session().hist.revision
            && self.step.same_pixels(&current)
            && self.source_stamp
                == current.origin.as_deref().or(editor.photo().src_path.as_deref()).and_then(file_stamp)
            && self.step.keep_skin == current.keep_skin
            && self.step.recipe == current.recipe
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) manual: bool,
    pub(crate) manual_default: bool,
    pub(crate) all_tools: bool,
    pub(crate) variants: bool,
    pub(crate) library_tools: bool,
    pub(crate) grid: bool,
    pub(crate) analysis: Option<Snapshot>,
    card: Option<Card>,
    drafts: HashMap<Card, (String, Option<&'static str>)>,
    draft: String,
    target: Option<&'static str>,
    conversation: conversation::Conversation,
    series: Option<series::Series>,
    reply: Option<(Arc<Snapshot>, String)>,
    pending: Option<(u64, Arc<Snapshot>, String)>,
    conflict: Option<(TextureHandle, Option<Crop>)>,
    pub(crate) preview: Option<TextureHandle>,
    pub(crate) history: bool,
    retry: bool,
    ime: bool,
    catalogue_loading: bool,
    personal: Option<bool>,
    page: usize,
    naming: Option<Box<SavePreset>>,
    tiles: Tiles,
}

struct SavePreset {
    name: String,
    entry: EditRecipe,
    losses: recipe_library::Losses,
    omitted_masks: usize,
    focus: bool,
    ime: bool,
    error: Option<String>,
}

impl State {
    pub(crate) fn preparing_presets(&self) -> bool {
        self.tiles.running || self.catalogue_loading
    }

    pub(crate) fn naming_preset(&self) -> bool {
        self.naming.is_some()
    }

    pub(crate) fn library_changed(&mut self) {
        self.catalogue_loading = false;
        self.tiles.invalidate();
    }

    pub(crate) fn reveal_preset(&mut self, index: usize) {
        self.personal = Some(true);
        self.page = index / Preset::PAGE;
        self.tiles.invalidate();
    }

    fn personal(&self, count: usize) -> bool {
        count > 0 && self.personal.unwrap_or(true)
    }

    pub(crate) fn transcript(&self) -> Option<&session::View> {
        self.conversation.view.as_deref()
    }

    pub(crate) fn reply(&self) -> Option<&str> {
        self.reply.as_ref().map(|(_, text)| text.as_str())
    }

    pub(crate) fn session_pending(&self) -> bool {
        self.conversation.busy()
    }

    pub(crate) fn dialogue_running(&self) -> bool {
        self.pending.is_some() || self.conversation.resume.is_some()
    }

    pub(crate) fn preview_crop(&self, current: Option<Crop>) -> Option<Crop> {
        match (&self.preview, &self.conflict) {
            (Some(shown), Some((proposal, crop))) if shown.id() == proposal.id() => *crop,
            _ => current,
        }
    }

    pub(crate) fn sync(&mut self, card: Option<Card>) {
        self.preview = None;
        if self.card == card {
            return;
        }
        if let Some(old) = self.card.take()
            && !self.draft.is_empty()
        {
            self.drafts.insert(old, (std::mem::take(&mut self.draft), self.target));
        }
        (self.draft, self.target) = card.as_ref().and_then(|c| self.drafts.remove(c)).unwrap_or_default();
        self.card = card;
        self.conversation.resume = None;
        self.reply = None;
        self.naming = None;
        self.conflict = None;
        self.retry = false;
        self.history = false;
        self.ime = false;
        self.tiles.invalidate();
    }

    pub(crate) fn cancelled(&mut self) -> Option<String> {
        self.analysis = None;
        let (_, _, request) = self.pending.take()?;
        if let Some(series) = self.series.as_mut().filter(|s| s.active()) {
            series.stop();
        } else {
            self.retry = true;
        }
        Some(request)
    }
}

pub(crate) type Answer = dialogue::Outcome<AppliedEdit>;

pub(crate) struct AppliedEdit {
    recipe: EditRecipe,
    turn: Turn,
    preview: ColorImage,
    reference: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Preset {
    Soft,
    Clear,
    Warm,
    Film,
    Mono,
    Saved(String),
}

impl Preset {
    const ALL: [Self; 5] = [Self::Soft, Self::Clear, Self::Warm, Self::Film, Self::Mono];
    const PAGE: usize = Self::ALL.len();

    pub(crate) fn name(&self, lang: Lang) -> &str {
        match self {
            Self::Soft => tr(lang, K_PHOTO_SOFT),
            Self::Clear => tr(lang, K_PHOTO_CLEAR),
            Self::Warm => tr(lang, K_PHOTO_WARM),
            Self::Film => tr(lang, K_PHOTO_FILM),
            Self::Mono => tr(lang, K_PHOTO_MONO),
            Self::Saved(name) => name,
        }
    }

    fn named(name: &str) -> anyhow::Result<Self> {
        let stored = recipe_library::list();
        let mut matches = Self::ALL
            .into_iter()
            .chain(stored.iter().filter(|r| r.error.is_none()).map(|r| Self::Saved(r.name.clone())))
            .filter(|p| [Lang::Zh, Lang::En].iter().any(|lang| p.name(*lang) == name));
        let preset = matches.next().ok_or(dialogue::Refusal::Preset)?;
        anyhow::ensure!(matches.next().is_none(), dialogue::Refusal::Preset);
        Ok(preset)
    }

    pub(crate) fn apply(&self, base: &EditRecipe, skin: bool) -> anyhow::Result<EditRecipe> {
        Ok(self.apply_with_source(base, skin)?.0)
    }

    // A preview on an edited photo also contains that photo's own masks.
    // Read the library once so the provenance and the preview cannot drift.
    fn apply_with_source(
        &self,
        base: &EditRecipe,
        skin: bool,
    ) -> anyhow::Result<(EditRecipe, Option<Box<EditRecipe>>)> {
        let mut r = base.clone();
        let mut source = None;
        match self {
            Self::Soft => {
                r.exposure_ev += 0.4;
                r.shadows += 36.;
                r.highlights -= 42.;
                r.contrast -= 10.;
                r.vibrance += 10.;
            }
            Self::Clear => {
                r.exposure_ev += 0.15;
                r.contrast += 18.;
                r.highlights -= 38.;
                r.shadows += 20.;
                r.vibrance += 18.;
                r.dehaze += 12.;
                r.temperature_k = Some(r.kelvin_at_warmth(r.warmth() - 10.));
            }
            Self::Warm => {
                r.temperature_k = Some(r.kelvin_at_warmth(r.warmth() + 18.));
                r.tint += 5.;
                r.exposure_ev += 0.2;
                r.shadows += 28.;
                r.highlights -= 32.;
                r.vibrance += 15.;
                r.contrast += 9.;
            }
            Self::Film => {
                r.blacks += 16.;
                r.highlights -= 24.;
                r.shadows += 12.;
                r.contrast += 10.;
                r.saturation -= 16.;
                r.grain += 18.;
            }
            Self::Mono => {
                r.saturation = -100.;
                r.contrast += 33.;
                r.shadows += 14.;
                r.highlights -= 26.;
                r.blacks -= 10.;
                r.clarity += 14.;
            }
            Self::Saved(name) => {
                let stored = recipe_library::read(name)?;
                r = recipe_library::on_photo(&recipe_library::preset(&stored).0, base);
                source = Some(Box::new(stored));
            }
        }
        if skin {
            autoshade::face::keep_skin_natural_in(&mut r);
        }
        let dropped = r.clamp();
        anyhow::ensure!(dropped.is_empty(), "{}", dropped.describe());
        Ok((r, source))
    }
}

pub(crate) type Previews = Vec<Option<(ColorImage, bool)>>;

pub(crate) struct ResolvedPreset {
    start: Snapshot,
    preset: Preset,
    recipe: EditRecipe,
}

#[derive(Default)]
struct Tiles {
    seq: u64,
    running: bool,
    base: Weak<image::DynamicImage>,
    revision: Option<u64>,
    reference: Option<Arc<EditRecipe>>,
    skin: bool,
    textures: Vec<Option<(TextureHandle, bool)>>,
    failed: bool,
}

impl Tiles {
    fn invalidate(&mut self) {
        self.revision = None;
        self.reference = None;
        self.textures.clear();
        self.failed = false;
    }
}

/// Render with the same film scale, geometry, crop placement and finishing
/// pass as the main canvas. Plate preserves the RAW's working colour space.
struct FrameSource {
    base: Arc<image::DynamicImage>,
    source: SourceFrame,
    film: Option<u32>,
}

impl FrameSource {
    fn of(editor: &mut Editor) -> anyhow::Result<Self> {
        let source = editor.source_frame()?;
        source.check(&editor.doc().recipe)?;
        let base = editor.photo().base_preview.clone().ok_or_else(|| anyhow::anyhow!("no preview"))?;
        Ok(Self { base, source, film: editor.film_short_edge() })
    }

    fn reference(&self, recipe: &EditRecipe) -> anyhow::Result<String> {
        let plate = Plate::thumbnail_of(&self.base, 1280);
        dialogue::reference_preview(self.render(&plate, recipe).rgb, recipe)
    }

    fn render(&self, plate: &Plate, recipe: &EditRecipe) -> PreviewDone {
        build_preview(
            plate.shared(),
            recipe.clone(),
            false,
            self.film,
            self.source.clone(),
            crate::scheduler::FrameTag { card: None, seq: 0 },
        )
    }
}

struct DialogueJob {
    series: bool,
    conversation: Vec<serde_json::Value>,
    reference: Option<conversation::Reference>,
    view: Arc<session::View>,
    previous: Option<conversation::Previous>,
    selection_count: usize,
    can_reduce: bool,
    before_last: Option<EditRecipe>,
    undo_steps: usize,
    redo_steps: usize,
    local: Arc<autoshade::harness::local_vision::LocalModel>,
    frame: FrameSource,
    snapshot: Arc<Snapshot>,
    request: String,
    history: Vec<Arc<Turn>>,
    target: Option<&'static str>,
    skin: bool,
}

impl DialogueJob {
    fn run(
        self,
        cancel: &std::sync::atomic::AtomicBool,
        progress: impl Fn(autoshade::text::Key),
    ) -> anyhow::Result<Answer> {
        let Self {
            series,
            conversation,
            reference,
            view,
            previous,
            selection_count,
            can_reduce,
            before_last,
            undo_steps,
            redo_steps,
            local,
            frame,
            snapshot,
            request,
            history,
            target,
            skin,
        } = self;
        let base = &snapshot.step.recipe;
        let raw = &snapshot.card.as_ref().unwrap().0;
        let source = snapshot.step.origin.as_ref().unwrap_or(raw);
        let plate = Plate::thumbnail_of(&frame.base, 1280);
        let history: Vec<_> = history.iter().map(Arc::as_ref).collect();
        let photo = snapshot.photo();
        let sensor = std::cell::OnceCell::new();
        let resolve = |recipe: &mut EditRecipe, first| {
            let pixels =
                sensor.get_or_init(|| Editor::original_frame_for(&frame.base, frame.source.corrected(), base));
            dialogue::resolve(raw, source, pixels, recipe, first, cancel)
        };
        let load_reference = |reference| -> anyhow::Result<dialogue::ReferenceView> {
            use dialogue::ReferenceView::*;
            match reference {
                conversation::Reference::Preset(preset) => {
                    let (mut r, entry) = preset.apply_with_source(base, skin)?;
                    if r.masks.len() > base.masks.len() {
                        progress(K_PHOTO_LOCATING);
                        resolve(&mut r, base.masks.len())?;
                    }
                    Ok(Recipe(Box::new(r), entry))
                }
                conversation::Reference::Frame(key) => {
                    session::frame(&key).map(Frame).map_err(|e| e.context(dialogue::Refusal::Reference))
                }
                conversation::Reference::Previous(source) => source.0.reference(&source.1.step.recipe).map(Frame),
            }
        };
        let reference = reference.map(&load_reference).transpose()?;
        let versions = view.versions(&photo, &snapshot.source_id());
        let local_model = local.settings.enabled || std::env::var_os("AUTOSHADE_DIALOGUE_PORT").is_some();
        let mut capture = local_model.then(autoshade::decode::CaptureSettings::default);
        let source_size = autoshade::decode::frame_size_with_capture(source, base.quarter_turns, capture.as_mut());
        let req = dialogue::Request {
            series,
            conversation: &conversation,
            reference,
            previous_photo: previous.as_ref().is_some_and(|p| p.1.photo().key != photo.key)
                || view.reference(&dialogue::ReferenceRequest::Previous, &photo).is_some(),
            selection_count,
            can_reduce,
            before_last: before_last.as_ref(),
            undo_steps,
            redo_steps,
            resolve: &resolve,
            raw_source: frame.source.is_raw(),
            source_size: source_size.as_ref().ok().copied(),
            capture: capture.as_ref(),
            plate: &frame.base,
            develop: &|recipe| {
                let _mem = crate::budget::heavy_permit(crate::budget::estimate_mb(Some(source)));
                anyhow::ensure!(!cancel.load(std::sync::atomic::Ordering::Relaxed), "cancelled");
                if frame.source.is_raw() {
                    autoshade::render::render_to_image(source, recipe, None, None)
                } else {
                    // baked-by-construction: the non-RAW arm of the active source frame above.
                    let src = autoshade::decode::load_image_for_develop(source)?;
                    autoshade::render::render_baked_to_image(
                        &src,
                        recipe,
                        None,
                        None,
                        frame.source.baked(),
                        frame.source.colour_nr_in_pixels(),
                        &autoshade::diag::photo(source),
                    )
                }
            },
            base_corrected: frame.source.corrected(),
            current: base,
            text: &request,
            history: &history,
            target,
            keep_skin: skin,
            preset: &|name| Preset::named(name)?.apply(base, skin),
            matching_turns: &|recipe| view.matching_turns(&snapshot.photo_with(recipe)),
            versions: &versions,
            read_reference: &|query| {
                if let dialogue::ReferenceRequest::Version { turn, before } = *query {
                    let r = snapshot.session_recipe(&view, turn, before)?;
                    frame.source.check(&r)?;
                    return Ok(dialogue::ReferenceView::Recipe(Box::new(r), None));
                }
                load_reference(conversation::Reference::lookup(query, &view, previous.as_ref(), &photo)?)
            },
            fit_crop: &|recipe, gesture| {
                // A rounded thumbnail aspect can move the export by a pixel.
                let &(w, h) = source_size.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
                let (w, h) = autoshade::render::inscribed_dims(w as f32, h as f32, recipe.straighten_deg);
                let current = recipe.crop.map(|c| [c.left, c.top, c.right, c.bottom]);
                let tex = (w.floor(), h.floor());
                let action = match gesture {
                    dialogue::CropGesture::Fit(ratio) => {
                        logic::crop::CropAction::Preset { current, aspect_px: Some(ratio), tex }
                    }
                    dialogue::CropGesture::Pan(dx, dy) => logic::crop::CropAction::Drag {
                        handle: 4,
                        start: current.ok_or(dialogue::Refusal::Area)?,
                        delta: (dx, dy),
                        aspect_px: None,
                        tex,
                    },
                };
                logic::crop::apply(recipe, action);
                Ok(())
            },
        };
        let result = dialogue::adjust(
            req,
            &local,
            cancel,
            |r| frame.render(&plate, r).rgb,
            |stage| {
                use dialogue::Stage;
                progress(match stage {
                    Stage::Loading => K_PHOTO_LOCAL_LOADING,
                    Stage::Replanning => K_PHOTO_REPLANNING,
                    Stage::Locating => K_PHOTO_LOCATING,
                    Stage::Checking => K_PHOTO_CHECKING,
                    Stage::Reviewing => K_PHOTO_REVIEWING,
                });
            },
        )?;
        Ok(match result {
            dialogue::Outcome::Reply(text, receipt) => Answer::Reply(text, receipt),
            dialogue::Outcome::Unapplied(text, receipt) => Answer::Unapplied(text, receipt),
            dialogue::Outcome::Unreviewed(receipt) => Answer::Unreviewed(receipt),
            dialogue::Outcome::Action(action, reply) => Answer::Action(action, reply),
            dialogue::Outcome::Edit((recipe, turn, preview)) => {
                let pixels = rgb_to_color_image(&preview);
                let reference = dialogue::reference_preview(preview, &recipe)?;
                Answer::Edit(AppliedEdit { recipe, turn, preview: pixels, reference })
            }
        })
    }
}

impl Editor {
    pub(crate) fn preset_base(&self) -> &EditRecipe {
        let hist = &self.session().hist;
        if hist.committed.preset.is_some() && self.doc().recipe == hist.committed.recipe {
            // Consecutive style clicks replace the look, without compounding
            // it. A manual or conversational step establishes a new base.
            return hist
                .undo_stack
                .iter()
                .rev()
                .find(|s| s.preset.is_none())
                .map_or(&self.doc().recipe, |s| &s.recipe);
        }
        &self.doc().recipe
    }
}

impl Commands<'_> {
    pub(crate) fn can_edit_photo(&self) -> bool {
        self.editor.photo().base_preview.is_some()
            && self.editor.photo().src_path.is_some()
            && !self.workspace.open().open_in_flight
            && self.workspace.open().source_part_inflight.is_none()
            && !self.workspace.busy()
            && !self.workspace.modal_up()
            && !self.workspace.tool_armed()
    }

    pub(crate) fn refresh_presets(&mut self) {
        if !self.workspace.rlib().recipes_loaded && !self.workspace.ui().photo_editor.catalogue_loading {
            self.workspace.ui_mut().photo_editor.catalogue_loading = true;
            self.services
                .spawn_worker(|| Msg::PresetList(recipe_library::list()), |_| Msg::PresetList(Vec::new()));
        }
        if self.workspace.ui().photo_editor.catalogue_loading {
            return;
        }
        let hist = &self.editor.session().hist;
        let Some(base) = self.editor.photo().base_preview.as_ref() else {
            return;
        };
        let revision = hist.revision;
        let skin = self.editor.skin_held(self.workspace);
        let tiles = &mut self.workspace.ui_mut().photo_editor.tiles;
        let same_plate = Weak::ptr_eq(&tiles.base, &Arc::downgrade(base)) && skin == tiles.skin;
        if same_plate && tiles.revision == Some(revision) {
            return;
        }
        if hist.committed.recipe != self.editor.doc().recipe
            || self.workspace.open().open_in_flight
            || self.workspace.open().source_part_inflight.is_some()
        {
            self.workspace.ui_mut().photo_editor.tiles.invalidate();
            return;
        }
        let reference = self.editor.preset_base();
        let tiles = &mut self.workspace.ui_mut().photo_editor.tiles;
        // Switching among looks on the same base never invalidates their
        // thumbnails. Advancing the revision also accepts a matching in-flight set.
        if same_plate && tiles.reference.as_deref() == Some(reference) {
            tiles.revision = Some(revision);
            return;
        }
        tiles.invalidate();
        if tiles.running {
            return;
        }
        let base = Arc::new(reference.clone());
        let Ok(source) = FrameSource::of(self.editor) else {
            tiles.failed = true;
            return;
        };
        tiles.base = Arc::downgrade(&source.base);
        tiles.revision = Some(revision);
        tiles.reference = Some(base.clone());
        tiles.skin = skin;
        tiles.running = true;
        tiles.seq = tiles.seq.wrapping_add(1);
        let seq = tiles.seq;
        let choices = self.preset_choices();
        self.services.spawn_worker(
            move || {
                let plate = Plate::thumbnail_of(&source.base, 640);
                let frames = choices
                    .into_iter()
                    .map(|p| {
                        let recipe = p.apply(&base, skin).ok()?;
                        let local = crate::persist::unresolved_develop_masks(&recipe) > 0;
                        Some((source.render(&plate, &recipe).after, local))
                    })
                    .collect();
                Msg::Presets(seq, Box::new(Ok(frames)))
            },
            move |e| Msg::Presets(seq, Box::new(Err(e))),
        );
    }

    fn preset_choices(&self) -> Vec<Preset> {
        let state = &self.workspace.ui().photo_editor;
        let library = &self.workspace.rlib().recipes;
        if !state.personal(library.len()) {
            return Preset::ALL.to_vec();
        }
        let start = state.page.min((library.len() - 1) / Preset::PAGE) * Preset::PAGE;
        library.iter().skip(start).take(Preset::PAGE).map(|r| Preset::Saved(r.name.clone())).collect()
    }

    pub(crate) fn finish_presets(&mut self, ctx: &Ctx, seq: u64, frames: anyhow::Result<Previews>) {
        let tiles = &mut self.workspace.ui_mut().photo_editor.tiles;
        if seq != tiles.seq {
            return;
        }
        tiles.running = false;
        if tiles.revision != Some(self.editor.session().hist.revision)
            || !self
                .editor
                .photo()
                .base_preview
                .as_ref()
                .is_some_and(|b| Weak::ptr_eq(&tiles.base, &Arc::downgrade(b)))
        {
            return;
        }
        match frames {
            Ok(frames) => {
                tiles.textures = frames
                    .into_iter()
                    .enumerate()
                    .map(|(i, tile)| {
                        tile.map(|(img, local)| {
                            (ctx.load_texture(format!("preset_{i}"), img, TextureOptions::LINEAR), local)
                        })
                    })
                    .collect();
            }
            Err(_) => tiles.failed = true,
        }
    }

    fn commit_photo_edit(&mut self, next: EditRecipe, preset: Option<Preset>, turn: Option<Turn>) {
        self.commit_pending_names();
        self.editor.commit_now(self.workspace);
        if self.editor.doc().recipe == next {
            return;
        }
        self.editor.doc_mut().recipe = next;
        self.editor.guard_portrait_skin(self.workspace);
        self.fork_edited_card();
        self.editor.resync_recipe_display(self.workspace);
        self.editor.session_mut().dirty = true;
        self.editor.commit_now(self.workspace);
        let head = &mut self.editor.history_mut().committed;
        head.preset = preset;
        head.turn = turn.map(Arc::new);
        self.workspace.ui_mut().photo_editor.preview = None;
    }

    pub(crate) fn apply_preset(&mut self, preset: Preset) {
        if self.can_edit_photo() {
            self.place_preset(preset);
        }
    }

    fn begin_save_preset(&mut self, name: &str, global_only: bool) {
        self.commit_pending_names();
        self.editor.commit_now(self.workspace);
        let (mut entry, losses) = recipe_library::preset(&self.editor.doc().recipe);
        let omitted_masks = if global_only { std::mem::take(&mut entry.masks).len() } else { 0 };
        self.workspace.ui_mut().photo_editor.naming = Some(Box::new(SavePreset {
            name: name.into(),
            entry,
            losses,
            omitted_masks,
            focus: true,
            ime: false,
            error: None,
        }));
    }

    pub(crate) fn place_preset(&mut self, preset: Preset) {
        self.commit_pending_names();
        self.editor.commit_now(self.workspace);
        let base = self.editor.preset_base();
        let first = base.masks.len();
        let mut recipe = match preset.apply(base, self.editor.skin_held(self.workspace)) {
            Ok(r) => r,
            Err(e) => {
                let message = trf(
                    self.lang,
                    K_ACTIONS_RECIPE_COULD_NOT_BE_READ,
                    &[("name", preset.name(self.lang)), ("err", &e.to_string())],
                );
                self.workspace.recipe_status(false, message);
                return;
            }
        };
        if recipe.masks.len() == first {
            self.accept_preset(preset, recipe);
            return;
        }
        // Only the preset's new selections may be re-derived. Existing
        // masks on the photograph retain their pixels and stack order.
        let mut added = EditRecipe {
            quarter_turns: recipe.quarter_turns,
            masks: recipe.masks.split_off(first),
            ..Default::default()
        };
        if crate::persist::unresolved_develop_masks(&added) == 0 {
            recipe.masks.append(&mut added.masks);
            self.accept_preset(preset, recipe);
            return;
        }
        let start = Snapshot::capture(self.editor, self.workspace);
        let Some((raw, _, _)) = start.card.clone() else {
            return;
        };
        let base = self.editor.photo().base_preview.clone();
        let corrected = self.editor.base_corrected();
        self.workspace.tools_mut().gen_epoch = self.workspace.tools().gen_epoch.wrapping_add(1);
        let (epoch, cancel) = self.workspace.arm_cancel();
        self.workspace.set_busy(true);
        self.workspace.set_status(tr(self.lang, K_PHOTO_LOCATING).into());
        self.services.spawn_worker(
            move || {
                let value = autoshade::with_sidecar_cancel(&cancel, || -> anyhow::Result<_> {
                    let source = start.step.origin.as_ref().unwrap_or(&raw);
                    let base = base.ok_or(dialogue::Refusal::Area)?;
                    let frame = Editor::original_frame_for(&base, corrected, &start.step.recipe);
                    dialogue::resolve(&raw, source, &frame, &mut added, 0, &cancel)?;
                    anyhow::ensure!(
                        crate::persist::unresolved_develop_masks(&added) == 0,
                        dialogue::Refusal::Area
                    );
                    recipe.masks.append(&mut added.masks);
                    Ok(ResolvedPreset { start, preset, recipe })
                });
                Msg::PresetResolved(epoch, Box::new(value))
            },
            move |e| Msg::PresetResolved(epoch, Box::new(Err(e))),
        );
    }

    pub(crate) fn finish_saved_preset(&mut self, epoch: u64, result: anyhow::Result<ResolvedPreset>) {
        if epoch != self.workspace.tools().gen_epoch {
            return;
        }
        self.workspace.tools_mut().gen_cancel = None;
        self.workspace.set_busy(false);
        match result {
            Ok(r) if !self.workspace.open().open_in_flight && r.start.matches(self.editor, self.workspace) => {
                self.accept_preset(r.preset, r.recipe);
            }
            Ok(_) => self.workspace.recipe_status(false, tr(self.lang, K_PHOTO_PRESET_CHANGED).into()),
            Err(_) => self.workspace.recipe_status(false, tr(self.lang, K_PHOTO_PRESET_AREA_FAILED).into()),
        }
    }

    fn clear_preset_failures(&mut self) {
        let notices = [K_PHOTO_PRESET_CHANGED, K_PHOTO_PRESET_AREA_FAILED].map(|key| tr(self.lang, key));
        self.workspace
            .chrome_mut()
            .toasts
            .retain(|t| t.kind != ToastKind::Error || !notices.contains(&t.text.as_str()));
    }

    fn accept_preset(&mut self, preset: Preset, recipe: EditRecipe) {
        self.clear_preset_failures();
        if self.editor.doc().recipe == recipe {
            self.workspace.set_status(tr(self.lang, K_PHOTO_PRESET_UNCHANGED).into());
            return;
        }
        let key = match preset {
            Preset::Saved(_) => K_ACTIONS_APPLIED_RECIPE_CTRL_Z_RETURNS_TO_BEFORE,
            _ => K_PHOTO_APPLIED,
        };
        let text = trf(self.lang, key, &[("name", preset.name(self.lang))]);
        self.commit_photo_edit(recipe, Some(preset), None);
        self.workspace.recipe_status(true, text);
    }

    fn dialogue_error(&mut self, message: String) {
        self.workspace.ui_mut().photo_editor.retry = true;
        self.workspace.set_status(message);
    }

    pub(crate) fn send_dialogue(&mut self) {
        if !self.workspace.ui().photo_editor.conversation.accepts_request() || !self.can_edit_photo() {
            return;
        }
        let request = self.workspace.ui().photo_editor.draft.clone();
        if request.trim().is_empty() {
            return;
        }
        let target = self.workspace.ui().photo_editor.target;
        self.commit_pending_names();
        self.editor.commit_now(self.workspace);
        if self.load_conversation(&request) {
            self.start_photo_request(request, target);
        }
    }

    fn reducible_turn(&self) -> Option<Arc<Turn>> {
        let state = &self.workspace.ui().photo_editor;
        let view = state.transcript()?;
        let hist = &self.editor.session().hist;
        let turn = match &hist.committed.turn {
            Some(turn) if view.lines.iter().any(|l| !l.undone && l.token == turn.token) => turn.clone(),
            None if hist.undo_stack.is_empty() => {
                Arc::new(view.current_edit(&Snapshot::capture(self.editor, self.workspace).photo())?)
            }
            _ => return None,
        };
        (turn.can_halve() && state.target.is_none_or(|area| turn.only_target(area))).then_some(turn)
    }

    fn dialogue_depth(&self, redo: bool) -> usize {
        let state = &self.workspace.ui().photo_editor;
        let hist = &self.editor.session().hist;
        if state.target.is_some()
            || state.series.as_ref().is_some_and(|s| s.active())
            || hist.committed.recipe != self.editor.doc().recipe
        {
            return 0;
        }
        // Stop at the first hand edit, unrelated session or unknown turn.
        // Undo leaves the committed state first. Redo enters the saved state.
        let owned = |step: &&crate::model::UndoStep| {
            step.turn.as_ref().is_some_and(|t| !t.token.is_empty() && state.conversation.knows_edit(&t.token))
        };
        if redo {
            hist.redo_stack.iter().rev().take_while(owned).count()
        } else {
            std::iter::once(&hist.committed)
                .chain(hist.undo_stack.iter().rev())
                .take(hist.undo_stack.len())
                .take_while(owned)
                .count()
        }
    }

    fn start_photo_request(&mut self, request: String, target: Option<&'static str>) {
        let hist = &self.editor.session().hist;
        let batch = self.workspace.ui().photo_editor.series.as_ref().filter(|s| s.active());
        let snapshot = Arc::new(Snapshot::capture(self.editor, self.workspace));
        let photo = snapshot.photo();
        let chat = &self.workspace.ui().photo_editor.conversation;
        let view = chat.view.clone().expect("loaded conversation");
        let conversation = view.context(&photo);
        let previous = chat.previous.clone();
        let reference = match batch {
            Some(series) => series.reference(),
            None => chat.pinned(),
        };
        let selection_count = self.workspace.gal().multi_sel.len();
        let can_reduce = batch.is_none() && self.reducible_turn().is_some();
        // A recipe is only a valid comparison on the very same source plate.
        let before_last = hist
            .undo_stack
            .last()
            .filter(|step| {
                step.same_pixels(&snapshot.step) && step.recipe.quarter_turns == snapshot.step.recipe.quarter_turns
            })
            .map(|step| step.recipe.clone());
        let mut history: Vec<_> = hist
            .undo_stack
            .iter()
            .chain([&hist.committed])
            .rev()
            .filter_map(|s| s.turn.clone())
            .filter(|turn| {
                view.lines.iter().rev().any(|line| {
                    !line.undone
                        && line.kind == "edited"
                        && line.photo.key == photo.key
                        && line.token == turn.token
                })
            })
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if history.is_empty()
            && let Some(previous) = view.current_edit(&photo)
        {
            history.push(Arc::new(previous));
        }
        let series = batch.is_some();
        let frame = match FrameSource::of(self.editor) {
            Ok(s) => s,
            Err(e) => {
                self.dialogue_error(format!("{} · {e}", tr(self.lang, K_GUI_PREVIEW_DEVELOP_FAILED)));
                return;
            }
        };
        let skin = self.editor.skin_held(self.workspace);
        self.workspace.tools_mut().gen_epoch = self.workspace.tools().gen_epoch.wrapping_add(1);
        let (epoch, cancel) = self.workspace.arm_cancel();
        self.workspace.set_busy(true);
        self.workspace.set_status(tr(self.lang, K_PHOTO_WORKING).into());
        let state = &mut self.workspace.ui_mut().photo_editor;
        state.conflict = None;
        state.retry = false;
        state.pending = Some((epoch, snapshot.clone(), request.clone()));
        let tx = self.services.tx.clone();
        let lang = self.lang;
        let local = self.services.local_model.borrow().clone();
        let job = DialogueJob {
            series,
            conversation,
            reference,
            view,
            previous,
            selection_count,
            can_reduce,
            before_last,
            undo_steps: self.dialogue_depth(false),
            redo_steps: self.dialogue_depth(true),
            local,
            frame,
            snapshot,
            request,
            history,
            target,
            skin,
        };
        self.services.spawn_worker(
            move || {
                let result = autoshade::with_sidecar_cancel(&cancel, || {
                    job.run(&cancel, |key| {
                        let _ = tx.send(Msg::Progress(epoch, tr(lang, key).into()));
                    })
                });
                Msg::Dialogue(epoch, Box::new(result))
            },
            move |e| Msg::Dialogue(epoch, Box::new(Err(e))),
        );
    }

    pub(crate) fn record_cancelled_dialogue(&mut self, request: String) {
        self.record_turn("cancelled", request, tr(self.lang, K_PHOTO_STOPPED).into(), None, None);
    }

    fn show_reply(&mut self, text: String) {
        let reply =
            (!text.trim().is_empty()).then(|| (Arc::new(Snapshot::capture(self.editor, self.workspace)), text));
        self.workspace.ui_mut().photo_editor.reply = reply;
    }

    fn with_reply(reply: &str, summary: String) -> String {
        if reply.trim().is_empty() { summary } else { format!("{reply}\n{summary}") }
    }

    fn execute_photo_action(&mut self, ctx: &Ctx, request: String, action: dialogue::PhotoAction, reply: String) {
        use dialogue::PhotoAction;
        let state = &mut self.workspace.ui_mut().photo_editor;
        state.reply = None;
        let mut tool = None;
        let key = match action {
            PhotoAction::Undo { count } | PhotoAction::Redo { count } => {
                let redo = matches!(action, PhotoAction::Redo { .. });
                if !(1..=self.dialogue_depth(redo)).contains(&count) {
                    return self.dialogue_error(tr(self.lang, K_PHOTO_CONFLICT).into());
                }
                for _ in 0..count {
                    if redo {
                        self.editor.redo(self.workspace, self.lang, ctx);
                    } else {
                        self.editor.undo(self.workspace, self.lang, ctx);
                    }
                }
                let Some(text) =
                    self.workspace.ui_mut().photo_editor.conversation.history_request(request, redo, count)
                else {
                    return self.dialogue_error(tr(self.lang, K_PHOTO_CONFLICT).into());
                };
                return self.dialogue_done(text);
            }
            PhotoAction::Remember => {
                let text = Self::with_reply(&reply, tr(self.lang, K_PHOTO_APPROVED).into());
                self.show_reply(reply);
                return self.record_turn("approved", request, text, None, None);
            }
            PhotoAction::Manual => {
                state.manual = true;
                K_PHOTO_MANUAL
            }
            PhotoAction::SavePreset { name, global_only } => {
                self.begin_save_preset(&name, global_only);
                tool = Some(serde_json::json!({"preset_form":name}));
                K_PHOTO_SAVE_PRESET
            }
            PhotoAction::Halve => {
                let Some((next, turn)) = self.reducible_turn().and_then(|turn| {
                    dialogue::halve(&self.editor.session().hist.committed.recipe, &turn, &request).ok()
                }) else {
                    return self.dialogue_error(tr(self.lang, K_PHOTO_NO_DELTA).into());
                };
                let summary = Self::with_reply(&reply, panels::adjustment_summary(self.lang, &turn));
                let tool = Some(turn.receipt());
                self.commit_photo_edit(next, None, Some(turn));
                self.record_turn("edited", request, summary, tool, None);
                return self.dialogue_done(reply);
            }
            PhotoAction::Series { targets, use_current, reference } => {
                let target = state.target;
                self.show_reply(reply);
                return self.propose_series(&request, target, targets, use_current, reference);
            }
        };
        self.workspace.ui_mut().photo_editor.draft.clear();
        self.workspace.set_status(String::new());
        self.record_turn("action", request, Self::with_reply(&reply, tr(self.lang, key).into()), tool, None);
        self.show_reply(reply);
    }

    fn dialogue_done(&mut self, reply: String) {
        self.show_reply(reply);
        let state = &mut self.workspace.ui_mut().photo_editor;
        if let Some(batch) = state.series.as_mut().filter(|s| s.active()) {
            batch.landed();
        } else {
            state.draft.clear();
        }
        state.retry = false;
        state.conflict = None;
        self.workspace.set_status(tr(self.lang, K_PHOTO_DONE).into());
    }

    pub(crate) fn finish_dialogue(&mut self, ctx: &Ctx, epoch: u64, result: anyhow::Result<Answer>) {
        if epoch != self.workspace.tools().gen_epoch {
            return;
        }
        let state = &mut self.workspace.ui_mut().photo_editor;
        if state.pending.as_ref().is_none_or(|(id, _, _)| *id != epoch) {
            return;
        }
        let (_, start, request) = state.pending.take().unwrap();
        self.workspace.tools_mut().gen_cancel = None;
        self.workspace.set_busy(false);
        if start.card != self.editor.preview_card() || self.workspace.open().open_in_flight {
            return;
        }
        let series = self.workspace.ui().photo_editor.series.as_ref().filter(|s| s.active());
        if let Some(batch) = series
            && !batch.still_current(&start.card.as_ref().unwrap().0)
        {
            self.dialogue_error(tr(self.lang, K_PHOTO_CONFLICT).into());
            return;
        }
        let unapplied = matches!(result, Ok(Answer::Unapplied(..)));
        match result {
            Ok(Answer::Unreviewed(tool)) => {
                if !start.matches(self.editor, self.workspace) {
                    return self.dialogue_error(tr(self.lang, K_PHOTO_CONFLICT).into());
                }
                let message = tr(self.lang, K_PHOTO_INCOMPLETE).to_owned();
                self.record_turn("unapplied", request, message.clone(), tool, None);
                self.dialogue_error(message);
            }
            Ok(Answer::Reply(text, tool) | Answer::Unapplied(text, tool)) => {
                let (kind, text) = if unapplied {
                    let status = tr(self.lang, K_PHOTO_TRIAL_DISCARDED);
                    let detail = text.trim().trim_start_matches(status).trim_start();
                    ("unapplied", if detail.is_empty() { status.into() } else { format!("{status}\n{detail}") })
                } else {
                    ("reply", text)
                };
                if !start.matches(self.editor, self.workspace) {
                    return self.dialogue_error(tr(self.lang, K_PHOTO_CONFLICT).into());
                }
                let state = &mut self.workspace.ui_mut().photo_editor;
                state.reply = Some((start, text.clone()));
                if state.series.as_ref().is_some_and(|s| s.active()) {
                    self.workspace.set_status(tr(self.lang, K_PHOTO_NO_CHANGE).into());
                } else {
                    if state.draft == request {
                        state.draft.clear();
                    }
                    self.workspace.set_status(String::new());
                }
                self.record_turn(kind, request, text, tool, None);
            }
            Ok(Answer::Action(action, reply)) => {
                if !start.matches(self.editor, self.workspace) {
                    return self.dialogue_error(tr(self.lang, K_PHOTO_CONFLICT).into());
                }
                self.execute_photo_action(ctx, request, action, reply);
            }
            Ok(Answer::Edit(answer)) if start.matches(self.editor, self.workspace) => {
                if answer.turn.preset.is_some() {
                    self.clear_preset_failures();
                }
                let reply = answer.turn.reply.clone();
                let summary = Self::with_reply(&reply, panels::adjustment_summary(self.lang, &answer.turn));
                let tool = Some(answer.turn.receipt());
                self.commit_photo_edit(answer.recipe, None, Some(answer.turn));
                self.record_turn("edited", request, summary, tool, Some(answer.reference));
                self.dialogue_done(reply);
            }
            Ok(Answer::Edit(answer)) => {
                let tex = ctx.load_texture("previous_suggestion", answer.preview, TextureOptions::LINEAR);
                self.workspace.ui_mut().photo_editor.conflict = Some((tex, answer.recipe.crop));
                let message = tr(self.lang, K_PHOTO_CONFLICT).to_owned();
                self.record_turn("conflict", request, message.clone(), None, None);
                self.dialogue_error(message);
            }
            Err(e) => {
                use dialogue::Refusal;
                let refusal = e.downcast_ref::<Refusal>();
                let key = match refusal {
                    Some(Refusal::Bridge) => K_PHOTO_BRIDGE_FAILED,
                    Some(Refusal::Connection) => K_PHOTO_CONNECTION_FAILED,
                    Some(Refusal::Service(401 | 403)) => K_PHOTO_ACCESS_FAILED,
                    Some(Refusal::Service(_)) => K_PHOTO_SERVICE_FAILED,
                    Some(Refusal::Incomplete) => K_PHOTO_INCOMPLETE,
                    Some(Refusal::Timeout) => K_PHOTO_TIMEOUT,
                    Some(Refusal::Local) => K_PHOTO_LOCAL_FAILED,
                    Some(Refusal::Reference) => K_PHOTO_REFERENCE_MISSING,
                    Some(Refusal::NoModel) => K_PHOTO_NO_MODEL,
                    Some(Refusal::Area) => K_PHOTO_NO_TARGET,
                    Some(Refusal::Unchanged) => K_PHOTO_NO_CHANGE,
                    Some(Refusal::Unsupported) => K_PHOTO_UNSUPPORTED,
                    Some(Refusal::Review) => K_PHOTO_REVIEW_FAILED,
                    Some(Refusal::Preset) => K_PHOTO_PRESET_MATCH,
                    None => K_PHOTO_FAILED,
                };
                let message = if let Some(Refusal::Service(status)) = refusal {
                    trf(self.lang, key, &[("status", &status.to_string())])
                } else {
                    tr(self.lang, key).to_owned()
                };
                self.record_turn("failed", request, message.clone(), None, None);
                self.dialogue_error(message);
            }
        }
    }
}
