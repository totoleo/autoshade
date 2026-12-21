use crate::harness::{Event as PhotoEvent, Key as PhotoKey};

/// Frame inputs and the corresponding texture deltas have to travel together.
/// A new texture map for each screenshot would lose earlier uploads.
struct PhotoWindow {
    app: AutoShadeApp,
    ctx: harness::Ctx,
    tick: usize,
    textures: ShotTextures,
    size: Sz,
}

impl PhotoWindow {
    fn open() -> Self {
        let mut app = AutoShadeApp::default().but_lang(Lang::Zh);
        app.workspace_mut().genai_mut().preview_edge = 2560;
        let ctx = harness::Ctx::new();
        crate::theme::install_fonts(&ctx);
        crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
        ctx.input_mut(|i| i.max_texture_side = 4096);
        Self { app, ctx, tick: 0, textures: ShotTextures::default(), size: sz(1440., 900.) }
    }

    fn frame(&mut self, events: Vec<PhotoEvent>) -> Out {
        self.tick += 1;
        let out = self.ctx.frame(&mut self.app, self.size, self.tick, events);
        out.record(&mut self.textures);
        out
    }

    fn idle(&mut self) -> Out {
        self.frame(Vec::new());
        self.frame(Vec::new())
    }

    fn position(&mut self, label: &str) -> Pt {
        let out = self.idle();
        out.text_rect(label).unwrap_or_else(|| panic!("missing {label} in {:?}", out.texts())).center()
    }

    fn at(&mut self, point: Pt) {
        for pressed in [true, false] {
            self.frame(vec![PhotoEvent::PointerMoved(point), PhotoEvent::PointerButton { pos: point, pressed }]);
        }
        self.frame(vec![PhotoEvent::PointerGone]);
    }

    fn press(&mut self, label: &str) {
        let p = self.position(label);
        self.at(p);
    }

    fn mark(&mut self, label: &str) {
        let p = self.position(label);
        for pressed in [true, false] {
            self.tick += 1;
            let events = vec![PhotoEvent::PointerMoved(p), PhotoEvent::PointerButton { pos: p, pressed }];
            let mods = harness::Mods { ctrl: true, command: true, shift: false };
            let out = self.ctx.frame_with_mods(&mut self.app, self.size, self.tick, events, mods);
            out.record(&mut self.textures);
        }
        self.frame(vec![PhotoEvent::PointerGone]);
    }

    fn drag_contrast(&mut self, distance: f32) -> f32 {
        let old = self.recipe().contrast;
        let row = self.position(tr(Lang::Zh, K_DEVELOP_CONTRAST));
        let num = self
            .idle()
            .text_rect_where(&format!("{old:.0}"), |r| r.min.x > row.x && (row.y - r.center().y).abs() < 3.)
            .expect("the numeric value on the contrast row")
            .center();
        let target = pt(num.x, num.y - distance);
        self.frame(vec![PhotoEvent::PointerMoved(num), PhotoEvent::PointerButton { pos: num, pressed: true }]);
        self.frame(vec![PhotoEvent::PointerMoved(target)]);
        self.frame(vec![PhotoEvent::PointerButton { pos: target, pressed: false }]);
        self.frame(vec![PhotoEvent::PointerGone]);
        let now = self.recipe().contrast;
        assert!(now > old, "contrast remained at {old}");
        now
    }

    fn crop_corner(&mut self) {
        self.frame(vec![PhotoEvent::Key(PhotoKey::R)]);
        let frame = self.idle();
        let art = frame.texture_rect(self.app.editor().plates().after_tex.as_ref().unwrap()).unwrap();
        let corner = shift(art.min, 2., 2.);
        let inside = shift(corner, 38., 52.);
        self.frame(vec![
            PhotoEvent::PointerMoved(corner),
            PhotoEvent::PointerButton { pos: corner, pressed: true },
        ]);
        self.frame(vec![PhotoEvent::PointerMoved(inside)]);
        self.frame(vec![PhotoEvent::PointerButton { pos: inside, pressed: false }]);
        self.frame(vec![PhotoEvent::PointerGone, PhotoEvent::Key(PhotoKey::Enter)]);
        self.wait();
    }

    fn nudge_sky_exposure(&mut self) {
        let mut ctx = harness::Ctx::new();
        crate::theme::install_fonts(&ctx);
        let mut tick = 0;
        let mut frame = |events| {
            tick += 1;
            ctx.run_events(440., 1000., tick, events, |ctx| {
                harness::side_panel(ctx, "sky_controls", 340., |ui| {
                    self.app.draw_panel(|p| {
                        if p.dev_mask_adjustments(ui, 0) {
                            p.editor.doc_mut().recipe.clamp();
                            p.editor.session_mut().dirty = true;
                        }
                    });
                });
            })
        };
        frame(Vec::new());
        let row = frame(Vec::new()).text_rect(tr(Lang::Zh, K_DEVELOP_EXPOSURE)).unwrap().center();
        frame(vec![PhotoEvent::PointerMoved(row)]);
        for _ in 0..6 {
            frame(vec![PhotoEvent::Key(PhotoKey::ArrowDown)]);
        }
        self.wait();
    }

    fn wait(&mut self) {
        let t = Instant::now();
        loop {
            self.frame(Vec::new());
            let busy = self.app.workspace().busy()
                || self.app.workspace().ui().photo_editor.session_pending()
                || self.app.workspace().open().open_in_flight
                || self.app.workspace().open().source_part_inflight.is_some()
                || self.app.editor().scheduler().busy()
                || self.app.workspace().gal().thumb_inflight > 0;
            if !busy && !self.app.editor().session().dirty {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(180), "{}", self.app.workspace().status());
            std::thread::sleep(Duration::from_millis(12));
        }
        self.idle();
    }

    fn wait_for_release(&mut self, worker: std::sync::Weak<std::sync::atomic::AtomicBool>) {
        let stop = Instant::now();
        while worker.upgrade().is_some() {
            assert!(stop.elapsed() < Duration::from_secs(3), "cancelled worker is still active");
            self.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(20));
        }
        eprintln!("cancel to worker exit {:?}", stop.elapsed());
        self.wait();
    }

    fn shoot(&mut self, root: &std::path::Path, name: &str) {
        self.idle();
        let started = Instant::now();
        while self.app.workspace().ui().photo_editor.preparing_presets()
            || (self.app.editor().plates().canvas_fade.is_some() && !self.app.commands().show_grid())
        {
            assert!(started.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(12));
            self.frame(Vec::new());
        }
        let out = self.idle();
        out.pixels(&self.ctx, &self.textures, self.size).save(root.join(format!("{name}.png"))).unwrap();
    }

    fn type_request(&mut self, request: &str) {
        self.press(tr(Lang::Zh, K_PHOTO_MESSAGE));
        let out = self.frame(vec![PhotoEvent::Text(request)]);
        assert!(out.texts().iter().any(|s| s.contains(request)), "{:?}", out.texts());
        self.frame(vec![PhotoEvent::Key(PhotoKey::Enter)]);
    }

    fn recipe(&self) -> EditRecipe {
        self.app.editor().doc().recipe.clone()
    }

    fn export_jpeg(&mut self, out: &std::path::Path) -> (u32, u32) {
        self.app.workspace_mut().exp_mut().dest = ExportDest::LastUsed;
        self.app.workspace_mut().exp_mut().last_dir = Some(out.to_owned());
        self.press("▾");
        self.press(tr(Lang::Zh, ExportFormat::Jpeg.label()));
        assert!(self.app.workspace().exp().format == ExportFormat::Jpeg);
        let ExportRoute::Render(jpg) = self.app.editor().export_route(self.app.workspace()) else {
            panic!("no export path")
        };
        assert!(jpg.starts_with(out) && !jpg.exists());
        assert_eq!(jpg.extension().unwrap(), "jpg");
        let t = Instant::now();
        self.press(tr(Lang::Zh, K_PHOTO_EXPORT));
        assert!(self.app.workspace().busy(), "{}", self.app.workspace().status());
        self.wait();
        eprintln!("export {:?}", t.elapsed());
        image::image_dimensions(&jpg).unwrap()
    }
}

#[test]
fn the_manual_panel_is_persistent_only_when_pinned() {
    let mut w = PhotoWindow::open();
    let frame = w.idle();
    assert!(frame.text_rect(tr(Lang::Zh, K_PHOTO_MANUAL)).is_none());
    assert!(w.app.workspace().view().mode == ViewMode::AfterOnly);
    w.press("···");
    w.press(tr(Lang::Zh, K_PHOTO_MANUAL));
    assert!(w.app.workspace().ui().photo_editor.manual);
    assert!(!w.app.prefs_snapshot().manual_default);
    w.app.workspace_mut().ui_mut().photo_editor.manual_default = true;
    w.app.workspace_mut().ui_mut().photo_editor.manual = false;
    let mut restored = AutoShadeApp::default();
    restored.restore_prefs(w.app.prefs_snapshot());
    assert!(restored.workspace().ui().photo_editor.manual);
    assert!(restored.prefs_snapshot().manual_default);
    let old: Prefs = serde_json::from_str("{}").unwrap();
    restored.restore_prefs(old);
    assert!(!restored.workspace().ui().photo_editor.manual);
}

#[test]
fn a_successful_preset_clears_only_the_old_preset_errors() {
    for lang in [Lang::Zh, Lang::En] {
        let mut app = AutoShadeApp::default().but_lang(lang);
        let other = tr(lang, K_PHOTO_CONFLICT);
        for message in [other, tr(lang, K_PHOTO_PRESET_CHANGED), tr(lang, K_PHOTO_PRESET_AREA_FAILED)] {
            app.workspace_mut().recipe_status(false, message.into());
        }
        assert_eq!(app.workspace().chrome().toasts.len(), 3);
        app.commands().place_preset(crate::photo_editor::Preset::Soft);
        assert!(app.editor().doc().recipe.exposure_ev > 0.);
        let toasts = &app.workspace().chrome().toasts;
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].text, other);
    }
}

#[test]
fn a_late_analysis_does_not_replace_manual_changes_or_save_them() {
    let (mut app, _scrub) = app_with_masked_photo("late_edit");
    let ctx = harness::Ctx::new();
    let (epoch, _) = app.workspace_mut().arm_cancel();
    app.workspace_mut().set_busy(true);
    app.editor_workspace_mut().0.doc_mut().recipe.exposure_ev = 0.;
    let start = crate::photo_editor::Snapshot::capture(app.editor(), app.workspace());
    app.workspace_mut().ui_mut().photo_editor.analysis = Some(start);
    let mut candidate = app.editor().doc().recipe.clone();
    candidate.contrast = 20.;
    app.editor_mut().doc_mut().recipe.exposure_ev = 0.5;
    let saved = app.editor().session().hist.saved_recipe.clone();
    let verdict = autoshade::advisor::Verdict {
        decision: autoshade::advisor::Decision::Accept,
        reasons: vec![],
        revised_hint: None,
    };
    app.services().tx.send(Msg::Analyzed(epoch, Box::new(Ok((candidate, verdict, Vec::new()))))).unwrap();
    app.poll_workers(&ctx);
    assert_eq!(app.editor().doc().recipe.exposure_ev, 0.5);
    assert_eq!(app.editor().session().hist.saved_recipe, saved);
    assert!(!app.workspace().busy());
    assert!(app.workspace().status().contains(tr(app.lang(), K_PHOTO_CONFLICT)));
}

struct PhotoCase {
    src: PathBuf,
    raw: PathBuf,
    out: PathBuf,
    original: String,
    _scrub: Scrub,
}

impl PhotoCase {
    fn new() -> Self {
        assert!(std::env::var("AUTOSHADE_DIALOGUE_PORT").is_ok_and(|s| s.parse::<u16>().is_ok_and(|p| p != 0)));
        let raw = PathBuf::from(std::env::var_os("AUTOSHADE_TEST_RAW").unwrap());
        let root = PathBuf::from(std::env::var_os("AUTOSHADE_SHOT_DIR").unwrap());
        let dir = root.join(new_variant_id());
        let date = raw.parent().unwrap().file_name().unwrap();
        let copy = dir.join("input").join(date);
        std::fs::create_dir_all(&copy).unwrap();
        let src = copy.join(raw.file_name().unwrap());
        let original = autoshade::describe::frame_digest(&raw).unwrap();
        std::fs::copy(&raw, &src).unwrap();
        let _scrub = Scrub(vec![dir.join("input"), autoshade::store::develop_dir(&src)]);
        let out = dir.join(date).join(raw.file_stem().unwrap());
        std::fs::create_dir_all(&out).unwrap();
        Self { src, raw, out, original, _scrub }
    }
}

fn copy_twin(src: &std::path::Path) -> PathBuf {
    let other = PathBuf::from(std::env::var_os("AUTOSHADE_TEST_TWIN").unwrap());
    assert_eq!(src.file_name(), other.file_name());
    let folder = src.parent().unwrap().parent().unwrap();
    let twin = folder.join(other.parent().unwrap().file_name().unwrap()).join(other.file_name().unwrap());
    assert_ne!(src, twin);
    std::fs::create_dir_all(twin.parent().unwrap()).unwrap();
    std::fs::copy(&other, &twin).unwrap();
    twin
}

#[test]
#[ignore = "two real RAWs with the same name from different date folders"]
fn switching_same_named_photos_keeps_their_edits_and_drafts_apart() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let twin = copy_twin(&src);
    let folder = src.parent().unwrap().parent().unwrap();
    let _other_store = Scrub(vec![autoshade::store::develop_dir(&twin)]);
    let name = gallery_name;
    let mut w = PhotoWindow::open();
    w.app.commands().open_folder(folder.to_path_buf());
    w.wait();
    w.wait();
    assert_eq!(w.app.workspace().gal().gallery.len(), 2);
    w.shoot(&out, "dates");
    w.press(&name(&src));
    w.wait();
    assert_eq!(w.app.editor().photo().src_path.as_ref(), Some(&src));
    w.press(tr(Lang::Zh, K_PHOTO_MONO));
    w.wait();
    let mono = w.recipe();
    assert_eq!(mono.saturation, -100.);
    w.press(&format!("{} ▾", tr(Lang::Zh, K_PHOTO_AUTO)));
    w.press(tr(Lang::Zh, K_PHOTO_SKY));
    w.press(tr(Lang::Zh, K_PHOTO_MESSAGE));
    let draft = "天空再亮一点";
    w.frame(vec![PhotoEvent::Text(draft)]);
    w.press(tr(Lang::Zh, K_PHOTO_GALLERY));
    w.press(&name(&twin));
    w.wait();
    assert_eq!(w.app.editor().photo().src_path.as_ref(), Some(&twin));
    assert_ne!(w.recipe().saturation, mono.saturation);
    assert!(w.idle().text_rect(tr(Lang::Zh, K_PHOTO_MESSAGE)).is_some());
    assert!(w.idle().text_rect(&format!("{} ▾", tr(Lang::Zh, K_PHOTO_AUTO))).is_some());
    w.press(tr(Lang::Zh, K_PHOTO_WARM));
    w.wait();
    w.press(tr(Lang::Zh, K_PHOTO_GALLERY));
    w.press(&name(&src));
    w.wait();
    assert_eq!(w.app.editor().photo().src_path.as_ref(), Some(&src));
    assert_eq!(w.recipe().saturation, mono.saturation);
    let frame = w.idle();
    assert!(frame.text_rect(&format!("{} ▾", tr(Lang::Zh, K_PHOTO_SKY))).is_some(), "{:?}", frame.texts());
    assert!(frame.texts().iter().any(|s| s.contains(draft)));
    assert!(!autoshade::store::recipe_target(&src).exists() && !autoshade::store::recipe_target(&twin).exists());
    w.shoot(&out, "return");
}

#[test]
#[ignore = "two real RAWs, an isolated pi store and a closed loopback port"]
fn a_waiting_request_stays_with_its_original_photo_and_revision() {
    let PhotoCase { src, _scrub, .. } = PhotoCase::new();
    let twin = copy_twin(&src);
    let _peer = Scrub(vec![autoshade::store::develop_dir(&twin)]);
    let open = || {
        let mut w = PhotoWindow::open();
        w.app.commands().open_path(src.clone());
        w.wait();
        w
    };
    let mut w = open();
    w.press(tr(Lang::Zh, K_PHOTO_CONVERSATION));
    w.wait();
    w.press(tr(Lang::Zh, K_PHOTO_APPROVE_CURRENT));
    w.wait();
    let branch = w.app.workspace().ui().photo_editor.transcript().unwrap();
    assert_eq!(branch.lines.len(), 1);
    let id = branch.id.clone();
    let approved = w.recipe();
    let original = crate::photo_editor::Snapshot::capture(w.app.editor(), w.app.workspace());
    assert_eq!(original.session_recipe(branch, 1, false).unwrap(), approved);
    assert!(original.session_recipe(branch, 1, true).is_err());
    drop(w);
    for action in ["cancel", "change", "switch"] {
        let mut w = open();
        w.type_request("颜色对了");
        assert!(w.app.workspace().ui().photo_editor.session_pending());
        assert!(w.app.workspace().ui().photo_editor.dialogue_running());
        assert!(!w.app.workspace().busy());
        match action {
            "cancel" => w.press(tr(Lang::Zh, K_PHOTO_SEND_CANCEL)),
            "change" => w.app.commands().apply_preset(crate::photo_editor::Preset::Mono),
            _ => w.app.commands().open_path(twin.clone()),
        }
        w.wait();
        let branch = w.app.workspace().ui().photo_editor.transcript().unwrap();
        assert_eq!(branch.id, id);
        assert_eq!(branch.lines.len(), 1, "{action} · {:?}", branch.lines);
        assert!(!w.app.workspace().ui().photo_editor.dialogue_running());
        let snapshot = crate::photo_editor::Snapshot::capture(w.app.editor(), w.app.workspace());
        let recovered = snapshot.session_recipe(branch, 1, false);
        if action == "switch" {
            assert!(recovered.is_err());
            assert_eq!(w.app.editor().photo().src_path.as_ref(), Some(&twin));
            assert!(w.idle().text_rect(tr(Lang::Zh, K_PHOTO_MESSAGE)).is_some());
        } else {
            assert_eq!(recovered.unwrap(), approved);
            assert!(w.idle().texts().iter().any(|s| s.contains("颜色对了")));
            if action == "change" {
                assert_eq!(w.recipe().saturation, -100.);
            }
        }
        assert!(!autoshade::store::recipe_target(&src).exists());
        assert!(!autoshade::store::recipe_target(&twin).exists());
    }
}

fn gallery_name(p: &std::path::Path) -> String {
    format!(
        "{} / {}",
        p.parent().unwrap().file_name().unwrap().to_string_lossy(),
        p.file_name().unwrap().to_string_lossy()
    )
}

fn marked_pair(src: &std::path::Path, twin: &std::path::Path) -> PhotoWindow {
    let mut w = PhotoWindow::open();
    w.app.commands().open_folder(src.parent().unwrap().parent().unwrap().to_owned());
    w.wait();
    w.wait();
    assert_eq!(w.app.workspace().gal().gallery.len(), 2);
    w.mark(&gallery_name(src));
    w.mark(&gallery_name(twin));
    assert_eq!(w.app.workspace().gal().multi_sel.len(), 2);
    w.press(&gallery_name(src));
    w.wait();
    w
}

#[test]
#[ignore = "two real RAWs, isolated gallery and loopback vision model"]
fn a_series_can_stop_and_resume_without_touching_the_reference() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let twin = copy_twin(&src);
    let _other = Scrub(vec![autoshade::store::develop_dir(&twin)]);
    let mut w = marked_pair(&src, &twin);
    w.press(tr(Lang::Zh, K_PHOTO_WARM));
    w.wait();
    let anchor = w.recipe();
    w.type_request("参考这张的色调，调整选中的照片，保留光影层次。");
    w.wait();
    let calls = autoshade::harness::dialogue::MAX_CALLS.to_string();
    let confirm = trf(Lang::Zh, K_PHOTO_SERIES_CHECK, &[("n", "1"), ("calls", &calls)]);
    assert!(w.idle().text_rect(&confirm).is_some());
    w.shoot(&out, "reference-selection");
    w.press(tr(Lang::Zh, K_PHOTO_SERIES_RUN));
    let started = Instant::now();
    while !w.app.workspace().ui().photo_editor.dialogue_running() {
        w.frame(Vec::new());
        assert!(started.elapsed() < Duration::from_secs(45), "{}", w.app.workspace().status());
        std::thread::sleep(Duration::from_millis(12));
    }
    assert_eq!(w.app.editor().photo().src_path.as_ref(), Some(&twin));
    let before = w.recipe();
    let worker = Arc::downgrade(w.app.workspace().tools().gen_cancel.as_ref().unwrap());
    w.press(tr(Lang::Zh, K_PHOTO_SEND_CANCEL));
    w.wait_for_release(worker);
    assert_eq!(w.recipe(), before);
    assert!(w.app.editor().session().hist.undo_stack.is_empty());
    let transcript = w.app.workspace().ui().photo_editor.transcript().unwrap();
    assert_eq!(transcript.lines.len(), 1);
    assert_eq!(transcript.lines[0].kind, "cancelled");
    assert_eq!(transcript.lines[0].reply, tr(Lang::Zh, K_PHOTO_STOPPED));
    w.shoot(&out, "series-stopped");
    w.press(tr(Lang::Zh, K_PHOTO_SERIES_RETRY));
    w.wait();
    let transcript = w.app.workspace().ui().photo_editor.transcript().unwrap();
    assert_eq!(transcript.lines.len(), 2);
    assert_eq!(transcript.lines[1].kind, "edited", "{:?}", transcript.lines);
    assert_ne!(w.recipe(), before);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 1);
    assert!(w.app.editor().session().hist.committed.turn.as_ref().unwrap().checks.reviews > 0);
    w.shoot(&out, "series-retried");
    w.press(tr(Lang::Zh, K_PHOTO_GALLERY));
    w.press(&gallery_name(&src));
    w.wait();
    assert_eq!(w.recipe(), anchor);
    assert!(!autoshade::store::recipe_target(&src).exists() && !autoshade::store::recipe_target(&twin).exists());
}

#[test]
#[ignore = "two real RAWs, isolated gallery and loopback vision model"]
fn selected_photos_keep_their_own_undo_and_retry_only_missing_edits() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let twin = copy_twin(&src);
    let _other = Scrub(vec![autoshade::store::develop_dir(&twin)]);
    let mut w = marked_pair(&src, &twin);
    let base = w.recipe();
    w.type_request("把选中的照片全图曝光提高 0.2 EV，其他不变。");
    w.wait();
    assert_eq!(w.recipe(), base);
    assert!(w.app.workspace().ui().photo_editor.transcript().unwrap().lines.is_empty());
    w.shoot(&out, "targets");
    let hidden = twin.with_extension("absent");
    std::fs::rename(&twin, &hidden).unwrap();
    w.press(tr(Lang::Zh, K_PHOTO_SERIES_RUN));
    w.wait();
    let edited = w.recipe();
    assert!((edited.exposure_ev - base.exposure_ev - 0.2).abs() < 0.001, "{}", w.app.workspace().status());
    assert_eq!(w.app.workspace().ui().photo_editor.transcript().unwrap().lines.len(), 1);
    assert!(w.idle().texts().iter().any(|s| s.contains(tr(Lang::Zh, K_PHOTO_SERIES_MISSING))));
    w.shoot(&out, "incomplete");
    std::fs::rename(&hidden, &twin).unwrap();
    w.press(tr(Lang::Zh, K_PHOTO_SERIES_RETRY));
    w.wait();
    assert_eq!(w.app.editor().photo().src_path.as_ref(), Some(&twin));
    let branch = w.app.workspace().ui().photo_editor.transcript().unwrap();
    assert_eq!(branch.lines.len(), 2, "{}", w.app.workspace().status());
    assert!(branch.lines.iter().all(|line| line.kind == "edited"), "{:?}", branch.lines);
    assert_ne!(branch.lines[0].photo.key, branch.lines[1].photo.key);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 1);
    let second = w.recipe();
    w.shoot(&out, "complete");
    w.press(tr(Lang::Zh, K_PHOTO_GALLERY));
    w.press(&gallery_name(&src));
    w.wait();
    assert_eq!(w.recipe(), edited);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 1);
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), base);
    w.type_request("请把上一张的全图曝光降低 0.1 EV，其他不变。");
    w.wait();
    assert_eq!(w.recipe(), base);
    w.press(tr(Lang::Zh, K_PHOTO_SERIES_RUN));
    w.wait();
    assert_eq!(w.app.editor().photo().src_path.as_ref(), Some(&twin));
    assert!((w.recipe().exposure_ev - second.exposure_ev + 0.1).abs() < 0.001, "{}", w.app.workspace().status());
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), second);
    assert!(!autoshade::store::recipe_target(&src).exists() && !autoshade::store::recipe_target(&twin).exists());
}

#[test]
#[ignore = "real RAW, private empty store and a loopback vision model"]
fn an_edit_and_rapid_undo_redo_resume_after_saving_and_reopening() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    w.type_request("只把全图曝光提高 0.4 EV，其他保持不变。");
    let started = Instant::now();
    while w.app.workspace().busy() {
        assert!(started.elapsed() < Duration::from_secs(100));
        std::thread::sleep(Duration::from_millis(12));
        w.frame(Vec::new());
    }
    assert!(w.app.workspace().ui().photo_editor.session_pending());
    let edited = w.recipe();
    assert!((edited.exposure_ev - base.exposure_ev - 0.4).abs() < 0.001);
    w.press(tr(Lang::Zh, K_APP_UNDO));
    assert_eq!(w.recipe(), base);
    w.press(tr(Lang::Zh, K_APP_REDO));
    assert_eq!(w.recipe(), edited);
    w.wait();
    let view = w.app.workspace().ui().photo_editor.transcript().unwrap();
    assert_eq!(view.lines.iter().map(|l| l.kind.as_str()).collect::<Vec<_>>(), ["edited", "undone", "redone"]);
    assert!(!view.lines[0].undone);
    for line in &view.lines[1..] {
        assert_eq!(line.tool.as_ref().unwrap()["edit"], view.lines[0].token);
    }
    let id = view.id.clone();
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    let path = autoshade::store::recipe_target(&src);
    let saved = std::fs::read(&path).unwrap();
    drop(w);

    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    assert_eq!(w.recipe(), edited);
    assert!(w.app.editor().session().hist.undo_stack.is_empty());
    w.type_request("收回来一半");
    w.wait();
    let view = w.app.workspace().ui().photo_editor.transcript().unwrap();
    assert_eq!(view.id, id);
    assert_eq!(view.lines.len(), 4, "{} {:?}", w.app.workspace().status(), view.lines);
    assert!((w.recipe().exposure_ev - base.exposure_ev - 0.2).abs() < 0.001);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 1);
    let store = PathBuf::from(std::env::var_os("AUTOSHADE_DATA_DIR").unwrap());
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(store.join("harness").join("photo-sessions").join("session.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    w.type_request("收回来一半");
    w.wait();
    let reduced = w.recipe();
    assert!((reduced.exposure_ev - base.exposure_ev - 0.1).abs() < 0.001);
    assert_eq!(w.app.workspace().ui().photo_editor.transcript().unwrap().lines.len(), 4);
    w.shoot(&out, "session-locked");
    drop(lock);
    w.press(tr(Lang::Zh, K_PHOTO_RETRY_SESSION));
    w.wait();
    let view = w.app.workspace().ui().photo_editor.transcript().unwrap();
    assert_eq!(view.lines.len(), 5, "{}", w.app.workspace().status());
    assert_eq!(w.recipe(), reduced);
    assert_ne!(w.app.workspace().status(), tr(Lang::Zh, K_PHOTO_SESSION_FAILED));
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 2);
    assert_eq!(std::fs::read(path).unwrap(), saved);
    w.shoot(&out, "session-recovered");
}

fn check_empty_preset_library() {
    use autoshade::recipe_library as library;
    let store = PathBuf::from(std::env::var_os("AUTOSHADE_DATA_DIR").unwrap());
    assert_eq!(library::library_dir(), store.join(library::DIR_NAME));
    assert!(library::list().is_empty());
}

#[test]
#[ignore = "real RAW, an empty isolated preset library and a closed loopback port"]
fn manual_presets_are_available_offline_across_pages() {
    check_empty_preset_library();
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let port = std::env::var("AUTOSHADE_DIALOGUE_PORT").unwrap().parse::<u16>().unwrap();
    assert!(std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).is_err());
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    w.press("···");
    w.press(tr(Lang::Zh, K_PHOTO_MANUAL));
    w.drag_contrast(35.);
    w.wait();
    w.press(tr(Lang::Zh, K_PHOTO_HIDE));
    let manual = w.recipe();
    w.size = sz(920., 680.);
    w.press(tr(Lang::Zh, K_PHOTO_SAVE_PRESET));
    assert!(w.app.workspace().modal_up());
    w.idle();
    w.frame(vec![PhotoEvent::Text("01")]);
    w.press(tr(Lang::Zh, K_PHOTO_CREATE_PRESET));
    for (style, name) in [
        (K_PHOTO_SOFT, "02"),
        (K_PHOTO_CLEAR, "03"),
        (K_PHOTO_WARM, "04"),
        (K_PHOTO_FILM, "05"),
        (K_PHOTO_MONO, "06"),
    ] {
        w.press(tr(Lang::Zh, K_PHOTO_BUILT_IN));
        w.press(tr(Lang::Zh, style));
        w.wait();
        w.press(tr(Lang::Zh, K_PHOTO_SAVE_PRESET));
        w.idle();
        w.frame(vec![PhotoEvent::Text(name)]);
        w.frame(vec![PhotoEvent::Key(PhotoKey::Enter)]);
        w.position(name);
    }
    assert_eq!(w.recipe().saturation, -100.);
    w.position("2 / 2");
    w.press("←");
    w.position("1 / 2");
    w.shoot(&out, "preset-pages");
    w.press("01");
    w.wait();
    assert_eq!(w.recipe(), manual);
    w.press("→");
    w.press("06");
    w.wait();
    assert_eq!(w.recipe().saturation, -100.);
    assert_eq!(recipe_library::list().len(), 6);
    assert!(!autoshade::store::recipe_target(&src).exists());
}

#[test]
#[ignore = "two sky RAWs, an empty isolated preset library, local vision model and sky segmentation"]
fn save_a_personal_preset_and_apply_it_to_another_photo() {
    use autoshade::recipe_library as library;
    check_empty_preset_library();
    let PhotoCase { src, raw, out, original, _scrub } = PhotoCase::new();
    let twin = copy_twin(&src);
    let twin_digest = autoshade::describe::frame_digest(&twin).unwrap();
    let _other_store = Scrub(vec![autoshade::store::develop_dir(&twin)]);
    let second = out
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(twin.parent().unwrap().file_name().unwrap())
        .join(twin.file_stem().unwrap());
    std::fs::create_dir_all(&second).unwrap();
    let name = "柔和光影";
    let local = "柔和光影天空";
    let path = library::entry_path(name);
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    w.press(tr(Lang::Zh, K_PHOTO_SOFT));
    w.wait();
    w.type_request("只把全图曝光提高 0.6 EV，其他保持不变。");
    w.wait();
    assert!((w.recipe().exposure_ev - 1.).abs() < 0.001, "{}", w.app.workspace().status());
    w.press("···");
    w.press(tr(Lang::Zh, K_PHOTO_MANUAL));
    let contrast = w.drag_contrast(35.);
    w.wait();
    let source = w.recipe();
    let revision = w.app.editor().session().hist.revision;
    w.press(tr(Lang::Zh, K_PHOTO_SAVE_PRESET));
    assert!(w.app.workspace().modal_up());
    w.idle();
    w.frame(vec![PhotoEvent::Preedit("ri")]);
    w.frame(vec![PhotoEvent::Commit(name), PhotoEvent::Key(PhotoKey::Enter)]);
    w.frame(vec![PhotoEvent::KeyCommand(PhotoKey::S)]);
    assert!(!path.exists() && w.app.workspace().modal_up());
    w.shoot(&out, "name");
    w.press(tr(Lang::Zh, K_PHOTO_CREATE_PRESET));
    assert!(path.is_file(), "{:?}", w.idle().texts());
    assert!(!w.app.workspace().modal_up());
    let stored = library::read(name).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(stored.contrast, contrast);
    assert_eq!(stored.exposure_ev, source.exposure_ev);
    assert_eq!(stored.highlights, source.highlights);
    assert_eq!(w.recipe(), source);
    assert_eq!(w.app.editor().session().hist.revision, revision);
    assert!(!autoshade::store::recipe_target(&src).exists());
    w.press(tr(Lang::Zh, K_PHOTO_HIDE));
    w.shoot(&out, "saved");
    w.position(name);
    w.type_request("保存为预设");
    w.wait();
    assert!(w.app.workspace().modal_up() && !w.app.workspace().busy());
    w.idle();
    w.frame(vec![PhotoEvent::Text(local)]);
    w.frame(vec![PhotoEvent::Key(PhotoKey::Escape)]);
    w.idle();
    assert!(!w.app.workspace().modal_up());
    assert_eq!(library::list().len(), 1);
    assert_eq!(w.app.editor().session().hist.revision, revision);
    w.type_request("只把天空曝光降低 0.6 EV，地面和其他参数保持不变。");
    w.wait();
    let with_sky = w.recipe();
    assert_eq!(with_sky.masks.len(), 1, "{}", w.app.workspace().status());
    w.press(tr(Lang::Zh, K_PHOTO_SAVE_PRESET));
    w.idle();
    w.frame(vec![PhotoEvent::Text(name)]);
    w.frame(vec![PhotoEvent::Key(PhotoKey::Enter)]);
    assert!(w.app.workspace().modal_up());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    w.shoot(&out, "duplicate");
    w.frame(vec![PhotoEvent::Text("天空")]);
    w.frame(vec![PhotoEvent::Key(PhotoKey::Enter)]);
    assert!(!w.app.workspace().modal_up(), "{:?}", w.idle().texts());
    let mut saved = library::read(local).unwrap();
    assert_eq!(saved.masks.len(), 1);
    assert!(saved.raster_paths_mut().is_empty());
    assert_eq!(library::list().len(), 2);
    let revision = w.app.editor().session().hist.revision;
    w.press(local);
    w.wait();
    assert_eq!(w.recipe(), with_sky);
    assert_eq!(w.app.editor().session().hist.revision, revision);
    assert_eq!(w.app.workspace().status(), tr(Lang::Zh, K_PHOTO_PRESET_UNCHANGED));
    assert!(!autoshade::store::recipe_target(&src).exists());
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    drop(w);

    let mut w = PhotoWindow::open();
    w.app.commands().open_path(twin.clone());
    w.wait();
    w.shoot(&second, "personal");
    w.position(name);
    w.position(local);
    w.crop_corner();
    let before = w.recipe();
    assert!(before.crop.is_some() && before.masks.is_empty());
    let revision = w.app.editor().session().hist.revision;
    w.press(tr(Lang::Zh, K_PHOTO_SAVE_PRESET));
    w.idle();
    w.frame(vec![PhotoEvent::Text("裁切")]);
    w.frame(vec![PhotoEvent::Key(PhotoKey::Enter)]);
    assert!(w.app.workspace().modal_up());
    w.position(tr(Lang::Zh, K_PHOTO_PRESET_EMPTY));
    w.press(tr(Lang::Zh, K_ACTIONS_CANCEL));
    assert_eq!(library::list().len(), 2);
    w.size = sz(920., 680.);
    w.shoot(&second, "narrow");
    w.position(tr(Lang::Zh, K_PHOTO_SAVE_PRESET));
    let look = w.position(name);
    assert!(look.y < w.position(tr(Lang::Zh, K_PHOTO_SEND)).y - 25., "preset below footer at {look:?}");
    w.frame(vec![PhotoEvent::PointerMoved(look)]);
    assert!(w.app.workspace().ui().photo_editor.preview.is_some());
    w.shoot(&second, "hover");
    w.frame(vec![PhotoEvent::PointerGone]);
    assert_eq!(w.recipe(), before);
    assert_eq!(w.app.editor().session().hist.revision, revision);
    let now = Instant::now();
    w.at(look);
    w.wait();
    let global = w.recipe();
    eprintln!("named look to preview {:?}, exposure {}, contrast {contrast}", now.elapsed(), global.exposure_ev);
    assert_eq!(global.crop, before.crop);
    assert_eq!(global.contrast, contrast);
    assert_eq!(global.exposure_ev, source.exposure_ev);
    assert_eq!(global.lens_profile, before.lens_profile);
    assert_eq!(global.as_shot_k, before.as_shot_k);
    assert!(global.masks.is_empty());
    let rgb = w.app.workspace().chrome().last_rgb.clone().unwrap();
    w.size = sz(1440., 900.);
    w.press(local);
    assert!(w.app.workspace().busy());
    w.press("···");
    w.press(tr(Lang::Zh, K_PHOTO_MANUAL));
    let manual = w.drag_contrast(14.);
    assert!(w.app.workspace().busy());
    w.wait();
    let stale = tr(Lang::Zh, K_PHOTO_PRESET_CHANGED);
    assert_eq!(w.app.workspace().status(), stale);
    assert!(w.app.workspace().chrome().toasts.iter().any(|t| t.text == stale));
    assert_eq!(w.recipe().contrast, manual);
    assert!(w.recipe().masks.is_empty());
    assert!(!autoshade::store::recipe_target(&twin).exists());
    w.shoot(&second, "preset-conflict");
    w.press(tr(Lang::Zh, K_PHOTO_HIDE));
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), global);
    w.press(local);
    w.wait();
    let mut result = w.recipe();
    assert!(!w.app.workspace().chrome().toasts.iter().any(|t| t.text == stale));
    assert_eq!(result.masks.len(), 1, "{}", w.app.workspace().status());
    let matte = result.raster_paths_mut().pop().unwrap().clone();
    assert!(std::path::Path::new(&matte).is_file());
    assert_ne!(matte, with_sky.clone().raster_paths_mut().pop().unwrap().as_str());
    assert_eq!(result.masks[0].exposure_ev, with_sky.masks[0].exposure_ev);
    assert_eq!(result.crop, before.crop);
    assert_eq!(result.contrast, contrast);
    assert_eq!(result.exposure_ev, source.exposure_ev);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() != Some(&rgb));
    assert!(!autoshade::store::recipe_target(&twin).exists());
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), global);
    w.press(tr(Lang::Zh, K_APP_REDO));
    w.wait();
    assert_eq!(w.recipe(), result);
    let by_button = w.app.workspace().chrome().last_rgb.clone().unwrap();
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), global);
    w.type_request("只套用名为「柔和光影天空」的预设，不要再做其他调整。");
    w.wait();
    assert_eq!(w.recipe(), result, "{}", w.app.workspace().status());
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&by_button));
    w.press(tr(Lang::Zh, K_PHOTO_HISTORY));
    w.shoot(&second, "applied");
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    let final_rgb = w.app.workspace().chrome().last_rgb.clone().unwrap();
    drop(w);
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(twin.clone());
    w.wait();
    assert_eq!(w.recipe().masks, result.masks);
    assert_eq!(w.recipe().crop, before.crop);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&final_rgb));
    w.type_request("只把全图曝光降低 0.2 EV，其他保持不变。");
    w.wait();
    let tuned = w.recipe();
    assert!((tuned.exposure_ev - (result.exposure_ev - 0.2)).abs() < 0.001, "{}", w.app.workspace().status());
    assert_eq!(tuned.masks, result.masks);
    assert_eq!(tuned.crop, before.crop);
    assert_eq!(tuned.contrast, contrast);
    w.press(tr(Lang::Zh, K_PHOTO_COMPARE));
    w.shoot(&second, "preset-compare");
    w.press(tr(Lang::Zh, K_PHOTO_COMPARE));
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    let dims = w.export_jpeg(&second);
    assert!(dims.0 > final_rgb.width() && dims.1 > final_rgb.height());
    assert_eq!(library::read(local).unwrap(), saved);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(autoshade::describe::frame_digest(&src).unwrap(), original);
    assert_eq!(autoshade::describe::frame_digest(&raw).unwrap(), original);
    assert_eq!(autoshade::describe::frame_digest(&twin).unwrap(), twin_digest);
    eprintln!(
        "two presets, separate sky selections, crop retained, reopened pixels match, tuned and exported {dims:?}"
    );
}

#[test]
#[ignore = "real RAW and a closed loopback port"]
fn a_disconnected_model_keeps_the_draft_and_manual_editor_working() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let port = std::env::var("AUTOSHADE_DIALOGUE_PORT").unwrap().parse::<u16>().unwrap();
    assert!(std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).is_err());
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let original = w.recipe();
    let instruction = "打开手动调节";
    w.type_request(instruction);
    w.wait();
    assert!(!w.app.workspace().ui().photo_editor.manual);
    assert!(w.app.workspace().status().contains(tr(Lang::Zh, K_PHOTO_CONNECTION_FAILED)));
    assert_eq!(w.app.workspace().ui().photo_editor.transcript().unwrap().lines[0].request, instruction);
    assert!(w.idle().texts().iter().any(|s| s.contains(instruction)));
    w.shoot(&out, "unavailable");
    assert_eq!(w.recipe(), original);
    assert!(w.app.editor().session().hist.undo_stack.is_empty());
    w.press(tr(Lang::Zh, K_PHOTO_RETRY));
    assert!(w.app.workspace().ui().photo_editor.dialogue_running());
    w.wait();
    assert_eq!(w.recipe(), original);
    w.press(tr(Lang::Zh, K_PHOTO_WARM));
    w.wait();
    assert_ne!(w.recipe(), original);
    assert!(w.idle().texts().iter().any(|s| s.contains(instruction)));
    w.press(instruction);
    w.frame((0..20).map(|_| PhotoEvent::Text("再保留一点暗部细节。\n")).collect());
    w.shoot(&out, "long-input");
    let p = w.position(tr(Lang::Zh, K_PHOTO_SEND));
    assert!(p.y > w.size.h - 140. && p.y < w.size.h - 30., "long text pushed the send button off screen");
    assert!(!autoshade::store::recipe_target(&src).exists());
}

#[test]
#[ignore = "natural language acceptance with a sunset RAW and a loopback vision model"]
fn a_photographer_can_start_with_words_and_switch_looks_afterward() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let before = w.recipe();
    let t = Instant::now();
    w.type_request("给整张照片加一点暖意，压一压过亮的高光，保留暗处的层次。");
    w.wait();
    let warm = w.recipe();
    eprintln!(
        "description to preview {:?} · warmth {:.1} to {:.1}, highlights {} to {}, shadows {} to {}",
        t.elapsed(),
        before.warmth(),
        warm.warmth(),
        before.highlights,
        warm.highlights,
        before.shadows,
        warm.shadows
    );
    assert!(
        warm.warmth() > before.warmth() && warm.highlights < before.highlights,
        "{}",
        w.app.workspace().status()
    );
    assert_eq!(warm.crop, before.crop);
    assert_eq!(warm.masks, before.masks);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 1);
    w.press(tr(Lang::Zh, K_PHOTO_HISTORY));
    w.shoot(&out, "sunset");
    w.press(tr(Lang::Zh, K_PHOTO_HISTORY));
    let mut times = vec![];
    let soft = w.position(tr(Lang::Zh, K_PHOTO_SOFT));
    let clear = w.position(tr(Lang::Zh, K_PHOTO_CLEAR));
    for p in [soft, clear].into_iter().cycle().take(40) {
        let start = Instant::now();
        let view = w.frame(vec![PhotoEvent::PointerMoved(p)]);
        assert!(w.app.workspace().ui().photo_editor.preview.is_some());
        assert!(view.texture_rect(w.app.editor().plates().after_tex.as_ref().unwrap()).is_none());
        times.push(start.elapsed());
    }
    times.sort();
    eprintln!("warm hover egui frame p95 {:?}", times[times.len() * 95 / 100 - 1]);
    let restored = w.frame(vec![PhotoEvent::PointerGone]);
    assert!(restored.texture_rect(w.app.editor().plates().after_tex.as_ref().unwrap()).is_some());
    assert!(restored.texture_rect(w.app.editor().plates().before_tex.as_ref().unwrap()).is_none());
    assert_eq!(warm, w.recipe());
    w.at(soft);
    w.wait();
    let first = w.recipe();
    w.at(clear);
    w.wait();
    let second = w.recipe();
    assert!((second.exposure_ev - warm.exposure_ev - 0.15).abs() < 0.001);
    assert!((first.exposure_ev - warm.exposure_ev - 0.4).abs() < 0.001);
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), first);
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), warm);
    w.type_request("打开手动调节");
    w.wait();
    assert!(w.app.workspace().ui().photo_editor.manual);
    assert!(!w.app.workspace().busy());
    assert!(!w.app.prefs_snapshot().manual_default);
    assert!(!autoshade::store::recipe_target(&src).exists());
}

#[test]
#[ignore = "landscape RAW with sky, loopback vision model, segmentation and isolated empty preset library"]
fn resume_a_look_on_another_photo_without_replaying_the_edit() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let twin = copy_twin(&src);
    let _peer = Scrub(vec![autoshade::store::develop_dir(&twin)]);
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    w.press(tr(Lang::Zh, K_PHOTO_WARM));
    w.wait();
    let approved = w.recipe();
    w.type_request("颜色对了");
    w.wait();
    let branch = w.app.workspace().ui().photo_editor.transcript().expect("missing session");
    assert_eq!(branch.lines.len(), 1, "{}", w.app.workspace().status());
    if branch.lines[0].kind == "reply" {
        assert!(!branch.lines[0].reply.trim().is_empty());
        assert_eq!(w.recipe(), approved);
        w.type_request("请保存当前效果作为参考。");
        w.wait();
    }
    let branch = w.app.workspace().ui().photo_editor.transcript().unwrap();
    let approval = branch.lines.len() - 1;
    assert_eq!(branch.lines[approval].kind, "approved");
    let key = branch.lines[approval].frame.clone().expect("missing frame");
    let id = branch.id.clone();
    assert!(!id.is_empty());
    assert_eq!(w.recipe(), approved);
    w.press(tr(Lang::Zh, K_PHOTO_MONO));
    w.wait();
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    let saved = std::fs::read(autoshade::store::recipe_target(&src)).unwrap();
    drop(w);

    let mut w = PhotoWindow::open();
    w.app.commands().open_path(twin.clone());
    w.wait();
    let before = w.recipe();
    w.shoot(&out, "second-before");
    w.type_request("沿用刚才那张的颜色，天空再淡一点。");
    w.wait();
    let branch = w.app.workspace().ui().photo_editor.transcript().unwrap();
    assert_eq!(branch.id, id);
    assert_eq!(branch.lines.len(), approval + 2, "{}", w.app.workspace().status());
    let adapted = branch.lines.last().unwrap();
    assert_ne!(branch.lines[approval].photo.key, adapted.photo.key);
    assert_eq!(branch.lines[approval].frame.as_ref(), Some(&key));
    assert_eq!(adapted.kind, "edited", "{}", w.app.workspace().status());
    eprintln!("adapted reference {:?}", adapted.tool);
    assert_ne!(w.recipe(), before);
    assert!(w.recipe().saturation > -95.);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 1);
    assert_eq!(std::fs::read(autoshade::store::recipe_target(&src)).unwrap(), saved);
    assert!(!autoshade::store::recipe_target(&twin).exists());
    w.shoot(&out, "second-after");
    w.press(tr(Lang::Zh, K_PHOTO_CONVERSATION));
    w.wait();
    let chat = w.app.workspace().ui().photo_editor.transcript().unwrap();
    assert_eq!(chat.lines[0].request, "颜色对了");
    assert_eq!(chat.lines[approval].frame.as_ref(), Some(&key));
    assert!(w.idle().text_rect(tr(Lang::Zh, K_PHOTO_REFERENCE)).is_some());
    w.shoot(&out, "resumed");
    let current = w.recipe();
    w.press(tr(Lang::Zh, K_PHOTO_REFERENCE));
    assert!(w.idle().text_rect(tr(Lang::Zh, K_PHOTO_NO_REFERENCE)).is_some());
    assert_eq!(w.recipe(), current);
    w.press(tr(Lang::Zh, K_PHOTO_NO_REFERENCE));
    assert!(w.idle().text_rect(tr(Lang::Zh, K_PHOTO_NO_REFERENCE)).is_none());
    w.press(tr(Lang::Zh, K_PHOTO_CONVERSATION));
    w.wait();
    w.press(tr(Lang::Zh, K_PHOTO_NEW_SESSION));
    w.wait();
    assert!(w.app.workspace().ui().photo_editor.transcript().unwrap().lines.is_empty());
    assert_eq!(w.recipe(), current);
    w.press(tr(Lang::Zh, K_PHOTO_SESSIONS));
    let button = w.idle().texts().into_iter().find(|s| s.contains("颜色对了")).expect("session title").to_string();
    w.press(&button);
    w.wait();
    assert_eq!(w.app.workspace().ui().photo_editor.transcript().unwrap().id, id);
    assert_eq!(w.recipe(), current);
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), before);
}

#[test]
#[ignore = "real RAW, empty private store, loopback model and AUTOSHADE_TEST_TURNS"]
fn photo_dialogue_respects_the_current_request_across_turns() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Probe {
        request: String,
        // Omit when the photographer leaves the decision to pi.
        expect: Option<String>,
        #[serde(default)]
        undo_after: bool,
        #[serde(default)]
        stop_and_retry: bool,
        #[serde(default)]
        save_and_reopen: bool,
        confirm_preset: Option<String>,
        #[serde(default)]
        global_preset: bool,
    }
    let turns = std::env::var("AUTOSHADE_TEST_TURNS").unwrap();
    let live = turns == "-";
    let mut queued =
        if live { Vec::new() } else { serde_json::from_str::<Vec<Probe>>(&turns).unwrap() }.into_iter();
    let mut lines = std::io::stdin().lines();
    let next = || {
        if live {
            lines.next().map(|line| serde_json::from_str::<Probe>(&line.unwrap()).unwrap())
        } else {
            queued.next()
        }
    };
    let PhotoCase { src, raw, original, out, _scrub } = PhotoCase::new();
    // Emit the settled canvas, not the planner's candidate. A driver can
    // inspect it and the actual reply before sending a new request on stdin.
    let report = |w: &PhotoWindow, last: Option<serde_json::Value>| {
        if live {
            let active = w.app.editor().photo().src_path.as_ref().unwrap();
            assert_eq!(active, &src);
            let texture = w.app.editor().plates().after_tex.as_ref().unwrap();
            let recipe = w.recipe();
            let canvas =
                autoshade::harness::dialogue::reference_preview(w.textures.rgb(texture), &recipe).unwrap();
            let state = serde_json::json!({
                "photo": autoshade::harness::session::label(active), "canvas": canvas,
                "recipe": recipe, "last": last, "modal": w.app.workspace().modal_up(),
            });
            println!("photo-state {state}");
        }
    };
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    w.shoot(&out, "before");
    let mut count = 0;
    let mut session = None;
    let mut previous = None;
    let mut saved = false;
    let initial = w.recipe();
    let mut presets = std::collections::BTreeMap::new();
    report(&w, None);
    for (index, probe) in std::iter::from_fn(next).enumerate() {
        assert!(!probe.request.trim().is_empty());
        let before = w.recipe();
        let history = &w.app.editor().session().hist;
        let steps = history.undo_stack.len();
        let undo = history.undo_stack.clone();
        let redo = history.redo_stack.clone();
        w.type_request(&probe.request);
        if probe.stop_and_retry {
            // Reopening may first be waiting for pi's session read. A stop
            // there cancels an unsent draft and generates no turn receipt.
            let started = Instant::now();
            let worker = loop {
                if let Some(worker) = &w.app.workspace().tools().gen_cancel {
                    break Arc::downgrade(worker);
                }
                assert!(started.elapsed() < Duration::from_secs(30), "{}", w.app.workspace().status());
                w.frame(Vec::new());
                std::thread::sleep(Duration::from_millis(12));
            };
            w.press(tr(Lang::Zh, K_PHOTO_SEND_CANCEL));
            w.wait_for_release(worker);
            assert_eq!(w.recipe(), before);
            assert_eq!(w.app.editor().session().hist.undo_stack.len(), steps);
            let view = w.app.workspace().ui().photo_editor.transcript().unwrap();
            assert_eq!(view.lines.len(), count + 1);
            assert_eq!(view.lines[count].kind, "cancelled");
            assert_eq!(view.lines[count].request, probe.request);
            count += 1;
            w.press(tr(Lang::Zh, K_PHOTO_RETRY));
        }
        w.wait();
        let view = w.app.workspace().ui().photo_editor.transcript().unwrap();
        count += 1;
        assert_eq!(view.lines.len(), count);
        assert_eq!(session.get_or_insert_with(|| view.id.clone()), &view.id);
        let line = view.lines.last().unwrap();
        assert_eq!(line.request, probe.request);
        assert!(!line.reply.trim().is_empty() && !line.interrupted(), "{}", line.reply);
        let edited = line.kind == "edited";
        let hist = &w.app.editor().session().hist;
        match line.kind.as_str() {
            "undone" | "redone" => {
                let back = line.kind == "undone";
                let receipt = line.tool.as_ref().unwrap();
                let depth = match receipt["edits"].as_array() {
                    Some(edits) => {
                        assert!(edits.len() > 1 && edits.iter().all(|t| t.is_string()));
                        edits.len()
                    }
                    None => {
                        assert!(receipt["edit"].is_string());
                        1
                    }
                };
                let stack = if back { undo } else { redo };
                let expected = &stack[stack.len() - depth];
                assert_eq!(w.recipe(), expected.recipe);
                assert_eq!(hist.undo_stack.len(), if back { steps - depth } else { steps + depth });
                previous = expected.turn.clone();
            }
            _ => {
                assert_eq!(edited, w.recipe() != before);
                assert_eq!(hist.undo_stack.len(), steps + usize::from(edited));
            }
        }
        if let Some(expected) = &probe.expect {
            assert_eq!(&line.kind, expected, "turn {index}: {}", line.reply);
        }
        if !saved {
            assert!(!autoshade::store::recipe_target(&src).exists());
        }
        if edited {
            let turn = hist.committed.turn.as_ref().unwrap();
            let snapshot = crate::photo_editor::Snapshot::capture(w.app.editor(), w.app.workspace());
            assert_eq!(snapshot.session_recipe(view, count, false).unwrap(), w.recipe());
            assert_eq!(snapshot.session_recipe(view, count, true).unwrap(), before);
            if let Some((n, start)) = turn.restored {
                assert!(n < count);
                assert_eq!(w.recipe(), snapshot.session_recipe(view, n, start).unwrap());
                assert_eq!(line.tool.as_ref().unwrap()["restored"], serde_json::json!([n, start]));
            } else if line.tool.as_ref().unwrap()["reduced"] == true {
                let (expected, _) =
                    autoshade::harness::dialogue::halve(&before, previous.as_deref().unwrap(), &probe.request)
                        .unwrap();
                assert_eq!(w.recipe(), expected);
            } else {
                assert!(turn.checks.reviews > 0 && turn.checks.score.is_some());
                if probe.expect.is_none() {
                    let goal = line.tool.as_ref().unwrap()["visual_goal"].as_str().unwrap();
                    assert!(!goal.trim().is_empty());
                }
            }
            assert!(line.frame.is_some());
            if !probe.undo_after {
                previous = Some(turn.clone());
            }
        } else if matches!(line.kind.as_str(), "reply" | "unapplied") {
            assert!(line.frame.is_none());
            if let Some(tool) = &line.tool {
                assert!(tool.as_object().unwrap().keys().all(|k| matches!(k.as_str(), "samples" | "discarded")));
                assert!(tool["samples"].is_object() || line.kind == "unapplied" && tool["discarded"].is_object());
                if line.kind == "reply" {
                    assert!(tool["discarded"].is_null());
                }
            }
            assert_eq!(w.app.workspace().ui().photo_editor.reply(), Some(line.reply.as_str()));
            let reply = line.reply.clone();
            assert!(w.idle().texts().join("").contains(&reply));
        }
        let last =
            w.app.workspace().ui().photo_editor.transcript().and_then(|v| v.lines.last()).map(
                |l| serde_json::json!({"request": l.request, "kind": l.kind, "reply": l.reply, "tool": l.tool}),
            );
        w.shoot(&out, &format!("turn-{index}"));
        assert!(!probe.global_preset || probe.confirm_preset.is_some());
        if let Some(name) = &probe.confirm_preset {
            if presets.is_empty() {
                check_empty_preset_library();
            }
            assert!(w.app.workspace().ui().photo_editor.naming_preset());
            assert!(w.idle().texts().iter().any(|t| t == name));
            let recipe = w.recipe();
            let mut expected = autoshade::recipe_library::preset(&recipe).0;
            if probe.global_preset {
                assert!(!expected.masks.is_empty());
                let count = expected.masks.len().to_string();
                let omitted = trf(Lang::Zh, K_DEVELOP_LOCAL_MASKS, &[("n", &count)]);
                let notice = trf(Lang::Zh, K_PHOTO_PRESET_SKIP, &[("items", &omitted)]);
                assert!(w.idle().texts().iter().any(|t| t == &notice));
                expected.masks.clear();
            }
            w.press(tr(Lang::Zh, K_PHOTO_CREATE_PRESET));
            w.wait();
            assert_eq!(w.recipe(), recipe);
            assert!(presets.insert(name.clone(), expected).is_none());
            assert_eq!(autoshade::recipe_library::list().len(), presets.len());
            for (label, entry) in &presets {
                assert_eq!(&autoshade::recipe_library::read(label).unwrap(), entry);
            }
        }
        if probe.undo_after && edited {
            w.press(tr(Lang::Zh, K_APP_UNDO));
            w.wait();
            assert_eq!(w.recipe(), before);
            count += 1;
            let view = w.app.workspace().ui().photo_editor.transcript().unwrap();
            assert_eq!(view.lines.len(), count);
            assert!(view.lines[count - 2].undone);
            assert_eq!(view.lines[count - 1].kind, "undone");
        }
        if probe.save_and_reopen {
            saved = true;
            let current = w.recipe();
            w.press(tr(Lang::Zh, K_PHOTO_SAVE));
            w.wait();
            drop(w);
            w = PhotoWindow::open();
            w.app.commands().open_path(src.clone());
            w.wait();
            assert_eq!(w.recipe(), current);
        }
        report(&w, last);
    }
    assert!(count > 0);
    // Once the conversation is over the test operator can use the normal
    // export button. No tool call or model response can trigger this.
    if live && w.recipe() != initial && !w.app.workspace().modal_up() {
        let final_recipe = w.recipe();
        let export = out.join("export");
        std::fs::create_dir(&export).unwrap();
        let (width, height) = w.export_jpeg(&export);
        assert!(width > 0 && height > 0);
        assert_eq!(w.recipe(), final_recipe);
    }
    assert_eq!(autoshade::describe::frame_digest(&src).unwrap(), original);
    assert_eq!(autoshade::describe::frame_digest(&raw).unwrap(), original);
}

#[test]
#[ignore = "landscape RAW with sky, loopback vision model, segmentation and isolated empty preset library"]
fn one_request_crops_grades_and_checks_a_real_photo() {
    use autoshade::recipe_library as library;
    check_empty_preset_library();
    let PhotoCase { src, raw, out, original, _scrub } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    let entry = autoshade::store::recipe_target(&src);
    let count = w.app.editor().session().hist.undo_stack.len();
    let started = Instant::now();
    w.type_request("把画面裁成正方形，把全图对比度设为 18，再把天空曝光降低 0.6 EV。其他设置保持不变。");
    w.wait();
    let edited = w.recipe();
    let history = &w.app.editor().session().hist;
    let turn = history.committed.turn.as_ref().unwrap_or_else(|| panic!("{}", w.app.workspace().status()));
    eprintln!(
        "request to checked preview {:?} · {:?} · {:?}",
        started.elapsed(),
        turn.checks,
        turn.adjustments().collect::<Vec<_>>()
    );
    assert!((1..=2).contains(&turn.checks.plans) && (1..=2).contains(&turn.checks.reviews));
    assert!(turn.checks.score.is_some());
    assert_eq!(history.undo_stack.len(), count + 1);
    assert_eq!(turn.aspect.as_deref(), Some("1:1"));
    let crop = edited.crop.unwrap();
    let rgb = w.app.workspace().chrome().last_rgb.as_ref().unwrap();
    let (width, height) =
        ((crop.right - crop.left) * rgb.width() as f32, (crop.bottom - crop.top) * rgb.height() as f32);
    assert!((width - height).abs() <= 2. && height > 0.);
    assert_eq!(edited.contrast, 18.);
    assert_eq!(edited.masks.len(), base.masks.len() + 1);
    let mask = edited.masks.last().unwrap();
    assert!(matches!(mask.mask, autoshade::recipe::MaskGeometry::AiMask { subtype: 2, raster: Some(_), .. }));
    assert!((mask.exposure_ev + 0.6).abs() < 0.001);
    let mut rest = edited.clone();
    rest.masks.pop();
    rest.crop = base.crop;
    rest.contrast = base.contrast;
    assert_eq!(rest, base);
    assert!(!entry.exists());
    w.press(tr(Lang::Zh, K_PHOTO_HISTORY));
    w.shoot(&out, "checked");
    w.press(tr(Lang::Zh, K_PHOTO_HISTORY));
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), base);
    w.press(tr(Lang::Zh, K_APP_REDO));
    w.wait();
    assert_eq!(w.recipe(), edited);
    w.type_request("减半");
    w.wait();
    let half = w.recipe();
    assert_eq!(half.crop, edited.crop);
    assert_eq!(half.contrast, (base.contrast + 18.) / 2.);
    assert!((half.masks.last().unwrap().exposure_ev + 0.3).abs() < 0.001);
    w.type_request("存为预设");
    w.wait();
    w.idle();
    let name = "天空光影";
    w.frame(vec![PhotoEvent::Text(name)]);
    w.press(tr(Lang::Zh, K_PHOTO_CREATE_PRESET));
    let preset = library::read(name).unwrap();
    assert_eq!(preset.crop, None);
    assert_eq!(preset.contrast, half.contrast);
    assert_eq!(preset.masks.len(), 1);
    assert!(matches!(preset.masks[0].mask, autoshade::recipe::MaskGeometry::AiMask { raster: None, .. }));
    assert!(!entry.exists());
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    assert!(entry.exists() && !w.app.editor().unsaved_marker_dirty());
    drop(w);

    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    assert_eq!(w.recipe().crop, half.crop);
    assert_eq!(w.recipe().masks, half.masks);
    let (width, height) = w.export_jpeg(&out);
    eprintln!("exported {width} × {height}");
    assert!(width > 1280);
    assert_eq!(width, height);
    assert_eq!(autoshade::describe::frame_digest(&raw).unwrap(), original);
    assert_eq!(autoshade::describe::frame_digest(&src).unwrap(), original);
}

#[test]
#[ignore = "landscape RAW, empty isolated preset library and loopback vision model"]
fn dialogue_uses_a_named_preset_then_adjusts_from_that_look() {
    check_empty_preset_library();
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    let edit = "先套用「柔和光影」预设，再把全图曝光提高 0.3 EV，其他保持不变。";
    w.type_request(edit);
    w.wait();
    let line = w.app.workspace().ui().photo_editor.transcript().unwrap().lines.last().unwrap();
    assert_eq!(line.request, edit);
    let clarification = line.kind == "reply";
    if clarification {
        assert!(!line.reply.trim().is_empty());
    } else {
        assert_eq!(w.app.workspace().status(), tr(Lang::Zh, K_PHOTO_PRESET_MATCH));
        assert!(w.idle().texts().iter().any(|s| s.contains(edit)));
    }
    assert!(w.app.editor().session().hist.undo_stack.is_empty());
    assert_eq!(w.recipe(), base);
    w.press(tr(Lang::Zh, K_PHOTO_SOFT));
    w.wait();
    let look = w.recipe();
    w.press(tr(Lang::Zh, K_PHOTO_SAVE_PRESET));
    w.idle();
    w.frame(vec![PhotoEvent::Text("柔和光影")]);
    w.press(tr(Lang::Zh, K_PHOTO_CREATE_PRESET));
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), base);
    if clarification {
        w.type_request(edit);
    } else {
        w.press(tr(Lang::Zh, K_PHOTO_RETRY));
    }
    w.wait();
    let turn = w
        .app
        .editor()
        .session()
        .hist
        .committed
        .turn
        .as_ref()
        .unwrap_or_else(|| panic!("{}", w.app.workspace().status()));
    eprintln!("preset with exposure · {:?} · {:?}", turn.checks, turn.adjustments().collect::<Vec<_>>());
    assert_eq!(turn.preset.as_deref(), Some("柔和光影"));
    assert!(turn.checks.score.is_some());
    let mut expected = look;
    expected.exposure_ev += 0.3;
    assert_eq!(w.recipe(), expected);
    assert!(!autoshade::store::recipe_target(&src).exists());
    w.shoot(&out, "named");
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), base);
}

#[test]
#[ignore = "landscape RAW and a loopback vision model"]
fn a_preset_can_guide_an_edit_without_being_applied() {
    check_empty_preset_library();
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    w.press(tr(Lang::Zh, K_PHOTO_WARM));
    w.wait();
    let warm = w.recipe();
    w.type_request("把这个效果存成预设，叫「暖光」。");
    w.wait();
    assert!(w.app.workspace().modal_up());
    w.shoot(&out, "naming");
    w.press(tr(Lang::Zh, K_PHOTO_CREATE_PRESET));
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), base);
    w.type_request("参考暖光预设的色彩，保留原来的亮度，只调全图冷暖。");
    w.wait();
    let history = &w.app.editor().session().hist;
    let turn = history.committed.turn.as_ref().unwrap_or_else(|| panic!("{}", w.app.workspace().status()));
    assert!(turn.preset.is_none());
    assert!(turn.checks.reviews > 0);
    assert_ne!(w.recipe(), warm);
    assert!(w.recipe().warmth() > base.warmth());
    assert_eq!(w.recipe().exposure_ev, base.exposure_ev);
    assert_eq!(w.recipe().contrast, base.contrast);
    w.shoot(&out, "adapted");
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), base);
}

#[test]
#[ignore = "landscape RAW and a loopback vision model"]
fn stopping_during_a_crop_review_discards_the_preview_and_allows_retry() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    let pixels = w.app.workspace().chrome().last_rgb.clone().unwrap();
    let edit = "只裁切成 4:5，其他参数不变，请检查效果。";
    w.type_request(edit);
    let start = Instant::now();
    while !w.app.workspace().status().contains(tr(Lang::Zh, K_PHOTO_REVIEWING)) {
        w.frame(Vec::new());
        assert!(
            w.app.workspace().busy() && start.elapsed() < Duration::from_secs(180),
            "{}",
            w.app.workspace().status()
        );
        std::thread::sleep(Duration::from_millis(12));
    }
    assert_eq!(w.recipe(), base);
    w.press(tr(Lang::Zh, K_PHOTO_SEND_CANCEL));
    w.wait();
    assert_eq!(w.recipe(), base);
    assert!(w.app.editor().session().hist.undo_stack.is_empty());
    assert!(w.idle().texts().iter().any(|s| s.contains(edit)));
    w.press(tr(Lang::Zh, K_PHOTO_RETRY));
    w.wait();
    let mut adjusted = w.recipe();
    let crop = adjusted.crop.take().unwrap_or_else(|| panic!("{}", w.app.workspace().status()));
    assert_eq!(adjusted, base);
    let history = &w.app.editor().session().hist;
    assert_eq!(history.undo_stack.len(), 1);
    let turn = history.committed.turn.as_ref().unwrap();
    assert_eq!(turn.aspect.as_deref(), Some("4:5"));
    assert!(turn.checks.reviews > 0 && turn.checks.score.is_some());
    assert!(!autoshade::store::recipe_target(&src).exists());
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&pixels));
    let ratio =
        ((crop.right - crop.left) * pixels.width() as f32) / ((crop.bottom - crop.top) * pixels.height() as f32);
    eprintln!("review cancelled and retried · aspect {ratio} · {:?}", turn.checks);
    assert!((ratio - 0.8).abs() < 0.002);
    w.shoot(&out, "crop");
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), base);

    w.press("···");
    w.press(tr(Lang::Zh, K_PHOTO_MANUAL));
    w.type_request(edit);
    let contrast = w.drag_contrast(28.);
    w.wait();
    assert_eq!(w.recipe().contrast, contrast);
    assert_eq!(w.recipe().crop, None);
    assert_eq!(w.app.workspace().status(), tr(Lang::Zh, K_PHOTO_CONFLICT));
    let hold = w.position(tr(Lang::Zh, K_PHOTO_PREVIOUS));
    w.frame(vec![PhotoEvent::PointerMoved(hold), PhotoEvent::PointerButton { pos: hold, pressed: true }]);
    assert_eq!(w.app.workspace().ui().photo_editor.preview_crop(None), Some(crop));
    w.frame(vec![PhotoEvent::PointerButton { pos: hold, pressed: false }]);
    w.frame(vec![PhotoEvent::PointerGone]);
    assert_eq!(w.app.workspace().ui().photo_editor.preview_crop(None), None);
    assert_eq!(w.recipe().contrast, contrast);
    assert!(!autoshade::store::recipe_target(&src).exists());
}

fn patch_mean(img: &image::RgbImage, cols: std::ops::Range<u32>, rows: std::ops::Range<u32>) -> f64 {
    let pixels = cols.len() * rows.len();
    assert!(pixels > 0);
    let mut sum = 0u64;
    for y in rows {
        for x in cols.clone() {
            sum += img.get_pixel(x, y).0.into_iter().map(u64::from).sum::<u64>();
        }
    }
    sum as f64 / (pixels * 3) as f64
}

#[test]
#[ignore = "Bayer RAW and installed local RAW denoise weights"]
fn stopping_raw_denoise_releases_the_worker_and_keeps_the_original() {
    let PhotoCase { src, raw, original, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let cfg = autoshade::config::Config::load();
    assert!(PathBuf::from(cfg.weights_dir).join("autoshade-raw-denoise-v2.pth").is_file());
    let count = w.app.editor().doc().variants.len();
    let base = w.recipe();
    w.app.commands().set_normal_denoise(true);
    let worker = Arc::downgrade(w.app.workspace().tools().gen_cancel.as_ref().expect("missing worker"));
    std::thread::sleep(Duration::from_secs(2));
    w.press(tr(Lang::Zh, K_APP_CANCEL));
    w.wait_for_release(worker);
    assert_eq!(w.app.editor().doc().variants.len(), count);
    assert_eq!(w.recipe(), base);
    assert_eq!(w.app.editor().active_source_path(), Some(src.clone()));
    w.app.commands().set_normal_denoise(true);
    w.wait();
    assert_eq!(w.app.editor().doc().variants.len(), count + 1, "{}", w.app.workspace().status());
    let master = w.app.editor().active_source_path().unwrap();
    assert_ne!(master, src);
    assert!(master.metadata().unwrap().len() > 0);
    eprintln!("denoised master {:?}", image::image_dimensions(&master).unwrap());
    w.app.commands().set_normal_denoise(false);
    w.wait();
    assert_eq!(w.app.editor().active_source_path(), Some(src.clone()));
    assert_eq!(autoshade::describe::frame_digest(&raw).unwrap(), original);
    assert_eq!(autoshade::describe::frame_digest(&src).unwrap(), original);
}

#[test]
#[ignore = "RAW, isolated new settings, closed fallback port and local Seppia files"]
fn local_vision_loads_only_for_dialogue_and_releases_on_settings_change() {
    use autoshade::config::{load_local_settings, local_settings_path};
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let root = PathBuf::from(std::env::var_os("AUTOSHADE_SHOT_DIR").unwrap());
    assert!(local_settings_path().starts_with(root) && !local_settings_path().exists());
    let log = autoshade::store::store_root().join("local-vision").join("server.log");
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    w.app.commands().load_settings_form();
    w.app.workspace_mut().ui_mut().show_settings = true;
    w.press(SettingsTab::Models.label(Lang::Zh));
    assert!(!w.app.workspace().ui().settings.local_vision.enabled);
    w.press(tr(Lang::Zh, K_PHOTO_LOCAL_ENABLE));
    w.press(tr(Lang::Zh, K_SETTINGS_SAVE_SETTINGS));
    assert_eq!(w.app.workspace().ui().settings.status, tr(Lang::Zh, K_PHOTO_LOCAL_FILES));
    assert!(!local_settings_path().exists());
    let form = &mut w.app.workspace_mut().ui_mut().settings.local_vision;
    form.server = std::env::var("AUTOSHADE_TEST_SEPPIA").unwrap();
    form.model = std::env::var("AUTOSHADE_TEST_GGUF").unwrap();
    form.projection = std::env::var("AUTOSHADE_TEST_MMPROJ").unwrap();
    let expected = form.clone();
    w.press(tr(Lang::Zh, K_SETTINGS_SAVE_SETTINGS));
    assert_eq!(load_local_settings().local_vision.as_ref(), Some(&expected));
    w.shoot(&out, "model");
    drop(w);
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    assert_eq!(w.app.services().local_model.borrow().settings, expected);
    assert!(!log.exists());
    let edit = "只把全图曝光提高 0.2 EV，其他保持不变。";
    w.type_request(edit);
    let start = Instant::now();
    while !log.exists() {
        w.frame(Vec::new());
        assert!(w.app.workspace().busy() && start.elapsed() < Duration::from_secs(10));
    }
    std::thread::sleep(Duration::from_millis(500));
    let worker = Arc::downgrade(w.app.workspace().tools().gen_cancel.as_ref().unwrap());
    w.press(tr(Lang::Zh, K_PHOTO_SEND_CANCEL));
    w.wait_for_release(worker);
    assert_eq!(w.recipe(), base);
    w.press(tr(Lang::Zh, K_PHOTO_RETRY));
    w.wait();
    assert!((w.recipe().exposure_ev - base.exposure_ev - 0.2).abs() < 0.001, "{}", w.app.workspace().status());
    w.app.commands().load_settings_form();
    w.app.workspace_mut().ui_mut().show_settings = true;
    w.press(SettingsTab::Models.label(Lang::Zh));
    w.press(tr(Lang::Zh, K_PHOTO_LOCAL_KEEP));
    w.press(tr(Lang::Zh, K_SETTINGS_SAVE_SETTINGS));
    assert!(w.app.services().local_model.borrow().settings.keep_loaded);
    w.app.workspace_mut().ui_mut().show_settings = false;
    w.idle();
    for delta in [0.4, 0.6] {
        let previous = w.recipe();
        w.type_request(edit);
        w.wait();
        let line = w.app.workspace().ui().photo_editor.transcript().unwrap().lines.last().unwrap();
        assert_eq!(line.request, edit);
        if line.kind == "reply" {
            assert!(!line.reply.trim().is_empty());
            assert_eq!(w.recipe(), previous);
            w.type_request("确认叠加。在当前曝光的基础上再提高 0.2 EV，其他保持不变。");
            w.wait();
        }
        assert!(
            (w.recipe().exposure_ev - base.exposure_ev - delta).abs() < 0.001,
            "{}",
            w.app.workspace().status()
        );
    }
    w.app.workspace_mut().ui_mut().show_settings = true;
    w.press(tr(Lang::Zh, K_PHOTO_LOCAL_ENABLE));
    w.press(tr(Lang::Zh, K_SETTINGS_SAVE_SETTINGS));
    assert!(!w.app.services().local_model.borrow().settings.enabled);
    assert!(!load_local_settings().local_vision.unwrap().enabled);
    assert!(!autoshade::store::recipe_target(&src).exists());
}

#[test]
#[ignore = "one RAW and a loopback vision model, keep the editor open across turns"]
fn successive_turns_release_the_worker_in_one_open_editor() {
    let PhotoCase { src, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    let steps = w.app.editor().session().hist.undo_stack.len();
    #[cfg(windows)]
    let mut handle_counts = Vec::new();
    for i in 0..10 {
        let (request, delta) = if i % 2 == 0 {
            ("只把全图曝光提高 0.2 EV，其他保持不变。", 0.2)
        } else {
            ("只把全图曝光降低 0.2 EV，其他保持不变。", -0.2)
        };
        let mut expected = w.recipe();
        expected.exposure_ev += delta;
        w.type_request(request);
        let worker = Arc::downgrade(w.app.workspace().tools().gen_cancel.as_ref().expect("missing worker"));
        w.wait();
        assert!(worker.upgrade().is_none());
        assert_eq!(w.recipe(), expected, "{}", w.app.workspace().status());
        let history = &w.app.editor().session().hist;
        assert_eq!(history.undo_stack.len(), steps + i + 1);
        let turn = history.committed.turn.as_ref().unwrap();
        assert_eq!(turn.request, request);
        eprintln!("completed turn {} · {:?}", i + 1, turn.checks);
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
            let mut handles = 0;
            // SAFETY: the pseudo-handle is for this process and the count is writable.
            assert_ne!(unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut handles) }, 0);
            assert!(handles > 0);
            handle_counts.push(handles);
            eprintln!("editor handles {handles}");
        }
    }
    #[cfg(windows)]
    assert!(
        handle_counts.windows(2).any(|pair| pair[1] <= pair[0]),
        "editor handles grew on every edit: {handle_counts:?}"
    );
    assert!((w.recipe().exposure_ev - base.exposure_ev).abs() < 0.001);
    assert!(!autoshade::store::recipe_target(&src).exists());
}

#[test]
#[ignore = "outdoor RAW, loopback vision model and an uncached sky segmentation"]
fn stopping_a_sky_edit_releases_the_worker_and_allows_retry() {
    let PhotoCase { src, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    let edit = "只把天空曝光降低 0.6 EV，其他保持不变。";
    w.type_request(edit);
    let start = Instant::now();
    while !w.app.workspace().status().contains(tr(Lang::Zh, K_PHOTO_LOCATING)) {
        w.frame(Vec::new());
        assert!(
            w.app.workspace().busy() && start.elapsed() < Duration::from_secs(180),
            "{}",
            w.app.workspace().status()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Wait past the source decode, into the uncached segmentation.
    std::thread::sleep(Duration::from_secs(2));
    let flag = Arc::downgrade(w.app.workspace().tools().gen_cancel.as_ref().unwrap());
    assert!(w.app.workspace().busy());
    w.press(tr(Lang::Zh, K_PHOTO_SEND_CANCEL));
    w.wait_for_release(flag);
    assert_eq!(w.recipe(), base);
    assert!(w.app.editor().session().hist.undo_stack.is_empty());
    assert!(w.idle().texts().iter().any(|s| s.contains(edit)));
    w.press(tr(Lang::Zh, K_PHOTO_RETRY));
    w.wait();
    assert_eq!(w.recipe().masks.len(), base.masks.len() + 1, "{}", w.app.workspace().status());
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 1);
    assert!(!autoshade::store::recipe_target(&src).exists());
}

#[test]
#[ignore = "outdoor RAW, isolated storage, local vision model and sky segmentation"]
fn manual_and_dialogue_sky_agree_before_a_curve_edit() {
    use autoshade::recipe::{CurvePoint, MaskGeometry};
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    w.press("···");
    w.press(tr(Lang::Zh, K_PHOTO_MANUAL));
    w.drag_contrast(22.);
    w.wait();
    w.press(tr(Lang::Zh, K_PHOTO_HIDE));
    w.crop_corner();
    let base = w.recipe();
    assert!(base.contrast > 0. && base.crop.is_some() && base.masks.is_empty());
    let saved = autoshade::store::recipe_target(&src);
    assert!(!saved.exists());
    let before = w.app.workspace().chrome().last_rgb.clone().unwrap();
    let count = w.app.editor().session().hist.undo_stack.len();

    w.app.commands().start_segment("sky", "Sky");
    w.wait();
    assert_eq!(w.recipe().masks.len(), 1, "{}", w.app.workspace().status());
    w.nudge_sky_exposure();
    let manual = w.recipe();
    let MaskGeometry::Bitmap { path } = &manual.masks[0].mask else { panic!("manual sky") };
    let matte = image::open(path).unwrap().into_luma8();
    let pixels = w.app.workspace().chrome().last_rgb.clone().unwrap();
    assert!((manual.masks[0].exposure_ev + 0.6).abs() < 0.001 && pixels != before);
    for _ in 0..2 {
        if w.recipe() == base {
            break;
        }
        w.press(tr(Lang::Zh, K_APP_UNDO));
        w.wait();
    }
    assert_eq!(w.recipe(), base);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), count);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&before));

    w.type_request("仅将天空的曝光降低 0.6 EV，其余都保持我刚调好的样子。");
    w.wait();
    let sky = w.recipe();
    assert_eq!(sky.masks.len(), 1, "{}", w.app.workspace().status());
    let MaskGeometry::AiMask { subtype: 2, raster: Some(path), .. } = &sky.masks[0].mask else { panic!("pi sky") };
    let pi_matte = image::open(path).unwrap().into_luma8();
    assert_eq!(sky.masks[0].exposure_ev, manual.masks[0].exposure_ev);
    let mut rest = sky.clone();
    rest.masks.pop();
    assert_eq!(rest, base);
    let actual = w.app.workspace().chrome().last_rgb.as_ref().unwrap();
    let diff = actual.pixels().zip(pixels.pixels()).filter(|(a, b)| a != b).count();
    eprintln!("manual {:?}, pi {:?}, different rendered pixels {diff}", matte.dimensions(), pi_matte.dimensions());
    assert!(matte == pi_matte, "sky masks differ");
    assert!(actual == &pixels, "manual and pi previews differ");
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), count + 1);
    w.shoot(&out, "cropped-sky");

    w.type_request(
        "只改全图的 RGB 主曲线。四个点的输入和输出分别为 0→0、64→48、192→208、255→255。别动任何其他参数。",
    );
    w.wait();
    let mut expected = sky.clone();
    expected.tone_curve =
        [(0, 0), (64, 48), (192, 208), (255, 255)].map(|(input, output)| CurvePoint { input, output }).to_vec();
    let history = &w.app.editor().session().hist;
    assert_eq!(history.undo_stack.len(), count + 2, "{}", w.app.workspace().status());
    let turn = history.committed.turn.as_ref().unwrap();
    assert!(turn.checks.score.is_some() && !turn.can_halve());
    assert_eq!(turn.settings().next().unwrap().1, "tone_curve");
    assert_eq!(w.recipe(), expected);
    let curved = w.app.workspace().chrome().last_rgb.clone().unwrap();
    assert!(curved != pixels && !saved.exists());
    w.shoot(&out, "master-curve");
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), sky);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&pixels));
    w.press(tr(Lang::Zh, K_APP_REDO));
    w.wait();
    assert_eq!(w.recipe(), expected);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&curved));
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    drop(w);

    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src);
    w.wait();
    assert_eq!(w.recipe(), expected);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&curved));
    assert!(!w.app.editor().unsaved_marker_dirty());
    w.shoot(&out, "master-curve-reopened");
}

#[test]
#[ignore = "real RAW, isolated storage and a loopback vision model"]
fn single_channel_curve_and_wheel_preserve_each_other() {
    use autoshade::recipe::CurvePoint;
    check_empty_preset_library();
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let mut expected = w.recipe();
    let initial = w.app.workspace().chrome().last_rgb.clone().unwrap();
    w.type_request("只动蓝通道曲线。把输入 0、128、255 三个点的输出分别设成 12、140、255。");
    w.wait();
    expected.blue_curve =
        [(0, 12), (128, 140), (255, 255)].map(|(input, output)| CurvePoint { input, output }).to_vec();
    assert_eq!(w.recipe().blue_curve, expected.blue_curve, "{}", w.app.workspace().status());
    assert_eq!(w.recipe(), expected);
    let blue = w.app.workspace().chrome().last_rgb.clone().unwrap();
    assert!(blue != initial);
    w.shoot(&out, "blue-curve");
    w.type_request("在刚才的结果上，只把色彩分级的阴影色轮设成色相 215°、饱和度 12。其余都保留。");
    w.wait();
    expected.color_grade.shadow_hue = 215.;
    expected.color_grade.shadow_sat = 12.;
    assert_eq!(w.recipe().color_grade, expected.color_grade, "{}", w.app.workspace().status());
    assert_eq!(w.recipe(), expected);
    let graded = w.app.workspace().chrome().last_rgb.clone().unwrap();
    assert!(graded != blue);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 2);
    let view = w.app.workspace().ui().photo_editor.transcript().unwrap();
    let summary = &view.lines.last().unwrap().reply;
    assert!(summary.contains("215°") && summary.contains("12"), "{summary}");
    w.press(tr(Lang::Zh, K_PHOTO_SAVE_PRESET));
    w.idle();
    w.frame(vec![PhotoEvent::Text("蓝调阴影")]);
    w.press(tr(Lang::Zh, K_PHOTO_CREATE_PRESET));
    let stored = autoshade::recipe_library::read("蓝调阴影").unwrap();
    assert_eq!(stored.blue_curve, expected.blue_curve);
    assert_eq!(stored.color_grade, expected.color_grade);
    assert!(!autoshade::store::recipe_target(&src).exists());
    w.press(tr(Lang::Zh, K_PHOTO_HISTORY));
    w.shoot(&out, "wheel");
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    drop(w);
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src);
    w.wait();
    assert_eq!(w.recipe(), expected);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&graded));
}

#[test]
#[ignore = "outdoor RAW with a sky, isolated store, local vision and segmentation"]
fn sky_curve_and_global_detail_controls_use_distinct_layers() {
    use autoshade::recipe::CurvePoint;
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    let before = w.app.workspace().chrome().last_rgb.clone().unwrap();
    w.press(&format!("{} ▾", tr(Lang::Zh, K_PHOTO_AUTO)));
    w.press(tr(Lang::Zh, K_PHOTO_SKY));
    w.type_request("只调整天空蒙版的主曲线，三个点分别是 0→0、128→102、255→255。");
    w.wait();
    let mut expected = w.recipe();
    assert_eq!(expected.masks.len(), 1, "{}", w.app.workspace().status());
    let mask = &expected.masks[0];
    let curve = [(0, 0), (128, 102), (255, 255)].map(|(input, output)| CurvePoint { input, output });
    assert_eq!(mask.main_curve, curve);
    let mut rest = expected.clone();
    rest.masks.clear();
    assert_eq!(rest, base);
    let sky = w.app.workspace().chrome().last_rgb.clone().unwrap();
    assert!(sky != before);
    w.shoot(&out, "sky-curve");
    w.press(&format!("{} ▾", tr(Lang::Zh, K_PHOTO_SKY)));
    w.press(tr(Lang::Zh, K_PHOTO_AUTO));
    w.type_request("只加全图胶片颗粒，数量设为 35，大小设为 32，密度设为 48。");
    w.wait();
    expected.grain = 35.;
    expected.set_resolved("grain_size", 32.);
    expected.set_resolved("grain_rough", 48.);
    assert_eq!(w.recipe().grain, expected.grain, "{}", w.app.workspace().status());
    assert_eq!(w.recipe(), expected);
    let grain = w.app.workspace().chrome().last_rgb.clone().unwrap();
    assert!(grain != sky);
    w.type_request("切换成黑白，黑白混色里把蓝色设成 -30。保留之前的曲线和颗粒，别动其他设置。");
    w.wait();
    expected.convert_to_grayscale = true;
    expected.gray_blue = -30.;
    assert!(w.recipe().convert_to_grayscale, "{}", w.app.workspace().status());
    assert_eq!(w.recipe(), expected);
    let result = w.app.workspace().chrome().last_rgb.clone().unwrap();
    assert!(result != grain);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 3);
    w.shoot(&out, "sky-grain-mono");
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    drop(w);
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src);
    w.wait();
    assert_eq!(w.recipe(), expected);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&result));
}

#[test]
#[ignore = "outdoor RAW with sky above foreground, local vision model and segmentation"]
fn sky_dialogue_is_local_and_survives_reopening() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    let base = w.recipe();
    let before = w.app.workspace().chrome().last_rgb.clone().unwrap();
    w.press(&format!("{} ▾", tr(Lang::Zh, K_PHOTO_AUTO)));
    w.press(tr(Lang::Zh, K_PHOTO_SKY));
    w.type_request("只把天空曝光降低 0.6 EV，地面和其他参数保持不变。");
    w.wait();
    let dark = w.recipe();
    assert_eq!(dark.masks.len(), base.masks.len() + 1, "{}", w.app.workspace().status());
    let mask = dark.masks.last().unwrap();
    assert!((mask.exposure_ev + 0.6).abs() < 0.001);
    let autoshade::recipe::MaskGeometry::AiMask { subtype: 2, raster: Some(path), .. } = &mask.mask else {
        panic!("missing sky matte")
    };
    assert!(std::path::Path::new(path).is_file());
    let mut global = dark.clone();
    global.masks.pop();
    assert_eq!(global, base);
    let after = w.app.workspace().chrome().last_rgb.as_ref().unwrap();
    assert_eq!(before.dimensions(), after.dimensions());
    let band_change = |y0: u32| {
        let mean = |img| patch_mean(img, 0..before.width(), y0..y0 + before.height() / 5);
        mean(&before) - mean(after)
    };
    let sky = band_change(0);
    let ground = band_change(before.height() * 4 / 5);
    eprintln!("mean brightness drop, top fifth {sky:.3}, bottom fifth {ground:.3}");
    assert!(sky > 1. && ground.abs() < sky * 0.1);
    w.shoot(&out, "sky");
    w.type_request("收回一半");
    w.wait();
    let mut half = dark.clone();
    half.masks.last_mut().unwrap().exposure_ev *= 0.5;
    assert_eq!(w.recipe(), half);
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    assert!(!w.app.editor().unsaved_marker_dirty());
    let rgb = w.app.workspace().chrome().last_rgb.clone().unwrap();
    drop(w);
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src);
    w.wait();
    assert_eq!(w.recipe().masks, half.masks);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&rgb));
}

#[test]
#[ignore = "RAW with a central subject, a clear border, local vision model and subject segmentation"]
fn dialogue_keeps_subject_and_background_edits_separate() {
    let PhotoCase { src, out, _scrub, .. } = PhotoCase::new();
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src);
    w.wait();
    let base = w.recipe();
    let before = w.app.workspace().chrome().last_rgb.clone().unwrap();
    w.type_request("只把主体曝光提高 0.6 EV，背景和其他参数保持不变。");
    w.wait();
    let subject = w.recipe();
    assert_eq!(subject.masks.len(), base.masks.len() + 1, "{}", w.app.workspace().status());
    let first = subject.masks.last().unwrap();
    assert!(!first.inverted && (first.exposure_ev - 0.6).abs() < 0.001);
    let mut other = subject.clone();
    other.masks.pop();
    assert_eq!(other, base);
    let middle = w.app.workspace().chrome().last_rgb.clone().unwrap();
    w.type_request("再把背景曝光降低 0.4 EV，保留刚才对主体的调整，其他参数不变。");
    w.wait();
    let mut both = w.recipe();
    assert_eq!(both.masks.len(), subject.masks.len() + 1, "{}", w.app.workspace().status());
    let last = both.masks.pop().unwrap();
    assert!(last.inverted && (last.exposure_ev + 0.4).abs() < 0.001);
    assert_eq!(both, subject);
    let after = w.app.workspace().chrome().last_rgb.as_ref().unwrap();
    let (width, height) = before.dimensions();
    assert_eq!(middle.dimensions(), (width, height));
    assert_eq!(after.dimensions(), (width, height));
    let movement = |xs: std::ops::Range<u32>| {
        let mean = |img| patch_mean(img, xs.clone(), height * 2 / 5..height * 3 / 5);
        let mid = mean(&middle);
        [mid - mean(&before), mid - mean(after)]
    };
    let center = movement(width * 2 / 5..width * 3 / 5);
    let edge = movement(0..width / 10);
    eprintln!("mean subject lift and background drop, center {center:.3?}, edge {edge:.3?}");
    assert!(center[0] > 1. && edge[0].abs() < center[0] * 0.1);
    assert!(edge[1] > 1. && center[1].abs() < edge[1] * 0.1);
    w.press(tr(Lang::Zh, K_PHOTO_COMPARE));
    w.press(tr(Lang::Zh, K_PHOTO_HISTORY));
    w.shoot(&out, "subject-background");
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), subject);
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&middle));
}

#[test]
#[ignore = "interactive acceptance with a real RAW and a loopback vision model"]
fn photo_dialogue_through_the_window() {
    let PhotoCase { src, raw, out, original, _scrub } = PhotoCase::new();
    let copy = src.parent().unwrap().to_owned();
    let recipe_target = autoshade::store::recipe_target(&src);
    let xmp = autoshade::store::xmp_target(&src);
    assert!(autoshade::decode::is_raw(&src) && !recipe_target.exists() && !xmp.exists());
    let mut w = PhotoWindow::open();
    w.app.commands().open_folder(copy);
    w.wait();
    w.wait();
    assert_eq!(w.app.workspace().gal().gallery.len(), 1);
    assert_eq!(w.app.workspace().gal().thumbs.len(), 1);
    w.shoot(&out, "grid");
    w.press(&src.file_name().unwrap().to_string_lossy());
    w.wait();
    assert_eq!(w.app.editor().photo().src_path.as_ref(), Some(&src));
    let base = w.recipe();
    let look = w.position(tr(Lang::Zh, K_PHOTO_SOFT));
    let wait = Instant::now();
    loop {
        w.frame(vec![PhotoEvent::PointerMoved(look)]);
        if w.app.workspace().ui().photo_editor.preview.is_some() {
            break;
        }
        assert!(wait.elapsed() < Duration::from_secs(25), "preset hover failed");
        std::thread::sleep(Duration::from_millis(12));
    }
    assert_eq!(w.recipe(), base);
    assert!(w.app.editor().session().hist.undo_stack.is_empty());
    w.frame(vec![PhotoEvent::PointerGone]);
    assert!(w.app.workspace().ui().photo_editor.preview.is_none());
    w.shoot(&out, "edit");
    w.size = sz(920., 680.);
    w.shoot(&out, "narrow");
    let send = w.position(tr(Lang::Zh, K_PHOTO_SEND));
    assert!(send.x < w.size.w - 42. && send.y < w.size.h - 30.);
    assert!(
        (w.position(tr(Lang::Zh, K_PHOTO_EXPORT)).y - w.position(tr(Lang::Zh, K_PHOTO_GALLERY)).y).abs() < 3.,
        "toolbar wrapped"
    );
    w.size = sz(1440., 900.);
    w.idle();
    let t = Instant::now();
    w.at(look);
    w.wait();
    assert!(!w.app.workspace().ui().photo_editor.preparing_presets(), "same base rebuilt thumbnails");
    eprintln!("preset to rendered preview {:?}", t.elapsed());
    let styled = w.recipe();
    assert_ne!(styled, base);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 1);
    assert!(!recipe_target.exists());
    let instruction = "只把全图曝光提高 0.6 EV，其他保持不变。";
    w.press(tr(Lang::Zh, K_PHOTO_MESSAGE));
    w.frame(vec![PhotoEvent::Preedit("zhi")]);
    w.frame(vec![PhotoEvent::Commit(instruction), PhotoEvent::Key(PhotoKey::Enter)]);
    assert!(!w.app.workspace().busy(), "IME submission started a model call");
    let out_text = w.idle().texts();
    assert!(out_text.iter().any(|s| s.contains(instruction)), "{out_text:?}");
    w.press(tr(Lang::Zh, K_PHOTO_SEND));
    assert!(w.app.workspace().ui().photo_editor.dialogue_running());
    w.press(tr(Lang::Zh, K_PHOTO_SEND_CANCEL));
    assert!(!w.app.workspace().busy() && !w.app.workspace().ui().photo_editor.dialogue_running());
    assert_eq!(w.recipe(), styled);
    assert!(w.idle().texts().iter().any(|s| s.contains(instruction)));
    let t = Instant::now();
    w.press(tr(Lang::Zh, K_PHOTO_RETRY));
    assert!(w.app.workspace().ui().photo_editor.dialogue_running());
    w.wait();
    eprintln!("first model edit to rendered preview {:?}", t.elapsed());
    let first = w.recipe();
    assert!((first.exposure_ev - styled.exposure_ev - 0.6).abs() < 0.001, "{}", w.app.workspace().status());
    assert_eq!(first.contrast, styled.contrast);
    assert_eq!(first.highlights, styled.highlights);
    let t = Instant::now();
    w.type_request("收回来一半");
    w.wait();
    eprintln!("halve to rendered preview {:?}", t.elapsed());
    let half = w.recipe();
    assert!((half.exposure_ev - styled.exposure_ev - 0.3).abs() < 0.001, "{}", w.app.workspace().status());
    assert_eq!(half.masks, styled.masks);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 3);
    w.press("···");
    w.press(tr(Lang::Zh, K_PHOTO_MANUAL));
    w.press(tr(Lang::Zh, K_PHOTO_PIN));
    assert!(w.app.prefs_snapshot().manual_default);
    w.drag_contrast(35.);
    w.wait();
    w.shoot(&out, "manual");
    let before = w.recipe();
    let request = "把上一次我让你调的那个滑块再增加 0.2，其他参数不变。";
    w.type_request(request);
    assert!(w.app.workspace().ui().photo_editor.dialogue_running());
    let manual = w.drag_contrast(14.);
    w.press(tr(Lang::Zh, K_PHOTO_HIDE));
    assert!(!w.app.workspace().ui().photo_editor.manual);
    w.wait();
    assert_eq!(w.recipe().contrast, manual);
    assert_eq!(w.recipe().exposure_ev, before.exposure_ev);
    assert!(!recipe_target.exists() && !xmp.exists());
    assert!(w.app.workspace().status().contains(tr(Lang::Zh, K_PHOTO_CONFLICT)), "{}", w.app.workspace().status());
    w.shoot(&out, "conflict");
    let hold = w.position(tr(Lang::Zh, K_PHOTO_PREVIOUS));
    w.frame(vec![PhotoEvent::PointerMoved(hold), PhotoEvent::PointerButton { pos: hold, pressed: true }]);
    assert!(w.app.workspace().ui().photo_editor.preview.is_some());
    w.frame(vec![PhotoEvent::PointerButton { pos: hold, pressed: false }]);
    w.frame(vec![PhotoEvent::PointerGone]);
    assert!(w.app.workspace().ui().photo_editor.preview.is_none());
    assert_eq!(w.recipe().contrast, manual);
    assert!(w.app.commands().can_edit_photo());
    w.press(tr(Lang::Zh, K_PHOTO_RETRY));
    assert!(
        w.app.workspace().ui().photo_editor.dialogue_running(),
        "retry did not start · {:?}",
        w.idle().texts()
    );
    w.wait();
    let final_recipe = w.recipe();
    assert!((final_recipe.exposure_ev - before.exposure_ev - 0.2).abs() < 0.001, "{}", w.app.workspace().status());
    assert_eq!(final_recipe.contrast, manual);
    assert!(!recipe_target.exists() && !xmp.exists());
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe().exposure_ev, half.exposure_ev);
    assert_eq!(w.recipe().contrast, manual);
    w.press(tr(Lang::Zh, K_APP_REDO));
    w.wait();
    assert_eq!(w.recipe(), final_recipe);
    w.press(tr(Lang::Zh, K_PHOTO_COMPARE));
    assert!(w.app.workspace().view().mode == ViewMode::SideBySide);
    w.shoot(&out, "compare");
    w.press(tr(Lang::Zh, K_PHOTO_COMPARE));
    w.press(tr(Lang::Zh, K_PHOTO_HISTORY));
    w.shoot(&out, "conversation");
    let send = w.position(tr(Lang::Zh, K_PHOTO_SEND));
    assert!(send.y < w.size.h - 30., "send hidden below status bar at {send:?}");
    w.press(tr(Lang::Zh, K_PHOTO_HISTORY));
    w.press(tr(Lang::Zh, K_PHOTO_SAVE));
    w.wait();
    assert!(!w.app.editor().unsaved_marker_dirty(), "{}", w.app.workspace().status());
    let saved: EditRecipe = serde_json::from_slice(&std::fs::read(&recipe_target).unwrap()).unwrap();
    assert_eq!(saved.exposure_ev, final_recipe.exposure_ev);
    assert_eq!(saved.contrast, manual);
    assert!(xmp.metadata().unwrap().len() > 0);
    let rgb = w.app.workspace().chrome().last_rgb.clone().unwrap();
    eprintln!(
        "{} → {} → {} → {} EV, contrast {}",
        styled.exposure_ev, first.exposure_ev, half.exposure_ev, final_recipe.exposure_ev, final_recipe.contrast
    );
    drop(w);
    let mut w = PhotoWindow::open();
    w.app.commands().open_path(src.clone());
    w.wait();
    assert!(w.app.workspace().chrome().last_rgb.as_ref() == Some(&rgb), "reopened preview differs");
    assert!(w.app.editor().session().hist.committed.turn.is_none());
    assert!(!w.app.commands().start_render_to(src.clone()));
    let dims = w.export_jpeg(&out);
    assert!(dims.0 > rgb.width() && dims.1 > rgb.height());
    assert_eq!(autoshade::describe::frame_digest(&src).unwrap(), original);
    assert_eq!(autoshade::describe::frame_digest(&raw).unwrap(), original);
    eprintln!("reopen matched pixel for pixel, exported {dims:?}");
    let reopened = w.recipe();
    w.type_request("把上次你调的那个滑块再增加 0.1，其他参数保持不变。");
    w.wait();
    assert!((w.recipe().exposure_ev - reopened.exposure_ev - 0.1).abs() < 0.001, "{}", w.app.workspace().status());
    let mut rest = w.recipe();
    rest.exposure_ev = reopened.exposure_ev;
    assert_eq!(rest, reopened);
    assert_eq!(w.app.editor().session().hist.undo_stack.len(), 1);
    w.press(tr(Lang::Zh, K_APP_UNDO));
    w.wait();
    assert_eq!(w.recipe(), reopened);
    let unchanged: EditRecipe = serde_json::from_slice(&std::fs::read(&recipe_target).unwrap()).unwrap();
    assert_eq!(unchanged, saved);
    assert_eq!(autoshade::describe::frame_digest(&src).unwrap(), original);
}
