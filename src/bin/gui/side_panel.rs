//! Keep the panel and the adjacent canvas at the user-selected boundary.
//! The framework uses the panel's content rectangle for both the remaining
//! space this frame and the width restored on the next frame.

use super::*;

pub(crate) fn controls_side_panel<R>(ctx: &Ctx, add_contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    drag_owned_panel(
        ctx,
        SidePanel::right(Id::new("controls")),
        CONTROLS_W_DEFAULT,
        CONTROLS_W_MIN..=controls_w_max(&ctx.style()),
        add_contents,
    )
}

pub(crate) fn library_side_panel<R>(ctx: &Ctx, add_contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    let max = FIELD_W_MAX + Frame::side_top_panel(&ctx.style()).inner_margin.sum().x;
    drag_owned_panel(
        ctx,
        SidePanel::left(Id::new("gallery")),
        LIBRARY_W_DEFAULT,
        LIBRARY_W_DEFAULT..=max,
        add_contents,
    )
}

fn drag_owned_panel<R>(
    ctx: &Ctx,
    panel: SidePanel,
    default: f32,
    range: std::ops::RangeInclusive<f32>,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    panel.default_width(default).width_range(range).show(ctx, |ui| {
        let given = ui.max_rect();
        let mut column = ui.new_child(UiBuilder::new().id_salt("column").max_rect(given).layout(*ui.layout()));
        let out = add_contents(&mut column);
        // Reserve the column without covering its controls with a second hit target.
        ui.advance_cursor_after_rect(given);
        out
    })
}
