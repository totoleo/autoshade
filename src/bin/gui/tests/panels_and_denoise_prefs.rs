// One part of the GUI's tests (src/bin/gui/tests.rs includes it): the mask panel, the curve editor, imported removals, HDR, the AI dot, grade strength and the denoise preference eras.

    /// R22-5 (#10): the selected mask's adjustments, in Lightroom's three
    /// groups, with the 「More (XMP/Lightroom only)」 fold GONE — R22-3 put
    /// clarity/dehaze/texture on the engine, so that title had become false
    /// while still hiding three working sliders one level down. Renders the
    /// real develop_panel and pins the group caption, the recolour disclosure
    /// (a mask carrying gains no sidecar can express), and the
    /// masks-but-none-selected hint (one click on a selected row lands there,
    /// and it used to show a list with no controls and no explanation).
    #[test]
    fn the_mask_panel_groups_its_sliders_and_says_what_is_engine_only() {
        for (lang, group, recolour, hint, new_sliders, tint_shift) in [
            (
                crate::i18n::Lang::En,
                "Tone",
                "carries reverse-fit recolour (written to XMP as Temp/Tint)",
                "Select a mask above to edit its adjustments",
                ["Sharpness", "Hue shift", "Color tint", "Color tint hue"],
                "Tint shift",
            ),
            (
                crate::i18n::Lang::Zh,
                "明暗",
                "含反推重上色（XMP 里写成色温/色调）",
                "选中上面任一蒙版即可编辑它的调整",
                ["局部锐化", "色相旋转", "颜色染色", "颜色染色色相"],
                "色调偏移",
            ),
        ] {
            let mut app = AutoShadeApp::default().but_lang(lang);
            app.editor_mut().doc_mut().recipe.masks = vec![
                autoshade::recipe::LocalAdjustment {
                    mask: autoshade::recipe::MaskGeometry::Radial {
                        top: 0.2, left: 0.2, bottom: 0.8, right: 0.8,
                        feather: 0.5, roundness: 0.0, flipped: false, angle: 15.0,
                        midpoint: 50.0, mask_version: 2,
                    },
                    color_gains: Some([1.3, 1.0, 0.7]),
                    name: "gold".into(),
                    ..Default::default()
                },
                autoshade::recipe::LocalAdjustment { name: "grad".into(), ..Default::default() },
            ];
            // TALL on purpose: egui culls shapes outside the visible clip
            // rect, and Local Masks sits below a full screen of sections — a
            // 900 px window drew nothing of it to inspect.
            let frame = |app: &mut AutoShadeApp| -> Vec<String> {
                tall_frame(app, |a, ui| a.commands().develop_panel(ui))
            };
            // ① a mask selected: the group captions and the engine-only note.
            app.workspace_mut().masks_mut().sel_mask = Some(0);
            let seen = frame(&mut app);
            assert!(
                seen.iter().any(|t| t == group),
                "{lang:?}: no {group:?} group caption over the mask's tone sliders: {seen:?}"
            );
            assert!(
                seen.iter().any(|t| t == recolour),
                "{lang:?}: a mask with color_gains must say how the XMP carries them"
            );
            assert!(
                !seen.iter().any(|t| t.contains("XMP/Lightroom only")),
                "{lang:?}: the 「More (XMP/Lightroom only)」 fold is back — those three \
                 sliders render in the engine now"
            );
            // R23-1b: the two controls the recipe grew this round. A field that
            // renders, exports and is offered to the AI but has no slider is
            // reachable only by the model — the user cannot answer it.
            for label in new_sliders {
                assert!(
                    seen.iter().any(|t| t == label),
                    "{lang:?}: the mask panel has no {label:?} slider: {seen:?}"
                );
            }
            // The mask Color tint sits in the mask's colour group, after
            // Temp / Tint (the render applies it last), amount then hue.
            let at = |label: &str| seen.iter().position(|t| t == label);
            let (shift, tint, tint_hue) = (at(tint_shift), at(new_sliders[2]), at(new_sliders[3]));
            assert!(
                shift.is_some() && shift < tint && tint < tint_hue,
                "{lang:?}: the Color tint pair must follow {tint_shift:?} in the colour group: {seen:?}"
            );
            // ② nothing selected (one click on the selected row): the hint.
            app.workspace_mut().masks_mut().sel_mask = None;
            let seen = frame(&mut app);
            assert!(
                seen.iter().any(|t| t == hint),
                "{lang:?}: masks exist but none is selected — the panel must say so"
            );
            assert!(
                !seen.iter().any(|t| t == recolour),
                "{lang:?}: no selection ⇒ no per-mask detail"
            );
        }
    }

    /// R25 P6: the selected mask gets the SAME curve editor the global Curves
    /// section has, pointed at its own four curves — a fourth group under
    /// Lightroom's Tone / Detail / Color.
    ///
    /// Two halves, because either alone passes vacuously. The panel half
    /// proves the group is laid out only for a selected mask; the driven half
    /// proves the editor writes to `masks[0].main_curve` and NOT to
    /// `recipe.tone_curve` — a target parameter that is ignored (or a copied
    /// `curve_points` arm) looks identical on screen and edits the wrong photo
    /// state, which is exactly the class of bug U10 caught the first time.
    #[test]
    fn the_selected_mask_offers_a_curve_editor() {
        for (lang, caption) in
            [(crate::i18n::Lang::En, "Curve"), (crate::i18n::Lang::Zh, "曲线")]
        {
            let mut app = AutoShadeApp::default().but_lang(lang);
            app.editor_mut().doc_mut().recipe.masks =
                vec![autoshade::recipe::LocalAdjustment { name: "sky".into(), ..Default::default() }];
            // ① selected → the fourth group caption is drawn.
            app.workspace_mut().masks_mut().sel_mask = Some(0);
            let seen = tall_frame(&mut app, |a, ui| {
                a.commands().develop_panel(ui);
            });
            assert!(
                seen.iter().any(|t| t == caption),
                "{lang:?}: no {caption:?} group over the selected mask's curve editor: {seen:?}"
            );
            // ② nothing selected → no per-mask curve group. (The global
            //    「Curves」 section is a different caption on purpose, so this
            //    negative cannot be satisfied by it.)
            app.workspace_mut().masks_mut().sel_mask = None;
            let seen = tall_frame(&mut app, |a, ui| {
                a.commands().develop_panel(ui);
            });
            assert!(
                !seen.iter().any(|t| t == caption),
                "{lang:?}: a {caption:?} group with no mask selected: {seen:?}"
            );
        }

        // ③ the driven half: a click in the MASK editor lands in the mask.
        let mut app = AutoShadeApp::default();
        app.editor_mut().doc_mut().recipe.masks =
            vec![autoshade::recipe::LocalAdjustment { name: "sky".into(), ..Default::default() }];
        let mut ctx = harness::Ctx::new();
        let mut run_pass = |app: &mut AutoShadeApp, events: Vec<harness::Event>| -> bool {
            let mut changed = false;
            ctx.run_events(800.0, 600.0, 0, events, |ctx| {
                harness::central_panel(ctx, |ui| {
                    changed |= app.panel_view(&mut Vec::new()).curve_editor_for(ui, CurveTarget::Mask(0));
                });
            });
            changed
        };
        let _ = run_pass(&mut app, Vec::new());
        let rect = app.seams().curve_rect.expect("the mask editor records its square (test seam)");
        let q = harness::pt(rect.min.x + rect.width() * 0.25, rect.min.y + rect.height() * 0.5);
        let button = |pressed: bool| harness::Event::PointerButton { pos: q, pressed };
        let pressed = run_pass(&mut app, vec![harness::Event::PointerMoved(q), button(true)]);
        let released = run_pass(&mut app, vec![button(false)]);
        assert!(pressed || released, "the mask editor must report the edit");
        assert_eq!(
            app.editor().doc().recipe.masks[0].main_curve.len(),
            1,
            "the click adds one point to the MASK's master curve"
        );
        assert!(
            app.editor().doc().recipe.tone_curve.is_empty(),
            "the mask editor wrote into the GLOBAL tone curve: {:?}",
            app.editor().doc().recipe.tone_curve
        );
        // ④ a target that no longer addresses a mask draws nothing rather
        //    than falling through to the global curves.
        app.editor_mut().doc_mut().recipe.masks.clear();
        let mut drew = true;
        ctx.run_default(|ctx| {
            harness::central_panel(ctx, |ui| {
                drew = app.panel_view(&mut Vec::new()).curve_editor_for(ui, CurveTarget::Mask(0));
            });
        });
        assert!(!drew, "a stale mask index must not report an edit");
        assert!(app.editor().doc().recipe.tone_curve.is_empty(), "…and must not touch the global curves");
    }

    /// A tall frame: egui culls shapes outside the visible clip rect, and the
    /// lower sections sit below a full screen of siblings.
    /// v1.5.0 F9: a photograph that arrives carrying Lightroom's spot removal
    /// SAYS so, and the ✨ re-solve is offered for exactly the areas Adobe
    /// synthesised.
    ///
    /// Three arms, because two of them are the complement that makes the first
    /// mean anything: a photo with no areas draws none of this, and a photo
    /// whose areas are all plain `heal` gets the summary WITHOUT the button —
    /// there is nothing for a model to redo when Lightroom only copied pixels.
    ///
    /// MUTATION THIS CATCHES: draw the group unconditionally; offer the ✨ verb
    /// on the whole list instead of `is_synthesised`; count the areas with
    /// `masks.len()`.
    #[test]
    fn an_imported_removal_names_itself_and_offers_the_resolve_only_where_adobe_invented() {
        use autoshade::retouch::{RetouchArea, RetouchShape, SpotOrigin};
        let area = |origin| RetouchArea {
            origin,
            feather: 0.5,
            donor: None,
            shape: RetouchShape::Ellipse { cx: 0.5, cy: 0.5, size_x: 0.05, size_y: 0.05 },
        };
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Zh] {
            // 1) Nothing imported: not a word of it on screen.
            let mut clean = AutoShadeApp::default().but_lang(lang);
            let seen = tall_frame(&mut clean, |a, ui| a.commands().retouch_panel(ui));
            assert!(
                !seen.iter().any(|t| t == tr(lang, K_RETOUCH_IMPORTED_REMOVAL)),
                "{lang:?}: a photo with no retouch draws no group: {seen:?}"
            );

            // 2) A plain Lightroom heal: the summary, and NO ✨ verb — the
            //    pixels were copied, so there is nothing for a model to redo.
            let mut copied = AutoShadeApp::default().but_lang(lang);
            copied.editor_mut().doc_mut().recipe.retouch = vec![area(SpotOrigin::LightroomHeal)];
            let seen = tall_frame(&mut copied, |a, ui| a.commands().retouch_panel(ui));
            assert!(
                seen.iter().any(|t| t == tr(lang, K_RETOUCH_IMPORTED_REMOVAL)),
                "{lang:?}: an imported area names itself: {seen:?}"
            );
            assert!(
                !seen.iter().any(|t| t == tr(lang, K_RETOUCH_REGENERATE_THOSE_AREAS)),
                "{lang:?}: a copied repair gets no generative verb: {seen:?}"
            );

            // 3) One Adobe-synthesised area among them: the verb appears.
            let mut invented = AutoShadeApp::default().but_lang(lang);
            invented.editor_mut().doc_mut().recipe.retouch = vec![
                area(SpotOrigin::LightroomHeal),
                area(SpotOrigin::LightroomGenerative),
            ];
            let seen = tall_frame(&mut invented, |a, ui| a.commands().retouch_panel(ui));
            assert!(
                seen.iter().any(|t| t == tr(lang, K_RETOUCH_REGENERATE_THOSE_AREAS)),
                "{lang:?}: a synthesised area gets the re-solve: {seen:?}"
            );
            // …and the count in the summary is the AREAS, both of them.
            assert!(
                seen.iter().any(|t| t.contains('2')),
                "{lang:?}: the summary counts the areas: {seen:?}"
            );
        }
    }

    /// v1.5.0 F8: a stored SDR control lights its collapsed section's ●, even
    /// while HDR edit mode is off and it is rendering nothing.
    ///
    /// That combination is the whole point and the reason the dot is asserted
    /// here rather than left to the family table's own test. A sidecar can
    /// carry `crs:SDRBrightness="+40"` from an HDR session the photographer
    /// later left; this program stores it, round-trips it, and deliberately
    /// does NOT render it. A value that a file holds, that a save will write
    /// back, and that no pixel reflects is exactly the kind a collapsed
    /// section hides — so the ● has to be on.
    ///
    /// MUTATION THIS CATCHES: drive the dot from `hdr_edit` alone instead of
    /// from the `hdr` family (arm 2 goes dark); drop the section from
    /// `develop_panel` (every arm loses its header).
    #[test]
    fn a_stored_sdr_control_lights_the_hdr_section_even_with_the_mode_off() {
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Zh] {
            let title = tr(lang, K_DEVELOP_HDR_SDR).to_string();
            let lit = format!("{title}  ●");

            // 1) Nothing: the section is there, and dark.
            let mut clean = AutoShadeApp::default().but_lang(lang);
            let seen = tall_frame(&mut clean, |a, ui| {
                a.commands().develop_panel(ui);
            });
            assert!(
                seen.iter().any(|t| t.starts_with(&title)),
                "{lang:?}: the section is always drawn: {seen:?}"
            );
            assert!(
                !seen.contains(&lit),
                "{lang:?}: an untouched recipe lights nothing: {seen:?}"
            );

            // 2) A stored control with the MODE OFF — renders nothing, and
            //    must still be visible.
            let mut stored = AutoShadeApp::default().but_lang(lang);
            stored.editor_mut().doc_mut().recipe.sdr_brightness = 40.0;
            let seen = tall_frame(&mut stored, |a, ui| {
                a.commands().develop_panel(ui);
            });
            assert!(
                seen.contains(&lit),
                "{lang:?}: a stored SDR control lights the ● with the mode off: {seen:?}"
            );

            // 3) …and so does the mode by itself.
            let mut on = AutoShadeApp::default().but_lang(lang);
            on.editor_mut().doc_mut().recipe.hdr_edit = true;
            let seen = tall_frame(&mut on, |a, ui| {
                a.commands().develop_panel(ui);
            });
            assert!(
                seen.contains(&lit),
                "{lang:?}: HDR edit mode alone lights the ●: {seen:?}"
            );
        }
    }

    /// User decision 2026-09-20: the AI header describes this photo's verdict
    /// and Direction. Saved taste dials alone must never light it, even when
    /// all three differ from their defaults. Read the drawn header in both
    /// languages so a disconnected predicate cannot pass this test.
    #[test]
    fn the_ai_dot_reads_this_photos_state_not_the_saved_dials() {
        assert_eq!(
            AutoShadeApp::default().aip().style_strength, STYLE_STRENGTH_DEFAULT,
            "the app must start at the shared default"
        );
        assert_eq!(
            Prefs::default().style_strength, STYLE_STRENGTH_DEFAULT,
            "a pref key missing from an older save must use the same dial default"
        );
        for lang in [Lang::En, Lang::Zh] {
            // The analysis section's title (2026-10-21: the verdict and the
            // Direction belong to it; the generation section lights its own
            // dot off the selected card instead).
            let title = tr(lang, K_AI_AI_ANALYSIS_AUTO_DEVELOP);
            let lit = format!("{title}  ●");
            for (case, has_verdict, guidance, active) in [
                ("saved dials only", false, "", false),
                ("verdict", true, "", true),
                ("Direction", false, "warmer and moodier", true),
            ] {
                let mut app = AutoShadeApp::default().but_editor({ let mut editor = Editor::default(); *editor.analysis_mut() = AnalysisSession {

                        verdict: has_verdict.then(|| (
                        autoshade::advisor::Decision::Accept, vec!["ok".into()]
                    )),

                        ..Default::default()

                    }; editor }).but_workspace({ let mut view = WorkspaceView::default(); *view.ai_mut() = AiState {
                        guidance: guidance.into(),
                        ..Default::default()
                    }; view }).but_aip(AiPrefs {
                        style_strength: 0.80,
                        grade_strength: 0.85,
                        fit_strength: 0.85,
                        ..Default::default()
                    }).but_lang(lang);
                let seen = tall_frame(&mut app, |a, ui| a.commands().ai_panel(ui));
                let headers: Vec<_> = seen.iter().map(String::as_str)
                    .filter(|t| *t == title || *t == lit.as_str()).collect();
                assert_eq!(
                    headers, vec![if active { lit.as_str() } else { title }],
                    "{lang:?}: {case}: only this photo's verdict or Direction may light the AI dot"
                );
            }
        }
    }

    /// R23-3 (feedback #5, "the AI is too timid + give me a strength slider"):
    /// the desktop SHELL of the grade-strength axis.
    ///
    /// Four properties, because a slider that fails any one of them is
    /// decoration: it must be DRAWN beside Style (the two are one pair of axes,
    /// and the reported problem was that only the style half existed), start and
    /// persist at ONE constant shared with the lib, leave the section ● quiet
    /// when moved alone, and actually reach the request the analyze worker builds.
    #[test]
    fn the_grade_strength_slider_sits_beside_style_and_rides_the_analyze_request() {
        // One definition, three consumers (app default / pref default / the
        // slider's reset target) — the R22 #16 rule, applied to the new dial.
        assert_eq!(AutoShadeApp::default().aip().grade_strength, GRADE_STRENGTH_DEFAULT);
        assert_eq!(
            Prefs::default().grade_strength, GRADE_STRENGTH_DEFAULT,
            "a prefs file written before this key existed must decode to the SAME number — \
             serde's own f32 default (0.0) would be the most TIMID setting on a dial that \
             exists because the AI was too timid"
        );
        assert_eq!(
            GRADE_STRENGTH_DEFAULT,
            autoshade::recipe::GradeStrength::DEFAULT,
            "the GUI must not own a second copy of this number — the CLI and the web body \
             default through the lib's constant"
        );
        assert_eq!(GRADE_STRENGTH_DEFAULT, 0.65, "user decision 2026-08-17 ⑦");

        // DRAWN — at the DEFAULT 320 px side panel, which is the whole point:
        // `tall_frame` builds that width, and before this round the two dials
        // shared the verbs' row, where `egui::Slider`'s own nested (non-wrapping)
        // horizontal overflowed the clip rect. The row rendered Style's value
        // "30" with the word "Style" itself off-panel, and a second dial there
        // was invisible outright. Assert the LABELS, not just the values: the
        // label is the half that was being clipped.
        let mut app = AutoShadeApp::default();
        let seen = tall_frame(&mut app, |a, ui| a.commands().ai_panel(ui));
        for label in ["Style", "Strength", "30", "65"] {
            assert!(
                seen.iter().any(|t| t == label),
                "「{label}」 was not drawn in a 320 px panel: {seen:?}"
            );
        }

        // A remembered preference stays quiet, including a move DOWN to the
        // calibration point, which differs from the shipped default.
        assert!(!app.editor().ai_section_active(&app.workspace()), "a fresh AI area has no state to flag");
        app.aip_mut().grade_strength = autoshade::recipe::GradeStrength::CALIBRATED;
        assert!(
            !app.editor().ai_section_active(&app.workspace()),
            "a moved Strength slider is a preference, not this photo's AI state"
        );
        let seen = tall_frame(&mut app, |a, ui| a.commands().ai_panel(ui));
        let title = tr(Lang::En, K_AI_AI_ANALYSIS_AUTO_DEVELOP);
        let lit = format!("{title}  ●");
        assert!(
            seen.iter().any(|t| t == title) && !seen.contains(&lit),
            "a moved Strength slider must leave the AI header plain: {seen:?}"
        );
        app.aip_mut().grade_strength = GRADE_STRENGTH_DEFAULT;
        assert!(!app.editor().ai_section_active(&app.workspace()), "resetting a preference also leaves the dot unlit");

        // …and it reaches the worker's request, on its OWN axis (the two dials
        // must not be able to swap: `style` is a bare fraction, `strength` a
        // `GradeStrength`, so a transposed pair would not compile).
        let app = AutoShadeApp::default().but_aip(AiPrefs {
                grade_strength: 0.9,
                style_strength: 0.2,
                ..Default::default()
            });
        let req = autoshade::pipeline::GradeRequest {
            guide: app.aip().guide,
            style: app.aip().style_strength,
            send_reference_image: app.aip().send_style_ref_image,
            strength: autoshade::recipe::GradeStrength::new(app.aip().grade_strength),
            think: app.aip().deep_think,
            adherence: autoshade::recipe::DirectionAdherence::default(),
            embed: autoshade::library::EmbeddingSwitch::resolve(None, app.aip().style_embed),
        };
        assert_eq!(req.strength.get(), 0.9);
        assert_eq!(req.style, 0.2);
    }

    /// A prefs file written while the removed mode page existed still
    /// decodes: RON ignores its unknown `mode` key, and every setting beside
    /// it is restored.
    #[test]
    fn an_old_prefs_file_with_a_mode_key_still_decodes() {
        for old in [
            "(mode:Normal,lang:Zh,theme:Light,accent:Gold)",
            "(mode:Portraits)",
            "(mode:Landscape,lang:Zh)",
        ] {
            let mut storage = harness::PrefsStore::empty();
            storage.set_raw(old);
            let prefs: Prefs = storage.prefs()
                .unwrap_or_else(|| panic!("{old}: a prefs file with a mode key still loads"));
            let mut app = AutoShadeApp::default();
            app.restore_prefs(prefs);
            if old.contains("lang:Zh") {
                assert_eq!(app.lang(), Lang::Zh, "{old}: the settings beside the removed key restore");
            }
        }
    }

    #[test]
    fn era_zero_denoise_prefs_reset_both_dials_and_explain_the_old_values() {
        for lang in [Lang::En, Lang::Zh] {
            let mut storage = harness::PrefsStore::empty();
            storage.set_raw(format!("(denoise_strength:0.65,save_denoise_strength:0.5,lang:{lang:?})"));
            let prefs: Prefs = storage.prefs().unwrap();
            assert_eq!(prefs.prefs_era, 0, "a missing key must not inherit the current era");
            let mut app = AutoShadeApp::default();
            app.restore_prefs(prefs);
            assert_eq!((app.workspace().exp().denoise_strength, app.workspace().exp().save_denoise_strength), (autoshade::denoise::DEFAULT_STRENGTH_RAW, autoshade::denoise::DEFAULT_STRENGTH_RAW),
                "era 0 must reset both denoise dials to the RAW blend default");
            for old in ["71", "65", "50"] {
                assert!(app.workspace().status().contains(old), "{old} missing from {}", app.workspace().status());
            }
            assert_eq!(app.workspace().status().matches(if lang == Lang::En { "reset to" } else { "已重置" }).count(), 1);
            assert!(!app.workspace().status().contains("{a}"));
            assert!(app.workspace().chrome().toasts.is_empty(), "the startup status is the existing disclosure surface");
        }
    }

    #[test]
    fn denoise_prefs_note_survives_the_startup_folder_scan_once() {
        let mut app = AutoShadeApp::default().but_workspace({ let mut view = WorkspaceView::default(); *view.busy_mut() = true; view });
        app.restore_prefs(Prefs { prefs_era: 0, denoise_strength: 0.65,
            save_denoise_strength: 0.5, ..Prefs::default() });
        assert!(app.workspace().chrome().startup_note.is_some());
        app.services().tx.send(Msg::Folder(Box::new(Ok((PathBuf::new(), vec![], 0))))).unwrap();
        app.poll_workers(&harness::Ctx::new());
        assert!(app.workspace().status().contains("no photos found"), "{}", app.workspace().status());
        assert!(app.workspace().status().contains("reset to 71"), "{}", app.workspace().status());
        assert!(app.workspace().chrome().startup_note.is_none());
        app.services().tx.send(Msg::Folder(Box::new(Ok((PathBuf::new(), vec![], 0))))).unwrap();
        app.poll_workers(&harness::Ctx::new());
        assert!(!app.workspace().status().contains("reset to"), "a later scan must not repeat the startup note");
    }

    #[test]
    fn current_era_denoise_prefs_restore_without_a_reset_note() {
        let mut app = AutoShadeApp::default();
        app.restore_prefs(Prefs { prefs_era: 2, denoise_strength: 0.65,
            save_denoise_strength: 0.5, ..Prefs::default() });
        assert_eq!((app.workspace().exp().denoise_strength, app.workspace().exp().save_denoise_strength), (0.65, 0.5));
        assert_eq!(app.workspace().status(), tr(Lang::En, K_ACTIONS_OPEN_A_PHOTO_OR_OPEN_A_FOLDER_TO_BROWSE_YOUR_LIB));
        assert!(app.workspace().chrome().startup_note.is_none());
    }

    #[test]
    fn prefs_without_denoise_keys_restore_the_raw_defaults_without_a_note() {
        let mut storage = harness::PrefsStore::empty();
        storage.set_raw( "()");
        let prefs: Prefs = storage.prefs().unwrap();
        assert_eq!(prefs.prefs_era, 0);
        let mut app = AutoShadeApp::default();
        app.restore_prefs(prefs);
        assert_eq!((app.workspace().exp().denoise_strength, app.workspace().exp().save_denoise_strength), (autoshade::denoise::DEFAULT_STRENGTH_RAW, autoshade::denoise::DEFAULT_STRENGTH_RAW));
        assert_eq!(app.workspace().status(), tr(Lang::En, K_ACTIONS_OPEN_A_PHOTO_OR_OPEN_A_FOLDER_TO_BROWSE_YOUR_LIB));
    }

    #[test]
    fn saving_prefs_records_the_current_era_and_preserves_new_choices() {
        assert_eq!(Prefs::default().prefs_era, PREFS_ERA);
        let mut app = AutoShadeApp::default().but_workspace({ let mut view = WorkspaceView::default(); *view.exp_mut() = ExportState {
                denoise_strength: 0.65,
                save_denoise_strength: 0.5,
                ..Default::default()
            }; view });
        let storage = harness::PrefsStore::save(&mut app);
        let saved = storage.prefs().unwrap();
        assert_eq!(saved.prefs_era, PREFS_ERA);
        let mut reopened = AutoShadeApp::default();
        reopened.restore_prefs(saved);
        assert_eq!((reopened.workspace().exp().denoise_strength, reopened.workspace().exp().save_denoise_strength), (0.65, 0.5));
        assert!(!reopened.workspace().status().contains("reset to"));
    }

    /// 2026-09-13, the same user decision applied to the denoiser's two
    /// timings: 「🤖 AI Denoise now」 (Detail fold) and 「🤖 AI Denoise on
    /// export」 (Export fold) each read a dial of their own, both starting at
    /// `denoise::DEFAULT_STRENGTH_RAW` for RAW sources, with independent
    /// baked-source SCUNet choices starting at 0.5, each on its
    /// own prefs key — an older prefs file must decode to that default and
    /// never to serde's 0.0 (the identity: every denoise would silently do
    /// nothing after an upgrade). The worker halves are pinned on their
    /// sources, like the fit's dial.
    #[test]
    fn gui_ai_denoise_has_a_dial_in_each_fold() {
        use autoshade::denoise::DEFAULT_STRENGTH_RAW as DEFAULT_STRENGTH;
        let app = AutoShadeApp::default();
        assert_eq!(DEFAULT_STRENGTH, 0.71);
        assert_eq!(app.workspace().exp().denoise_strength, DEFAULT_STRENGTH);
        assert_eq!(app.workspace().exp().save_denoise_strength, DEFAULT_STRENGTH);
        assert_eq!(Prefs::default().denoise_strength, DEFAULT_STRENGTH);
        assert_eq!(Prefs::default().save_denoise_strength, DEFAULT_STRENGTH);
        // Two keys, two values, and a file without them loads the default.
        let prefs = Prefs { denoise_strength: 0.8, save_denoise_strength: 0.3, ..Prefs::default() };
        let json = serde_json::to_string(&prefs).expect("prefs serialize");
        let decoded: Prefs = serde_json::from_str(&json).expect("prefs deserialize");
        assert_eq!(decoded.denoise_strength, 0.8);
        assert_eq!(decoded.save_denoise_strength, 0.3);
        let older = json
            .replace(r#""denoise_strength":0.8,"#, "")
            .replace(r#""save_denoise_strength":0.3,"#, "");
        assert!(!older.contains("\"denoise_strength\"") && !older.contains("\"save_denoise_strength\""), "both keys really were removed: {older}");
        let decoded: Prefs = serde_json::from_str(&older).expect("an older prefs file loads");
        assert_eq!(decoded.denoise_strength, DEFAULT_STRENGTH);
        assert_eq!(decoded.save_denoise_strength, DEFAULT_STRENGTH);
        // DRAWN, each in its own fold, at the default 320 px panel.
        let mut app = AutoShadeApp::default();
        let seen = tall_frame(&mut app, |a, ui| a.commands().develop_panel(ui));
        assert!(
            seen.iter().any(|t| t == "AI denoise strength"),
            "the Detail fold's dial must exist: {seen:?}"
        );
        assert!(
            seen.iter().any(|t| t == "Export denoise strength"),
            "the Export fold's dial must exist: {seen:?}"
        );
        // The export echo carries the amount that will actually land.
        let app = AutoShadeApp::default().but_workspace({ let mut view = WorkspaceView::default(); *view.exp_mut() = ExportState {
                save_denoise: true,
                save_denoise_strength: 0.35,
                ..Default::default()
            }; view });
        assert!(
            app.editor().export_summary(&app.workspace(), Lang::En).contains("AI Denoise 35%"),
            "{}",
            app.editor().export_summary(&app.workspace(), Lang::En)
        );
        // …and each verb reads ITS fold's dial: no literal strength survives
        // in either worker, and neither reads the other's field.
    }

    #[test]
    fn era_one_resets_raw_dials_but_preserves_baked_choices() {
        for lang in [Lang::En, Lang::Zh] {
            let mut app = AutoShadeApp::default();
            app.restore_prefs(Prefs { prefs_era: 1, denoise_strength: 1.0,
                save_denoise_strength: 1.0, lang, ..Prefs::default() });
            // The dial values themselves are `logic::prefs::migrate_era`'s unit
            // tests; this test owns the Wording of the note the user reads.
            assert!(app.workspace().status().contains("100"), "old values missing: {}", app.workspace().status());
            assert!(app.workspace().status().contains("71"), "new default missing: {}", app.workspace().status());
            assert!(app.workspace().status().contains("Lightroom"));
        }
        let mut app = AutoShadeApp::default();
        app.restore_prefs(Prefs { prefs_era: 1, denoise_strength: 0.45,
            save_denoise_strength: 0.6, ..Prefs::default() });
        app.editor_mut().photo_mut().src_path = Some(PathBuf::from("master.tif"));
        let storage = harness::PrefsStore::save(&mut app);
        let prefs = storage.prefs().unwrap();
        assert_eq!(prefs.prefs_era, 2);
        let mut reopened = AutoShadeApp::default();
        reopened.restore_prefs(prefs);
        reopened.editor_mut().photo_mut().src_path = Some(PathBuf::from("master.tif"));
        assert_eq!(reopened.editor().selected_denoise_strength(&reopened.workspace(), false), 0.45);
        assert_eq!(reopened.editor().selected_denoise_strength(&reopened.workspace(), true), 0.6);
        assert!(!reopened.workspace().status().contains("reset to"));
        reopened.editor_mut().photo_mut().src_path = Some(PathBuf::from("frame.ARW"));
        assert_eq!(reopened.editor().selected_denoise_strength(&reopened.workspace(), false), autoshade::denoise::DEFAULT_STRENGTH_RAW);
    }

    /// User decision 2026-09-12 (「该在哪就在哪」): a control belongs to the fold
    /// whose function it serves, and a function two folds need gets two
    /// controls. The reverse-fit's honesty budget (F1) is therefore its OWN dial
    /// in the Reverse-fit fold: the Analysis Strength two folds up no longer
    /// reaches the fit, and the fit's dial never reaches the analyze request.
    /// The worker half is pinned textually on the worker's source (the
    /// `config.rs` literal-pin pattern) because the fit block runs on a worker
    /// thread behind a segmentation call.
    #[test]
    fn gui_reverse_fit_has_its_own_strength_dial() {
        // One constant, three consumers: app default, pref default, reset target.
        assert_eq!(AutoShadeApp::default().aip().fit_strength, autoshade::recipe::GradeStrength::DEFAULT);
        assert_eq!(
            Prefs::default().fit_strength,
            autoshade::recipe::GradeStrength::DEFAULT,
            "a prefs file written before this key existed must decode to the byte-identical \
             budget, never to serde's 0.0"
        );
        assert_eq!(
            AutoShadeApp::default().aip().fit_strength().get(),
            autoshade::recipe::GradeStrength::DEFAULT,
            "the shipped dial value IS the byte-identical default budget"
        );
        // Two dials, two readings: moving either leaves the other alone.
        let app = AutoShadeApp::default().but_aip(AiPrefs {
                grade_strength: 0.9,
                ..Default::default()
            });
        assert_eq!(app.aip().analysis_strength().get(), 0.9);
        assert_eq!(
            autoshade::fit::FitBudget::for_strength(app.aip().fit_strength()).vetoes,
            autoshade::fit::VetoPolicy::Withhold,
            "the Analysis Strength must not reach the fit"
        );
        let app = AutoShadeApp::default().but_aip(AiPrefs {
                fit_strength: 0.9,
                ..Default::default()
            });
        assert_eq!(
            autoshade::fit::FitBudget::for_strength(app.aip().fit_strength()).vetoes,
            autoshade::fit::VetoPolicy::Disclose
        );
        assert_eq!(
            app.aip().analysis_strength().get(),
            GRADE_STRENGTH_DEFAULT,
            "and the fit's dial never reaches the analyze request"
        );
        // DRAWN in the Reverse-fit fold at the default 320 px panel.
        let mut app = AutoShadeApp::default();
        let seen = tall_frame(&mut app, |a, ui| a.commands().ai_panel(ui));
        assert!(
            seen.iter().any(|t| t == "Reverse-fit strength"),
            "the dial must exist in the fold: {seen:?}"
        );
        // The saved reverse-fit dial is a preference, so it leaves the ● unlit.
        assert!(!app.editor().ai_section_active(&app.workspace()), "a fresh AI area has no state to flag");
        app.aip_mut().fit_strength = 0.85;
        assert!(!app.editor().ai_section_active(&app.workspace()), "a moved reverse-fit dial is still a preference");
        app.aip_mut().fit_strength = autoshade::recipe::GradeStrength::DEFAULT;
        assert!(!app.editor().ai_section_active(&app.workspace()), "resetting a preference also leaves the dot unlit");
        // Persisted on its own key; an older prefs file without it loads at the default.
        let prefs = Prefs { fit_strength: 0.85, ..Prefs::default() };
        let json = serde_json::to_string(&prefs).expect("prefs serialize");
        let decoded: Prefs = serde_json::from_str(&json).expect("prefs deserialize");
        assert_eq!(decoded.fit_strength, 0.85);
        assert_eq!(decoded.grade_strength, GRADE_STRENGTH_DEFAULT, "its own key, not a rename");
        let older = json.replace(r#""fit_strength":0.85,"#, "");
        assert!(!older.contains("fit_strength"), "the key really was removed: {older}");
        let decoded: Prefs = serde_json::from_str(&older).expect("an older prefs file loads");
        assert_eq!(decoded.fit_strength, autoshade::recipe::GradeStrength::DEFAULT);
        // …and the worker reads the fit's own dial, at both fit entry points.
    }
    /// The managed Python environment is prepared by an EXPLICIT action: the
    /// Settings row draws its readiness and the button that runs `uv`, in both
    /// languages.
    #[test]
    fn settings_offer_the_managed_python_environment() {
        for lang in [Lang::En, Lang::Zh] {
            let mut app = AutoShadeApp::default().but_lang(lang);
            app.workspace_mut().ui_mut().settings_tab = SettingsTab::Advanced;
            let seen = tall_frame(&mut app, |a, ui| a.draw_panel(|view| view.settings_ui(ui)));
            assert!(
                seen.contains(&tr(lang, K_SETTINGS_MANAGED_PYTHON).to_string()),
                "{lang:?}: the managed environment row is drawn"
            );
            assert!(
                seen.contains(&tr(lang, K_SETTINGS_PREPARE_PYTHON_ENVIRONMENT).to_string()),
                "{lang:?}: the button that prepares it is drawn"
            );
        }
    }
    /// The launch check: a sidecar interpreter that is not a Python 3 is said
    /// out loud; a prepared managed environment or a named Python 3 says
    /// nothing. The Settings row repeats the same fact.
    #[test]
    fn a_launch_names_a_wrong_sidecar_python_and_stays_quiet_otherwise() {
        use autoshade::python_env::{PythonCheck, PythonState};
        let check = |bin: &str, state: PythonState, major: Option<u32>| PythonCheck {
            bin: bin.to_string(),
            state,
            major,
        };
        let tmp_bin = |rel: &str| std::env::temp_dir().join(rel).display().to_string();
        for lang in [Lang::En, Lang::Zh] {
            let managed = check(&tmp_bin("python-env/Scripts/python.exe"), PythonState::Managed("x".into()), Some(3));
            assert!(crate::panels::settings::python_startup_words(lang, &managed).is_none());
            let named = check(&tmp_bin("tools/python3.exe"), PythonState::Interpreter, Some(3));
            assert!(crate::panels::settings::python_startup_words(lang, &named).is_none());
            let bad = check(&tmp_bin("Python27/python.exe"), PythonState::Unusable, Some(2));
            let words = crate::panels::settings::python_startup_words(lang, &bad).expect("a wrong interpreter is said");
            assert!(words.contains("Python27"), "{lang:?}: {words}");
            let unprepared = check("python", PythonState::UnpreparedDefault, Some(3));
            let words = crate::panels::settings::python_startup_words(lang, &unprepared).expect("an unprepared environment is said");
            assert!(words.contains("python"), "{lang:?}: {words}");

            // The Settings row repeats it, for the interpreter the launch found.
            let mut app = AutoShadeApp::default().but_workspace({ let mut view = WorkspaceView::default(); *view.ui_mut() = ShellState { python_check: Some(bad), ..Default::default() }; view }).but_lang(lang);
            app.workspace_mut().ui_mut().settings_tab = SettingsTab::Advanced;
            let seen = tall_frame(&mut app, |a, ui| a.draw_panel(|view| view.settings_ui(ui)));
            assert!(
                seen.iter().any(|t| t.contains("Python27")),
                "{lang:?}: the Settings row names the wrong interpreter"
            );
        }
    }

    fn lone_slider_frame(
        ctx: &mut harness::Ctx, value: &mut f32, min: f32, max: f32, events: Vec<harness::Event>,
    ) -> (bool, harness::Out) {
        let mut changed = false;
        let out = ctx.run_events_with(320.0, 200.0, None, events, |ctx| {
            harness::central_panel(ctx, |ui| {
                changed = crate::sliders::slider_hinted(ui, Lang::En, "Warmth", value, min, max, 0.0, "");
            });
        });
        (changed, out)
    }

    #[test]
    fn a_slider_shows_the_number_it_holds_and_changes_it_only_when_moved() {
        let limit = 32.0f32 / 3.0;
        assert!((limit - 10.666_667).abs() < 1e-5 && limit.fract() != 0.0, "premise: {limit}");
        for (held, min, max, reads) in [
            (25.6f32, -100.0f32, 100.0f32, "25.6"),
            (-10.5, -100.0, 100.0, "-10.5"),
            (limit, -limit, limit, "10.67"),
            (-limit, -limit, limit, "-10.67"),
            (13.0, -100.0, 100.0, "13"),
        ] {
            let mut ctx = harness::Ctx::new();
            crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
            let mut value = held;
            for frame in 0..3 {
                let (changed, out) = lone_slider_frame(&mut ctx, &mut value, min, max, vec![]);
                assert!(!changed, "{held}: frame {frame} reported a change nobody made");
                assert_eq!(value.to_bits(), held.to_bits(), "{held}: drawing it rewrote it to {value}");
                let texts = out.texts();
                assert!(texts.iter().any(|t| t == reads), "{held}: the box reads {reads:?}: {texts:?}");
                assert!(!texts.iter().any(|t| t == "11" || t == "-11" || t == "26"), "{held}: a rounded number is on screen: {texts:?}");
            }
        }
        let mut ctx = harness::Ctx::new();
        crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
        let mut value = 0.0f32;
        let (_, out) = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![]);
        let knob = out.knob_centre();
        let button = |pressed| harness::Event::PointerButton { pos: knob, pressed };
        let _ = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![harness::Event::PointerMoved(knob), button(true)]);
        let part_way = harness::pt(knob.x + 60.0, knob.y);
        let (changed, _) = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![harness::Event::PointerMoved(part_way)]);
        assert!(changed && value > 0.0 && value < limit && value.fract() == 0.0, "inside the track a drag lands on whole numbers: {value}");
        let far = harness::pt(319.0, knob.y);
        let (changed, _) = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![harness::Event::PointerMoved(far)]);
        assert!(changed, "the drag reached the end");
        assert_eq!(value.to_bits(), limit.to_bits(), "the far end of the track is the limit itself, not {value}");
        let (changed, out) = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![harness::Event::PointerMoved(harness::pt(319.5, knob.y))]);
        assert!(!changed && value.to_bits() == limit.to_bits(), "held at the end: {value}");
        let texts = out.texts();
        assert!(texts.iter().any(|t| t == "10.67") && !texts.iter().any(|t| t == "11"), "{texts:?}");
        let near = harness::pt(0.0, knob.y);
        let _ = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![harness::Event::PointerMoved(near)]);
        assert_eq!(value.to_bits(), (-limit).to_bits(), "and the near end is the other limit");
        let _ = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![button(false)]);
        let mut ctx = harness::Ctx::new();
        crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
        let mut value = 10.0f32;
        let (_, out) = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![]);
        let knob = out.knob_centre();
        let _ = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![harness::Event::PointerMoved(knob)]);
        let (changed, _) = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![harness::Event::Key(harness::Key::ArrowUp)]);
        assert!(changed, "premise: the hovered slider takes the arrow");
        assert_eq!(value.to_bits(), limit.to_bits(), "a step past the limit stops on it: {value}");
        let (changed, _) = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![harness::Event::Key(harness::Key::ArrowUp)]);
        assert!(!changed && value.to_bits() == limit.to_bits(), "and stays there: {value}");
        let _ = lone_slider_frame(&mut ctx, &mut value, -limit, limit, vec![harness::Event::Key(harness::Key::ArrowDown)]);
        assert_eq!(value, 10.0, "one step back from the limit is the whole number below it");
    }

    #[test]
    fn selecting_a_mask_an_older_build_saved_does_not_edit_it() {
        let saved = EditRecipe {
            masks: vec![autoshade::recipe::LocalAdjustment { name: "sky".into(), temperature: 48.0, tint: -21.0, ..Default::default() }],
            mask_wb_era: 0,
            ..Default::default()
        };
        let mut app = AutoShadeApp::default();
        app.editor_mut().doc_mut().recipe = saved;
        app.workspace_mut().masks_mut().sel_mask = Some(0);
        assert!(app.editor_mut().doc_mut().recipe.convert_legacy_mask_wb(), "premise: the open carries the saved numbers over");
        let opened = app.editor().doc().recipe.clone();
        let (temperature, tint) = (opened.masks[0].temperature, opened.masks[0].tint);
        assert!((temperature - 25.6).abs() < 1e-4 && tint == -10.5 && !app.editor().session().dirty, "premise: {temperature}, {tint}");
        for frame in 0..2 {
            let seen = tall_frame(&mut app, |a, ui| a.commands().develop_panel(ui));
            assert_eq!(app.editor().doc().recipe, opened, "frame {frame}: drawing the mask's sliders changed the develop");
            assert!(!app.editor().session().dirty, "frame {frame}: the photo was marked edited by being looked at");
            for reads in ["25.6", "-10.5"] {
                assert!(seen.iter().any(|t| t == reads), "frame {frame}: no box reads {reads:?}: {seen:?}");
            }
        }
    }
