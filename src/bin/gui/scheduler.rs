//! At most one full preview and one reduced preview can be in flight.
//! Only a matching full render publishes the active card thumbnail.

use super::*;
use std::sync::Weak;

#[derive(Default)]
pub(crate) struct DevelopScheduler {
    pub(crate) inflight: bool,
    pub(crate) count: u64,
    pub(crate) draft: Draft,
}

impl DevelopScheduler {
    pub(crate) fn busy(&self) -> bool {
        self.inflight || self.draft.inflight
    }
}

const DRAFT_BUDGET_MS: f32 = 120.0;
const DRAFT_EDGE_FLOOR: u32 = 1024;
const DRAFT_EDGE_STEP: u32 = 256;
pub(crate) const DRAFT_SETTLE: Duration = Duration::from_millis(150);
const DRAFT_SETTLE_SHARE: f32 = 0.2;

pub(crate) fn settle_time(full_ms: Option<f32>) -> Duration {
    let share = Duration::from_millis((full_ms.unwrap_or(0.0).max(0.0) * DRAFT_SETTLE_SHARE).round() as u64);
    DRAFT_SETTLE.max(share)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DevelopPlan {
    Full,
    Draft(u32),
    Wait(Option<Duration>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FrameTag {
    pub(crate) card: Option<(PathBuf, usize, String)>,
    pub(crate) seq: u64,
}

pub(crate) type DraftDone = (PreviewDone, u32, Arc<image::DynamicImage>);

/// A weak reference pins the allocation identity without keeping the full
/// pixels alive after a photo change.
type BaseId = Weak<image::DynamicImage>;

fn names(id: &BaseId, base: &Arc<image::DynamicImage>) -> bool {
    std::ptr::eq(id.as_ptr(), Arc::as_ptr(base))
}

#[derive(Default)]
pub(crate) struct Draft {
    full_cost: Option<(BaseId, f32)>,
    pub(crate) reduced: Option<(BaseId, u32, Arc<image::DynamicImage>)>,
    pub(crate) inflight: bool,
    seen: Option<EditRecipe>,
    pub(crate) last_stir: Option<Instant>,
    drafted: Option<(BaseId, EditRecipe)>,
    seq: u64,
    pub(crate) shown_seq: u64,
    on_canvas: Option<(BaseId, EditRecipe, bool)>,
    pub(crate) stands_for: Option<Vec2>,
}

/// The measured render time scales with area. Require at least a twofold
/// reduction and round the edge down so small timing changes reuse a base.
pub(crate) fn draft_edge(base_long: u32, full_ms: f32) -> Option<u32> {
    if full_ms <= DRAFT_BUDGET_MS {
        return None;
    }
    let want = base_long as f32 * (DRAFT_BUDGET_MS / full_ms).sqrt();
    let edge = ((want / DRAFT_EDGE_STEP as f32).floor() as u32 * DRAFT_EDGE_STEP).max(DRAFT_EDGE_FLOOR);
    (u64::from(edge) * u64::from(edge) * 2 <= u64::from(base_long) * u64::from(base_long)).then_some(edge)
}

/// Render at a smaller size while reporting the full image coordinates to
/// zoom, clipping and the hit tests. The renderer may transpose the image.
pub(crate) fn build_draft(
    full: Arc<image::DynamicImage>,
    cached: Option<Arc<image::DynamicImage>>,
    edge: u32,
    render: impl FnOnce(Arc<image::DynamicImage>) -> PreviewDone,
) -> DraftDone {
    let reduced = cached.unwrap_or_else(|| Arc::new(autoshade::render::thumbnail(&full, edge, edge)));
    let (rw, rh) = (reduced.width().max(1) as f32, reduced.height().max(1) as f32);
    let mut done = render(reduced.clone());
    let (dw, dh) = (done.rgb.width() as f32, done.rgb.height() as f32);
    done.stands_for = Some(vec2(full.width() as f32 * (dw / rw), full.height() as f32 * (dh / rh)));
    done.base = full;
    (done, edge, reduced)
}

impl Draft {
    /// Keep the completed draft visible for the settle interval. Until the
    /// first full render finishes there is no evidence this base needs drafts.
    pub(crate) fn plan(
        &mut self,
        base: &Arc<image::DynamicImage>,
        recipe: &EditRecipe,
        now: Instant,
        pointer_down: bool,
    ) -> DevelopPlan {
        self.observe(recipe, now);
        let cost = self.full_cost_of(base);
        let long = base.width().max(base.height());
        let Some(edge) = cost.and_then(|ms| draft_edge(long, ms)) else {
            return DevelopPlan::Full;
        };
        let settle = settle_time(cost);
        if !self.in_gesture(now, pointer_down, settle) {
            return if self.inflight_on(base) { DevelopPlan::Wait(None) } else { DevelopPlan::Full };
        }
        if !self.drafted_is(base, recipe) && !self.shows_full_of(base, recipe) {
            return DevelopPlan::Draft(edge);
        }
        DevelopPlan::Wait(if pointer_down { None } else { self.until_settled(now, settle) })
    }

    fn observe(&mut self, recipe: &EditRecipe, now: Instant) {
        if self.seen.as_ref() != Some(recipe) {
            self.seen = Some(recipe.clone());
            self.last_stir = Some(now);
        }
        if self.reduced.as_ref().is_some_and(|(of, ..)| of.strong_count() == 0) {
            self.reduced = None;
        }
    }

    pub(crate) fn in_gesture(&self, now: Instant, pointer_down: bool, settle: Duration) -> bool {
        pointer_down || self.last_stir.is_some_and(|t| now.saturating_duration_since(t) < settle)
    }

    fn until_settled(&self, now: Instant, settle: Duration) -> Option<Duration> {
        self.last_stir.map(|t| settle.saturating_sub(now.saturating_duration_since(t)))
    }

    fn inflight_on(&self, base: &Arc<image::DynamicImage>) -> bool {
        self.inflight && self.drafted.as_ref().is_some_and(|(of, _)| names(of, base))
    }

    pub(crate) fn full_cost_of(&self, base: &Arc<image::DynamicImage>) -> Option<f32> {
        self.full_cost.as_ref().filter(|(of, _)| names(of, base)).map(|(_, ms)| *ms)
    }

    pub(crate) fn note_full_cost(&mut self, base: &Arc<image::DynamicImage>, took: Duration) {
        self.full_cost = Some((Arc::downgrade(base), took.as_secs_f32() * 1000.0));
    }

    pub(crate) fn dispatching(
        &mut self,
        base: &Arc<image::DynamicImage>,
        edge: u32,
        recipe: &EditRecipe,
    ) -> Option<Arc<image::DynamicImage>> {
        self.inflight = true;
        self.drafted = Some((Arc::downgrade(base), recipe.clone()));
        self.reduced.as_ref().filter(|(of, at, _)| *at == edge && names(of, base)).map(|(_, _, pixels)| pixels.clone())
    }

    fn drafted_is(&self, base: &Arc<image::DynamicImage>, recipe: &EditRecipe) -> bool {
        self.drafted.as_ref().is_some_and(|(of, r)| names(of, base) && r == recipe)
    }

    pub(crate) fn shows_full_of(&self, base: &Arc<image::DynamicImage>, recipe: &EditRecipe) -> bool {
        self.on_canvas.as_ref().is_some_and(|(of, r, full)| *full && names(of, base) && r == recipe)
    }

    pub(crate) fn frame_shown(
        &mut self,
        base: &Arc<image::DynamicImage>,
        recipe: EditRecipe,
        tag: &FrameTag,
        stands_for: Option<Vec2>,
    ) {
        self.shown_seq = self.shown_seq.max(tag.seq);
        self.on_canvas = Some((Arc::downgrade(base), recipe, stands_for.is_none()));
        self.stands_for = stands_for;
    }
}

impl Editor {
    pub(crate) fn preview_card(&self) -> Option<(PathBuf, usize, String)> {
        let path = self.photo().src_path.clone()?;
        let id = self.active_variant().map(|v| v.id.clone()).unwrap_or_default();
        Some((path, self.active(), id))
    }

    pub(crate) fn frame_tag(&mut self) -> FrameTag {
        self.scheduler_mut().draft.seq += 1;
        FrameTag { card: self.preview_card(), seq: self.scheduler().draft.seq }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_cost_and_reuse_belong_to_one_base() {
        for (long, cost, want) in [
            (4096, 120.0, None),
            (4096, 480.0, Some(2048)),
            (2048, 2000.0, Some(1024)),
            (1280, 2000.0, None),
        ] {
            assert_eq!(draft_edge(long, cost), want, "{long} px, {cost} ms");
        }
        let now = Instant::now();
        let base = Arc::new(image::DynamicImage::new_rgb8(2048, 32));
        let other = Arc::new((*base).clone());
        let recipe = EditRecipe::default();
        let mut draft = Draft::default();
        assert_eq!(draft.plan(&base, &recipe, now, false), DevelopPlan::Full);
        draft.note_full_cost(&base, Duration::from_secs(2));
        assert_eq!(draft.plan(&base, &recipe, now, false), DevelopPlan::Draft(1024));
        let cut = Arc::new(image::DynamicImage::new_rgb8(1024, 16));
        draft.reduced = Some((Arc::downgrade(&base), 1024, cut.clone()));
        assert!(Arc::ptr_eq(&draft.dispatching(&base, 1024, &recipe).unwrap(), &cut));
        assert!(draft.dispatching(&base, 1280, &recipe).is_none());
        assert!(draft.dispatching(&other, 1024, &recipe).is_none());
        assert_eq!(draft.plan(&other, &recipe, now, true), DevelopPlan::Full);
        drop(base);
        draft.plan(&other, &recipe, now, false);
        assert!(draft.reduced.is_none());
    }

    #[test]
    fn a_held_pointer_delays_the_full_frame_and_a_failed_draft_can_settle() {
        let mut draft = Draft::default();
        let base = Arc::new(image::DynamicImage::new_rgb8(2048, 32));
        let recipe = EditRecipe::default();
        let start = Instant::now();
        let later = start + Duration::from_secs(3);
        draft.note_full_cost(&base, Duration::from_secs(2));
        assert_eq!(draft.plan(&base, &recipe, start, true), DevelopPlan::Draft(1024));
        draft.dispatching(&base, 1024, &recipe);
        assert_eq!(draft.plan(&base, &recipe, later, false), DevelopPlan::Wait(None));
        draft.inflight = false;
        assert_eq!(draft.plan(&base, &recipe, later, true), DevelopPlan::Wait(None));
        assert_eq!(draft.plan(&base, &recipe, later, false), DevelopPlan::Full);
        assert_eq!(settle_time(Some(2000.0)), Duration::from_millis(400));
        assert_eq!(settle_time(None), DRAFT_SETTLE);
    }
}
