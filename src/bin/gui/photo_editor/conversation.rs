//! Connect the active pi branch to the editor. Session entries describe
//! what happened. Only the normal editor commit path can change pixels.
use super::*;
use session::{Event as Receipt, Operation, Photo};

pub(super) type Previous = Arc<(FrameSource, Snapshot)>;

#[derive(Clone)]
pub(super) enum Reference {
    Previous(Previous),
    Frame(String),
    Preset(Preset),
}

#[derive(Default)]
pub(super) struct Conversation {
    pub visible: bool,
    pub view: Option<Arc<session::View>>,
    pub pinned: Option<(String, String)>,
    pub previous: Option<Previous>,
    pub(super) resume: Option<(Snapshot, String)>,
    pending: Option<Operation>,
    render: Option<(Previous, Option<Arc<EditRecipe>>)>,
    queued: Vec<Receipt>,
    pub retry: Option<Operation>,
}

impl Conversation {
    pub fn busy(&self) -> bool {
        self.pending.is_some() || (self.retry.is_none() && !self.queued.is_empty())
    }

    pub fn accepts_request(&self) -> bool {
        self.resume.is_none()
            && !matches!(self.pending, Some(Operation::Select { .. }))
            && !matches!(&self.pending, Some(Operation::Append { events, .. }) if events.first().is_some_and(|e| e.kind == "approved"))
    }

    // Undo and redo already enqueue the receipt that toggles the original
    // edit's status. Preserve the spoken request on that same history event.
    pub(super) fn history_request(&mut self, request: String, redo: bool, count: usize) -> Option<String> {
        let start = self.queued.len().checked_sub(count)?;
        let events = &self.queued[start..];
        let kind = if redo { "redone" } else { "undone" };
        if events.is_empty() || events.iter().any(|event| event.kind != kind) {
            return None;
        }
        let summary = events.iter().map(|e| format!("{}\n{}", e.request, e.reply)).collect::<Vec<_>>().join("\n");
        let tokens = events.iter().map(|e| e.tool.as_ref()?.get("edit")?.as_str()).collect::<Option<Vec<_>>>()?;
        let grouped = (count > 1).then(|| serde_json::json!({"edits":tokens}));
        // Only the last event carries the final view. A spoken instruction
        // stays one pi message even when it covers several editor steps.
        let mut event = self.queued.pop()?;
        self.queued.truncate(start);
        if grouped.is_some() {
            event.tool = grouped;
        }
        event.reply = summary.clone();
        event.request = request;
        self.queued.push(event);
        Some(summary)
    }

    pub(super) fn knows_edit(&self, token: &str) -> bool {
        if matches!(self.pending, Some(Operation::Select { .. })) {
            return false;
        }
        self.view.as_ref().is_some_and(|v| v.lines.iter().any(|l| l.token == token))
            || [&self.pending, &self.retry].into_iter().flatten().any(
                |op| matches!(op, Operation::Append { events, .. } if events.iter().any(|e| e.token == token)),
            )
    }

    pub fn id(&self) -> Option<String> {
        self.view.as_ref().map(|view| view.id.clone())
    }

    pub fn fresh(&mut self) {
        let sessions = self.view.as_ref().and_then(|view| view.sessions.clone());
        self.view = Some(Arc::new(session::View { sessions, ..Default::default() }));
        self.pinned = None;
        self.previous = None;
        self.resume = None;
    }

    pub fn pinned(&self) -> Option<Reference> {
        self.pinned.as_ref().map(|(key, _)| Reference::Frame(key.clone()))
    }
}

impl Reference {
    pub(super) fn lookup(
        query: &dialogue::ReferenceRequest,
        view: &session::View,
        previous: Option<&Previous>,
        current: &Photo,
    ) -> anyhow::Result<Self> {
        use dialogue::ReferenceRequest as Source;
        match query {
            Source::Preset { name } => Ok(Self::Preset(Preset::named(name)?)),
            Source::Previous if previous.is_some_and(|p| p.1.photo().key != current.key) => {
                Ok(Self::Previous(previous.unwrap().clone()))
            }
            _ => view
                .reference(query, current)
                .map(|key| Self::Frame(key.into()))
                .ok_or_else(|| dialogue::Refusal::Reference.into()),
        }
    }
}

impl Editor {
    pub(crate) fn note_history(&self, workspace: &mut WorkspaceView, lang: Lang, turn: &Turn, redo: bool) {
        if turn.token.is_empty()
            || self.photo().src_path.is_none()
            || !workspace.ui().photo_editor.conversation.knows_edit(&turn.token)
        {
            return;
        }
        let photo = Snapshot::capture(self, workspace).photo();
        let event = Receipt {
            token: new_variant_id(),
            photo,
            kind: if redo { "redone" } else { "undone" },
            request: tr(lang, if redo { K_APP_REDO } else { K_APP_UNDO }).into(),
            reply: panels::adjustment_summary(lang, turn),
            tool: Some(serde_json::json!({"edit": turn.token})),
            preview: None,
        };
        workspace.ui_mut().photo_editor.conversation.queued.push(event);
    }
}

impl Commands<'_> {
    pub(super) fn flush_photo_history(&mut self) {
        let chat = &mut self.workspace.ui_mut().photo_editor.conversation;
        if chat.pending.is_none() && chat.retry.is_none() && !chat.queued.is_empty() {
            let Some(id) = chat.id() else { return };
            let events = std::mem::take(&mut chat.queued);
            self.session_command(Operation::Append { id, events });
        }
    }

    pub(crate) fn remember_outgoing_photo(&mut self, next: &std::path::Path) {
        let Some(old) = self.editor.photo().src_path.as_ref() else { return };
        if old == next || self.workspace.open().open_in_flight {
            return;
        }
        let state = &mut self.workspace.ui_mut().photo_editor;
        if let Some(series) = &mut state.series {
            if series.active() && !series.opens(next) {
                series.stop();
            } else if !series.active() && !series.finished() {
                state.series = None;
            }
        }
        let previous = FrameSource::of(self.editor)
            .ok()
            .map(|frame| Arc::new((frame, Snapshot::capture(self.editor, self.workspace))));
        self.workspace.ui_mut().photo_editor.conversation.previous = previous;
    }

    pub(super) fn load_conversation(&mut self, request: &str) -> bool {
        let conversation = &self.workspace.ui().photo_editor.conversation;
        if conversation.retry.is_some() {
            self.workspace.ui_mut().photo_editor.conversation.visible = true;
            self.dialogue_error(tr(self.lang, K_PHOTO_SESSION_FAILED).into());
            return false;
        }
        // A follow-up may arrive before pi has recorded the last edit or
        // cancellation. Reuse the initial read's snapshot guard for both.
        let busy = conversation.busy();
        if !busy && conversation.view.is_some() {
            return true;
        }
        if !busy && !session::exists() {
            self.workspace.ui_mut().photo_editor.conversation.view = Some(Arc::new(session::View::default()));
            return true;
        }
        let snapshot = Snapshot::capture(self.editor, self.workspace);
        self.workspace.ui_mut().photo_editor.conversation.resume = Some((snapshot, request.to_owned()));
        if !busy {
            self.session_command(Operation::Read);
        }
        false
    }

    pub(super) fn session_command(&mut self, op: Operation) {
        let chat = &mut self.workspace.ui_mut().photo_editor.conversation;
        if chat.pending.is_some() {
            return;
        }
        let preview = chat.render.clone();
        chat.pending = Some(op.clone());
        self.services.spawn_worker(
            move || {
                let mut op = op;
                let run = || -> anyhow::Result<session::View> {
                    if let (Some((source, before)), Operation::Append { events, .. }) = (preview, &mut op) {
                        let (frame, snapshot) = source.as_ref();
                        let raw = &snapshot.card.as_ref().unwrap().0;
                        let event = &mut events[0];
                        let recipe = &snapshot.step.recipe;
                        if event.preview.is_none() {
                            event.preview = Some(frame.reference(recipe)?);
                        }
                        // A missing local resource prevents exact restoration,
                        // not the recording of the conversation or its frame.
                        if snapshot.source_stamp.is_some() {
                            let saved = serde_json::json!({
                                "source":snapshot.source_id(),
                                "after":session::save_recipe(raw, recipe).ok(),
                                "before":before.as_deref().and_then(|r| session::save_recipe(raw, r).ok()),
                                "start":before.as_deref().map(|r| snapshot.photo_with(r).look),
                            });
                            if saved["before"].is_string() || saved["after"].is_string() {
                                event.tool.get_or_insert_with(|| serde_json::json!({}))["saved"] = saved;
                            }
                        }
                    }
                    session::run(&op)
                };
                Msg::PhotoSession(Box::new(run()))
            },
            |e| Msg::PhotoSession(Box::new(Err(e))),
        );
    }

    pub(crate) fn finish_photo_session(&mut self, result: anyhow::Result<session::View>) {
        let Some(op) = self.workspace.ui_mut().photo_editor.conversation.pending.take() else { return };
        if result.is_ok() && self.workspace.status() == tr(self.lang, K_PHOTO_SESSION_FAILED) {
            self.workspace.set_status(String::new());
        }
        let state = &mut self.workspace.ui_mut().photo_editor;
        let chat = &mut state.conversation;
        let Ok(mut view) = result else {
            if let Err(error) = result {
                eprintln!("Photo session: {error:#}");
            }
            if matches!(op, Operation::Append { .. }) {
                chat.retry = Some(op);
            } else {
                state.retry = true;
            }
            chat.resume = None;
            chat.visible = true;
            self.workspace.set_status(tr(self.lang, K_PHOTO_SESSION_FAILED).into());
            return;
        };
        chat.retry = None;
        chat.render = None;
        if matches!(op, Operation::Select { .. }) {
            state.reply = None;
            state.series = None;
            state.retry = false;
            chat.previous = None;
            chat.pinned = None;
        }
        if let Operation::Append { events, .. } = &op
            && let Some(event) = events.first()
            && event.kind == "approved"
            && self
                .editor
                .photo()
                .src_path
                .as_deref()
                .is_some_and(|p| autoshade::store::photo_key(p) == event.photo.key)
        {
            if state.draft == event.request {
                state.draft.clear();
            }
            state.retry = false;
            self.workspace.set_status(tr(self.lang, K_PHOTO_APPROVED).into());
        }
        let chat = &mut self.workspace.ui_mut().photo_editor.conversation;
        if view.sessions.is_none() {
            view.sessions = chat.view.as_ref().and_then(|previous| previous.sessions.clone());
        }
        chat.view = Some(Arc::new(view));
        if let Some((start, text)) = chat.resume.take() {
            if self.can_edit_photo()
                && start.matches(self.editor, self.workspace)
                && self.workspace.ui().photo_editor.draft == text
            {
                self.send_dialogue();
            } else {
                self.dialogue_error(tr(self.lang, K_PHOTO_CONFLICT).into());
            }
        }
    }

    pub(super) fn record_turn(
        &mut self,
        kind: &'static str,
        request: String,
        reply: String,
        tool: Option<serde_json::Value>,
        preview: Option<String>,
    ) {
        let Some(id) = self.workspace.ui().photo_editor.conversation.id() else { return };
        if self.editor.photo().src_path.is_none() {
            return;
        }
        let start = Snapshot::capture(self.editor, self.workspace);
        let photo = start.photo();
        let token = new_variant_id();
        if kind == "edited"
            && let Some(turn) = &mut self.editor.history_mut().committed.turn
        {
            Arc::make_mut(turn).token.clone_from(&token);
        }
        let render = if matches!(kind, "approved" | "edited") {
            let Ok(frame) = FrameSource::of(self.editor) else {
                return self.dialogue_error(tr(self.lang, K_PHOTO_REFERENCE_MISSING).into());
            };
            let before = self
                .editor
                .session()
                .hist
                .undo_stack
                .last()
                .filter(|s| {
                    kind == "edited"
                        && s.same_pixels(&start.step)
                        && s.recipe.quarter_turns == start.step.recipe.quarter_turns
                })
                .map(|s| Arc::new(s.recipe.clone()));
            Some((Arc::new((frame, start)), before))
        } else {
            None
        };
        let event = Receipt { token, photo, kind, request, reply, tool, preview };
        self.workspace.ui_mut().photo_editor.conversation.render = render;
        self.session_command(Operation::Append { id, events: vec![event] });
    }
}
