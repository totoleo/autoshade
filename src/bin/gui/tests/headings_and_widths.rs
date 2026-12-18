// One part of the GUI's tests (src/bin/gui/tests.rs includes it): the side
// panel's heading levels and the reverse-fit From menu's width (2026-10-01).

    /// The AI panel with a ▣ and a ◈ card standing on the ◈ one, so the
    /// reverse-fit fold draws its From menu.
    fn app_with_fit_sources(lang: crate::i18n::Lang) -> AutoShadeApp {
        let master: std::path::PathBuf = "out/_headings_test.denoise.png".into();
        let variants = [(VariantKind::Original, ORIGINAL_VARIANT_ID, None), (VariantKind::Denoised, "dn", Some(master))]
            .into_iter()
            .map(|(kind, id, origin)| Variant {
                kind,
                origin,
                id: id.to_owned(),
                name: None,
                recipe: Default::default(),
                base: None,
                thumb: None,
            })
            .collect();
        AutoShadeApp::default().but_editor({ let mut editor = Editor::default(); *editor.doc_mut() = Document {
     variants,
     active: 1,
     ..Default::default()
 }; editor }).but_lang(lang)
    }

    /// Two frames of the AI panel in a side panel `width` px wide, every text
    /// shape of the last frame with its font size.
    fn ai_panel_at(app: &mut AutoShadeApp, width: f32) -> Vec<(String, f32)> {
        ai_panel_texts_with_sizes(app, width)
    }

    /// User report 2026-10-01 (screenshot: the 「起点」 menu running the whole
    /// width of a dragged-wide panel): the reverse-fit From menu is a
    /// row-filling control and keeps the panel's readable ceiling — it ends on
    /// the same right edge as the two verbs under it, at the default width and
    /// at a wide one.
    ///
    /// MUTATION THIS CATCHES: `.width(ui.available_width())` back on the menu.
    #[test]
    fn the_reverse_fit_from_menu_ends_where_the_verb_row_ends() {
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Zh] {
            for width in [320.0, 900.0] {
                let mut app = app_with_fit_sources(lang);
                ai_panel_at(&mut app, width);
                let menu = app.seams().fit_from_rect.expect("the From menu was drawn");
                let extract = tr(lang, K_AI_EXTRACT_STYLE);
                let verb = crate::buttons::DRAWN
                    .with_borrow(|d| d.iter().find(|d| d.label == extract).map(|d| d.rect))
                    .expect("the Extract style verb was drawn");
                assert!(
                    (menu.right() - verb.right()).abs() <= 1.5,
                    "{lang:?} at {width} px: the From menu ends at {:.1}, the verb row at {:.1}",
                    menu.right(),
                    verb.right()
                );
            }
        }
    }

    /// User report 2026-10-01 (「看不出哪些子类别是属于哪些大类别的」): the AI
    /// panel's title out-ranks its folds — it is drawn in the Heading size the
    /// Develop and Retouch titles use, larger than a fold's title — and its
    /// folds sit under two named group heads, as Develop's sit under theirs.
    /// The same frame pins the other user report of that day
    /// (「这些分类线太丑了」) on the source: the three side panels draw no
    /// hairline fences, because a separator is a shape with no text to find.
    ///
    /// MUTATION THIS CATCHES: the AI title back at Button size; a group head
    /// dropped; a `ui.separator()` back in a side panel.
    #[test]
    fn the_ai_title_outranks_its_folds_and_its_folds_sit_under_group_heads() {
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Zh] {
            let mut app = app_with_fit_sources(lang);
            let seen = ai_panel_at(&mut app, 320.0);
            let at = |t: &str| {
                seen.iter()
                    .position(|(s, _)| s == t)
                    .unwrap_or_else(|| panic!("{lang:?}: 「{t}」 was not drawn: {seen:?}"))
            };
            // Two first-level sections (2026-10-21), each a Heading over its
            // own folds: generation and reverse-fit first, analysis second,
            // and the adjust fold sits inside the analysis section.
            let fold = seen[at(tr(lang, K_AI_ANALYSIS_PAID_API))].1;
            let titles = [tr(lang, K_AI_AI_GENERATION_REVERSE_FIT), tr(lang, K_AI_AI_ANALYSIS_AUTO_DEVELOP)];
            for title in titles {
                let size = seen[at(title)].1;
                assert!(size > fold + 2.0, "{lang:?}: the 「{title}」 title ({size}) does not out-rank its folds ({fold})");
            }
            let order = [
                at(tr(lang, K_AI_AI_GENERATION_REVERSE_FIT)),
                at(tr(lang, K_AI_GENERATE_WHOLE_IMAGE_PAID_API)),
                at(tr(lang, K_AI_AI_ANALYSIS_AUTO_DEVELOP)),
                at(tr(lang, K_AI_ANALYSIS_PAID_API)),
                at(tr(lang, K_AI_ADJUST_THE_SELECTED_VARIANT_PAID_API)),
            ];
            assert!(order.windows(2).all(|w| w[0] < w[1]), "{lang:?}: section heads out of order: {order:?}");
            // The retired verb, by its two old labels (no longer in the table).
            assert!(!seen.iter().any(|(s, _)| s == "AI Refine" || s == "AI 微调"), "{lang:?}: the retired Refine verb is still drawn");
        }
        let panels = [include_str!("../panels/ai.rs"), include_str!("../panels/develop.rs"), concat!(include_str!("../panels/retouch.rs"), include_str!("../retouch_actions.rs"))];
        let fences = panels.iter().map(|src| src.matches(".separator()").count()).sum::<usize>();
        assert_eq!(fences, 0, "a side panel (ai / develop / retouch) draws a hairline separator again");
    }

    #[test]
    fn the_library_keeps_the_edited_mark_beside_a_long_photo_name() {
        for lang in [Lang::En, Lang::Zh] {
            let mut ctx = harness::Ctx::new();
            crate::theme::install_fonts(&ctx);
            crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
            let mut app = AutoShadeApp::default().but_lang(lang);
            let name = "long-file-name-".repeat(6);
            let gal = app.workspace_mut().gal_mut();
            gal.gallery = vec![PathBuf::from(format!("{name}.png"))];
            gal.gallery_dir = Some(PathBuf::from("."));
            gal.thumbs.insert(0, ctx.gray_texture("photo", 48, 32));
            gal.edited_badge.insert(0, true);
            gal.multi_sel.insert(0);
            let mut last = None;
            for _ in 0..3 {
                last = Some(ctx.run(1200.0, 800.0, |ctx| {
                    crate::side_panel::library_side_panel(ctx, |ui| app.draw_panel(|panel| panel.gallery_panel(ui)));
                }));
            }
            let out = last.unwrap();
            let filename = out.text_rect(&name).expect("the name is drawn");
            let mark = out.text_rect(tr(lang, K_GALLERY_EDITED)).expect("the edited mark is drawn");
            let ext = out.text_rect("PNG").expect("the extension is drawn");
            let selected = out.text_rect(tr(lang, K_GALLERY_SELECTED)).expect("selection is drawn");
            assert!(filename.right() <= mark.left() && mark.right() <= crate::theme::LIBRARY_W_DEFAULT);
            assert!((filename.center().y - mark.center().y).abs() < 2.0);
            assert!(selected.min.y >= mark.max.y && selected.right() <= ext.left());
            assert!(ext.right() <= crate::theme::LIBRARY_W_DEFAULT);
        }
    }

    #[test]
    fn long_model_names_stay_inside_the_settings_window() {
        for lang in [Lang::En, Lang::Zh] {
            let mut app = AutoShadeApp::default().but_lang(lang);
            let ui = app.workspace_mut().ui_mut();
            ui.settings_tab = SettingsTab::Models;
            ui.show_settings = true;
            ui.settings.analysis_provider_api = true;
            let mut ctx = harness::Ctx::new();
            crate::theme::install_fonts(&ctx);
            crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
            let mut width = |app: &mut AutoShadeApp| {
                let mut seen = Vec::new();
                for _ in 0..3 {
                    seen = ctx.run(1280.0, 900.0, |ctx| app.upd_sheets(ctx)).texts();
                }
                assert!(seen.iter().any(|s| s == tr(lang, K_SETTINGS_COMFYUI_LOCAL_GENERATION)));
                ctx.memory(|m| m.area_rect("settings_window")).expect("settings drawn").width()
            };
            let before = width(&mut app);
            let long = "custom-model-id-".repeat(12);
            let f = &mut app.workspace_mut().ui_mut().settings;
            f.analysis_model = long.clone();
            f.analysis_effort = long.clone();
            f.image_model = long.clone();
            f.image_gen_model = long.clone();
            f.image_models.from_base = f.image_base_url.clone();
            f.image_models.chat.push(long.clone());
            f.image_models.vision.insert(long.clone(), false);
            f.image_models.efforts.insert(long.clone(), vec![]);
            let after = width(&mut app);
            assert!(after <= before + 0.5 && after < ctx.content_rect().width(), "{lang:?}: settings grew from {before} to {after}");
            let f = &app.workspace().ui().settings;
            for value in [&f.analysis_model, &f.analysis_effort, &f.image_model, &f.image_gen_model] {
                assert_eq!(value, &long);
            }
            assert_eq!(f.image_models.vision_of(&f.image_model), Some(false));
        }
    }

    #[test]
    fn the_selected_mask_fits_the_narrow_controls_column() {
        use autoshade::recipe::{MaskCombine, MaskGeometry};
        for lang in [Lang::En, Lang::Zh] {
            let mut ctx = harness::Ctx::new();
            crate::theme::install_fonts(&ctx);
            crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
            let col = controls_column_width(&ctx, crate::theme::CONTROLS_W_MIN);
            let mut app = app_with_every_button(lang);
            let mask = &mut app.editor_mut().doc_mut().recipe.masks[0];
            mask.name = "A long mask name ".repeat(5);
            mask.exposure_ev = 0.5;
            mask.mask = MaskGeometry::Radial {
                top: 0.2, left: 0.2, bottom: 0.8, right: 0.8,
                feather: 0.5, roundness: 0.0, flipped: false, angle: 0.0,
                midpoint: 50.0, mask_version: 2,
            };
            mask.components[0].mode = MaskCombine::Intersect;
            let mut last = None;
            for _ in 0..3 {
                let mut used = None;
                let out = ctx.run(1400.0, 6000.0, |ctx| {
                    ctx.memory_mut(|m| m.set_everything_is_visible(true));
                    panel_exact(ctx, "mask", crate::theme::CONTROLS_W_MIN, |ui| {
                        ui.scope(|ui| {
                            ui.set_max_width(col);
                            app.draw_panel(|panel| { panel.dev_masks(ui, true); });
                            used = Some(ui.min_rect().width());
                        });
                    });
                });
                last = Some((used.expect("mask panel laid out"), out.texts()));
            }
            let (used, labels) = last.unwrap();
            for key in [K_DEVELOP_FLIP, K_DEVELOP_REDRAW, K_DEVELOP_EDGE_FEATHER] {
                assert!(labels.iter().any(|s| s.contains(tr(lang, key))), "{lang:?}: {key:?} missing");
            }
            assert!(used <= col + 0.5, "{lang:?}: the mask takes {used} of {col} px");
        }
    }

    /// An oversized row may affect neither the current canvas edge nor the
    /// remembered panel width. A stored width still respects the drag cap.
    #[test]
    fn the_controls_panel_width_follows_the_drag_not_the_content() {
        let mut ctx = harness::Ctx::new();
        crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
        for row in [900.0, 10.0, 900.0, 10.0] {
            let width = harness::library_panel_with_row(&mut ctx, row);
            assert!((width - crate::theme::LIBRARY_W_DEFAULT).abs() < 0.5);
        }
        let widths: Vec<f32> = (0..4).map(|_| controls_panel_with_row(&mut ctx, 900.0)).collect();
        assert!(
            widths.iter().all(|w| (w - crate::theme::CONTROLS_W_DEFAULT).abs() < 0.5),
            "an over-wide row widened the panel: {widths:?}"
        );

        let mut ctx = harness::Ctx::new();
        crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
        seed_controls_width(&ctx, 1200.0);
        let max = controls_max_width(&ctx);
        let w = controls_panel_with_row(&mut ctx, 10.0);
        assert!((w - max).abs() < 0.5, "a remembered 1200 px came back at {w}, not the {max} cap");
        let column = controls_column_width(&ctx, max);
        assert!(
            (column - crate::theme::FIELD_W_MAX).abs() < 0.5,
            "at the cap the content column is {column}, not the {} readable ceiling",
            crate::theme::FIELD_W_MAX
        );
    }

    /// User 2026-10-14: 「"展开折叠"的按钮，放上去给阴影动画」. A fold's header
    /// rises under the pointer — a raised plate in the theme's hover fill fades
    /// in — and settles back once the pointer leaves.
    ///
    /// MUTATION THIS CATCHES: `card_fold` never filling its `lift` slot.
    #[test]
    fn a_fold_header_rises_under_the_pointer_and_settles_back() {
        let mut ctx = harness::Ctx::new();
        crate::theme::install_theme(&ctx, crate::theme::ThemePref::Dark);
        let hover = crate::theme::current_theme().colors().widget_hover;
        let rest = card_fold_frame(&mut ctx, 0.0, Some(pt(390.0, 290.0)));
        assert!(!shapes_have_fill(&rest.0, hover), "a header the pointer is not on is flat");
        let on = rest.1.center();
        let mut risen = None;
        for i in 1..=40 {
            risen = Some(card_fold_frame(&mut ctx, i as f64 / 60.0, Some(on)));
        }
        assert!(shapes_have_fill(&risen.unwrap().0, hover), "under the pointer the header carries its raised plate");
        let mut settled = None;
        for i in 41..=80 {
            settled = Some(card_fold_frame(&mut ctx, i as f64 / 60.0, Some(pt(390.0, 290.0))));
        }
        assert!(!shapes_have_fill(&settled.unwrap().0, hover), "the plate fades out once the pointer leaves");
    }
