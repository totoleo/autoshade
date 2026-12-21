//! The same dialogue, run on an explicit list of photos. Review freezes paths
//! rather than row numbers. Each edit lands on its own canvas, never on disk.
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Review,
    Open,
    Loading,
    Editing,
    Finished,
}

struct Target {
    path: PathBuf,
    stamp: FileStamp,
    saved: FileStamp,
}

impl Target {
    fn changed(&self) -> Option<autoshade::text::Key> {
        let stamp = file_stamp(&self.path);
        if stamp.is_none() {
            Some(K_PHOTO_SERIES_MISSING)
        } else if stamp != self.stamp || file_stamp(&autoshade::store::recipe_target(&self.path)) != self.saved {
            Some(K_PHOTO_SERIES_CHANGED)
        } else {
            None
        }
    }
}

pub(super) struct Series {
    phase: Phase,
    text: String,
    area: Option<&'static str>,
    anchor: conversation::Previous,
    use_anchor: bool,
    reference: Option<conversation::Reference>,
    pending: VecDeque<Target>,
    failed: Vec<(Target, String)>,
    done: usize,
    stop: bool,
}

impl Series {
    pub fn finished(&self) -> bool {
        self.phase == Phase::Finished
    }

    pub fn active(&self) -> bool {
        matches!(self.phase, Phase::Open | Phase::Loading | Phase::Editing)
    }

    pub fn reference(&self) -> Option<conversation::Reference> {
        if self.use_anchor {
            Some(conversation::Reference::Previous(self.anchor.clone()))
        } else {
            self.reference.clone()
        }
    }

    pub fn landed(&mut self) {
        if self.phase == Phase::Editing {
            self.pending.pop_front();
            self.done += 1;
            self.phase = Phase::Open;
        }
    }

    pub fn stop(&mut self) {
        self.stop = true;
    }

    pub fn opens(&self, path: &std::path::Path) -> bool {
        self.phase == Phase::Loading && self.pending.front().is_some_and(|t| t.path == path)
    }

    pub fn still_current(&self, path: &std::path::Path) -> bool {
        self.phase == Phase::Editing
            && self.pending.front().is_some_and(|t| t.path == path && t.changed().is_none())
    }
}

impl Commands<'_> {
    pub(super) fn propose_series(
        &mut self,
        text: &str,
        area: Option<&'static str>,
        recipients: dialogue::Recipients,
        use_anchor: bool,
        query: Option<dialogue::ReferenceRequest>,
    ) {
        use dialogue::Recipients;
        let state = &self.workspace.ui().photo_editor;
        let gal = self.workspace.gal();
        let current = self.editor.photo().src_path.as_ref().unwrap();
        let paths = match recipients {
            Recipients::Previous => state
                .conversation
                .previous
                .as_ref()
                .and_then(|prev| prev.1.card.as_ref().map(|card| card.0.clone()))
                .filter(|path| path != current)
                .into_iter()
                .collect::<Vec<_>>(),
            Recipients::Selection | Recipients::Others => gal
                .gallery
                .iter()
                .enumerate()
                .filter(|(index, path)| {
                    gal.multi_sel.contains(index) && (recipients != Recipients::Others || *path != current)
                })
                .map(|(_, path)| path.clone())
                .collect(),
        };
        if paths.is_empty() {
            self.dialogue_error(tr(self.lang, K_PHOTO_SELECT_TARGETS).into());
            return;
        }
        let mut keys = std::collections::HashSet::new();
        let pending = paths
            .into_iter()
            .filter(|p| keys.insert(autoshade::store::photo_key(p)))
            .map(|path| Target {
                stamp: file_stamp(&path),
                saved: file_stamp(&autoshade::store::recipe_target(&path)),
                path,
            })
            .collect::<VecDeque<_>>();
        let snapshot = Snapshot::capture(self.editor, self.workspace);
        let reference = if let Some(source) = query.filter(|_| !use_anchor) {
            let chat = &state.conversation;
            let view = state.transcript().expect("loaded conversation");
            match conversation::Reference::lookup(&source, view, chat.previous.as_ref(), &snapshot.photo()) {
                Ok(reference) => Some(reference),
                Err(_) => return self.dialogue_error(tr(self.lang, K_PHOTO_REFERENCE_MISSING).into()),
            }
        } else if use_anchor {
            None
        } else {
            state.conversation.pinned()
        };
        let Ok(frame) = FrameSource::of(self.editor) else {
            self.dialogue_error(tr(self.lang, K_PHOTO_REFERENCE_MISSING).into());
            return;
        };
        let anchor = Arc::new((frame, snapshot));
        let state = &mut self.workspace.ui_mut().photo_editor;
        state.series = Some(Series {
            phase: Phase::Review,
            text: text.into(),
            area,
            anchor,
            use_anchor,
            reference,
            pending,
            failed: Vec::new(),
            done: 0,
            stop: false,
        });
        state.conversation.visible = false;
        state.history = false;
    }

    pub(super) fn advance_series(&mut self) {
        if self.workspace.busy()
            || self.workspace.ui().photo_editor.session_pending()
            || self.workspace.open().open_in_flight
        {
            return;
        }
        if !self.workspace.ui().photo_editor.series.as_ref().is_some_and(Series::active) {
            return;
        }
        let status = self.workspace.status().to_owned();
        let state = &mut self.workspace.ui_mut().photo_editor;
        let series = state.series.as_mut().unwrap();
        // A successful receipt removed the front target. An uncommitted
        // request keeps its place until we can disclose it as incomplete.
        if series.phase == Phase::Loading {
            if series.pending.front().is_some_and(|t| self.editor.photo().src_path.as_ref() != Some(&t.path)) {
                series
                    .failed
                    .push((series.pending.pop_front().unwrap(), tr(self.lang, K_PHOTO_SERIES_OPEN).into()));
            }
            series.phase = Phase::Open;
        }
        if series.phase == Phase::Editing {
            if let Some(target) = series.pending.pop_front() {
                let reason = if series.stop {
                    tr(self.lang, K_PHOTO_SERIES_STOPPED).into()
                } else if status.is_empty() {
                    tr(self.lang, K_PHOTO_NO_CHANGE).into()
                } else {
                    status
                };
                series.failed.push((target, reason));
            }
            series.phase = Phase::Open;
        }
        if series.stop || state.conversation.retry.is_some() {
            let key = if series.stop { K_PHOTO_SERIES_STOPPED } else { K_PHOTO_SERIES_SESSION };
            series.failed.extend(series.pending.drain(..).map(|t| (t, tr(self.lang, key).into())));
        }
        while let Some(target) = series.pending.front() {
            if let Some(key) = target.changed() {
                series.failed.push((series.pending.pop_front().unwrap(), tr(self.lang, key).into()));
                continue;
            }
            if self.editor.photo().src_path.as_ref() != Some(&target.path) {
                series.phase = Phase::Loading;
                let path = target.path.clone();
                self.open_path(path);
                return;
            }
            if self.workspace.open().source_part_inflight.is_some() {
                return;
            }
            if self.workspace.open().open_unresolved
                || !self.can_edit_photo()
                || crate::persist::unresolved_develop_masks(&self.editor.doc().recipe) > 0
            {
                let series = self.workspace.ui_mut().photo_editor.series.as_mut().unwrap();
                series.failed.push((series.pending.pop_front().unwrap(), tr(self.lang, K_PHOTO_NO_TARGET).into()));
                self.services.view_ctx.request_repaint();
                return;
            }
            let series = self.workspace.ui_mut().photo_editor.series.as_mut().unwrap();
            series.phase = Phase::Editing;
            let (request, target) = (series.text.clone(), series.area);
            self.start_photo_request(request, target);
            self.services.view_ctx.request_repaint();
            return;
        }
        series.phase = Phase::Finished;
        let message = trf(
            self.lang,
            K_PHOTO_SERIES_DONE,
            &[("done", &series.done.to_string()), ("left", &series.failed.len().to_string())],
        );
        let restore =
            self.editor.photo().src_path.is_none().then(|| series.anchor.1.card.as_ref().unwrap().0.clone());
        if series.failed.is_empty() {
            state.series = None;
        }
        self.workspace.set_status(message);
        if let Some(path) = restore {
            self.open_path(path);
        }
    }

    pub(super) fn series_panel(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let ready = !self.workspace.busy() && !self.workspace.ui().photo_editor.session_pending();
        let Some(series) = &self.workspace.ui().photo_editor.series else { return };
        let current = series.anchor.1.card.as_ref().unwrap().0.clone();
        let changed = series.phase == Phase::Review && !series.anchor.1.matches(self.editor, self.workspace);
        let state = &mut self.workspace.ui_mut().photo_editor;
        let series = state.series.as_mut().unwrap();
        let mut clear = false;
        let mut advance = false;
        match series.phase {
            Phase::Review => {
                ScrollArea::vertical().id_salt("series_request").max_height(80.).show(ui, |ui| {
                    ui.label(&series.text);
                    if let Some((_, reply)) = &state.reply {
                        ui.label(reply);
                    }
                });
                if series.reference.is_none() {
                    ui.checkbox(&mut series.use_anchor, tr(lang, K_PHOTO_MATCH_CURRENT));
                }
                let rows = series
                    .pending
                    .iter()
                    .filter(|t| !series.use_anchor || t.path != current)
                    .map(|t| target_name(&t.path))
                    .collect::<Vec<_>>();
                let count = rows.len();
                let per_photo = usize::from(dialogue::MAX_CALLS);
                ui.label(trf(
                    lang,
                    K_PHOTO_SERIES_CHECK,
                    &[("n", &count.to_string()), ("calls", &(count * per_photo).to_string())],
                ));
                ScrollArea::vertical().id_salt("recipients").max_height(64.).show(ui, |ui| {
                    ui.label(rows.join("    "));
                });
                if changed {
                    ui.weak(tr(lang, K_PHOTO_CONFLICT));
                }
                ui.row(|ui| {
                    if ui
                        .add_enabled(ready && !changed && count > 0, Button::new(tr(lang, K_PHOTO_SERIES_RUN)))
                        .clicked()
                    {
                        if series.use_anchor {
                            series.pending.retain(|t| t.path != current);
                        }
                        series.phase = Phase::Open;
                        state.reply = None;
                        state.draft.clear();
                        advance = true;
                    }
                    clear = ui.button(tr(lang, K_ACTIONS_CANCEL)).clicked();
                });
            }
            Phase::Finished => {
                ui.row_wrapped(|ui| {
                    ui.label(trf(
                        lang,
                        K_PHOTO_SERIES_DONE,
                        &[("done", &series.done.to_string()), ("left", &series.failed.len().to_string())],
                    ));
                    if !series.failed.is_empty()
                        && ui
                            .add_enabled(
                                ready && state.conversation.retry.is_none(),
                                Button::new(tr(lang, K_PHOTO_SERIES_RETRY)),
                            )
                            .clicked()
                    {
                        series.pending.extend(series.failed.drain(..).map(|(target, _)| target));
                        series.stop = false;
                        series.phase = Phase::Open;
                        advance = true;
                    }
                    clear = ui.button(tr(lang, K_PHOTO_HIDE)).clicked();
                });
                if !series.failed.is_empty() {
                    ScrollArea::vertical().id_salt("incomplete").max_height(64.).show(ui, |ui| {
                        ui.label(
                            series
                                .failed
                                .iter()
                                .map(|(t, reason)| format!("{} · {reason}", target_name(&t.path)))
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                    });
                }
            }
            Phase::Open | Phase::Loading | Phase::Editing => {
                let mut cancel = false;
                ui.row(|ui| {
                    ui.label(trf(
                        lang,
                        K_PHOTO_SERIES_PROGRESS,
                        &[("done", &series.done.to_string()), ("left", &series.pending.len().to_string())],
                    ));
                    if ui.button(tr(lang, K_PHOTO_SEND_CANCEL)).clicked() {
                        series.stop();
                        cancel = state.pending.is_some();
                    }
                });
                if cancel {
                    self.cancel_generative();
                }
                return;
            }
        }
        if clear {
            state.series = None;
        }
        if advance {
            self.advance_series();
        }
    }
}

fn target_name(path: &std::path::Path) -> String {
    let folder = path.parent().and_then(std::path::Path::file_name).unwrap_or_default().to_string_lossy();
    format!("{folder}/{}", path.file_name().unwrap_or_default().to_string_lossy())
}
