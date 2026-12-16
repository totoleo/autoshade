//! A side panel persists its content rectangle. Restore the dragged width
//! after layout so an overflowing row cannot widen the next frame.

use super::*;

pub(crate) fn controls_side_panel<R>(
    ctx: &Ctx,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    drag_owned_panel(ctx, "controls", CONTROLS_W_DEFAULT, CONTROLS_W_MIN..=controls_w_max(&ctx.style()), add_contents)
}

pub(crate) fn library_side_panel<R>(ctx: &Ctx, add_contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    let max = FIELD_W_MAX + Frame::side_top_panel(&ctx.style()).inner_margin.sum().x;
    drag_owned_panel(ctx, "gallery", LIBRARY_W_DEFAULT, LIBRARY_W_DEFAULT..=max, add_contents)
}

fn drag_owned_panel<R>(
    ctx: &Ctx,
    id: &str,
    default: f32,
    range: std::ops::RangeInclusive<f32>,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    let id = Id::new(id);
    let stored = panel::PanelState::load(ctx, id).map(|s| s.rect.width());
    let response = SidePanel::left(id)
        .default_width(default)
        .width_range(range.clone())
        .show(ctx, add_contents);
    let rect = response.response.rect;
    let drag = ctx.read_response(id.with("__resize")).filter(Response::dragged);
    let laid = match drag.and_then(|d| d.interact_pointer_pos()) {
        Some(pointer) => pointer.x - rect.left(),
        None => stored.unwrap_or(default),
    };
    let laid = laid.clamp(*range.start(), *range.end()).min(ctx.content_rect().width());
    if (rect.width() - laid).abs() > 0.5 {
        let rect = Rect::from_min_size(rect.min, vec2(laid, rect.height()));
        ctx.data_mut(|d| d.insert_persisted(id, panel::PanelState { rect }));
    }
    response
}
