//! The single-photo harness runs a bounded plan against a private copy of
//! the live edit. Only an inspected result may leave the worker.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use image::{DynamicImage, RgbImage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{EditRecipe, ProcessCommand};
use crate::advisor::{self, Decision, catalogue};
use crate::recipe::{
    Crop, CurvePoint, HSL_BANDS, LR_COMPANION_DEFAULTS, LocalAdjustment, MaskGeometry, RangeMask,
};

#[derive(Serialize)]
struct Colour {
    rgb: [f32; 3],
    hue_deg: Option<f32>,
    saturation_pct: f32,
    nearest_band: Option<&'static str>,
}

#[derive(Serialize)]
struct Reading {
    #[serde(flatten)]
    colour: Colour,
    neutral_wb: Option<Settings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    since_last: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vs_reference: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<Value>,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Report {
    Open {
        request: String,
        task: Value,
        before: String,
        reference: Option<String>,
        edit_schema: Value,
        review_schema: Value,
        max_calls: u8,
    },
    Reference {
        image: Option<String>,
        settings: Option<Value>,
    },
    Sample {
        readings: Vec<Reading>,
    },
    Invalid {
        reason: String,
        exhausted: bool,
    },
    Preview {
        evidence: Value,
        after: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        aligned: Option<String>,
    },
    Revise {
        critique: String,
        hint: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Failure {
        reason: Refusal,
    },
    Reply {
        text: String,
    },
    Action {
        operation: PhotoAction,
        #[serde(default)]
        reply: String,
    },
    Reference {
        source: ReferenceRequest,
    },
    Sample {
        points: Vec<(f32, f32)>,
        #[serde(default)]
        inspect: Vec<usize>,
        #[serde(default)]
        native: Vec<usize>,
    },
    Invalid,
    Unreviewed,
    Revisit {
        turn: usize,
    },
    Restore {
        turn: usize,
        #[serde(default)]
        before: bool,
    },
    Preview {
        plan: String,
        goal: Option<String>,
    },
    Verify {
        judgement: String,
        #[serde(default)]
        final_check: bool,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReferenceRequest {
    Original,
    BeforeLast,
    Layer {
        id: usize,
    },
    Version {
        turn: usize,
        #[serde(default)]
        before: bool,
    },
    Previous,
    Approved,
    First,
    Yesterday,
    Photo {
        name: String,
    },
    Preset {
        name: String,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Recipients {
    Previous,
    Selection,
    Others,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhotoAction {
    Remember,
    Manual,
    SavePreset {
        name: String,
        #[serde(default)]
        global_only: bool,
    },
    Halve,
    Undo {
        count: usize,
    },
    Redo {
        count: usize,
    },
    Series {
        targets: Recipients,
        use_current: bool,
        reference: Option<ReferenceRequest>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Loading,
    Replanning,
    Locating,
    Checking,
    Reviewing,
}

#[derive(Debug, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    #[error("pi dialogue bridge failed")]
    Bridge,
    #[error("could not reach the model")]
    Connection,
    #[error("model service returned HTTP {0}")]
    Service(u16),
    #[error("incomplete model response")]
    Incomplete,
    #[error("dialogue timed out")]
    Timeout,
    #[error("local vision model unavailable")]
    Local,
    #[error("configure an analysis key or a valid local model port")]
    NoModel,
    #[error("the requested reference is unavailable")]
    Reference,
    #[error("the requested area could not be resolved")]
    Area,
    #[error("no applicable adjustment")]
    Unchanged,
    #[error("invalid photo tool arguments")]
    Unsupported,
    #[error("the result did not pass review")]
    Review,
    #[error("unknown or ambiguous preset")]
    Preset,
}

fn configure(cmd: &mut ProcessCommand) -> Result<()> {
    if let Some(port) = std::env::var_os("AUTOSHADE_DIALOGUE_PORT") {
        ensure!(port.to_str().and_then(|s| s.parse::<u16>().ok()).is_some_and(|p| p > 0), Refusal::NoModel);
        cmd.env_remove("DEEPSEEK_API_KEY").env_remove("OPENAI_API_KEY");
    } else if !std::env::var("DEEPSEEK_API_KEY").is_ok_and(|s| !s.trim().is_empty()) {
        let cfg = crate::config::Config::load();
        let key = cfg.analysis_api_key.as_deref().filter(|k| !k.trim().is_empty());
        ensure!(
            cfg.analysis_base_url.trim_end_matches('/') == crate::config::DEEPSEEK_BASE && key.is_some(),
            Refusal::NoModel
        );
        cmd.env("DEEPSEEK_API_KEY", key.unwrap());
    }
    Ok(())
}

type Dials = BTreeMap<String, f32>;
type Settings = BTreeMap<String, Value>;
type Band = (f32, f32);

const REGIONS: &[&str] = &["sky", "subject", "background", "face", "eyes"];

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Gradient {
    Linear { zero_x: f32, zero_y: f32, full_x: f32, full_y: f32 },
    Radial { left: f32, top: f32, right: f32, bottom: f32, feather: f32 },
}

impl Gradient {
    // The model points into the displayed photo. Like the canvas handles,
    // masks live in the original plate, before lens correction and rotation.
    fn geometry(&self, req: &Request<'_>, target: &str, existing: Option<&MaskGeometry>) -> Result<MaskGeometry> {
        let point = |x, y| req.original(target, x, y);
        match *self {
            Self::Linear { zero_x, zero_y, full_x, full_y } if target == "linear" => {
                let (zero_x, zero_y) = point(zero_x, zero_y)?;
                let (full_x, full_y) = point(full_x, full_y)?;
                ensure!((zero_x, zero_y) != (full_x, full_y), Refusal::Area);
                Ok(MaskGeometry::Linear { zero_x, zero_y, full_x, full_y })
            }
            Self::Radial { left, top, right, bottom, feather } if target == "radial" => {
                ensure!(left < right && top < bottom, Refusal::Area);
                checked(target, "feather", feather, (0., 1.))?;
                let mut rect = Crop { left: 1., top: 1., right: 0., bottom: 0. };
                for (x, y) in [(left, top), (right, bottom), (left, bottom), (right, top)] {
                    let (u, v) = point(x, y)?;
                    rect.left = rect.left.min(u);
                    rect.top = rect.top.min(v);
                    rect.right = rect.right.max(u);
                    rect.bottom = rect.bottom.max(v);
                }
                let Crop { left, top, right, bottom } = rect;
                ensure!(left < right && top < bottom, Refusal::Area);
                let (roundness, flipped, angle, midpoint, mask_version) = match existing {
                    Some(&MaskGeometry::Radial { roundness, flipped, angle, midpoint, mask_version, .. }) => {
                        (roundness, flipped, angle, midpoint, mask_version)
                    }
                    _ => (0., false, 0., 50., 2),
                };
                Ok(MaskGeometry::Radial {
                    left,
                    top,
                    right,
                    bottom,
                    feather,
                    roundness,
                    flipped,
                    angle,
                    midpoint,
                    mask_version,
                })
            }
            _ => bail!(Refusal::Area),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Change {
    target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    area: Option<Gradient>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    invert: bool,
    add: Dials,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    set: Settings,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    limited: Dials,
    #[serde(skip)]
    index: Option<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Spot {
    x: f32,
    y: f32,
    radius: f32,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Point {
    x: f32,
    y: f32,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelCrop {
    width: u32,
    height: u32,
    point: Option<Point>,
    place: Option<Point>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    Preset {
        name: String,
    },
    Frame {
        aspect: Option<String>,
        straighten_deg: Option<f32>,
        crop: Option<Crop>,
        crop_pixels: Option<PixelCrop>,
        #[serde(default)]
        uncrop: bool,
    },
    CenterOn {
        x: f32,
        y: f32,
        place: Option<Point>,
    },
    NeutralPoint {
        x: f32,
        y: f32,
    },
    Set {
        values: Settings,
    },
    Layer {
        id: usize,
        values: Settings,
    },
    Heal(Spot),
    Adjust(Change),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    steps: Vec<Step>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Checks {
    pub plans: u8,
    pub reviews: u8,
    pub score: Option<f32>,
}

/// An annotation on the editor's existing undo step. No image or path data.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Turn {
    #[serde(skip)]
    pub token: String,
    #[serde(skip)]
    visual_goal: Option<String>,
    #[serde(skip)]
    pub reply: String,
    pub request: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored: Option<(usize, bool)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crop: Option<Crop>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub straighten_deg: Option<f32>,
    changes: Vec<Change>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    heal_spots: Vec<Spot>,
    #[serde(skip)]
    neutral_point: Option<(f32, f32)>,
    #[serde(skip)]
    samples: Option<Value>,
    #[serde(skip)]
    pub checks: Checks,
    #[serde(skip)]
    raw_source: bool,
    #[serde(skip)]
    reduced: bool,
}

impl Turn {
    // These fields belong to the exact editor revision, never to a model's
    // tool arguments. Restoring them requires a match on the full live look.
    pub fn receipt(&self) -> Value {
        let mut data = json!(self);
        data["visual_goal"] = json!(self.visual_goal);
        if let Some(points) = &self.samples {
            data["samples"] = points.clone();
        }
        data["checks"] = json!({
            "plans": self.checks.plans, "reviews": self.checks.reviews, "score": self.checks.score,
        });
        data["indices"] = json!(self.changes.iter().map(|c| c.index).collect::<Vec<_>>());
        data["raw_source"] = json!(self.raw_source);
        data["reduced"] = json!(self.reduced);
        data
    }

    pub(super) fn from_receipt(data: &Value, token: &str) -> Option<Self> {
        let mut turn: Self = serde_json::from_value(data.clone()).ok()?;
        let indices: Vec<Option<usize>> = serde_json::from_value(data.get("indices")?.clone()).ok()?;
        if indices.len() != turn.changes.len() {
            return None;
        }
        for (change, index) in turn.changes.iter_mut().zip(indices) {
            if (change.target == "global") != index.is_none() {
                return None;
            }
            change.index = index;
        }
        turn.raw_source = data["raw_source"].as_bool()?;
        turn.reduced = data["reduced"].as_bool()?;
        turn.token = token.to_owned();
        turn.visual_goal = data["visual_goal"].as_str().map(str::to_owned);
        Some(turn)
    }

    pub fn repair_count(&self) -> usize {
        self.heal_spots.len()
    }

    pub fn only_target(&self, target: &str) -> bool {
        self.preset.is_none()
            && self.heal_spots.is_empty()
            && (target == "global"
                || (self.aspect.is_none() && self.crop.is_none() && self.straighten_deg.is_none()))
            && !self.changes.is_empty()
            && self.changes.iter().all(|change| change.target == target && !change.invert)
    }

    pub fn adjustments(&self) -> impl Iterator<Item = (&str, &str, f32)> {
        self.changes
            .iter()
            .flat_map(|change| change.add.iter().map(|(k, v)| (change.target.as_str(), k.as_str(), *v)))
    }

    pub fn settings(&self) -> impl Iterator<Item = (&str, &str, &Value)> {
        self.changes
            .iter()
            .flat_map(|change| change.set.iter().map(|(k, v)| (change.target.as_str(), k.as_str(), v)))
    }

    pub fn inverted(&self, target: &str) -> bool {
        self.changes.iter().any(|c| c.target == target && c.invert)
    }

    pub fn can_halve(&self) -> bool {
        self.settings().next().is_none() && self.adjustments().next().is_some()
    }

    // One mask per region. A control cannot be both an increment and a destination.
    fn group(&mut self, change: Change) -> Result<()> {
        ensure!(change.limited.is_empty(), Refusal::Unsupported);
        ensure!(!change.add.is_empty() || !change.set.is_empty(), Refusal::Unsupported);
        let target = &change.target;
        let group = self.changes.iter_mut().find(|g| {
            g.target == *target
                && g.area == change.area
                && (change.area.is_none()
                    || (g.invert == change.invert && g.set.get("range") == change.set.get("range")))
        });
        for key in change.add.keys().chain(change.set.keys()) {
            if (change.add.contains_key(key) && change.set.contains_key(key))
                || group.as_ref().is_some_and(|g| g.add.contains_key(key) || g.set.contains_key(key))
            {
                return Err(invalid(target, key, "specified more than once"));
            }
        }
        if let Some(group) = group {
            ensure!(group.area.is_none() && change.area.is_none() && group.invert == change.invert, Refusal::Area);
            group.add.extend(change.add);
            group.set.extend(change.set);
        } else {
            self.changes.push(change);
        }
        Ok(())
    }
}

fn invalid(target: &str, key: &str, reason: &str) -> anyhow::Error {
    anyhow::Error::new(Refusal::Unsupported).context(format!("{target}.{key}: {reason}"))
}

fn dial<'a>(r: &'a mut EditRecipe, index: Option<usize>, key: &str) -> Result<&'a mut f32> {
    macro_rules! common {
        ($item:ident, $($name:ident),+) => {
            match key {
                $(stringify!($name) => return Ok(&mut $item.$name),)+
                _ => {}
            }
        }
    }
    if let Some(i) = index {
        let m = r.masks.get_mut(i).context("local adjustment no longer present")?;
        common!(
            m,
            exposure_ev,
            contrast,
            highlights,
            shadows,
            whites,
            blacks,
            saturation,
            clarity,
            texture,
            dehaze,
            tint,
            sharpness,
            hue,
            toning_hue,
            toning_amount,
            noise_reduction
        );
        if key == "warmth" {
            return Ok(&mut m.temperature);
        }
    } else {
        common!(
            r,
            exposure_ev,
            contrast,
            highlights,
            shadows,
            whites,
            blacks,
            saturation,
            clarity,
            texture,
            dehaze,
            tint,
            vibrance,
            grain,
            noise_reduction,
            post_crop_vignette,
            post_crop_vignette_round,
            post_crop_vignette_hl,
            lens_vignette,
            lens_vignette_mid,
            lens_distortion,
            cal_shadow_tint,
            cal_red_hue,
            cal_red_sat,
            cal_green_hue,
            cal_green_sat,
            cal_blue_hue,
            cal_blue_sat
        );
        if let Some((axis, band)) = key.split_once('_')
            && let Some(i) = HSL_BANDS.iter().position(|b| b.eq_ignore_ascii_case(band))
        {
            if axis == "gray" {
                return r.gray_mixer_mut(i).ok_or_else(|| Refusal::Unsupported.into());
            }
            if let Some(a) = catalogue::HSL_AXES.iter().position(|(name, _)| *name == axis) {
                return catalogue::hsl_value_mut(&mut r.hsl, a, i).ok_or_else(|| Refusal::Unsupported.into());
            }
        }
    }
    bail!(Refusal::Unsupported)
}

fn companion(key: &str) -> bool {
    LR_COMPANION_DEFAULTS.iter().any(|(k, _)| *k == key)
}

fn value(r: &mut EditRecipe, index: Option<usize>, key: &str, raw_source: bool) -> Result<f32> {
    match (index, key) {
        (None, "warmth") => Ok(r.warmth()),
        (None, "sharpening") => Ok(r.capture_sharpening(raw_source)),
        (None, _) if companion(key) => Ok(r.resolved(key)),
        _ => Ok(*dial(r, index, key)?),
    }
}

fn write_value(r: &mut EditRecipe, index: Option<usize>, key: &str, value: f32) -> Result<()> {
    match (index, key) {
        (None, "warmth") => r.temperature_k = Some(r.kelvin_at_warmth(value)),
        (None, _) if companion(key) => r.set_resolved(key, value),
        _ => *dial(r, index, key)? = value,
    }
    Ok(())
}

fn curve<'a>(r: &'a mut EditRecipe, index: Option<usize>, key: &str) -> Option<&'a mut Vec<CurvePoint>> {
    Some(if let Some(index) = index {
        let m = r.masks.get_mut(index)?;
        match key {
            "main_curve" => &mut m.main_curve,
            "red_curve" => &mut m.red_curve,
            "green_curve" => &mut m.green_curve,
            "blue_curve" => &mut m.blue_curve,
            _ => return None,
        }
    } else {
        match key {
            "tone_curve" => &mut r.tone_curve,
            "red_curve" => &mut r.red_curve,
            "green_curve" => &mut r.green_curve,
            "blue_curve" => &mut r.blue_curve,
            _ => return None,
        }
    })
}

#[derive(Clone, Copy)]
enum Field {
    Slider(Band),
    Curve,
    Grade,
    Range,
    Grayscale,
    VignetteStyle(Band),
}

// The full recipe includes paths, geometry, camera measurements and controls
// without a patch writer. Publish only the intersection with the live editor.
fn fields(local: bool) -> &'static BTreeMap<String, Field> {
    use std::sync::LazyLock;
    static GLOBAL: LazyLock<BTreeMap<String, Field>> = LazyLock::new(|| collect_fields(false));
    static LOCAL: LazyLock<BTreeMap<String, Field>> = LazyLock::new(|| collect_fields(true));
    if local { &LOCAL } else { &GLOBAL }
}

fn collect_fields(local: bool) -> BTreeMap<String, Field> {
    use catalogue::Shape;
    let mut probe = EditRecipe::default();
    let index = local.then(|| {
        probe.masks.push(LocalAdjustment::default());
        0
    });
    let rows: &[catalogue::Control] = if local { &catalogue::LOCAL_CONTROLS } else { &catalogue::RECIPE_CONTROLS };
    let mut out = BTreeMap::new();
    for c in rows.iter().filter(|c| !c.engine_only) {
        let name = match c.name {
            "temperature" | "temperature_k" => "warmth",
            name => name,
        };
        let field = match c.shape {
            Shape::Hsl if !local => {
                for band in catalogue::hsl_expansion() {
                    let key = band.metric.trim_start_matches("hsl.").replace('.', "_");
                    if dial(&mut probe, None, &key).is_ok() {
                        out.insert(key, Field::Slider((-100., 100.)));
                    }
                }
                continue;
            }
            Shape::Curve if curve(&mut probe, index, name).is_some() => Field::Curve,
            Shape::NullableRangeMask if local && name == "range" => Field::Range,
            Shape::ColorGrade if !local && name == "color_grade" => Field::Grade,
            Shape::NullableBool if !local && name == "convert_to_grayscale" => Field::Grayscale,
            _ if !local && name == "post_crop_vignette_style" => Field::VignetteStyle(c.range.unwrap()),
            _ if c.shape.is_scalar() && value(&mut probe, index, name, false).is_ok() => {
                Field::Slider(if c.name == "temperature_k" { (-100., 100.) } else { c.range.unwrap() })
            }
            _ => continue,
        };
        out.insert(name.to_owned(), field);
    }
    out
}

fn delta_band(key: &str, (lo, hi): Band, local: bool) -> Band {
    // Regions start with neutral sliders. Increments on an existing global
    // slider may go either way, even when the slider itself is nonnegative.
    let limit = if key == "exposure_ev" {
        3.
    } else if local {
        hi
    } else {
        100.
    };
    if local { (lo.max(-limit), hi.min(limit)) } else { (-limit, limit) }
}

fn number((lo, hi): Band) -> Value {
    json!({"type":"number", "minimum":lo, "maximum":hi})
}

fn warmth_range(base: &EditRecipe) -> Band {
    let mut wb = EditRecipe { as_shot_k: base.as_shot_k, ..Default::default() };
    let mut reachable = |value| {
        wb.temperature_k = Some(base.kelvin_at_warmth(value));
        wb.warmth()
    };
    (reachable(-100.), reachable(100.))
}

fn patch_schema(base: &EditRecipe, local: bool, relative: bool) -> Value {
    let mut names = Vec::new();
    let mut special = Settings::new();
    let common = (-100., 100.);
    for (key, field) in fields(local) {
        let schema = match *field {
            Field::Slider(range) => {
                let band = if relative {
                    delta_band(key, range, local)
                } else if !local && key == "warmth" {
                    warmth_range(base)
                } else {
                    range
                };
                (band != common).then(|| number(band))
            }
            Field::Curve if relative && !local => continue,
            Field::Curve => Some(json!({"$ref":"#/$defs/curve"})),
            Field::Range => Some(json!({"$ref":"#/$defs/range"})),
            _ if relative => continue,
            Field::Grade => {
                let components: Settings =
                    catalogue::COLOR_GRADE_FIELDS.iter().map(|f| (f.field().into(), number(f.range))).collect();
                Some(
                    json!({"type":"object", "minProperties":1,"properties":components,"additionalProperties":false}),
                )
            }
            Field::Grayscale => Some(json!({"type":"boolean"})),
            // pi truncates fractional "integer" inputs before checking bounds.
            Field::VignetteStyle((lo, hi)) => {
                Some(json!({"type":"number","multipleOf":1,"minimum":lo,"maximum":hi}))
            }
        };
        names.push(key);
        if let Some(schema) = schema {
            special.insert(key.clone(), schema);
        }
    }
    json!({"type":"object", "minProperties":1, "propertyNames":{"enum":names},
        "properties":special, "additionalProperties":number(common)})
}

fn gradient_kind(mask: &MaskGeometry) -> Option<&'static str> {
    match mask {
        MaskGeometry::Linear { .. } => Some("linear"),
        MaskGeometry::Radial { .. } => Some("radial"),
        _ => None,
    }
}

const GRADIENTS: [(&str, &[&str]); 2] = [
    ("linear", &["zero_x", "zero_y", "full_x", "full_y"]),
    ("radial", &["left", "top", "right", "bottom", "feather"]),
];

fn gradient_schema(edges: &[&str], mut patch: Value) -> Value {
    for &edge in edges {
        patch[edge] = number((0., 1.));
    }
    let required: Vec<_> = patch.as_object().unwrap().keys().collect();
    json!({"type":"object","additionalProperties":false,"properties":patch,"required":required})
}

fn point_schema(description: &str) -> Value {
    json!({"type":"object","required":["x","y"],"additionalProperties":false,
        "properties":{"x":number((0.,1.)),"y":number((0.,1.))},"description":description})
}

// A plan is executed and checked as one unit. Each independent layer
// needs another render to measure its actual contribution.
const MAX_STEPS: usize = 8;
// Same radius range as retouch::detect_spots, in fractions of the visible short edge.
const SPOT_RADIUS: Band = (0.003, 0.08);

fn edit_schema(req: &Request<'_>) -> Value {
    let mut properties = Settings::new();
    let mut defs = json!({"curve":catalogue::Shape::Curve.schema().unwrap()});
    defs["curve"]["description"] =
        json!("Replace just this curve. Increasing input, 2 or more points, [] resets.");
    if req.target.is_none() {
        properties.insert("heal_spots".into(), json!({
            "type":"array","minItems":1,"maxItems":MAX_STEPS,
            "description":format!("Use texture near (x,y) in image 1. Radius includes the feathered edge. Cover the entire mark with the inner {:.0}% of this radius, measured as a fraction of the shorter visible side.",
                100. * (1.-crate::retouch::HealSpot::default().feather)),
            "items":{"type":"object","additionalProperties":false,"required":["x","y","radius"],
                "properties":{"x":number((0.,1.)),"y":number((0.,1.)),"radius":number(SPOT_RADIUS)}}
        }));
        properties.insert(
            "preset".into(),
            json!({"type":"string","minLength":1,"description":"Exact name to apply first."}),
        );
    }
    if req.target.is_none_or(|t| t == "global") {
        let mut crop = catalogue::Shape::NullableCrop.schema().unwrap();
        crop["type"] = json!("object");
        for edge in crop["properties"].as_object_mut().unwrap().values_mut() {
            *edge = number((0., 1.));
        }
        if req.current.crop.is_some() {
            let mut pan = point_schema(
                "Keep the crop size. Give the feature's current x,y in image 1 and its destination in place. Omit place to centre it. Equal source and destination on one axis keeps that axis fixed. Do not combine with other framing controls.",
            );
            pan["properties"]["place"] = point_schema("Desired position in the new frame, 0..1.");
            properties.insert("center_on".into(), pan);
            crop["description"] = json!(
                "Trim within image 1. To replace the crop using full-photo coordinates, also pass uncrop:true. For a pan at constant size use center_on."
            );
            properties.insert("uncrop".into(), json!({"type":"boolean",
                "description":"Return to the full frame before applying an optional crop or aspect. Keeps all other edits."}));
        }
        if let Some((width, height)) = req.uncropped_size(req.current) {
            let edge = |n: u32| json!({"type":"number","multipleOf":1,"minimum":n.div_ceil(20),"maximum":n});
            properties.insert("crop_pixels".into(), json!({
                "type":"object","additionalProperties":false,"required":["width","height"],
                "description":"Exact unscaled pixel dimensions on the full photo. Keep point from image 1 at place in the new frame, stopping at the edges. Both positions default to the centre. Use alone for framing.",
                "properties":{
                    "width":edge(width),"height":edge(height),
                    "point":point_schema("Position in image 1, 0..1."),
                    "place":point_schema("Desired position in the resulting crop, 0..1.")
                }
            }));
        }
        properties.insert("crop".into(), crop);
        properties.insert("aspect".into(), json!({"type":"string","pattern":"^[0-9]+:[0-9]+$"}));
        properties.insert(
            "straighten_deg".into(),
            number(catalogue::global_control("straighten_deg").unwrap().range.unwrap()),
        );
        properties.insert("set_global_to".into(), patch_schema(req.current, false, false));
        properties.insert("add_global".into(), patch_schema(req.current, false, true));
        properties.insert("neutral_point".into(), point_schema(
            "Apply the editor's global white balance eyedropper at (x,y) in image 1, then remeasure. Use for a known neutral surface. Do not combine with a preset or other global WB values."
        ));
    }
    if req.target.is_none() && !req.current.masks.is_empty() {
        let layer = &mut defs["layer"];
        *layer = patch_schema(req.current, true, false);
        layer["propertyNames"]["enum"].as_array_mut().unwrap().push(json!("enabled"));
        layer["properties"]["enabled"] = json!({"type":"boolean",
            "description":"Switch just this mask on or off. Keep all its adjustments for later."});
        let shapes: Vec<_> = GRADIENTS
            .into_iter()
            .filter(|(kind, _)| req.current.masks.iter().any(|m| gradient_kind(&m.mask) == Some(*kind)))
            .map(|(kind, edges)| gradient_schema(edges, json!({"kind":{"type":"string","enum":[kind]}})))
            .collect();
        if !shapes.is_empty() {
            layer["propertyNames"]["enum"].as_array_mut().unwrap().push(json!("geometry"));
            layer["properties"]["geometry"] = json!({"anyOf":shapes,
                "description":"Reposition this existing gradient in image 1. Keep its kind, other settings and layer order."});
        }
        properties.insert(
            "set_layers".into(),
            json!({
                "type":"array", "minItems":1, "maxItems":MAX_STEPS.min(req.current.masks.len()),
                "items":{"type":"object","additionalProperties":false,"required":["id","values"],
                    "properties":{"id":{"type":"number","multipleOf":1,"minimum":1,"maximum":req.current.masks.len()},
                        "values":{"$ref":"#/$defs/layer"}}}
            }),
        );
    }
    if req.current.masks.len() < crate::recipe::MAX_MASKS {
        for &area in REGIONS.iter().filter(|&&area| req.target.is_none_or(|t| t == area)) {
            properties.insert(area.into(), json!({"$ref":"#/$defs/region"}));
        }
        if req.target.is_none() {
            for (kind, edges) in GRADIENTS {
                defs[kind] = gradient_schema(edges, json!({"adjust":{"$ref":"#/$defs/region"}}));
                let one = json!({"$ref":format!("#/$defs/{kind}")});
                let limit = (crate::recipe::MAX_MASKS - req.current.masks.len()).min(MAX_STEPS);
                // pi reports the first equally deep anyOf failure. Put the
                // array first so an overlong list reports its actual limit.
                properties.insert(
                    kind.into(),
                    json!({"anyOf":[{"type":"array","items":one,"minItems":1,"maxItems":limit},one]}),
                );
            }
        }
        if req.target != Some("global") {
            let region = &mut defs["region"];
            *region = patch_schema(req.current, true, true);
            if req.target.is_none() {
                region["propertyNames"]["enum"].as_array_mut().unwrap().push(json!("invert"));
                region["properties"]["invert"] =
                    json!({"type":"boolean","description":"Affect the outside of this new mask."});
            }
        }
    }
    if !defs["region"].is_null() || !defs["layer"].is_null() {
        defs["range"] = catalogue::Shape::NullableRangeMask.schema().unwrap();
        for item in defs["range"]["anyOf"].as_array_mut().unwrap() {
            if let Some(fields) = item["properties"].as_object_mut() {
                for schema in fields.values_mut().filter(|s| s["type"] == "number") {
                    *schema = number((0., 1.));
                }
            }
        }
    }
    json!({"properties":properties, "$defs":defs})
}

fn checked(target: &str, key: &str, n: f32, (lo, hi): Band) -> Result<f32> {
    if !(lo..=hi).contains(&n) {
        return Err(invalid(target, key, &format!("expected a number in {lo}..{hi}")));
    }
    Ok(n)
}

fn apply_setting(r: &mut EditRecipe, change: &Change, key: &str, v: Value) -> Result<Option<Value>> {
    let target = change.target.as_str();
    let local = change.index.is_some();
    let bad = |reason: &str| invalid(target, key, reason);
    match fields(local).get(key) {
        Some(Field::Curve) => {
            let points: Vec<CurvePoint> = serde_json::from_value(v)
                .map_err(|_| bad("expected an array of {input, output} integers in 0..255"))?;
            if points.len() == 1 || !points.windows(2).all(|w| w[0].input < w[1].input) {
                return Err(bad("use at least two strictly increasing inputs, or [] to reset"));
            }
            let slot = curve(r, change.index, key).ok_or_else(|| bad("curve unavailable"))?;
            if *slot == points {
                return Ok(None);
            }
            *slot = points;
            Ok(Some(json!(slot)))
        }
        Some(Field::Range) => {
            let range: Option<RangeMask> =
                serde_json::from_value(v).map_err(|_| bad("expected a luminance or colour range, or null"))?;
            match range {
                Some(RangeMask::Luminance { lo_outer, lo, hi, hi_outer }) => {
                    if !(0. <= lo_outer && lo_outer <= lo && lo <= hi && hi <= hi_outer && hi_outer <= 1.) {
                        return Err(bad("expected 0 <= lo_outer <= lo <= hi <= hi_outer <= 1"));
                    }
                }
                Some(RangeMask::Color { r, g, b, amount, px, py }) => {
                    for n in [r, g, b, amount, px, py] {
                        checked(target, key, n, (0., 1.))?;
                    }
                }
                None => {}
            }
            let slot = &mut r.masks[change.index.ok_or(Refusal::Area)?].range;
            let changed = *slot != range;
            *slot = range;
            Ok(changed.then(|| json!(range)))
        }
        Some(Field::Grade) => {
            let patch = v.as_object().filter(|p| !p.is_empty()).ok_or_else(|| bad("supply wheel fields"))?;
            let mut applied = Settings::new();
            for (component, value) in patch {
                let path = format!("{key}.{component}");
                let field = catalogue::COLOR_GRADE_FIELDS
                    .iter()
                    .find(|f| f.field() == component)
                    .ok_or_else(|| invalid(target, &path, "unknown wheel field"))?;
                let n = value.as_f64().ok_or_else(|| invalid(target, &path, "expected a number"))? as f32;
                let n = checked(target, &path, n, field.range)?;
                let n = if component.ends_with("_hue") { n.rem_euclid(360.) } else { n };
                let slot = catalogue::color_grade_value_mut(&mut r.color_grade, component).unwrap();
                if *slot != n {
                    *slot = n;
                    applied.insert(component.clone(), json!(n));
                }
            }
            Ok((!applied.is_empty()).then(|| json!(applied)))
        }
        Some(Field::Grayscale) => {
            let flag = v.as_bool().ok_or_else(|| bad("expected a boolean"))?;
            let changed = r.convert_to_grayscale != flag;
            r.convert_to_grayscale = flag;
            Ok(changed.then_some(v))
        }
        Some(Field::VignetteStyle(range)) => {
            let style = v.as_i64().ok_or_else(|| bad("expected a style index"))? as f32;
            checked(target, key, style, *range)?;
            let changed = r.resolved(key) != style;
            if changed {
                r.set_resolved(key, style);
            }
            Ok(changed.then_some(v))
        }
        _ => Err(bad("not settable on this target")),
    }
}

fn prepare(base: &EditRecipe, changes: &mut [Change], req: &Request<'_>) -> Result<EditRecipe> {
    let (locked_target, keep_skin, raw_source) = (req.target, req.keep_skin, req.raw_source);
    ensure!(!changes.is_empty(), Refusal::Unchanged);
    let mut next = base.clone();
    let mut masks = json!({"masks":[]});
    for change in &mut *changes {
        let target = change.target.as_str();
        ensure!(locked_target.is_none_or(|t| t == target), Refusal::Area);
        if change.invert {
            ensure!(locked_target.is_none() && target != "global" && change.index.is_none(), Refusal::Area);
        }
        if let Some(index) = change.index {
            ensure!(locked_target.is_none() && index < base.masks.len(), Refusal::Area);
            ensure!(target == format!("layer {}", index + 1), Refusal::Area);
        } else if target != "global" {
            let pending = masks["masks"].as_array_mut().unwrap();
            let index = base.masks.len() + pending.len();
            if index >= crate::recipe::MAX_MASKS {
                return Err(invalid(target, "mask", "no space for another local adjustment"));
            }
            change.index = Some(index);
            if let Some(area) = &change.area {
                ensure!(req.target.is_none(), Refusal::Area);
                pending.push(json!({"mask":area.geometry(req, target, None)?}));
                // Give each distinct gradient its actual layer number, so
                // review, history and the next edit refer to the same mask.
                change.target = format!("{target} {}", index + 1);
            } else {
                ensure!(REGIONS.contains(&target), Refusal::Area);
                pending.push(json!({"mask":{"kind":"ai","what":target}}));
            }
        }
    }
    ensure!(advisor::expand_ai_mask_intents(&mut masks).is_empty(), "invalid area");
    let local: Vec<LocalAdjustment> = serde_json::from_value(masks["masks"].take())?;
    next.masks.extend(local);
    for change in changes {
        if let Some(index) = change.index
            && change.invert
        {
            // Some named areas already expand to an inverted mask.
            next.masks[index].inverted ^= true;
        }
        let local = change.index.is_some();
        // Repeating a global setting is harmless beside a crop or local edit.
        // A blocked increment or a local layer with no effect still needs correction.
        let absolute_only = !local && change.add.is_empty() && !change.set.is_empty();
        let controls = fields(local);
        let mut absolute = Dials::new();
        for (key, v) in std::mem::take(&mut change.set) {
            if key == "geometry" {
                let i = change.index.filter(|&i| i < base.masks.len()).ok_or(Refusal::Area)?;
                let mask = &mut next.masks[i].mask;
                let kind = gradient_kind(mask).ok_or(Refusal::Area)?;
                let region: Gradient = serde_json::from_value(v.clone()).map_err(|_| {
                    invalid(&change.target, &key, "expected the same gradient kind and all coordinates")
                })?;
                let moved = region.geometry(req, kind, Some(mask))?;
                if moved != *mask {
                    *mask = moved;
                    change.set.insert(key, v);
                }
            } else if key == "enabled" {
                let i = change.index.filter(|&i| i < base.masks.len()).ok_or(Refusal::Area)?;
                let enabled = v.as_bool().ok_or(Refusal::Unsupported)?;
                if next.masks[i].enabled != enabled {
                    next.masks[i].enabled = enabled;
                    change.set.insert(key, v);
                }
            } else if (!local || change.index.is_some_and(|i| i < base.masks.len()))
                && let Some(Field::Slider(range)) = controls.get(&key)
            {
                let n = v.as_f64().ok_or_else(|| invalid(&change.target, &key, "expected a number"))? as f32;
                let n = checked(&change.target, &key, n, *range)?;
                absolute.insert(key.clone(), n);
                change.add.insert(key, n);
            } else if let Some(applied) = apply_setting(&mut next, change, &key, v)? {
                change.set.insert(key, applied);
            }
        }
        let mut previous = Dials::new();
        for (key, &n) in &change.add {
            let Some(&Field::Slider(range)) = controls.get(key) else {
                return Err(invalid(&change.target, key, "not a slider for this target"));
            };
            let before = value(&mut next, change.index, key, raw_source)?;
            let desired = if absolute.contains_key(key) {
                n
            } else {
                before + checked(&change.target, key, n, delta_band(key, range, local))?
            };
            let bounded = desired.clamp(range.0, range.1);
            if bounded != before {
                write_value(&mut next, change.index, key, bounded)?;
            }
            previous.insert(key.clone(), before);
        }
        if keep_skin && let Some(index) = change.index {
            let m = &mut next.masks[index];
            if crate::face::guards_skin(m.role) {
                crate::face::keep_skin_natural(m);
            }
        }
        // Store effective movement for undo history, review and repeated reductions.
        for (key, n) in &mut change.add {
            let actual = value(&mut next, change.index, key, raw_source)?;
            let delta = actual - previous[key];
            if let Some(goal) = absolute.get(key) {
                if (actual - goal).abs() >= 0.01 {
                    return Err(invalid(&change.target, key, &format!("unreachable value {goal}, got {actual}")));
                }
            } else if (delta - *n).abs() >= 0.01 {
                change.limited.insert(key.clone(), *n);
            }
            *n = delta;
        }
        change.add.retain(|_, v| *v != 0.);
        if !absolute_only && change.add.is_empty() && change.set.is_empty() {
            return Err(
                anyhow::Error::new(Refusal::Unchanged).context(format!("{}: no setting changed", change.target))
            );
        }
    }
    Ok(next)
}

/// Resolve only the new masks. Existing bitmaps, their paths and the order
/// of the stack are not model output and must not be re-segmented.
pub fn resolve(
    raw: &Path,
    source: &Path,
    frame: &DynamicImage,
    recipe: &mut EditRecipe,
    first: usize,
    cancel: &AtomicBool,
) -> Result<()> {
    let cfg = crate::config::Config::load();
    let mut additions = EditRecipe {
        quarter_turns: recipe.quarter_turns,
        masks: recipe.masks.split_off(first),
        ..Default::default()
    };
    let faces = crate::face::resolve_face_masks(&cfg, raw, source, &mut additions);
    ensure!(faces.dropped.is_empty(), Refusal::Area);
    ensure!(!cancel.load(Ordering::Relaxed), "cancelled");
    let segmentation = crate::segment::resolve_ai_masks_on(&cfg, raw, source, &mut additions, Some(frame));
    ensure!(segmentation.unresolved.is_empty(), Refusal::Area);
    recipe.masks.extend(additions.masks);
    Ok(())
}

#[derive(Debug)]
pub enum Outcome<T> {
    Reply(String, Option<Value>),
    Unapplied(String, Option<Value>),
    Unreviewed(Option<Value>),
    Action(PhotoAction, String),
    Edit(T),
}

pub enum CropGesture {
    Fit(f32),
    Pan(f32, f32),
}

pub enum ReferenceView {
    Frame(String),
    /// Displayed settings and, for a personal preset, the separate library entry.
    Recipe(Box<EditRecipe>, Option<Box<EditRecipe>>),
}

pub struct Request<'a> {
    pub reference: Option<ReferenceView>,
    pub versions: &'a [Value],
    pub conversation: &'a [Value],
    pub series: bool,
    pub selection_count: usize,
    pub previous_photo: bool,
    pub can_reduce: bool,
    pub before_last: Option<&'a EditRecipe>,
    pub undo_steps: usize,
    pub redo_steps: usize,
    pub resolve: &'a dyn Fn(&mut EditRecipe, usize) -> Result<()>,
    pub raw_source: bool,
    pub source_size: Option<(usize, usize)>,
    pub capture: Option<&'a crate::decode::CaptureSettings>,
    pub plate: &'a DynamicImage,
    pub develop: &'a dyn Fn(&EditRecipe) -> Result<DynamicImage>,
    pub base_corrected: bool,
    pub current: &'a EditRecipe,
    pub text: &'a str,
    pub history: &'a [&'a Turn],
    pub target: Option<&'a str>,
    pub keep_skin: bool,
    pub preset: &'a dyn Fn(&str) -> Result<EditRecipe>,
    pub matching_turns: &'a dyn Fn(&EditRecipe) -> Vec<usize>,
    pub read_reference: &'a dyn Fn(&ReferenceRequest) -> Result<ReferenceView>,
    pub fit_crop: &'a dyn Fn(&mut EditRecipe, CropGesture) -> Result<()>,
}

impl Request<'_> {
    fn uncropped_size(&self, recipe: &EditRecipe) -> Option<(u32, u32)> {
        // A constrained perspective warp can shrink the crop during rendering.
        // The preview and the source header alone cannot establish its size.
        if recipe.crop_constrain_to_warp {
            return None;
        }
        let (w, h) = self.source_size?;
        Some(if recipe.straighten_deg.abs() < 1e-3 {
            (w as u32, h as u32)
        } else {
            let (w, h) = crate::render::inscribed_dims(w as f32, h as f32, recipe.straighten_deg);
            ((w as u32).max(1), (h as u32).max(1))
        })
    }

    fn full_size(&self, recipe: &EditRecipe) -> Option<(u32, u32)> {
        let (w, h) = self.uncropped_size(recipe)?;
        let Some((x, y, cw, ch)) = recipe.crop.as_ref().and_then(|c| crate::render::crop_window(w, h, c)) else {
            return Some((w, h));
        };
        Some((cw.min(w.saturating_sub(x)), ch.min(h.saturating_sub(y))))
    }

    fn plate_size(&self) -> (f32, f32) {
        (self.plate.width() as f32, self.plate.height() as f32)
    }

    fn original(&self, target: &str, x: f32, y: f32) -> Result<(f32, f32)> {
        let r = self.current;
        let (x, y) = inside(r.crop, checked(target, "x", x, (0., 1.))?, checked(target, "y", y, (0., 1.))?);
        Ok(crate::render::view_to_original_norm(
            x,
            y,
            self.plate_size(),
            r.straighten_deg,
            &crate::render::geometry_profile(r),
            r.lens_distortion,
        ))
    }

    fn settings(&self, recipe: &EditRecipe) -> Value {
        let mut settings = controls(recipe, self.raw_source);
        if recipe.retouch.is_empty() {
            return settings;
        }
        let (w, h) = self.plate_size();
        let c = recipe.crop.unwrap_or(FULL_FRAME);
        let profile = crate::render::geometry_profile(recipe);
        let project = |x, y| {
            let (u, v) = crate::render::original_to_view_norm(
                x,
                y,
                (w, h),
                recipe.straighten_deg,
                &profile,
                recipe.lens_distortion,
            );
            ((u - c.left) / (c.right - c.left), (v - c.top) / (c.bottom - c.top))
        };
        let mut recent = Vec::new();
        for (index, r) in recipe.retouch.iter().enumerate().rev().take(MAX_STEPS) {
            if let crate::retouch::RetouchShape::Ellipse { cx, cy, size_x, size_y } = r.shape {
                let (x, y) = project(cx, cy);
                if (0.0..=1.).contains(&x) && (0.0..=1.).contains(&y) {
                    let (rx, ry) = project(cx + size_x.max(size_y), cy);
                    let (a, b) = crate::render::inscribed_dims(w, h, recipe.straighten_deg);
                    let (a, b) = (a * (c.right - c.left), b * (c.bottom - c.top));
                    let radius = ((rx - x) * a).hypot((ry - y) * b) / a.min(b);
                    recent.push(json!({"index":index+1, "x":x,"y":y,"approx_radius":radius, "feather":r.feather}));
                }
            }
        }
        if !recent.is_empty() {
            settings["recent_spots"] = json!(recent);
        }
        settings
    }

    fn repair(&self, spot: Spot) -> Result<crate::retouch::RetouchArea> {
        let (cx, cy) = self.original("heal", spot.x, spot.y)?;
        let radius = checked("heal", "radius", spot.radius, SPOT_RADIUS)?;
        // RetouchShape stores both radii in original-frame width units.
        // Transform a point on the rim with the same lens and crop as the centre.
        let (w, h) = self.plate_size();
        let c = self.current.crop.unwrap_or(FULL_FRAME);
        let dx = radius * (h * (c.bottom - c.top) / (w * (c.right - c.left))).min(1.);
        let edge = if spot.x > 0.5 { spot.x - dx } else { spot.x + dx };
        let (x, y) = self.original("heal", edge, spot.y)?;
        let size = (x - cx).hypot((y - cy) * h / w);
        ensure!(size.is_finite() && size > 0., Refusal::Area);
        Ok(crate::retouch::RetouchArea {
            shape: crate::retouch::RetouchShape::Ellipse { cx, cy, size_x: size, size_y: size },
            feather: crate::retouch::HealSpot::default().feather,
            ..Default::default()
        })
    }

    // The displayed colour comes from the developed preview. The neutral
    // solve uses the same underlying pixel as the manual eyedropper.
    fn neutral_wb(&self, x: f32, y: f32) -> Result<Option<Settings>> {
        let r = self.current;
        let (mut u, mut v) = self.original("sample", x, y)?;
        if self.base_corrected {
            (u, v) = crate::render::lens_ungeom_norm(
                u,
                v,
                self.plate_size(),
                &crate::render::geometry_profile(r),
                r.lens_distortion,
            );
        }
        Ok(crate::render::sample_5x5_mean(self.plate, u, v).filter(|px| px.iter().all(|&c| c > 0. && c < 1.)).map(
            |px| {
                let (k, tint) = crate::render::solve_wb_for(px, r);
                let wb = EditRecipe { as_shot_k: r.as_shot_k, temperature_k: Some(k), ..Default::default() };
                Settings::from([("warmth".into(), json!(wb.warmth())), ("tint".into(), json!(tint))])
            },
        ))
    }

    fn sample(
        &self,
        preview: &DynamicImage,
        x: f32,
        y: f32,
        inspect: bool,
        native: Option<&DynamicImage>,
    ) -> Result<Reading> {
        // Use the same 5x5 preview sample that the editor can track through a trial.
        let rgb = rgb_at(preview, x, y)?;
        let detail = if inspect || native.is_some() {
            let view = native.unwrap_or(preview);
            let (w, h) = (view.width(), view.height());
            let size = if native.is_some() { NATIVE_EDGE } else { w.min(h) / 5 };
            let (l, t, side, bounds) = sample_window(view, (x, y), size);
            let patch = view.crop_imm(l, t, side, side);
            let full = native.map(|_| (w, h)).or_else(|| self.full_size(self.current));
            let tones = inspect_tones(&patch, (l, t), (w, h), full);
            let image = if native.is_some() {
                native_image(patch.into_rgb8())?
            } else {
                encode(&patch.resize_exact(320, 320, image::imageops::FilterType::Triangle))?
            };
            Some(
                json!({"bounds":bounds, "image":image, "tones":tones,"native":native.is_some(),"full_size_px":full}),
            )
        } else {
            None
        };
        Ok(Reading {
            since_last: None,
            vs_reference: None,
            neutral_wb: self.neutral_wb(x, y)?,
            colour: mean_colour(rgb.map(u64::from), 1),
            detail,
        })
    }
}

fn rgb_at(img: &DynamicImage, x: f32, y: f32) -> Result<[u8; 3]> {
    let rgb = crate::render::sample_5x5_mean(img, x, y).ok_or(Refusal::Area)?;
    Ok(rgb.map(|c| (c * 255.).round() as u8))
}

fn aspect_ratio(label: &str) -> Result<f32> {
    let (w, h) = label.split_once(':').ok_or(Refusal::Unsupported)?;
    let positive = |s: &str| s.parse::<u16>().ok().filter(|v| *v > 0).ok_or(Refusal::Unsupported);
    let ratio = positive(w)? as f32 / positive(h)? as f32;
    ensure!((0.1..=10.).contains(&ratio), Refusal::Unsupported);
    Ok(ratio)
}

const FULL_FRAME: Crop = Crop { left: 0., top: 0., right: 1., bottom: 1. };

fn inside(current: Option<Crop>, x: f32, y: f32) -> (f32, f32) {
    let c = current.unwrap_or(FULL_FRAME);
    (c.left + (c.right - c.left) * x, c.top + (c.bottom - c.top) * y)
}

fn crop_visible(current: Option<Crop>, crop: Crop) -> Result<Crop> {
    for edge in [crop.left, crop.right, crop.top, crop.bottom] {
        checked("frame", "crop", edge, (0., 1.))?;
    }
    let (left, top) = inside(current, crop.left, crop.top);
    let (right, bottom) = inside(current, crop.right, crop.bottom);
    // Keep the crop reachable with the editor's drag handles.
    if right - left < 0.05 || bottom - top < 0.05 {
        return Err(invalid("frame", "crop", "need ordered edges and at least 5% of each original side"));
    }
    Ok(Crop { left, top, right, bottom })
}

impl Point {
    const CENTRE: Self = Self { x: 0.5, y: 0.5 };
    fn checked(self, tool: &str) -> Result<Self> {
        checked(tool, "x", self.x, (0., 1.))?;
        checked(tool, "y", self.y, (0., 1.))?;
        Ok(self)
    }
}

impl PixelCrop {
    fn frame(self, req: &Request<'_>) -> Result<Crop> {
        let (w, h) = req.uncropped_size(req.current).ok_or(Refusal::Area)?;
        let point = self.point.unwrap_or(Point::CENTRE).checked("crop_pixels")?;
        let place = self.place.unwrap_or(Point::CENTRE).checked("crop_pixels")?;
        let (x, y) = inside(req.current.crop, point.x, point.y);
        let axis = |size: u32, n: u32, point: f32, at: f32| -> Result<(f32, f32)> {
            if n == 0 || !(size.div_ceil(20)..=size).contains(&n) {
                return Err(invalid("frame", "crop_pixels", "each side must be 5% to 100% of its source"));
            }
            let start = (point * size as f32 - at * n as f32).round().clamp(0., (size - n) as f32);
            Ok((start / size as f32, (start + n as f32) / size as f32))
        };
        let (left, right) = axis(w, self.width, x, place.x)?;
        let (top, bottom) = axis(h, self.height, y, place.y)?;
        Ok(Crop { left, top, right, bottom })
    }
}

impl Plan {
    fn parse(text: &str) -> Result<Self> {
        let plan: Self = serde_json::from_str(advisor::strip_code_fence(text))
            .map_err(|e| invalid("plan", "steps", &e.to_string()))?;
        let spots = plan.steps.iter().filter(|s| matches!(s, Step::Heal(_))).count();
        if spots > MAX_STEPS || plan.steps.len() - spots > MAX_STEPS {
            return Err(invalid(
                "plan",
                "steps",
                &format!("at most {MAX_STEPS} spots and {MAX_STEPS} other adjustments"),
            ));
        }
        Ok(plan)
    }

    fn stage(self, req: &Request<'_>) -> Result<(EditRecipe, Turn, Option<EditRecipe>)> {
        ensure!(!self.steps.is_empty(), Refusal::Unchanged);
        let mut preset = None;
        let wide = req.target.is_none_or(|area| area == "global");
        let mut turn = Turn { request: req.text.into(), raw_source: req.raw_source, ..Default::default() };
        let mut next = req.current.clone();
        let mut framed = false;
        for (i, step) in self.steps.into_iter().enumerate() {
            if matches!(step, Step::Frame { .. } | Step::CenterOn { .. }) {
                ensure!(wide && !framed, Refusal::Unsupported);
                framed = true;
            }
            match step {
                Step::Preset { name } => {
                    ensure!(i == 0 && req.target.is_none(), Refusal::Unsupported);
                    next = (req.preset)(&name).context(Refusal::Preset)?;
                    preset = Some(next.clone());
                    turn.preset = Some(name);
                }
                Step::CenterOn { x, y, place } => {
                    ensure!(preset.is_none(), Refusal::Unsupported);
                    let c = next.crop.ok_or(Refusal::Area)?;
                    let at = place.unwrap_or(Point::CENTRE).checked("center_on")?;
                    let source = Point { x, y }.checked("center_on")?;
                    let dx = (source.x - at.x) * (c.right - c.left);
                    let dy = (source.y - at.y) * (c.bottom - c.top);
                    (req.fit_crop)(&mut next, CropGesture::Pan(dx, dy))?;
                    ensure!(next.crop != req.current.crop, Refusal::Unchanged);
                    turn.crop = next.crop;
                }
                Step::Frame { aspect, straighten_deg, crop, crop_pixels: Some(px), uncrop } => {
                    if preset.is_some() || crop.is_some() || straighten_deg.is_some() || uncrop {
                        return Err(invalid(
                            "frame",
                            "crop_pixels",
                            "use on its own, without a preset, crop, straighten or uncrop",
                        ));
                    }
                    if let Some(label) = aspect {
                        ensure!(aspect_ratio(&label)? == px.width as f32 / px.height as f32, Refusal::Area);
                        turn.aspect = Some(label);
                    }
                    next.crop = Some(px.frame(req)?);
                    ensure!(req.full_size(&next) == Some((px.width, px.height)), Refusal::Area);
                    turn.crop = next.crop;
                }
                Step::Frame { aspect, straighten_deg, crop, crop_pixels: None, uncrop } => {
                    ensure!(
                        aspect.is_some() || straighten_deg.is_some() || crop.is_some() || uncrop,
                        Refusal::Unsupported
                    );
                    if uncrop {
                        next.crop = None;
                    }
                    if let Some(rect) = crop {
                        next.crop = Some(crop_visible(next.crop, rect)?);
                    }
                    if let Some(angle) = straighten_deg.filter(|v| *v != next.straighten_deg) {
                        checked(
                            "frame",
                            "straighten_deg",
                            angle,
                            catalogue::global_control("straighten_deg").unwrap().range.unwrap(),
                        )?;
                        next.straighten_deg = angle;
                        turn.straighten_deg = Some(angle);
                    }
                    if let Some(label) = aspect {
                        let ratio = aspect_ratio(&label)
                            .context("frame.aspect: expected a positive width:height ratio in 0.1..10")?;
                        (req.fit_crop)(&mut next, CropGesture::Fit(ratio))?;
                        turn.aspect = Some(label);
                    }
                    if (crop.is_some() || uncrop) && req.current.crop != next.crop {
                        turn.crop = Some(next.crop.unwrap_or(FULL_FRAME));
                    }
                }
                Step::Heal(spot) => {
                    ensure!(req.target.is_none(), Refusal::Unsupported);
                    next.retouch.push(req.repair(spot)?);
                    turn.heal_spots.push(spot);
                }
                Step::NeutralPoint { x, y } => {
                    ensure!(wide && preset.is_none(), Refusal::Unsupported);
                    let set = req.neutral_wb(x, y)?.ok_or_else(|| {
                        invalid(
                            "neutral_point",
                            "sample",
                            "no usable colour at this point, avoid clipped channels",
                        )
                    })?;
                    turn.group(Change { target: "global".into(), set, ..Default::default() })?;
                    turn.neutral_point = Some((x, y));
                }
                Step::Set { values } => {
                    ensure!(wide, Refusal::Unsupported);
                    turn.group(Change { target: "global".into(), set: values, ..Default::default() })?;
                }
                Step::Layer { id, values } => {
                    ensure!(req.target.is_none() && (1..=req.current.masks.len()).contains(&id), Refusal::Area);
                    ensure!(turn.preset.is_none(), Refusal::Unsupported);
                    turn.group(Change {
                        target: format!("layer {id}"),
                        index: Some(id - 1),
                        set: values,
                        ..Default::default()
                    })?;
                }
                Step::Adjust(change) => {
                    if change.area.is_none() {
                        ensure!(
                            change.target == "global" || REGIONS.contains(&change.target.as_str()),
                            Refusal::Area
                        );
                    } else {
                        ensure!(matches!(change.target.as_str(), "linear" | "radial"), Refusal::Area);
                    }
                    ensure!(change.target != "global" || change.set.is_empty(), Refusal::Unsupported);
                    turn.group(change)?;
                }
            }
        }
        if !turn.changes.is_empty() {
            next = prepare(&next, &mut turn.changes, req)?;
            turn.changes.retain(|c| !c.add.is_empty() || !c.set.is_empty());
        }
        ensure!(next != *req.current, Refusal::Unchanged);
        Ok((next, turn, preset))
    }
}

/// A cropped, developed view. Both the model and the histogram see just
/// these pixels. The host keeps the full preview for comparisons.
fn visible(rgb: RgbImage, recipe: &EditRecipe) -> DynamicImage {
    crate::render::apply_crop(DynamicImage::ImageRgb8(rgb), recipe.crop.as_ref())
}

fn encode(img: &DynamicImage) -> Result<String> {
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 89).encode_image(img)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(jpeg))
}

// Cropping a small preview can leave the whole subject smaller than one
// detail inspection. In that case show the actual developed crop. Keep
// comparisons, sampling and trial identity on their original common grid.
fn view_image(
    req: &Request<'_>,
    cancel: &AtomicBool,
    recipe: &EditRecipe,
    preview: &DynamicImage,
    developed: &std::cell::OnceCell<Option<DynamicImage>>,
) -> Result<String> {
    let edge = preview.width().max(preview.height());
    if recipe.crop.is_some() && edge < NATIVE_EDGE && req.full_size(recipe).is_some_and(|(w, h)| w.max(h) > edge) {
        checkpoint(cancel)?;
        let full = developed.get_or_init(|| (req.develop)(recipe).ok());
        checkpoint(cancel)?;
        if let Some(img) = full.as_ref().filter(|img| img.width().max(img.height()) > edge) {
            return if img.width().max(img.height()) > 768 {
                encode(&img.thumbnail(768, 768))
            } else {
                encode(img)
            };
        }
    }
    encode(preview)
}

pub fn reference_preview(rgb: RgbImage, recipe: &EditRecipe) -> Result<String> {
    let img = visible(rgb, recipe);
    encode(&img.thumbnail(768, 768))
}

fn measurements(img: &DynamicImage) -> Value {
    let hist = crate::decode::compute_histogram(img);
    let low = hist.luma.iter().position(|&n| n > 0);
    let high = hist.luma.iter().rposition(|&n| n > 0);
    // Measure before JPEG encoding. Chroma subsampling can otherwise make
    // neutral pixels beside a coloured object appear tinted.
    let (w, h) = (img.width(), img.height());
    let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
    let mut count = 0u32;
    let mut peak = 0u8;
    let mut buckets = [0u32; 8];
    for (x, y, &image::Rgb([r, g, b])) in img.as_rgb8().expect("visible RGB preview").enumerate_pixels() {
        let spread = r.max(g).max(b) - r.min(g).min(b);
        peak = peak.max(spread);
        if spread >= 8 {
            let (hue, _, _) = crate::render::rgb_to_hsl(r as f32 / 255., g as f32 / 255., b as f32 / 255.);
            buckets[nearest_band(hue * 360.)] += 1;
            count += 1;
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    let bands: BTreeMap<_, _> = HSL_BANDS.into_iter().zip(buckets).filter(|&(_, n)| n > 0).collect();
    let bounds = (count > 0).then(|| Crop {
        left: left as f32 / w as f32,
        top: top as f32 / h as f32,
        right: right as f32 / w as f32,
        bottom: bottom as f32 / h as f32,
    });
    json!({
        "width": img.width(), "height": img.height(), "tones": advisor::hist_summary(&hist),
        "black_pct": hist.clip_black_pct, "white_pct": hist.clip_white_pct,
        "luma_min_max":[low, high],"channel_255_pixels":[hist.r[255],hist.g[255],hist.b[255]],
        "rgb_spread": {"peak":peak,"pixels_at_least_8":count,"bounds":bounds,"nearest_band_counts":bands},
    })
}

fn same_geometry(base: &EditRecipe, next: &EditRecipe) -> bool {
    base.crop == next.crop
        && base.quarter_turns == next.quarter_turns
        && base.straighten_deg == next.straighten_deg
        && base.lens_distortion == next.lens_distortion
        && crate::render::geometry_profile(base) == crate::render::geometry_profile(next)
}

// Each cell compares the same part of the two visible frames. The engine's
// area thumbnail supplies the averages, not a classification of the subject.
fn luma_change(
    base: &EditRecipe,
    next: &EditRecipe,
    before: &DynamicImage,
    after: &DynamicImage,
) -> Option<[[i16; 3]; 3]> {
    if !same_geometry(base, next) || before.width() != after.width() || before.height() != after.height() {
        return None;
    }
    let a = before.thumbnail_exact(3, 3).into_luma8();
    let b = after.thumbnail_exact(3, 3).into_luma8();
    Some(std::array::from_fn(|y| {
        std::array::from_fn(|x| {
            let i = y * 3 + x;
            i16::from(b.as_raw()[i]) - i16::from(a.as_raw()[i])
        })
    }))
}

// An endpoint moving off the edge of the histogram does not by itself
// recover detail. Measure the same pixels in both developed frames.
fn endpoint_changes(before: &DynamicImage, after: &DynamicImage) -> Vec<Value> {
    let mut bins = [[0u32; 256]; 2];
    for (rgb, luma) in before.as_bytes().chunks_exact(3).zip(after.to_luma8().into_raw()) {
        let index = match rgb {
            [0, 0, 0] => 0,
            [255, 255, 255] => 1,
            _ => continue,
        };
        bins[index][luma as usize] += 1;
    }
    let mut readings = Vec::new();
    for (initial, counts) in [0, 255].into_iter().zip(bins) {
        let count: u32 = counts.iter().sum();
        if counts[initial] == count {
            continue;
        }
        let (peak, n) = counts.iter().enumerate().max_by_key(|(_, n)| *n).unwrap();
        readings.push(json!({"from":initial, "pixels":count, "mode":peak,"pixels_at_mode":n}));
    }
    readings
}

fn mask_active(layer: &LocalAdjustment) -> bool {
    layer.enabled && layer.amount > 0. && crate::render::engine_active(layer)
}

fn nearest_band(degrees: f32) -> usize {
    let (a, b, weight) = crate::render::bracket_bands(degrees, &crate::render::HSL_CENTERS);
    if weight <= 0.5 { a } else { b }
}

fn mean_colour(sum: [u64; 3], count: usize) -> Colour {
    let rgb = sum.map(|s| s as f32 / count as f32);
    let [r, g, b] = rgb.map(|x| x / 255.);
    let (h, s, _) = crate::render::rgb_to_hsl(r, g, b);
    let hue = (s > 0.).then_some(h * 360.);
    let band = hue.map(|degrees| HSL_BANDS[nearest_band(degrees)]);
    Colour { rgb, hue_deg: hue, nearest_band: band, saturation_pct: s * 100. }
}

// Two luminance ranges in the actual inspection window, measured before
// display scaling. Their bounding boxes do not imply an object selection.
fn inspect_tones(patch: &DynamicImage, (l, t): (u32, u32), (w, h): (u32, u32), full: Option<(u32, u32)>) -> Value {
    let plane = patch.to_luma8();
    let lo = plane.as_raw().iter().min().copied().unwrap_or_default();
    let hi = plane.as_raw().iter().max().copied().unwrap_or_default();
    let mid = lo + (hi - lo) / 2;
    let extent = |bright: bool| {
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        for (x, y, p) in plane.enumerate_pixels() {
            if (p[0] > mid) == bright {
                x0 = x0.min(x + l);
                y0 = y0.min(y + t);
                x1 = x1.max(x + l + 1);
                y1 = y1.max(y + t + 1);
            }
        }
        if x1 == 0 {
            return None;
        }
        let a = Crop {
            left: x0 as f32 / w as f32,
            top: y0 as f32 / h as f32,
            right: x1 as f32 / w as f32,
            bottom: y1 as f32 / h as f32,
        };
        let size = full.map(|(width, height)| {
            [
                ((a.right - a.left) * width as f32).round() as u32,
                ((a.bottom - a.top) * height as f32).round() as u32,
            ]
        });
        Some(json!({"bounds":a,"approx_full_px":size}))
    };
    json!({"min_max":[lo,hi],"mid":mid,"above":extent(true),"at_or_below":extent(false)})
}

// Near the edges the centre of an enlarged patch need not be the
// requested point. Return its actual extent on the visible photo.
fn detail_window(view: &DynamicImage, cx: u32, cy: u32, side: u32) -> (u32, u32, u32, Crop) {
    let (w, h) = (view.width(), view.height());
    let side = side.max(1).min(w.min(h));
    let x = cx.saturating_sub(side / 2).min(w - side);
    let y = cy.saturating_sub(side / 2).min(h - side);
    let area = Crop {
        left: x as f32 / w as f32,
        top: y as f32 / h as f32,
        right: (x + side) as f32 / w as f32,
        bottom: (y + side) as f32 / h as f32,
    };
    (x, y, side, area)
}

const NATIVE_EDGE: u32 = 320;

fn sample_window(view: &DynamicImage, (x, y): (f32, f32), size: u32) -> (u32, u32, u32, Crop) {
    let pixel = |v: f32, n: u32| (v * (n - 1) as f32).round() as u32;
    detail_window(view, pixel(x, view.width()), pixel(y, view.height()), size)
}

// Re-encoding an inspection patch as JPEG would add grain and block edges.
fn native_image(pixels: RgbImage) -> Result<String> {
    let patch = DynamicImage::ImageRgb8(pixels);
    Ok(base64::engine::general_purpose::STANDARD.encode(crate::generative::encode_png(&patch)?))
}

fn patch_tones(region: &DynamicImage, x: u32, y: u32, view: &DynamicImage) -> Value {
    let side = region.width();
    // The extremes of single pixels include grain. Measure the same
    // small blocks on each side and locate them in the actual photo.
    let n = side.min(16);
    let grid = region.thumbnail_exact(n, n).into_luma8();
    let mut cells: Vec<_> = grid.enumerate_pixels().map(|(u, v, p)| (p[0], u, v)).collect();
    cells.sort_unstable();
    let at = |(level, u, v): (u8, u32, u32)| {
        let point = |offset: u32, cell: u32, total: u32| {
            (offset as f32 + (cell as f32 + 0.5) * side as f32 / n as f32) / total as f32
        };
        json!([level, point(x, u, view.width()), point(y, v, view.height())])
    };
    json!({"dark":at(cells[0]),"mid":cells[cells.len()/2].0,"light":at(*cells.last().unwrap())})
}

fn native_pair(before: &DynamicImage, after: &DynamicImage, from: (f32, f32), at: (f32, f32)) -> Result<Value> {
    let side = [before, after].iter().fold(NATIVE_EDGE, |n, img| n.min(img.width()).min(img.height()));
    let mut pair = RgbImage::new(side * 2, side);
    let mut areas = Vec::new();
    let mut tones = Vec::new();
    for (i, (img, point)) in [(before, from), (after, at)].into_iter().enumerate() {
        let (l, t, _, bounds) = sample_window(img, point, side);
        let region = img.crop_imm(l, t, side, side);
        tones.push(patch_tones(&region, l, t, img));
        let patch = region.into_rgb8();
        image::imageops::replace(&mut pair, &patch, i as i64 * side as i64, 0);
        areas.push(bounds);
    }
    Ok(json!({"bounds":areas, "image":native_image(pair)?,"from":from,"at":at,"patch_tones":tones}))
}

// Fit both sides of the same small repair in one review image. The
// neighbouring pixels matter: a patch can miss part of the intended mark.
fn repair_detail(
    reference: &DynamicImage,
    after: &DynamicImage,
    [l, t, r, b]: [u32; 4],
) -> Result<(String, [u8; 2], Crop, Vec<Value>)> {
    let (x, y, side, area) = detail_window(after, (l + r) / 2, (t + b) / 2, 2 * (r - l).max(b - t));
    let mut pair = RgbImage::new(320, 160);
    let mut span = [0; 2];
    let mut tones = Vec::new();
    for (i, image) in [reference, after].into_iter().enumerate() {
        let region = image.crop_imm(x, y, side, side);
        let luma = region.to_luma8().into_raw();
        span[i] = luma.iter().max().unwrap() - luma.iter().min().unwrap();
        tones.push(patch_tones(&region, x, y, after));
        let view = region.resize_exact(160, 160, image::imageops::FilterType::Triangle).into_rgb8();
        image::imageops::replace(&mut pair, &view, i as i64 * 160, 0);
    }
    // A faint mark can disappear on a small display. Stretch both halves
    // together so residuals remain comparable. The top row stays in colour.
    let gray = image::imageops::grayscale(&pair);
    let lo = *gray.as_raw().iter().min().unwrap();
    let range = (gray.as_raw().iter().max().unwrap() - lo).max(1);
    let check = RgbImage::from_fn(320, 320, |x, y| {
        if y < 160 {
            return *pair.get_pixel(x, y);
        }
        let tone = u16::from(gray.get_pixel(x, y - 160)[0] - lo) * 255 / u16::from(range);
        image::Rgb([tone as u8; 3])
    });
    Ok((encode(&DynamicImage::ImageRgb8(check))?, span, area, tones))
}

fn pixel_effect(
    reference: &DynamicImage,
    after: &DynamicImage,
    target: &str,
    local: bool,
    mut changes: Option<&mut [u8]>,
) -> Result<(Value, [u32; 4])> {
    ensure!(reference.width() == after.width() && reference.height() == after.height(), Refusal::Review);
    let width = after.width() as usize;
    let height = after.height() as usize;
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    let mut changed = 0;
    let (mut from_rgb, mut to_rgb) = ([0; 3], [0; 3]);
    let mut absolute = [[0u64; 3]; 3];
    let pairs = reference.as_bytes().chunks_exact(3).zip(after.as_bytes().chunks_exact(3));
    for (i, (a, b)) in pairs.enumerate() {
        if a != b {
            let (x, y) = (i % width, i / width);
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
            let cell = &mut absolute[3 * y / height][3 * x / width];
            for channel in 0..3 {
                let delta = a[channel].abs_diff(b[channel]);
                if let Some(map) = changes.as_deref_mut() {
                    map[i] = map[i].max(delta);
                }
                *cell += u64::from(delta);
                from_rgb[channel] += u64::from(a[channel]);
                to_rgb[channel] += u64::from(b[channel]);
            }
            changed += 1;
        }
    }
    if changed == 0 {
        let cause = if local { Refusal::Area } else { Refusal::Unchanged };
        return Err(anyhow::Error::new(cause).context(format!("{target}: no visible change in this crop")));
    }
    // Absolute differences keep opposite changes from cancelling.
    // Average over the entire cell, including its untouched pixels.
    let extent = |i: usize, n: usize| ((i + 1) * n).div_ceil(3) - (i * n).div_ceil(3);
    let grid: [[f32; 3]; 3] = std::array::from_fn(|y| {
        std::array::from_fn(|x| {
            let area = extent(x, width) * extent(y, height);
            absolute[y][x] as f32 / (3 * area.max(1)) as f32
        })
    });
    let mean = absolute.into_iter().flatten().sum::<u64>() as f32 / (changed * 3) as f32;
    let evidence = json!({
            "changed_pixels": changed, "mean_abs_rgb": mean, "abs_rgb_3x3": grid,
            "affected_colour": {"without":mean_colour(from_rgb,changed), "with":mean_colour(to_rgb,changed)},
            "bounds": {
                "left": left as f32 / width as f32, "top": top as f32 / height as f32,
                "right": right as f32 / width as f32, "bottom": bottom as f32 / height as f32,
            },
    });
    Ok((evidence, [left as u32, top as u32, right as u32, bottom as u32]))
}

fn point_difference(current: [u8; 3], comparison: [u8; 3]) -> Value {
    use image::Pixel;
    let luma = |rgb| i16::from(image::Rgb(rgb).to_luma()[0]);
    json!({"comparison_rgb":comparison, "current_rgb":current,
        "current_minus_comparison_luma":luma(current) - luma(comparison)})
}

fn comparison_points(current: &DynamicImage, other: &DynamicImage, points: &[(f32, f32)]) -> Result<Value> {
    let mut compared = Vec::new();
    for &(x, y) in points {
        let mut data = point_difference(rgb_at(current, x, y)?, rgb_at(other, x, y)?);
        data["x"] = json!(x);
        data["y"] = json!(y);
        compared.push(data);
    }
    Ok(Value::Array(compared))
}

fn layer_effect(off: &DynamicImage, on: &DynamicImage) -> Result<Value> {
    if off == on { Ok(json!({"changed_pixels":0})) } else { Ok(pixel_effect(off, on, "layer", true, None)?.0) }
}

// A geometric mask can cover pixels that the adjustment did not change.
// Show the strongest measured channel change across the edited layers,
// including the old footprint when a layer moved. Grey is the trial for orientation.
fn change_overlay(after: &DynamicImage, changes: &[u8]) -> DynamicImage {
    use image::Pixel;
    let mut view = after.grayscale().into_rgba8();
    for (pixel, &delta) in view.pixels_mut().zip(changes) {
        pixel.blend(&image::Rgba([255, 0, 0, delta.saturating_mul(10).min(196)]));
    }
    DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(view).into_rgb8())
}

// Remove one tool's effect at a time without changing the other layers or
// framing. A sky outside the crop must not pass because contrast changed.
fn verify_tools(
    req: &Request<'_>,
    turn: &Turn,
    next: &mut EditRecipe,
    preset: Option<&EditRecipe>,
    views: (&DynamicImage, &DynamicImage),
    render: &impl Fn(&EditRecipe) -> RgbImage,
    cancel: &AtomicBool,
) -> Result<(Vec<Value>, Option<String>)> {
    let (before, after) = views;
    let mut results = Vec::new();
    let mut local = None;
    if let Some(label) = &turn.aspect {
        let ratio = aspect_ratio(label)?;
        ensure!((after.width() as f32 - ratio * after.height() as f32).abs() <= 1. + ratio, Refusal::Unsupported);
    }
    // The control image already uses the trial crop, even on a mixed edit.
    let single = turn.changes.len() + turn.repair_count() == 1
        && turn.preset.is_none()
        && req.current.straighten_deg == next.straighten_deg;
    for change in &turn.changes {
        checkpoint(cancel)?;
        let control;
        let reference = if single {
            before
        } else {
            let mut without =
                if change.index.is_none() { preset.unwrap_or(req.current).clone() } else { next.clone() };
            if let Some(index) = change.index {
                if let Some(existing) = req.current.masks.get(index) {
                    without.masks[index] = existing.clone();
                } else {
                    without.masks.remove(index);
                }
            } else {
                without.masks.clone_from(&next.masks);
                without.retouch.clone_from(&next.retouch);
                without.crop = next.crop;
                without.straighten_deg = next.straighten_deg;
            }
            control = visible(render(&without), &without);
            &control
        };
        let pixels = change.index.map(|_| {
            local.get_or_insert_with(|| vec![0; after.width() as usize * after.height() as usize]).as_mut_slice()
        });
        let (mut impact, _) = pixel_effect(reference, after, &change.target, change.index.is_some(), pixels)?;
        // A completely clipped slider belongs in the review, but contributes
        // no movement to the undo receipt or the next reduction.
        let mut delta = change.add.clone();
        for key in change.limited.keys() {
            delta.entry(key.clone()).or_insert(0.);
        }
        let mut values = change.set.clone();
        for key in delta.keys() {
            values.insert(key.clone(), json!(value(next, change.index, key, req.raw_source)?));
        }
        impact["target"] = json!(change.target);
        impact["delta"] = json!(delta);
        impact["final_values"] = json!(values);
        impact["active_after"] = json!(change.index.map(|i| mask_active(&next.masks[i])));
        let existing = change.index.filter(|&i| i < req.current.masks.len());
        impact["existing"] = json!(existing.is_some());
        // When a mask moves, the delta includes pixels it stopped covering.
        // Toggle this layer on the final stack to isolate its new footprint.
        if let Some(i) = existing {
            let effect = if next.masks[i].enabled {
                checkpoint(cancel)?;
                let mut off = next.clone();
                off.masks[i].enabled = false;
                layer_effect(&visible(render(&off), &off), after)?
            } else {
                json!({"changed_pixels":0})
            };
            impact["active_after"] = json!(effect["changed_pixels"] != 0);
            impact["effect_after"] = effect;
        }
        results.push(impact);
    }
    for i in 0..turn.repair_count() {
        checkpoint(cancel)?;
        let control;
        let reference = if single {
            before
        } else {
            let mut without = next.clone();
            without.retouch.remove(next.retouch.len() - turn.repair_count() + i);
            control = visible(render(&without), &without);
            &control
        };
        let (mut impact, bounds) = pixel_effect(reference, after, &format!("heal_spots[{i}]"), true, None)?;
        let (pair, span, area, tones) = repair_detail(reference, after, bounds)?;
        impact["patch_tones"] = json!(tones);
        impact["detail_bounds"] = json!(area);
        impact["repair_index"] = json!(i);
        impact["detail_pair"] = json!(pair);
        impact["luma_span"] = json!(span);
        results.push(impact);
    }
    let overlay = local
        .map(|map| encode(&change_overlay(after, &map).thumbnail(512, 512)))
        .transpose()?;
    Ok((results, overlay))
}

// Do not send a user's mask names, bitmap paths or segmentation data.
fn layers(look: &mut EditRecipe) -> Vec<Value> {
    (0..look.masks.len())
        .map(|i| {
            let mut controls = Settings::new();
            for (key, field) in fields(true) {
                match field {
                    Field::Slider(_) => {
                        let position = value(look, Some(i), key, false).unwrap();
                        if position != 0. {
                            controls.insert(key.clone(), json!(position));
                        }
                    }
                    Field::Curve => {
                        let points = curve(look, Some(i), key).unwrap();
                        if !points.is_empty() {
                            controls.insert(key.clone(), json!(points));
                        }
                    }
                    Field::Range if look.masks[i].range.is_some() => {
                        controls.insert(key.clone(), json!(look.masks[i].range));
                    }
                    _ => {}
                }
            }
            let layer = &look.masks[i];
            let area = match &layer.mask {
                MaskGeometry::AiMask { subtype: 1, .. } => "subject",
                MaskGeometry::AiMask { subtype: 2, .. } => "sky",
                _ => gradient_kind(&layer.mask).unwrap_or_else(|| layer.role.tag()),
            };
            let mut summary = json!({"id": i + 1, "area": area, "controls": controls, "enabled": layer.enabled,
            "inverted": layer.net_inverted(), "amount": layer.amount, "has_effect": mask_active(layer)});
            if gradient_kind(&layer.mask).is_some() {
                summary["original_geometry"] = json!(layer.mask);
            }
            summary
        })
        .collect()
}

fn controls(base: &EditRecipe, raw_source: bool) -> Value {
    let mut look = base.clone();
    let mut current = json!({
        "crop": base.crop, "local_count": base.masks.len(), "straighten_deg": base.straighten_deg,
        "temperature_k": base.temperature_k.or(base.as_shot_k),
    });
    if !base.retouch.is_empty() {
        current["repair_count"] = json!(base.retouch.len());
    }
    if !look.masks.is_empty() {
        current["layers"] = json!(layers(&mut look));
    }
    for (key, field) in fields(false) {
        let setting = match field {
            Field::Slider(_) => {
                let v = value(&mut look, None, key, raw_source).unwrap();
                if v == 0.
                    && !matches!(key.as_str(), "exposure_ev" | "grain" | "post_crop_vignette" | "lens_vignette")
                {
                    continue;
                }
                json!(v)
            }
            Field::Curve => {
                let points = curve(&mut look, None, key).unwrap();
                if points.is_empty() {
                    continue;
                }
                json!(points)
            }
            Field::Range => unreachable!("only local masks have ranges"),
            Field::Grade if base.color_grade == Default::default() => continue,
            Field::Grade => json!(base.color_grade),
            Field::Grayscale => json!(base.convert_to_grayscale),
            Field::VignetteStyle(_) => json!(base.resolved(key)),
        };
        current[key] = setting;
    }
    current
}

// Coordinates describe a displayed view. A new crop, rotation or lens
// correction makes them unsuitable for a same-pixel comparison.
fn sample_frame(r: &EditRecipe, view: &DynamicImage) -> String {
    let geometry = (
        r.crop,
        r.quarter_turns,
        r.straighten_deg,
        r.lens_distortion,
        crate::render::geometry_profile(r),
        view.width(),
        view.height(),
    );
    crate::sha256::sha256_hex(&serde_json::to_vec(&geometry).expect("serializable frame"))
}

fn sample_record(r: &EditRecipe, view: &DynamicImage, points: &[(f32, f32)]) -> Option<Value> {
    if points.is_empty() {
        return None;
    }
    let spots = points.iter().map(|&(x, y)| Ok((x, y, rgb_at(view, x, y)?))).collect::<Result<Vec<_>>>().ok()?;
    Some(json!({"frame":sample_frame(r,view), "spots":spots}))
}

fn resample(req: &Request<'_>, before: &DynamicImage) -> Option<(Value, Vec<(f32, f32)>)> {
    let (line, record) =
        req.conversation.iter().rev().find_map(|msg| msg["samples"].as_object().map(|s| (msg, s)))?;
    if record.get("frame")?.as_str()? != sample_frame(req.current, before) {
        return None;
    }
    let points: Vec<(f32, f32, [u8; 3])> = serde_json::from_value(record.get("spots")?.clone()).ok()?;
    let mut readings = Vec::new();
    let mut locations = Vec::new();
    for (x, y, then) in points {
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return None;
        }
        locations.push((x, y));
        readings.push(json!({"x":x,"y":y,"then_rgb":then,"now_rgb":rgb_at(before,x,y).ok()?}));
    }
    Some((json!({"turn":line["turn"], "points":readings}), locations))
}

fn trial_image(after: &DynamicImage) -> String {
    format!("{}x{}-{}", after.width(), after.height(), crate::sha256::sha256_hex(after.as_bytes()))
}

fn trial_at(line: &Value) -> Option<(&str, &str)> {
    if line["kind"] != "unapplied" || line["matches_current_view"] != true {
        return None;
    }
    let trial = &line["discarded"];
    Some((trial["plan"].as_str()?, trial["image"].as_str()?))
}

// Use the same selection as the save dialog. Neither a mask's shape
// nor the fact that an edit is local tells us whether it is portable.
fn preset_contents(recipe: &EditRecipe, include_layers: bool) -> Value {
    let (entry, omitted) = crate::recipe_library::preset(recipe);
    let mut saved = controls(&entry, false);
    let empty = controls(&EditRecipe::default(), false);
    let layers = saved["layers"].take();
    let areas: Vec<_> = layers.as_array().into_iter().flatten().map(|l| l["area"].clone()).collect();
    saved
        .as_object_mut()
        .unwrap()
        .retain(|k, v| !matches!(k.as_str(), "layers" | "local_count" | "temperature_k") && empty[k] != *v);
    for key in &entry.explicit_zero {
        if fields(false).contains_key(key) {
            saved[key] = json!(0);
        }
    }
    let relative = entry.temperature_k.is_some() && entry.as_shot_k.is_some();
    if let Some(k) = entry.temperature_k {
        if relative {
            saved["warmth"] = json!(entry.warmth());
        } else {
            saved.as_object_mut().unwrap().remove("warmth");
            saved["temperature_k"] = json!(k);
        }
    }
    let mut contents = json!({"global":saved,"masks":areas,"relative_warmth":relative,
        "omitted":{"masks":omitted.masks,"spot_repairs":omitted.repairs,"pixel_layers":omitted.layers,
        "geometry":omitted.geometry,"lens_blur":omitted.lens_blur,"colour_field":omitted.colour_field}});
    if include_layers && layers.is_array() {
        contents["layers"] = layers;
    }
    contents
}

// Opening the naming dialog does not save anything. The user can cancel,
// rename or replace a file. Only use names actually listed in the library.
fn recent_presets(root: &std::path::Path, conversation: &[Value]) -> Value {
    use crate::recipe_library as library;
    let names: Vec<_> = conversation.iter().filter_map(|line| line["preset_form"].as_str()).collect();
    let mut files = serde_json::Map::new();
    if !names.is_empty() {
        for item in library::list_in(root) {
            if item.error.is_none()
                && names.contains(&item.name.as_str())
                && library::entry_path_in(root, &item.name).symlink_metadata().is_ok_and(|f| f.is_file())
                && let Ok(r) = library::read_in(root, &item.name)
            {
                files.insert(item.name, preset_contents(&r, false));
            }
        }
    }
    Value::Object(files)
}

fn task(req: &Request<'_>, before: &DynamicImage) -> (Value, Vec<(f32, f32)>) {
    let mut state = json!({
        "series": req.series, "conversation": req.conversation, "previous": req.history,
        "before_last": req.before_last.is_some(), "undo_steps": req.undo_steps, "redo_steps": req.redo_steps,
        "locked_target": req.target, "can_reduce": req.can_reduce, "previous_photo": req.previous_photo,
        "selection_count": req.selection_count,
        "source": {"raw":req.raw_source,"before_crop_px":req.source_size,"full_size_px":req.full_size(req.current)},
        "before": measurements(before), "can_sample": true, "can_inspect_native": true,
        "current": req.settings(req.current),

    });
    // A magnification may cut through the feature being measured. Keep the
    // bounds of each tonal range on the whole visible frame as well.
    if let Some(size) = req.full_size(req.current) {
        state["view_tones"] =
            inspect_tones(before, (0, 0), (before.width(), before.height()), Some(size));
    }
    if let Some(capture) = req.capture {
        state["capture"] = json!(capture);
    }
    if !req.series && req.target.is_none() && !req.versions.is_empty() {
        state["versions"] = json!(req.versions);
    }
    if !req.series {
        state["would_save_preset"] = preset_contents(req.current, false);
        if req.conversation.iter().any(|line| line["preset_form"].is_string()) {
            state["recent_preset_files"] = recent_presets(&crate::store::store_root(), req.conversation);
        }
    }
    let locations = if let Some((readings, locations)) = resample(req, before) {
        state["remeasured"] = readings;
        locations
    } else {
        Vec::new()
    };
    // Keep private trial plans and view identities on the editor side.
    for line in state["conversation"].as_array_mut().unwrap() {
        if !req.series && req.target.is_none() && trial_at(line).is_some() {
            let saved = &line["discarded"];
            line["trial"] = json!({"size":saved["size"], "full_size_px":saved["full_size_px"]});
        }
        if let Some(data) = line.as_object_mut() {
            data.remove("preset_form");
            data.remove("discarded");
            data.remove("samples");
        }
    }
    (state, locations)
}

fn checkpoint(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "cancelled");
    Ok(())
}

pub fn adjust(
    req: Request<'_>,
    local: &super::local_vision::LocalModel,
    cancel: &AtomicBool,
    render: impl Fn(&EditRecipe) -> RgbImage,
    progress: impl Fn(Stage),
) -> Result<Outcome<(EditRecipe, Turn, RgbImage)>> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::Stdio;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Duration;

    checkpoint(cancel)?;
    let script = super::find_named_script("complete.mjs").context(Refusal::Bridge)?;
    let mut cmd = super::node_command(&super::node_exe());
    let _session = if local.settings.enabled {
        local.connect(&mut cmd, cancel, || progress(Stage::Loading))?
    } else {
        configure(&mut cmd)?;
        None
    };
    cmd.arg(script).arg("--dialogue").stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut pi = super::PiChild::start(&mut cmd).context(Refusal::Bridge)?;
    let mut input = pi.child.stdin.take().context(Refusal::Bridge)?;
    let mut output = BufReader::new(pi.child.stdout.take().context(Refusal::Bridge)?);

    // One process per edit. Both directions can block on a pipe, including
    // while the model is loading. The watchdog owns the child for that reason.
    std::thread::scope(|scope| {
        let (done, receiver) = mpsc::channel::<()>();
        let watchdog = scope.spawn(move || -> Result<()> {
            let clock = Instant::now();
            while let Err(RecvTimeoutError::Timeout) = receiver.recv_timeout(Duration::from_millis(50)) {
                checkpoint(cancel)?;
                ensure!(clock.elapsed().as_secs() < advisor::VERIFY_TIMEOUT_SECS, Refusal::Timeout);
            }
            // EOF normally closes pi. A stuck provider must not outlive this edit.
            let _ = pi.wait_for(Some(Duration::from_millis(300)));
            Ok(())
        });
        let result = serve(req, cancel, render, progress, |packet| {
            let mut line = serde_json::to_vec(&packet)?;
            line.push(b'\n');
            input.write_all(&line).context(Refusal::Bridge)?;
            line.clear();
            // The return pipe carries text, tool arguments and verdicts, never images.
            output.by_ref().take(64 * 1024).read_until(b'\n', &mut line).context(Refusal::Bridge)?;
            ensure!(line.last() == Some(&b'\n'), Refusal::Bridge);
            serde_json::from_slice(&line).context(Refusal::Bridge)
        });
        drop(input);
        drop(done);
        watchdog.join().expect("pi watchdog")?;
        result
    })
}

const MAX_PLANS: u8 = 2;
// A reference and a colour reading can both precede a preview and its revision.
pub const MAX_CALLS: u8 = MAX_PLANS * 2 + 2;

// Pi owns the conversation. The editor exposes a private preview tool and
// accepts a verdict only for the exact candidate whose pixels it returned.
fn serve(
    mut req: Request<'_>,
    cancel: &AtomicBool,
    render: impl Fn(&EditRecipe) -> RgbImage,
    progress: impl Fn(Stage),
    mut exchange: impl FnMut(Report) -> Result<Command>,
) -> Result<Outcome<(EditRecipe, Turn, RgbImage)>> {
    ensure!(!req.text.trim().is_empty(), "empty request");
    checkpoint(cancel)?;
    let before = visible(render(req.current), req.current);
    let developed = std::cell::OnceCell::new();
    let (task, previous_samples) = task(&req, &before);
    let initial = task["before"].clone();
    let mut report = Report::Open {
        request: req.text.to_owned(),
        reference: match req.reference.take() {
            Some(ReferenceView::Frame(image)) => Some(image),
            Some(ReferenceView::Recipe(r, _)) => Some(reference_preview(render(&r), &r)?),
            None => None,
        },
        task,
        before: view_image(&req, cancel, req.current, &before, &developed)?,
        edit_schema: edit_schema(&req),
        review_schema: advisor::judgement_schema(),
        max_calls: MAX_CALLS,
    };
    let version_available = |turn: usize, before: bool| {
        !req.series
            && req.target.is_none()
            && turn > 0
            && req.versions.iter().any(|v| v["turn"] == turn && v[if before { "before" } else { "after" }] == true)
    };
    let mut checks = Checks::default();
    let previous_view = std::cell::OnceCell::new();
    let mut native_points = Vec::new();
    let mut rejected: Option<(Value, String)> = None;
    let mut samples = Vec::new();
    let mut comparison_view: Option<DynamicImage> = None;
    let mut trial = None;
    let receipt = |samples: &[(f32, f32)], trial: Option<Value>| {
        let samples = sample_record(req.current, &before, samples);
        (samples.is_some() || trial.is_some()).then(|| json!({"samples":samples, "discarded":trial}))
    };
    let mut calls = 0;
    loop {
        checkpoint(cancel)?;
        ensure!(calls < MAX_CALLS, Refusal::Unsupported);
        calls += 1;
        let command = exchange(report)?;
        checkpoint(cancel)?;
        let mut replay = None;
        let command = if let Command::Revisit { turn } = command {
            ensure!(!req.series && req.target.is_none() && turn > 0, Refusal::Unsupported);
            let (plan, image) = req
                .conversation
                .iter()
                .find(|line| line["turn"] == turn)
                .and_then(trial_at)
                .ok_or(Refusal::Unsupported)?;
            replay = Some((turn, image));
            Command::Preview { plan: plan.into(), goal: Some(req.text.to_owned()) }
        } else {
            command
        };
        let plan_text;
        let staged = match command {
            Command::Failure { reason } => bail!(reason),
            Command::Reply { text } => {
                ensure!(!text.trim().is_empty(), "empty reply");
                return Ok(if checks.plans == MAX_PLANS || checks.reviews > 0 {
                    // A proposed revision without a new preview cannot
                    // supersede pi's account of the actual rejected image.
                    let explanation = rejected.map(|(_, reply)| reply).filter(|s| !s.is_empty()).unwrap_or(text);
                    Outcome::Unapplied(explanation, receipt(&samples, trial))
                } else {
                    Outcome::Reply(text, receipt(&samples, None))
                });
            }
            Command::Restore { turn, before } => {
                // Like undo, this can only select an existing state. The
                // model never supplies recipe fields, paths or storage keys.
                ensure!(checks.plans == 0 && version_available(turn, before), Refusal::Unsupported);
                let source = ReferenceRequest::Version { turn, before };
                let Ok(ReferenceView::Recipe(mut recipe, None)) = (req.read_reference)(&source) else {
                    checkpoint(cancel)?;
                    report = Report::Invalid { reason: Refusal::Reference.to_string(), exhausted: false };
                    continue;
                };
                let unavailable = recipe.quarter_turns != req.current.quarter_turns
                    || (req.keep_skin && crate::face::keep_skin_natural_in(&mut recipe));
                if unavailable || recipe.as_ref() == req.current {
                    report = Report::Invalid {
                        reason: if unavailable {
                            Refusal::Reference.to_string()
                        } else {
                            "The selected version is already the current image. No change.".into()
                        },
                        exhausted: false,
                    };
                    continue;
                }
                checkpoint(cancel)?;
                let preview = render(&recipe);
                checkpoint(cancel)?;
                let restore = Turn {
                    request: req.text.into(),
                    restored: Some((turn, before)),
                    raw_source: req.raw_source,
                    ..Default::default()
                };
                return Ok(Outcome::Edit((*recipe, restore, preview)));
            }
            Command::Action { operation, reply } => {
                ensure!(!req.series && checks.plans < MAX_PLANS, Refusal::Unsupported);
                match operation {
                    PhotoAction::Undo { count } => ensure!(
                        (1..=req.undo_steps).contains(&count) && req.target.is_none(),
                        Refusal::Unsupported
                    ),
                    PhotoAction::Redo { count } => ensure!(
                        (1..=req.redo_steps).contains(&count) && req.target.is_none(),
                        Refusal::Unsupported
                    ),
                    _ => {}
                }
                return Ok(Outcome::Action(operation, reply));
            }
            Command::Sample { points, inspect, native } => {
                ensure!(
                    !points.is_empty() && inspect.iter().chain(&native).all(|i| *i < points.len()),
                    Refusal::Area
                );
                // This request has one immutable starting recipe. Never pay for a
                // full develop for ordinary readings or repeat it for another point.
                let full = if native.is_empty() {
                    None
                } else {
                    let img = developed.get_or_init(|| {
                        progress(Stage::Checking);
                        (req.develop)(req.current).ok()
                    });
                    checkpoint(cancel)?;
                    img.as_ref()
                };
                let previous = req
                    .before_last
                    .filter(|r| same_geometry(req.current, r))
                    .map(|r| previous_view.get_or_init(|| visible(render(r), r)))
                    .filter(|view| (view.width(), view.height()) == (before.width(), before.height()));
                let readings = points
                    .iter()
                    .enumerate()
                    .map(|(i, &(x, y))| {
                        let mut reading =
                            req.sample(&before, x, y, inspect.contains(&i), full.filter(|_| native.contains(&i)))?;
                        if let Some(previous) = previous {
                            reading.since_last = Some(point_difference(
                                reading.colour.rgb.map(|v| v as u8),
                                rgb_at(previous, x, y)?,
                            ));
                        }
                        if let Some(reference) = &comparison_view {
                            reading.vs_reference = Some(point_difference(
                                reading.colour.rgb.map(|v| v as u8),
                                rgb_at(reference, x, y)?,
                            ));
                        }
                        Ok(reading)
                    })
                    .collect::<Result<_>>()?;
                if full.is_some() {
                    native_points.extend(native.iter().map(|&i| points[i]));
                }
                report = Report::Sample { readings };
                for point in points {
                    if !samples.contains(&point) {
                        samples.push(point);
                    }
                }
                continue;
            }
            Command::Reference { source: ReferenceRequest::Layer { id } } => {
                comparison_view = None;
                let mut comparison = req.current.clone();
                let Some(layer) = id.checked_sub(1).and_then(|i| comparison.masks.get_mut(i)) else {
                    report = Report::Reference { image: None, settings: None };
                    continue;
                };
                layer.enabled = !layer.enabled;
                let enabled = layer.enabled;
                // Use the rendered contribution, including overlap, tone and
                // colour ranges. A mask outline cannot tell us what changed.
                let other = visible(render(&comparison), &comparison);
                let (off, on) = if enabled { (&before, &other) } else { (&other, &before) };
                let impact = layer_effect(off, on)?;
                report = Report::Reference {
                    image: Some(encode(&other.thumbnail(768, 768))?),
                    settings: Some(json!({"id":id,"enabled_in_comparison":enabled,"effect_when_enabled":impact,
                        "samples":comparison_points(&before,&other,if samples.is_empty() { &previous_samples } else { &samples })?})),
                };
                comparison_view = Some(other);
                continue;
            }
            Command::Reference { source } => {
                comparison_view = None;
                let reference = match source {
                    ReferenceRequest::Original => {
                        Some(ReferenceView::Recipe(Box::new(req.current.start_only()), None))
                    }
                    ReferenceRequest::BeforeLast => {
                        req.before_last.map(|r| ReferenceView::Recipe(Box::new(r.clone()), None))
                    }
                    ReferenceRequest::Version { turn, before } if !version_available(turn, before) => None,
                    _ => (req.read_reference)(&source).ok(),
                };
                report = match reference {
                    Some(ReferenceView::Recipe(r, entry)) => {
                        let other = visible(render(&r), &r);
                        let mut data = req.settings(&r);
                        if let Some(entry) = entry {
                            data["saved_preset"] = preset_contents(&entry, true);
                        }
                        data["preserved_prefix_layers"] =
                            json!(req.current.masks.iter().zip(&r.masks).take_while(|(a, b)| a == b).count());
                        let image = encode(&other.thumbnail(768, 768))?;
                        let positions = if samples.is_empty() { &previous_samples } else { &samples };
                        if let Some(delta) = luma_change(req.current, &r, &before, &other) {
                            let mut impact = layer_effect(&before, &other)?;
                            impact["luma_change_3x3"] = json!(delta);
                            impact["samples"] = comparison_points(&before, &other, positions)?;
                            data["relative_to_current"] = impact;
                            comparison_view = Some(other);
                        } else {
                            data["different_geometry"] = json!(true);
                            // The editor's original rendition can omit lens corrections.
                            // A recorded pre-edit view is a separate, labelled comparison.
                            if matches!(source, ReferenceRequest::Original)
                                && !positions.is_empty()
                                && let Some(turn) = req
                                    .versions
                                    .iter()
                                    .find(|v| v["before"] == true)
                                    .and_then(|v| v["turn"].as_u64())
                                    .map(|n| n as usize)
                                && version_available(turn, true)
                                && let Ok(ReferenceView::Recipe(saved, _)) =
                                    (req.read_reference)(&ReferenceRequest::Version { turn, before: true })
                                && same_geometry(req.current, &saved)
                            {
                                let initial = visible(render(&saved), &saved);
                                if initial.width() == before.width() && initial.height() == before.height() {
                                    data["before_edit"] = json!({"turn":turn,
                                        "samples":comparison_points(&before,&initial,positions)?});
                                }
                            }
                        }
                        Report::Reference { image: Some(image), settings: Some(data) }
                    }
                    Some(ReferenceView::Frame(image)) => Report::Reference { image: Some(image), settings: None },
                    None => Report::Reference { image: None, settings: None },
                };
                continue;
            }
            Command::Preview { plan, goal } => {
                ensure!(checks.plans < MAX_PLANS && calls < MAX_CALLS, Refusal::Unsupported);
                checks.plans += 1;
                plan_text = plan;
                Plan::parse(&plan_text).and_then(|p| {
                    let (recipe, mut turn, preset) = p.stage(&req)?;
                    // A precise tool call may omit an extra statement of intent.
                    // In that case retain the photographer's own words verbatim.
                    turn.visual_goal =
                        Some(goal.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| req.text.to_owned()));
                    Ok((recipe, turn, preset))
                })
            }
            // A malformed final message cannot turn a discarded trial into
            // an unsupported user request. The UI already labels this outcome.
            Command::Invalid if !req.series && (rejected.is_some() || checks.plans == MAX_PLANS) => {
                return Ok(Outcome::Unapplied(
                    rejected.map(|(_, text)| text).unwrap_or_default(),
                    receipt(&samples, trial),
                ));
            }
            Command::Invalid => bail!(Refusal::Incomplete),
            Command::Revisit { .. } => bail!(Refusal::Unsupported),
            Command::Verify { .. } | Command::Unreviewed => bail!(Refusal::Review),
        };
        let staged = staged.and_then(|(mut next, turn, preset)| {
            if let Some((previous, _)) = &rejected {
                ensure!(
                    previous != &json!(turn),
                    anyhow::Error::new(Refusal::Unchanged).context("This identical preview was already discarded")
                );
            }
            let first = req.current.masks.len();
            if next
                .masks
                .iter()
                .skip(first)
                .any(|m| !matches!(m.mask, MaskGeometry::Linear { .. } | MaskGeometry::Radial { .. }))
            {
                progress(Stage::Locating);
                checkpoint(cancel)?;
                (req.resolve)(&mut next, first)?;
            }
            checkpoint(cancel)?;
            progress(Stage::Checking);
            let preview = render(&next);
            let after = visible(preview.clone(), &next);
            if after == before {
                return Err(anyhow::Error::new(Refusal::Unchanged).context(
                    "No visible change in the current crop. Check whether the edited controls are active.",
                ));
            }
            // A changed crop can move the histogram even with every dial
            // unchanged. Render the same composition with the starting settings.
            let aligned = (req.current.crop != next.crop
                && req.current.straighten_deg == next.straighten_deg
                && (!turn.changes.is_empty() || turn.repair_count() > 0 || preset.is_some()))
            .then(|| {
                let mut start = req.current.clone();
                start.crop = next.crop;
                (visible(render(&start), &start), start)
            });
            let control = aligned.as_ref().map_or(&before, |(image, _)| image);
            let results =
                verify_tools(&req, &turn, &mut next, preset.as_ref(), (control, &after), &render, cancel)?;
            checkpoint(cancel)?;
            if replay.is_some_and(|(_, id)| id != trial_image(&after)) {
                return Err(invalid("preview", "revisit", "The earlier trial no longer renders identically."));
            }
            Ok((next, turn, preview, after, results, aligned))
        });
        let (next, mut turn, preview, after, results, aligned) = match staged {
            Err(e)
                if (checks.plans < MAX_PLANS || !req.series)
                    && calls < MAX_CALLS
                    && matches!(
                        e.downcast_ref(),
                        Some(Refusal::Unsupported | Refusal::Preset | Refusal::Unchanged | Refusal::Area)
                    ) =>
            {
                // The replacement could not be rendered. Only the previous
                // trial was seen, reviewed and kept for a possible revisit.
                if !req.series
                    && checks.plans == MAX_PLANS
                    && let Some((_, text)) = &rejected
                    && !text.is_empty()
                {
                    return Ok(Outcome::Unapplied(text.clone(), receipt(&samples, trial)));
                }
                progress(Stage::Replanning);
                report = Report::Invalid { reason: e.to_string(), exhausted: checks.plans == MAX_PLANS };
                continue;
            }
            result => result?,
        };
        {
            progress(Stage::Reviewing);
            calls += 1;
            let (control, original) = aligned.as_ref().map_or((&before, req.current), |(img, start)| (img, start));
            let grid = luma_change(original, &next, control, &after);
            let aligned = if aligned.is_some() && grid.is_some() { Some(encode(control)?) } else { None };
            let mut evidence = json!({
                "series": req.series, "visual_goal": turn.visual_goal,
                "locked_target": req.target, "applied": turn, "verified": results.0, "local_changes": results.1,
                "before": if aligned.is_some() { measurements(control) } else { initial.clone() },
                "after": measurements(&after),
                "full_size_px":req.full_size(&next),
                "luma_change_3x3": grid,
            });
            // Named looks can replace several controls without generating
            // slider changes. Report what survived blending on this photo.
            if turn.preset.is_some() {
                evidence["preset_result"] = controls(&next, req.raw_source);
            }
            if checks.plans == MAX_PLANS {
                evidence["final_preview"] = json!(true);
            }
            let matches = (req.matching_turns)(&next);
            if !matches.is_empty() {
                evidence["matches_turns"] = json!(matches);
            }
            if let Some((index, _)) = replay {
                evidence["reproduces_turn"] = json!(index);
            }
            if req.current.crop != next.crop {
                evidence["final_crop"] = json!(next.crop.unwrap_or(FULL_FRAME));
            }
            if let Some((x, y)) = turn.neutral_point {
                evidence["eyedropper"] = json!({"x":x,"y":y});
                if !samples.contains(&(x, y)) {
                    samples.push((x, y));
                }
            }
            // Compare the previous probes against both views, without
            // replacing their historical reading on every later edit.
            let mut probes = if samples.is_empty() { previous_samples.clone() } else { samples.clone() };
            // Donor search and blending run at the resolution of each render.
            // Even if pi did not zoom in, compare the actual full-size repair.
            for spot in &turn.heal_spots {
                let p = (spot.x, spot.y);
                if !probes.contains(&p) {
                    probes.push(p);
                }
            }
            let comparable = !evidence["luma_change_3x3"].is_null();
            if comparable {
                let changed = endpoint_changes(control, &after);
                if !changed.is_empty() {
                    evidence["endpoints"] = json!(changed);
                }
            }
            let candidate_image = std::cell::OnceCell::new();
            if !probes.is_empty() && comparable {
                let mut points = Vec::new();
                let mut positions = Vec::new();
                let mut correspondence = Vec::new();
                for point in probes {
                    let (x, y) = point;
                    let (x, y) = if aligned.is_some() {
                        let c = next.crop.unwrap_or(FULL_FRAME);
                        let (a, b) = inside(req.current.crop, x, y);
                        if !(c.left..=c.right).contains(&a) || !(c.top..=c.bottom).contains(&b) {
                            continue;
                        }
                        ((a - c.left) / (c.right - c.left), (b - c.top) / (c.bottom - c.top))
                    } else {
                        (x, y)
                    };
                    let repaired = turn.heal_spots.iter().any(|s| (s.x, s.y) == point);
                    if (repaired || native_points.contains(&point)) && !positions.contains(&(x, y)) {
                        correspondence.push((point, (x, y)));
                    }
                    positions.push((x, y));
                    points.push(
                        json!({"x":x,"y":y,"before_rgb":rgb_at(control,x,y)?,"after_rgb":rgb_at(&after,x,y)?}),
                    );
                }
                if !correspondence.is_empty() {
                    checkpoint(cancel)?;
                    let start = developed.get_or_init(|| (req.develop)(req.current).ok());
                    checkpoint(cancel)?;
                    if let Some(start) = start
                        && let Some(candidate) = candidate_image.get_or_init(|| (req.develop)(&next).ok())
                    {
                        checkpoint(cancel)?;
                        let pairs = correspondence
                            .into_iter()
                            .map(|(from, at)| native_pair(start, candidate, from, at))
                            .collect::<Result<Vec<_>>>()?;
                        evidence["native_pairs"] = Value::Array(pairs);
                    } else {
                        evidence["native_unavailable"] = json!(true);
                    }
                }
                if !samples.is_empty() || turn.repair_count() > 0 {
                    turn.samples = sample_record(&next, &after, &positions);
                }
                if !points.is_empty() {
                    evidence["sampled_points"] = json!(points);
                }
            }
            let discarded = || {
                json!({
                    "plan":plan_text, "image":trial_image(&after), "size":[after.width(),after.height()],
                    "full_size_px":req.full_size(&next),
                })
            };
            let image = view_image(&req, cancel, &next, &after, &candidate_image)?;
            drop(candidate_image);
            let packet = Report::Preview { evidence, after: image, aligned };
            checkpoint(cancel)?;
            let (response, final_check) = match exchange(packet)? {
                Command::Verify { judgement, final_check } => (judgement, final_check),
                Command::Unreviewed if !req.series => {
                    checkpoint(cancel)?;
                    return Ok(Outcome::Unreviewed(receipt(&samples, Some(discarded()))));
                }
                Command::Failure { reason } => bail!(reason),
                _ => bail!(Refusal::Review),
            };
            checkpoint(cancel)?;
            checks.reviews += 1;
            let judgement = advisor::parse_judgement(&response, &[]).context(Refusal::Review)?;
            if !req.series {
                let review: Value = serde_json::from_str(advisor::strip_code_fence(&response))?;
                turn.reply = review["reply"].as_str().unwrap_or_default().trim().to_owned();
            }
            if !matches!(judgement.decision, Decision::Accept) && !req.series {
                trial = Some(discarded());
            }
            match judgement.decision {
                Decision::Accept => {
                    checks.score = Some(judgement.score);
                }
                // Reading references and recovering truncated completions can
                // leave too little budget for another plan AND its review.
                Decision::Revise if checks.plans < MAX_PLANS && !final_check && calls + 2 <= MAX_CALLS => {
                    rejected = Some((json!(turn), turn.reply));
                    progress(Stage::Replanning);
                    report = Report::Revise { critique: judgement.critique, hint: judgement.hint };
                    continue;
                }
                _ if !req.series => {
                    // Neither the reviewer's private critique nor its hints enter the session.
                    ensure!(!turn.reply.is_empty(), Refusal::Review);
                    return Ok(Outcome::Unapplied(turn.reply, receipt(&samples, trial)));
                }
                _ => bail!(Refusal::Review),
            }
        }
        turn.checks = checks;
        return Ok(Outcome::Edit((next, turn, preview)));
    }
}

/// Reduce the last applied delta, not the whole recipe. The caller binds
/// the turn to its undo head, including the local mask indices.
pub fn halve(current: &EditRecipe, turn: &Turn, text: &str) -> Result<(EditRecipe, Turn)> {
    ensure!(turn.can_halve(), Refusal::Unsupported);
    let mut next = current.clone();
    let mut result = turn.clone();
    result.request = text.to_owned();
    result.reply.clear();
    result.aspect = None;
    result.crop = None;
    result.neutral_point = None;
    result.heal_spots.clear();
    result.samples = None;
    result.straighten_deg = None;
    result.preset = None;
    result.checks = Checks::default();
    // Repeated halvings continue in the same direction. History and the
    // next model call always see the actual signed movement of each step.
    result.reduced = true;
    for change in &mut result.changes {
        change.limited.clear();
        for (key, delta) in &mut change.add {
            let before = value(&mut next, change.index, key, turn.raw_source)?;
            let amount = if turn.reduced { *delta * 0.5 } else { -*delta * 0.5 };
            write_value(&mut next, change.index, key, before + amount)?;
            *delta = value(&mut next, change.index, key, turn.raw_source)? - before;
        }
    }
    ensure!(next.clamp().is_empty() && next != *current, "nothing to reduce");
    Ok((next, result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(target: &str, key: &str, delta: f32) -> Change {
        Change { target: target.into(), add: BTreeMap::from([(key.into(), delta)]), ..Default::default() }
    }

    fn apply(base: &EditRecipe, changes: &mut [Change], target: Option<&str>, skin: bool) -> Result<EditRecipe> {
        let mut req = request(base, "adjust");
        req.target = target;
        req.keep_skin = skin;
        req.raw_source = false;
        prepare(base, changes, &req)
    }

    fn request<'a>(current: &'a EditRecipe, text: &'a str) -> Request<'a> {
        static PLATE: std::sync::LazyLock<DynamicImage> =
            std::sync::LazyLock::new(|| DynamicImage::new_rgb8(24, 16));
        Request {
            plate: &PLATE,
            develop: &|_| panic!("unexpected full-size develop"),
            base_corrected: false,
            current,
            text,
            target: None,
            keep_skin: false,
            history: &[],
            selection_count: 0,
            previous_photo: false,
            can_reduce: false,
            before_last: None,
            undo_steps: 0,
            redo_steps: 0,
            reference: None,
            conversation: &[],
            series: false,
            preset: &|_| bail!(Refusal::Preset),
            matching_turns: &|_| Vec::new(),
            versions: &[],
            read_reference: &|_| bail!(Refusal::Reference),
            resolve: &|_, _| bail!(Refusal::Area),
            raw_source: true,
            source_size: None,
            capture: None,
            fit_crop: &|_, _| panic!("unexpected crop"),
        }
    }

    fn render(r: &EditRecipe) -> RgbImage {
        let level = (100. + 50. * r.exposure_ev) as u8;
        RgbImage::from_pixel(24, 16, image::Rgb([level; 3]))
    }

    fn exposure(delta: f32) -> String {
        json!({"steps":[{"step":"adjust","target":"global","add":{"exposure_ev":delta}}]}).to_string()
    }

    fn judgement(decision: &str) -> String {
        json!({"decision":decision, "score":89, "critique":"image two", "hint":"less lift"}).to_string()
    }

    fn preview(plan: String) -> Command {
        Command::Preview { plan, goal: None }
    }

    fn verify(decision: &str) -> Command {
        Command::Verify { judgement: judgement(decision), final_check: false }
    }

    #[test]
    #[ignore = "requires the desktop pi bridge and installed Node dependencies"]
    fn pi_validates_the_live_edit_schema() {
        let script = crate::harness::find_named_script("dialogue.mjs").unwrap();
        let mut recipe = EditRecipe::default();
        recipe.masks.push(LocalAdjustment {
            mask: MaskGeometry::Linear { zero_x: 0., zero_y: 0., full_x: 0., full_y: 1. },
            ..Default::default()
        });
        recipe.crop = Some(Crop { left: 0.1, ..FULL_FRAME });
        let mut req = request(&recipe, "edit");
        req.source_size = Some((2400, 1600));
        let schema = edit_schema(&req);
        let status = crate::harness::node_command(&crate::harness::node_exe())
            .args(["--test"])
            .arg(script.with_file_name("tests").join("dialogue.test.mjs"))
            .env("AUTOSHADE_TEST_EDIT_SCHEMA", schema.to_string())
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn named_forms_use_only_live_library_entries() {
        use crate::recipe_library as library;
        let dir = crate::test_dir("named-forms");
        let history = [json!({"preset_form":"travel"}), json!({"preset_form":"elsewhere"})];
        let mut r = EditRecipe { grain: 12., ..Default::default() };
        library::create_in(&dir, "other", &r).unwrap();
        assert_eq!(recent_presets(&dir, &history), json!({}));
        library::create_in(&dir, "travel", &r).unwrap();
        let info = recent_presets(&dir, &history);
        assert_eq!(info.as_object().unwrap().len(), 1);
        assert_eq!(info["travel"]["masks"], json!([]));
        assert_eq!(info["travel"]["global"]["grain"], json!(12.));
        r.grain = 7.;
        library::replace_in(&dir, "travel", &r).unwrap();
        assert_eq!(recent_presets(&dir, &history)["travel"]["global"]["grain"], json!(7.));
        library::rename_in(&dir, "travel", "archive").unwrap();
        assert_eq!(recent_presets(&dir, &history), json!({}));
    }

    #[test]
    fn references_and_samples_use_the_same_pair_in_either_order() {
        let current = EditRecipe { exposure_ev: 0.5, ..Default::default() };
        let old = EditRecipe { exposure_ev: 0.3, ..Default::default() };
        let point = (0.2, 0.75);
        let history =
            [json!({"turn":9,"samples":sample_record(&current,&visible(render(&current),&current),&[point])})];
        let mut req = request(&current, "compare");
        req.before_last = Some(&old);
        req.conversation = &history;
        let mut stage = 0;
        let answer = serve(
            req,
            &AtomicBool::new(false),
            render,
            |_| {},
            |event| {
                let cmd = match event {
                    Report::Open { .. } => Command::Reference { source: ReferenceRequest::Original },
                    Report::Reference { settings: Some(data), .. } => {
                        let sample = &data["relative_to_current"]["samples"][0];
                        assert_eq!(sample["comparison_rgb"], json!([100, 100, 100]));
                        assert_eq!(sample["current_minus_comparison_luma"], 25);
                        Command::Sample { points: vec![point], inspect: vec![], native: vec![] }
                    }
                    Report::Sample { readings } => {
                        assert_eq!(readings[0].since_last.as_ref().unwrap()["current_minus_comparison_luma"], 10);
                        if stage == 2 {
                            assert_eq!(
                                readings[0].vs_reference.as_ref().unwrap()["current_minus_comparison_luma"],
                                25
                            );
                        } else {
                            assert!(readings[0].vs_reference.is_none());
                        }
                        if stage == 2 {
                            Command::Reference { source: ReferenceRequest::Layer { id: 99 } }
                        } else {
                            Command::Reply { text: "done".into() }
                        }
                    }
                    Report::Reference { settings: None, .. } => {
                        Command::Sample { points: vec![point], inspect: vec![], native: vec![] }
                    }
                    _ => panic!(),
                };
                stage += 1;
                Ok(cmd)
            },
        )
        .unwrap();
        let Outcome::Reply(_, Some(receipt)) = answer else { panic!() };
        assert_eq!(stage, 5);
        assert_eq!(receipt["samples"]["spots"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn an_unaligned_original_cannot_claim_a_pixel_match_from_the_previous_read() {
        let current = EditRecipe { lens_distortion: 2., exposure_ev: 0.4, ..Default::default() };
        let start = EditRecipe { exposure_ev: -0.2, ..current.clone() };
        let versions = [json!({"turn":3,"before":true,"after":true})];
        let history = [
            json!({"turn":12,"samples":sample_record(&current,&visible(render(&current),&current),&[(0.5,0.2)])}),
        ];
        let read = |s: &ReferenceRequest| {
            assert!(matches!(s, ReferenceRequest::Version { turn: 3, before: true }));
            Ok(ReferenceView::Recipe(Box::new(start.clone()), None))
        };
        let mut req = request(&current, "compare");
        req.versions = &versions;
        req.read_reference = &read;
        req.conversation = &history;
        let mut checked = false;
        serve(
            req,
            &AtomicBool::new(false),
            render,
            |_| {},
            |event| {
                Ok(match event {
                    Report::Open { .. } => Command::Reference { source: ReferenceRequest::Original },
                    Report::Reference { settings: Some(data), .. } => {
                        assert_eq!(data["different_geometry"], true);
                        assert!(data.get("relative_to_current").is_none());
                        assert_eq!(data["before_edit"]["turn"], 3);
                        assert_eq!(data["before_edit"]["samples"][0]["comparison_rgb"], json!([90, 90, 90]));
                        checked = true;
                        Command::Reply { text: "done".into() }
                    }
                    _ => panic!(),
                })
            },
        )
        .unwrap();
        assert!(checked);
    }

    #[test]
    fn comparison_frames_are_derived_from_the_active_photo_and_the_same_controls() {
        let last = EditRecipe { exposure_ev: -0.65, contrast: 21., ..Default::default() };
        let current = EditRecipe { exposure_ev: 0.6, ..last.clone() };
        let mut req = request(&current, "compare");
        req.before_last = Some(&last);
        let original = current.start_only();
        let mut seen = 0;
        let answer = serve(
            req,
            &AtomicBool::new(false),
            render,
            |_| {},
            |report| match report {
                Report::Open { task, .. } => {
                    assert_eq!(task["before_last"], true);
                    assert_eq!(task["current"]["contrast"], 21.);
                    Ok(Command::Reference { source: ReferenceRequest::BeforeLast })
                }
                Report::Reference { image, settings } => {
                    let previous = if seen == 0 { &last } else { &original };
                    assert_eq!(image.unwrap(), reference_preview(render(previous), previous)?);
                    let mut measured = settings.unwrap();
                    assert_eq!(
                        measured.as_object_mut().unwrap().remove("preserved_prefix_layers"),
                        Some(json!(0))
                    );
                    let impact = measured.as_object_mut().unwrap().remove("relative_to_current").unwrap();
                    assert_eq!(impact["changed_pixels"], 24 * 16);
                    assert_eq!(measured, controls(previous, true));
                    seen += 1;
                    if seen == 1 {
                        Ok(Command::Reference { source: ReferenceRequest::Original })
                    } else {
                        Ok(Command::Reply { text: "Compared".into() })
                    }
                }
                _ => panic!("only reading"),
            },
        )
        .unwrap();
        assert_eq!(seen, 2);
        assert!(matches!(answer, Outcome::Reply(..)));
    }

    #[test]
    fn saved_states_are_local_to_the_requested_turn_and_exactly_undoable() {
        let base = EditRecipe { contrast: 7., ..Default::default() };
        let prior = EditRecipe {
            exposure_ev: -0.35,
            post_crop_vignette: -25.,
            post_crop_vignette_feather: 72.,
            ..base.clone()
        };
        let versions = [json!({"turn":5,"before":true,"after":true})];
        let operation = |turn, locked, series, exists: bool| {
            let read = |query: &ReferenceRequest| {
                assert!(matches!(query, ReferenceRequest::Version { turn: 5, before: false }));
                ensure!(exists, Refusal::Reference);
                Ok(ReferenceView::Recipe(Box::new(prior.clone()), None))
            };
            let mut req = request(&base, "restore");
            req.read_reference = &read;
            req.versions = &versions;
            req.target = locked;
            req.series = series;
            serve(
                req,
                &AtomicBool::new(false),
                render,
                |_| {},
                |event| {
                    Ok(match event {
                        Report::Open { .. } => Command::Restore { turn, before: false },
                        Report::Invalid { exhausted: false, .. } if !exists => {
                            Command::Reply { text: "Unavailable".into() }
                        }
                        _ => panic!("unexpected restore result"),
                    })
                },
            )
        };
        for failed in [
            operation(4, None, false, true),
            operation(5, Some("sky"), false, true),
            operation(5, None, true, true),
        ] {
            assert!(failed.is_err());
        }
        assert!(matches!(operation(5, None, false, false).unwrap(), Outcome::Reply(..)));
        let Outcome::Edit((next, turn, preview)) = operation(5, None, false, true).unwrap() else { panic!() };
        assert_eq!(next, prior);
        assert_eq!(preview, render(&prior));
        assert_eq!(turn.restored, Some((5, false)));
        assert_eq!(turn.receipt()["restored"], json!([5, false]));
        assert!(!turn.can_halve());
    }

    #[test]
    fn readings_measure_the_sign_of_the_last_edit_only_in_the_same_frame() {
        let base = EditRecipe::default();
        for (exposure, rotated) in [(0.5, false), (-0.5, false), (0., false), (0.5, true)] {
            let last =
                EditRecipe { exposure_ev: exposure, quarter_turns: u8::from(rotated), ..Default::default() };
            let mut req = request(&base, "compare");
            req.before_last = Some(&last);
            let result = serve(
                req,
                &AtomicBool::new(false),
                render,
                |_| {},
                |event| {
                    Ok(match event {
                        Report::Open { .. } => {
                            Command::Sample { points: vec![(0.5, 0.5)], inspect: vec![], native: vec![] }
                        }
                        Report::Sample { readings } => {
                            let prior = &readings[0].since_last;
                            assert_eq!(prior.is_none(), rotated);
                            if let Some(prior) = prior {
                                let v = prior["current_minus_comparison_luma"].as_i64().unwrap();
                                assert_eq!(v, 100 - i64::from(render(&last).get_pixel(0, 0)[0]));
                            }
                            Command::Reply { text: "Compared".into() }
                        }
                        _ => panic!("read only"),
                    })
                },
            )
            .unwrap();
            assert!(matches!(result, Outcome::Reply(..)));
        }
    }

    #[test]
    fn reading_a_preset_measures_the_effect_on_this_photo_and_preserved_masks() {
        let base = EditRecipe { masks: vec![LocalAdjustment::default()], ..Default::default() };
        for exposure in [0., 0.45] {
            let named = EditRecipe { exposure_ev: exposure, ..base.clone() };
            let mut req = request(&base, "compare");
            let mut entry = named.clone();
            if exposure == 0. {
                entry.masks.clear();
            }
            let lookup = |_: &ReferenceRequest| {
                Ok(ReferenceView::Recipe(Box::new(named.clone()), Some(Box::new(entry.clone()))))
            };
            req.read_reference = &lookup;
            let answer = serve(
                req,
                &AtomicBool::new(false),
                render,
                |_| {},
                |event| {
                    Ok(match event {
                        Report::Open { .. } => {
                            Command::Sample { points: vec![(0.5, 0.5)], inspect: vec![], native: vec![] }
                        }
                        Report::Sample { .. } => {
                            Command::Reference { source: ReferenceRequest::Preset { name: "Example".into() } }
                        }
                        Report::Reference { image, settings } => {
                            assert_eq!(image.unwrap(), reference_preview(render(&named), &named)?);
                            let data = settings.unwrap();
                            assert_eq!(data["preserved_prefix_layers"], 1);
                            assert_eq!(data["local_count"], 1);
                            let saved = &data["saved_preset"];
                            assert_eq!(saved["masks"].as_array().unwrap().len(), entry.masks.len());
                            assert_eq!(saved["layers"].is_array(), !entry.masks.is_empty());
                            let effect = &data["relative_to_current"];
                            assert_eq!(effect["changed_pixels"], if exposure == 0. { 0 } else { 24 * 16 });
                            assert_eq!(effect["samples"][0]["current_rgb"], json!([100, 100, 100]));
                            assert_eq!(
                                effect["samples"][0]["comparison_rgb"],
                                json!(render(&named).get_pixel(0, 0).0)
                            );
                            Command::Reply { text: "Compared".into() }
                        }
                        _ => panic!("read only"),
                    })
                },
            )
            .unwrap();
            assert!(matches!(answer, Outcome::Reply(..)));
        }
    }

    #[test]
    fn inspecting_a_layer_compares_the_two_renders_without_changing_the_switch() {
        for (enabled, id) in [(true, 1), (false, 1), (true, 0), (false, 2)] {
            let mut base = EditRecipe::default();
            base.masks.push(LocalAdjustment { enabled, ..Default::default() });
            let render_layer = |r: &EditRecipe| {
                RgbImage::from_fn(24, 18, |x, _| {
                    image::Rgb(if r.masks[0].enabled && x >= 16 { [90, 100, 140] } else { [90, 100, 100] })
                })
            };
            let outcome = serve(
                request(&base, "compare"),
                &AtomicBool::new(false),
                render_layer,
                |_| {},
                |packet| {
                    Ok(match packet {
                        Report::Open { .. } => Command::Reference { source: ReferenceRequest::Layer { id } },
                        Report::Reference { image, settings } => {
                            assert_eq!(image.is_some(), id == 1);
                            assert_eq!(settings.is_some(), id == 1);
                            if id == 1 {
                                let data = settings.unwrap();
                                assert_eq!(data["enabled_in_comparison"], !enabled);
                                let difference = &data["effect_when_enabled"];
                                assert_eq!(difference["changed_pixels"], 8 * 18);
                                assert_eq!(difference["abs_rgb_3x3"][1][0], 0.);
                                assert_eq!(difference["affected_colour"]["with"]["rgb"][2], 140.);
                                let mut switched = base.clone();
                                switched.masks[0].enabled = !enabled;
                                assert_eq!(image.unwrap(), reference_preview(render_layer(&switched), &switched)?);
                            }
                            Command::Reply { text: "Compared".into() }
                        }
                        _ => panic!("read only"),
                    })
                },
            )
            .unwrap();
            assert!(matches!(outcome, Outcome::Reply(..)));
            assert_eq!(base.masks[0].enabled, enabled);
        }
    }

    #[test]
    fn an_existing_layer_can_move_away_from_every_pixel_that_changed() {
        let mut base = EditRecipe::default();
        base.masks.push(LocalAdjustment {
            mask: MaskGeometry::Linear { zero_x: 0., zero_y: 0.25, full_x: 0., full_y: 0.5 },
            exposure_ev: 1.,
            ..Default::default()
        });
        let render = |recipe: &EditRecipe| {
            let m = &recipe.masks[0];
            let MaskGeometry::Linear { zero_y, .. } = m.mask else { panic!() };
            RgbImage::from_fn(24, 16, |_, y| {
                image::Rgb([if m.enabled && y as f32 >= 16. * zero_y { 160 } else { 80 }; 3])
            })
        };
        let req = request(&base, "move");
        let geometry = json!({"kind":"linear","zero_x":0.,"zero_y":0.75,"full_x":0.,"full_y":1.});
        let plan =
            Plan::parse(&json!({"steps":[{"step":"layer","id":1,"values":{"geometry":geometry}}]}).to_string())
                .unwrap();
        let (mut next, turn, _) = plan.stage(&req).unwrap();
        let before = visible(render(&base), &base);
        let after = visible(render(&next), &next);
        let (impacts, overlay) =
            verify_tools(&req, &turn, &mut next, None, (&before, &after), &render, &AtomicBool::new(false))
                .unwrap();
        assert!(overlay.is_some());
        assert_eq!(impacts[0]["bounds"]["top"], 0.25);
        assert_eq!(impacts[0]["bounds"]["bottom"], 0.75);
        assert_eq!(impacts[0]["effect_after"]["bounds"]["top"], 0.75);
        assert_eq!(impacts[0]["effect_after"]["bounds"]["bottom"], 1.);
        assert_eq!(impacts[0]["effect_after"]["changed_pixels"], 24 * 4);
        assert!(next.masks[0].enabled);
    }

    #[test]
    fn two_gradients_are_measured_and_reduced_as_distinct_layers() {
        let mut base = EditRecipe::default();
        base.masks.push(LocalAdjustment::default());
        let step = |y, amount| {
            json!({"step":"adjust", "target":"linear","add":{"contrast":amount},
            "area":{"kind":"linear","zero_x":0.5,"zero_y":0.5,"full_x":0.5,"full_y":y}})
        };
        let apply = |y| {
            Plan::parse(&json!({"steps":[step(0., 10.),step(y,-14.)]}).to_string())
                .unwrap()
                .stage(&request(&base, "light and shadow"))
        };
        assert!(apply(0.).is_err());
        let mut opposite = step(0., -14.);
        opposite["invert"] = json!(true);
        let (pair, _, _) = Plan::parse(&json!({"steps":[step(0., 10.),opposite]}).to_string())
            .unwrap()
            .stage(&request(&base, "both sides"))
            .unwrap();
        assert_eq!(pair.masks[1].mask, pair.masks[2].mask);
        assert_ne!(pair.masks[1].net_inverted(), pair.masks[2].net_inverted());
        assert_eq!((pair.masks[1].contrast, pair.masks[2].contrast), (10., -14.));
        let (next, turn, _) = apply(1.).unwrap();
        assert_eq!(turn.changes.iter().map(|c| c.target.as_str()).collect::<Vec<_>>(), ["linear 2", "linear 3"]);
        let (half, _) = halve(&next, &turn, "half").unwrap();
        assert_eq!(half.masks[0], base.masks[0]);
        assert_eq!(half.masks[1].contrast, 5.);
        assert_eq!(half.masks[2].contrast, -7.);
    }

    #[test]
    fn ranges_refine_coverage_and_inactive_layers_do_not_disappear_from_the_receipt() {
        let base = EditRecipe::default();
        let lum = json!({"kind":"luminance", "lo_outer":0.4, "lo":0.6, "hi":1., "hi_outer":1.});
        let color = json!({"kind":"color", "r":1., "g":0., "b":0., "amount":0.5, "px":0.5, "py":0.5});
        let patch =
            |range| Change { set: BTreeMap::from([("range".into(), range)]), ..change("sky", "contrast", 6.) };
        let mut next = apply(&base, &mut [patch(lum.clone())], None, false).unwrap();
        assert_eq!(layers(&mut next)[0]["has_effect"], true);
        let range = next.masks[0].range.unwrap();
        assert_eq!(crate::render::range_weight(&range, &[0.25; 3]), 0.);
        assert_eq!(crate::render::range_weight(&range, &[0.75; 3]), 1.);
        let edit =
            |values| Plan::parse(&json!({"steps":[{"step":"layer","id":1,"values":values}]}).to_string()).unwrap();
        let (mut toned, _, _) = edit(json!({"range":color})).stage(&request(&next, "refine")).unwrap();
        assert_eq!(layers(&mut toned)[0]["controls"]["range"], color);
        assert_eq!(toned.masks[0].mask, next.masks[0].mask);
        let (mut parked, _, _) =
            edit(json!({"range":null,"contrast":0})).stage(&request(&toned, "reset")).unwrap();
        assert_eq!(layers(&mut parked)[0]["has_effect"], false);
        assert_eq!(layers(&mut parked)[0]["enabled"], true);
        let (mut off, turn, _) = edit(json!({"enabled":false})).stage(&request(&toned, "mute")).unwrap();
        assert_eq!(layers(&mut off)[0]["enabled"], false);
        assert_eq!(layers(&mut off)[0]["has_effect"], false);
        assert_eq!(turn.settings().next().unwrap().1, "enabled");
        assert_eq!(edit(json!({"enabled":true})).stage(&request(&off, "restore")).unwrap().0, toned);
        assert!(edit(json!({"enabled":1})).stage(&request(&toned, "invalid")).is_err());
        let mut attempt = patch(color.clone());
        attempt.set.insert("enabled".into(), json!(false));
        assert!(apply(&base, &mut [attempt], None, false).is_err());
        assert_eq!(parked.masks[0].range, None);
        for (mut invalid, key) in [(lum, "lo_outer"), (color, "r")] {
            invalid[key] = json!(-0.2);
            assert!(apply(&base, &mut [patch(invalid)], None, false).is_err());
        }
    }

    #[test]
    fn a_region_follows_the_visible_frame_and_a_revision_keeps_the_same_mask() {
        let mut base =
            EditRecipe { crop: Some(Crop { left: 0.25, right: 0.75, top: 0., bottom: 1. }), ..Default::default() };
        base.masks.push(LocalAdjustment::default());
        let plan = |steps| Plan::parse(&json!({"steps": steps}).to_string()).unwrap();
        let moves = json!([
            {"step":"frame","crop":{"left":0.5,"top":0.05,"right":1,"bottom":1}},
            {"step":"adjust","target":"linear","add":{"exposure_ev":0.75,"contrast":15},
             "area":{"kind":"linear","zero_x":0.25,"zero_y":0.5,"full_x":0.75,"full_y":0.5}},
        ]);
        let (next, turn, _) = plan(moves.clone()).stage(&request(&base, "edit")).unwrap();
        assert_eq!(next.crop.unwrap(), Crop { left: 0.5, right: 0.75, top: 0.05, bottom: 1. });
        assert_eq!(turn.crop, next.crop);
        assert_eq!(next.masks.len(), 2);
        assert_eq!(
            next.masks[1].mask,
            MaskGeometry::Linear { zero_x: 0.375, zero_y: 0.5, full_x: 0.625, full_y: 0.5 }
        );
        let layer = json!([{"step":"layer","id":2,"values":{"exposure_ev":0}}]);
        let (patched, revision, _) = plan(layer.clone()).stage(&request(&next, "adjust")).unwrap();
        let mut expected = next.clone();
        expected.masks[1].exposure_ev = 0.;
        assert_eq!(patched, expected);
        let (reduced, _) = halve(&patched, &revision, "reduce").unwrap();
        expected.masks[1].exposure_ev = 0.375;
        assert_eq!(reduced, expected);
        let mut locked = request(&next, "edit");
        locked.target = Some("sky");
        assert!(plan(moves).stage(&locked).is_err());
        assert!(plan(layer.clone()).stage(&locked).is_err());
        assert!(plan(layer).stage(&request(&base, "edit")).is_err());
        let mut private = base;
        private.masks[0].name = "private name".into();
        private.masks[0].mask = MaskGeometry::Bitmap { path: "private raster".into() };
        assert!(!controls(&private, true).to_string().contains("private"));
    }

    #[test]
    fn a_tight_crop_shows_developed_pixels_once_with_a_preview_fallback() {
        let base = EditRecipe { crop: Some(Crop { left: 0.25, right: 0.75, ..FULL_FRAME }), ..Default::default() };
        let cancel = AtomicBool::new(false);
        let reads = std::cell::Cell::new(0);
        let develop = |r: &EditRecipe| {
            reads.set(reads.get() + 1);
            Ok(visible(RgbImage::from_pixel(720, 320, image::Rgb([25; 3])), r))
        };
        let mut req = request(&base, "inspect");
        req.source_size = Some((720, 320));
        req.develop = &develop;
        let cache = std::cell::OnceCell::new();
        let preview = visible(render(&base), &base);
        let large = DynamicImage::new_rgb8(360, 320);
        assert_eq!(view_image(&req, &cancel, &base, &large, &cache).unwrap(), encode(&large).unwrap());
        assert_eq!(reads.get(), 0);
        let expected =
            encode(&DynamicImage::ImageRgb8(RgbImage::from_pixel(360, 320, image::Rgb([25; 3])))).unwrap();
        for _ in 0..2 {
            assert_eq!(view_image(&req, &cancel, &base, &preview, &cache).unwrap(), expected);
        }
        assert_eq!(reads.get(), 1);
        req.develop = &|_| bail!("unavailable");
        assert_eq!(
            view_image(&req, &cancel, &base, &preview, &Default::default()).unwrap(),
            encode(&preview).unwrap()
        );
        cancel.store(true, Ordering::Relaxed);
        assert!(view_image(&req, &cancel, &base, &preview, &cache).is_err());
    }

    #[test]
    fn preview_size_is_not_the_size_of_the_open_photo_or_the_cropped_result() {
        let mut base = EditRecipe {
            crop: Some(Crop { left: 0.123, top: 0.09, right: 0.93, bottom: 0.812 }),
            ..Default::default()
        };
        let small = visible(render(&base), &base);
        let mut req = request(&base, "size");
        let (task_without_header, _) = task(&req, &small);
        assert!(task_without_header["source"]["full_size_px"].is_null());
        assert!(task_without_header.get("view_tones").is_none());
        req.source_size = Some((437, 281));
        let (task_with_header, _) = task(&req, &small);
        let output = crate::render::apply_crop(DynamicImage::new_rgb8(437, 281), base.crop.as_ref());
        assert_eq!(task_with_header["source"]["before_crop_px"], json!([437, 281]));
        assert_eq!(task_with_header["source"]["full_size_px"], json!([output.width(), output.height()]));
        assert_eq!(task_with_header["before"]["width"], small.width());
        assert_eq!(
            task_with_header["view_tones"],
            inspect_tones(&small, (0, 0), (small.width(), small.height()), Some((output.width(), output.height())))
        );
        assert_ne!(small.width(), output.width());
        base.crop_constrain_to_warp = true;
        let mut req = request(&base, "size");
        req.source_size = Some((437, 281));
        assert!(req.full_size(&base).is_none());
    }

    #[test]
    fn reframing_with_an_edit_compares_like_areas_and_moves_probes_with_the_crop() {
        let base = EditRecipe::default();
        let plan = json!({"steps":[
            {"step":"frame","crop":{"left":0.5,"top":0.,"right":1.,"bottom":1.}},
            {"step":"adjust","target":"global","add":{"exposure_ev":0.4}}
        ]});
        let mut renders = 0;
        let count = std::cell::Cell::new(0);
        let paint = |recipe: &EditRecipe| {
            count.set(count.get() + 1);
            RgbImage::from_fn(24, 16, |x, _| {
                image::Rgb([if x < 12 { 220 } else { 30 + (50. * recipe.exposure_ev) as u8 }; 3])
            })
        };
        let result = serve(
            request(&base, "crop and lift"),
            &AtomicBool::new(false),
            paint,
            |_| {},
            |r| {
                Ok(match r {
                    Report::Open { .. } => {
                        Command::Sample { points: vec![(0.1, 0.5), (0.625, 0.5)], inspect: vec![], native: vec![] }
                    }
                    Report::Sample { .. } => preview(plan.to_string()),
                    Report::Preview { evidence, aligned, .. } => {
                        renders = count.get();
                        assert_eq!(
                            aligned.unwrap(),
                            encode(&DynamicImage::ImageRgb8(RgbImage::from_pixel(12, 16, image::Rgb([30; 3]))))?
                        );
                        assert_eq!(evidence["before"]["width"], 12);
                        assert_eq!(evidence["luma_change_3x3"], json!(([[20; 3]; 3])));
                        assert_eq!(
                            evidence["sampled_points"],
                            json!([{"x":0.25,"y":0.5,"before_rgb":[30,30,30],"after_rgb":[50,50,50]}])
                        );
                        verify("accept")
                    }
                    _ => panic!(),
                })
            },
        )
        .unwrap();
        let Outcome::Edit((_, turn, _)) = result else { panic!() };
        assert_eq!(renders, 3);
        assert_eq!(turn.samples.unwrap()["spots"], json!([[0.25, 0.5, [50, 50, 50]]]));
    }

    #[test]
    fn a_pixel_crop_uses_the_visible_anchor_and_full_resolution_rounding() {
        let base = EditRecipe { crop: Some(Crop { left: 0.25, right: 0.75, ..FULL_FRAME }), ..Default::default() };
        let mut req = request(&base, "frame");
        let plan = |pixels: Value, aspect: Option<&str>| {
            Plan::parse(
                &json!({
                    "steps":[{"step":"frame","crop_pixels":pixels,"aspect":aspect}]
                })
                .to_string(),
            )
            .unwrap()
        };
        let px = json!({"width":200,"height":351,"point":{"x":0.75,"y":0.4},"place":{"x":0.25,"y":0.5}});
        assert!(edit_schema(&req)["properties"]["crop_pixels"].is_null());
        assert!(plan(px.clone(), None).stage(&req).is_err());
        req.source_size = Some((800, 601));
        assert_eq!(edit_schema(&req)["properties"]["crop_pixels"]["properties"]["height"]["minimum"], 31);
        let (next, turn, _) = plan(px.clone(), Some("200:351")).stage(&req).unwrap();
        assert_eq!(turn.crop, next.crop);
        assert_eq!(crate::render::crop_window(800, 601, &next.crop.unwrap()), Some((450, 65, 200, 351)));
        let image = crate::render::apply_crop(DynamicImage::new_rgb8(800, 601), next.crop.as_ref());
        assert_eq!((image.width(), image.height()), (200, 351));
        assert!(plan(px.clone(), Some("1:1")).stage(&req).is_err());
        for (k, v) in [("width", json!(801)), ("height", json!(30)), ("point", json!({"x":-0.1,"y":0.5}))] {
            let mut bad = px.clone();
            bad[k] = v;
            assert!(plan(bad, None).stage(&req).is_err());
        }
        let edge = json!({"width":40,"height":599,"point":{"x":1.,"y":0.}});
        let (next, _, _) = plan(edge, None).stage(&req).unwrap();
        assert_eq!(crate::render::crop_window(800, 601, &next.crop.unwrap()), Some((580, 0, 40, 599)));
        let mut req = request(&next, "move");
        req.source_size = Some((800, 601));
        let (expanded, _, _) = plan(json!({"width":600,"height":600}), None).stage(&req).unwrap();
        assert_eq!(crate::render::crop_window(800, 601, &expanded.crop.unwrap()), Some((200, 0, 600, 600)));
    }

    #[test]
    fn reshaping_a_gradient_preserves_its_settings_identity_and_neighbours() {
        let mut base =
            EditRecipe { crop: Some(Crop { left: 0.25, right: 0.75, ..FULL_FRAME }), ..Default::default() };
        for mask in [
            MaskGeometry::Linear { zero_x: 0., zero_y: 0., full_x: 0., full_y: 1. },
            MaskGeometry::Radial {
                left: 0.,
                top: 0.,
                right: 1.,
                bottom: 1.,
                feather: 0.1,
                roundness: 0.3,
                flipped: true,
                angle: 0.2,
                midpoint: 60.,
                mask_version: 1,
            },
            MaskGeometry::Bitmap { path: "untouched".into() },
        ] {
            base.masks.push(LocalAdjustment { mask, contrast: 11., inverted: true, ..Default::default() });
        }
        let change = |id: usize, geometry: &Value| {
            Plan::parse(&json!({"steps":[{"step":"layer","id":id,"values":{"geometry":geometry}}]}).to_string())
                .unwrap()
                .stage(&request(&base, "move"))
        };
        let line = json!({"kind":"linear","zero_x":0.25,"zero_y":0.2,"full_x":0.75,"full_y":0.45});
        let radial = json!({"kind":"radial","left":0.,"top":0.2,"right":0.5,"bottom":0.8,"feather":0.75});
        let (moved, turn, _) = change(1, &line).unwrap();
        let mut expected = base.clone();
        expected.masks[0].mask = MaskGeometry::Linear { zero_x: 0.375, zero_y: 0.2, full_x: 0.625, full_y: 0.45 };
        assert_eq!(expected, moved);
        assert_eq!(turn.settings().next(), Some(("layer 1", "geometry", &line)));
        assert!(!turn.can_halve());
        let (moved, _, _) = change(2, &radial).unwrap();
        expected = base.clone();
        expected.masks[1].mask = MaskGeometry::Radial {
            left: 0.25,
            top: 0.2,
            right: 0.5,
            bottom: 0.8,
            feather: 0.75,
            roundness: 0.3,
            flipped: true,
            angle: 0.2,
            midpoint: 60.,
            mask_version: 1,
        };
        assert_eq!(expected, moved);
        assert!(change(1, &radial).is_err());
        assert!(change(2, &line).is_err());
        assert!(change(3, &line).is_err());
        assert!(change(1, &json!({"kind":"linear","zero_x":0.,"zero_y":0.,"full_x":0.,"full_y":0.})).is_err());
    }

    #[test]
    fn invalid_geometry_and_unavailable_history_leave_the_current_edit_intact() {
        let base = EditRecipe::default();
        for step in [
            json!({"step":"frame","crop":{"left":0.8,"right":0.2,"top":0,"bottom":1}}),
            json!({"step":"frame","crop":{"left":0,"right":1.1,"top":0,"bottom":1}}),
            json!({"step":"adjust","target":"radial","area":{"kind":"radial","left":0,"right":1,"top":0,
                "bottom":1,"feather":-1},"add":{"shadows":12}}),
            json!({"step":"adjust","target":"subject","area":{"kind":"linear","zero_x":0,
                "full_x":1,"zero_y":0,"full_y":0},"add":{"contrast":6}}),
            json!({"step":"layer","id":0,"values":{"shadows":-5}}),
        ] {
            let source = json!({"steps":[step]}).to_string();
            assert!(Plan::parse(&source).and_then(|p| p.stage(&request(&base, "edit"))).is_err());
        }
        for kind in ["undo", "redo"] {
            for (count, depth, target, valid) in [
                (1, 0, None, false),
                (0, 1, None, false),
                (2, 1, None, false),
                (2, 2, None, true),
                (1, 2, Some("sky"), false),
            ] {
                let mut req = request(&base, "history");
                if kind == "undo" {
                    req.undo_steps = depth
                } else {
                    req.redo_steps = depth
                }
                req.target = target;
                let command = json!({"op":"action","operation":{"kind":kind,"count":count},"reply":""});
                let result = serve(
                    req,
                    &AtomicBool::new(false),
                    render,
                    |_| {},
                    |_| Ok(serde_json::from_value(command.clone())?),
                );
                assert_eq!(matches!(result, Ok(Outcome::Action(..))), valid);
            }
        }
        assert_eq!(base, EditRecipe::default());
    }

    #[test]
    fn an_exhausted_tool_returns_the_explanation_and_never_commits() {
        let base = EditRecipe::default();
        let mut attempts = 0;
        let reply = serve(
            request(&base, "edit"),
            &AtomicBool::new(false),
            render,
            |_| {},
            |packet| {
                if let Report::Invalid { exhausted: true, .. } = packet {
                    return Ok(Command::Reply { text: "No changes".into() });
                }
                attempts += 1;
                Ok(preview(
                    json!({"steps":[{"step":"adjust","target":"sky","add":{"saturation":-10}}]}).to_string(),
                ))
            },
        )
        .unwrap();
        assert_eq!(attempts, MAX_PLANS);
        assert!(matches!(reply, Outcome::Unapplied(..)));
    }

    #[test]
    fn a_message_is_forwarded_verbatim_and_pi_chooses_the_outcome() {
        let base = EditRecipe::default();
        let cancel = AtomicBool::new(false);
        let long = "光".repeat(2200);
        for text in ["不好看", "  存为预设\n", "上一张", "Half", "打开手动调节", &long] {
            let run = |command| {
                let mut command = Some(command);
                serve(
                    request(&base, text),
                    &cancel,
                    render,
                    |_| {},
                    |report| match report {
                        Report::Open { request, task, .. } => {
                            assert_eq!(request, text);
                            assert!(!task.to_string().contains(text));
                            Ok(command.take().unwrap())
                        }
                        Report::Preview { .. } => Ok(verify("accept")),
                        _ => panic!(),
                    },
                )
            };
            let answer = "  你对哪里不满意？\n";
            assert!(
                matches!(run(Command::Reply { text: answer.into() }), Ok(Outcome::Reply(s, _)) if s == answer)
            );
            let Outcome::Edit((edited, turn, _)) = run(preview(exposure(0.2))).unwrap() else { panic!() };
            assert_eq!(turn.request, text);
            assert_eq!(turn.receipt()["visual_goal"], text);
            assert_eq!(edited.exposure_ev, 0.2);
            assert_eq!(turn.checks.reviews, 1);
            let action = Command::Action { operation: PhotoAction::Manual, reply: String::new() };
            assert!(matches!(run(action), Ok(Outcome::Action(PhotoAction::Manual, _))));
        }
    }

    #[test]
    fn read_only_samples_survive_a_tone_edit_but_not_a_new_frame() {
        let base = EditRecipe::default();
        let answer = serve(
            request(&base, "sample"),
            &AtomicBool::new(false),
            render,
            |_| {},
            |packet| {
                Ok(match packet {
                    Report::Open { .. } => Command::Sample {
                        points: vec![(0.05, 0.55), (0.4, 0.65)],
                        inspect: vec![],
                        native: vec![],
                    },
                    Report::Sample { .. } => Command::Reply { text: "Measured".into() },
                    _ => panic!(),
                })
            },
        )
        .unwrap();
        let Outcome::Reply(_, Some(record)) = answer else { panic!() };
        let mut record = record;
        record["turn"] = json!(19);
        let history = [record, json!({"kind":"edited"})];
        for (crop, valid) in [(None, true), (Some(Crop { left: 0.5, ..FULL_FRAME }), false)] {
            let current = EditRecipe { crop, exposure_ev: 0.4, ..base.clone() };
            let mut req = request(&current, "compare");
            req.conversation = &history;
            let (state, _) = task(&req, &visible(render(&current), &current));
            assert!(!state["conversation"][0].is_object() || state["conversation"][0].get("samples").is_none());
            assert_eq!(state["remeasured"].is_object(), valid);
            if valid {
                assert_eq!(state["remeasured"]["turn"], 19);
                let first = &state["remeasured"]["points"][0];
                assert_eq!(first["y"], json!(0.55_f32));
                assert_eq!(first["then_rgb"], json!([100, 100, 100]));
                assert_eq!(first["now_rgb"], json!([120, 120, 120]));
            }
            let result = serve(
                req,
                &AtomicBool::new(false),
                render,
                |_| {},
                |packet| {
                    Ok(match packet {
                        Report::Open { .. } => preview(exposure(-0.4)),
                        Report::Preview { evidence, .. } => {
                            let probes = &evidence["sampled_points"];
                            assert_eq!(probes.is_array(), valid);
                            if valid {
                                assert_eq!(probes.as_array().unwrap().len(), 2);
                                assert_eq!(probes[0]["before_rgb"], json!([120, 120, 120]));
                                assert_eq!(probes[0]["after_rgb"], json!([100, 100, 100]));
                            }
                            verify("accept")
                        }
                        _ => panic!(),
                    })
                },
            )
            .unwrap();
            let Outcome::Edit((_, turn, _)) = result else { panic!() };
            assert!(turn.samples.is_none());
        }
    }

    #[test]
    fn a_requested_discarded_trial_has_to_match_the_turn_pixels_and_pass_a_new_review() {
        let base = EditRecipe::default();
        let run = |req: Request<'_>, open: Command, ok: bool| {
            let mut cmd = Some(open);
            serve(
                req,
                &AtomicBool::new(false),
                render,
                |_| {},
                |packet| {
                    Ok(match packet {
                        Report::Open { task, .. } => {
                            assert!(!task["conversation"].to_string().contains("steps"));
                            assert!(!task.to_string().contains("discarded"));
                            assert!(!task.to_string().contains("plan"));
                            cmd.take().unwrap()
                        }
                        Report::Preview { evidence, .. } => {
                            assert_eq!(evidence["reproduces_turn"].is_number(), ok);
                            if ok {
                                verify("accept")
                            } else {
                                Command::Verify{final_check:true,judgement:json!({
                        "decision":"reject","critique":"private note","reply":"Too flat","score":33,"hint":null
                    }).to_string()}
                            }
                        }
                        Report::Invalid { reason, .. } => {
                            assert!(reason.contains("identically"));
                            Command::Reply { text: "Changed".into() }
                        }
                        _ => panic!(),
                    })
                },
            )
        };
        let mut initial = request(&base, "first");
        initial.source_size = Some((2400, 1600));
        let reply = run(initial, preview(exposure(0.3)), false).unwrap();
        let Outcome::Unapplied(_, Some(mut receipt)) = reply else { panic!() };
        assert!(!receipt.to_string().contains("private note"));
        receipt["kind"] = json!("unapplied");
        receipt["turn"] = json!(7);
        receipt["matches_current_view"] = json!(true);
        let mut other = receipt.clone();
        other["turn"] = json!(11);
        other["discarded"]["plan"] = json!(exposure(-0.4));
        other["discarded"]["image"] =
            json!(trial_image(&visible(render(&EditRecipe { exposure_ev: -0.4, ..base.clone() }), &base)));
        assert_eq!(receipt["discarded"]["size"], json!([24, 16]));
        let mut events = [receipt, other];
        let mut view = request(&base, "again");
        view.conversation = &events;
        let (context, _) = task(&view, view.plate);
        assert_eq!(context["conversation"][0]["trial"]["full_size_px"], json!([2400, 1600]));
        let check = |events: &[Value], index: usize, locked: bool| {
            let mut req = request(&base, "again");
            req.conversation = events;
            if locked {
                req.target = Some("sky");
            }
            run(req, Command::Revisit { turn: index }, true)
        };
        for (index, ev) in [(11, -0.4), (7, 0.3)] {
            let Outcome::Edit((after, turn, _)) = check(&events, index, false).unwrap() else { panic!() };
            assert_eq!(after.exposure_ev, ev);
            assert_eq!(turn.checks.reviews, 1);
        }
        assert!(check(&events, 8, false).is_err());
        assert!(check(&events, 7, true).is_err());
        events[0]["discarded"]["image"] = json!("different");
        assert!(matches!(check(&events, 7, false).unwrap(), Outcome::Reply(..)));
        events[0]["matches_current_view"] = json!(false);
        assert!(check(&events, 7, false).is_err());
        assert!(check(&[], 7, false).is_err());
    }

    #[test]
    fn neutral_point_matches_the_eyedropper_and_rejects_conflicting_or_clipped_samples() {
        let plate = DynamicImage::ImageRgb8(RgbImage::from_fn(48, 24, |x, _| {
            image::Rgb(if x > 36 { [157, 140, 135] } else { [255, 200, 200] })
        }));
        let base = EditRecipe {
            as_shot_k: Some(4900.),
            crop: Some(Crop { left: 0.5, ..FULL_FRAME }),
            contrast: 6.,
            ..Default::default()
        };
        let mut req = request(&base, "balance");
        req.plate = &plate;
        let point = json!({"step":"neutral_point","x":0.75,"y":0.5});
        let stage = |steps: Value| Plan::parse(&json!({"steps":steps}).to_string()).unwrap().stage(&req);
        assert!(stage(json!([{"step":"neutral_point","x":0.2,"y":0.5}])).is_err());
        assert!(stage(json!([point,{"step":"set","values":{"tint":1.}}])).is_err());
        assert!(stage(json!([{"step":"adjust","target":"global","add":{"warmth":3.}},point])).is_err());
        let px = crate::render::sample_5x5_mean(&plate, 0.875, 0.5).unwrap();
        let (k, tint) = crate::render::solve_wb_for(px, &base);
        let expected = EditRecipe { tint, temperature_k: Some(k), ..base.clone() };
        let outcome = serve(
            req,
            &AtomicBool::new(false),
            |r| {
                RgbImage::from_pixel(
                    48,
                    24,
                    image::Rgb([if r.temperature_k.is_none() { 160 } else { 148 }, 140, 135]),
                )
            },
            |_| {},
            |packet| match packet {
                Report::Open { edit_schema, .. } => {
                    assert!(edit_schema["properties"]["neutral_point"].is_object());
                    Ok(preview(json!({"steps":[point]}).to_string()))
                }
                Report::Preview { evidence, .. } => {
                    assert_eq!(evidence["eyedropper"]["x"], 0.75);
                    assert_eq!(evidence["sampled_points"][0]["before_rgb"], json!([160, 140, 135]));
                    assert_eq!(evidence["sampled_points"][0]["after_rgb"], json!([148, 140, 135]));
                    Ok(verify("accept"))
                }
                _ => panic!(),
            },
        )
        .unwrap();
        let Outcome::Edit((mut next, _, _)) = outcome else { panic!() };
        assert!((next.temperature_k.replace(k).unwrap() - k).abs() < 0.01);
        assert_eq!(next, expected);
    }

    #[test]
    fn only_inspected_points_get_a_full_size_pair_rendered_with_the_trial_settings() {
        let base = EditRecipe::default();
        for fail in [false, true] {
            let mut req = request(&base, "compare fine texture");
            let calls = std::cell::Cell::new(0);
            let develop = |r: &EditRecipe| {
                calls.set(calls.get() + 1);
                ensure!(!fail || r.exposure_ev == 0., "source lost");
                Ok(DynamicImage::ImageRgb8(render(r)))
            };
            req.develop = &develop;
            let result = serve(
                req,
                &AtomicBool::new(false),
                render,
                |_| {},
                |r| match r {
                    Report::Open { .. } => Ok(Command::Sample {
                        points: vec![(0., 0.), (1., 1.), (0., 0.)],
                        inspect: vec![1],
                        native: vec![0, 2],
                    }),
                    Report::Sample { .. } => Ok(preview(exposure(1.))),
                    Report::Preview { evidence, .. } => {
                        if fail {
                            assert!(evidence["native_pairs"].is_null());
                            assert_eq!(evidence["native_unavailable"], true);
                        } else {
                            let pairs = evidence["native_pairs"].as_array().unwrap();
                            assert_eq!(pairs.len(), 1);
                            let bytes = base64::engine::general_purpose::STANDARD
                                .decode(pairs[0]["image"].as_str().unwrap())
                                .unwrap();
                            let image = image::load_from_memory(&bytes).unwrap().into_rgb8();
                            assert_eq!(image.dimensions(), (32, 16));
                            assert_eq!(image.get_pixel(15, 0).0, [100; 3]);
                            assert_eq!(image.get_pixel(16, 0).0, [150; 3]);
                        }
                        Ok(Command::Verify {
                            judgement: json!({"decision":"reject","score":25,"critique":"Needs more detail","reply":"Detail not confirmed","hint":null}).to_string(),
                            final_check: true,
                        })
                    }
                    _ => panic!("unexpected step"),
                },
            )
            .unwrap();
            assert!(matches!(result, Outcome::Unapplied(..)));
            assert_eq!(calls.get(), 2);
        }
    }

    #[test]
    fn full_size_reads_are_lazy_cropped_pixel_for_pixel_and_shared_only_within_a_request() {
        let base = EditRecipe::default();
        let develops = std::cell::Cell::new(0);
        for missing in [false, true] {
            let mut req = request(&base, "check details");
            let develop = |_: &EditRecipe| {
                develops.set(develops.get() + 1);
                ensure!(!missing, "source disappeared");
                Ok(DynamicImage::ImageRgb8(RgbImage::from_fn(640, 400, |x, y| image::Rgb([x as u8, y as u8, 35]))))
            };
            req.develop = &develop;
            let mut n = 0;
            let sample = |x| Command::Sample { points: vec![(x, 1.), (x, 1.)], inspect: vec![0], native: vec![1] };
            let outcome = serve(
                req,
                &AtomicBool::new(false),
                render,
                |_| {},
                |report| match report {
                    Report::Open { .. } => Ok(sample(0.)),
                    Report::Sample { readings } => {
                        assert_eq!(readings[0].detail.as_ref().unwrap()["native"], false);
                        assert_eq!(readings[0].colour.rgb, readings[1].colour.rgb);
                        if missing {
                            assert!(readings[1].detail.is_none());
                        } else {
                            let detail = readings[1].detail.as_ref().unwrap();
                            assert_eq!(detail["native"], true);
                            assert_eq!(detail["full_size_px"], json!([640, 400]));
                            let data = base64::engine::general_purpose::STANDARD
                                .decode(detail["image"].as_str().unwrap())
                                .unwrap();
                            let patch = image::load_from_memory_with_format(&data, image::ImageFormat::Png)
                                .unwrap()
                                .into_rgb8();
                            assert_eq!(patch.dimensions(), (320, 320));
                            assert_eq!(patch.get_pixel(0, 0).0, [(320 * n) as u8, 80, 35]);
                            assert_eq!(patch.get_pixel(319, 319).0, [(320 * n + 319) as u8, 399_u32 as u8, 35]);
                        }
                        n += 1;
                        Ok(if n == 1 { sample(1.) } else { Command::Reply { text: "Checked".into() } })
                    }
                    _ => panic!("unexpected report"),
                },
            )
            .unwrap();
            assert!(matches!(outcome, Outcome::Reply(..)));
            assert_eq!(n, 2);
            assert_eq!(develops.get(), if missing { 2 } else { 1 });
        }
    }

    #[test]
    fn sampling_uses_the_cropped_base_for_white_balance_and_checks_the_same_point_afterwards() {
        let plate = DynamicImage::ImageRgb8(RgbImage::from_fn(24, 16, |x, _| {
            if x >= 12 { image::Rgb([157, 140, 135]) } else { image::Rgb([20, 60, 80]) }
        }));
        let base = EditRecipe { crop: Some(Crop { left: 0.5, ..FULL_FRAME }), ..Default::default() };
        let mut req = request(&base, "compare");
        req.plate = &plate;
        assert!(req.sample(&plate, 1.01, 0.5, true, None).is_err());
        let outcome = serve(
            req,
            &AtomicBool::new(false),
            render,
            |_| {},
            |packet| match packet {
                Report::Open { task, .. } => {
                    assert_eq!(task["can_sample"], true);
                    assert_eq!(task["can_inspect_native"], true);
                    Ok(Command::Sample { points: vec![(0.3, 0.5), (0.7, 0.6)], inspect: vec![1], native: vec![] })
                }
                Report::Sample { readings } => {
                    assert_eq!(readings.len(), 2);
                    assert!(readings[0].detail.is_none());
                    let detail = readings[1].detail.as_ref().unwrap();
                    let area: Crop = serde_json::from_value(detail["bounds"].clone()).unwrap();
                    assert!(area.left <= 0.7 && area.right >= 0.7 && area.top <= 0.6 && area.bottom >= 0.6);
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(detail["image"].as_str().unwrap())
                        .unwrap();
                    let img = image::load_from_memory(&bytes).unwrap();
                    assert_eq!((img.width(), img.height()), (320, 320));
                    assert_eq!(readings[0].colour.rgb, [100.; 3]);
                    assert!(readings[0].colour.nearest_band.is_none());
                    let sample = crate::render::sample_5x5_mean(&plate, 0.65, 0.5).unwrap();
                    let (temperature, tint) = crate::render::solve_wb_for(sample, &base);
                    let mut wb = base.clone();
                    wb.temperature_k = Some(temperature);
                    assert_eq!(json!(readings[0].neutral_wb), json!({"warmth":wb.warmth(),"tint":tint}));
                    Ok(preview(exposure(0.4)))
                }
                Report::Preview { evidence, .. } => {
                    assert_eq!(evidence["sampled_points"][1]["y"], json!(0.6_f32));
                    let spot = &evidence["sampled_points"][0];
                    assert_eq!(spot["before_rgb"], json!([100, 100, 100]));
                    assert_eq!(spot["after_rgb"], json!([120, 120, 120]));
                    Ok(verify("accept"))
                }
                _ => panic!(),
            },
        )
        .unwrap();
        let Outcome::Edit((next, _, _)) = outcome else { panic!() };
        assert_eq!(next, EditRecipe { exposure_ev: 0.4, ..base });
    }

    #[test]
    fn pan_uses_the_visible_frame_and_keeps_manual_edits() {
        let c = Crop { left: 0.25, right: 0.75, top: 0., bottom: 0.5 };
        let base = EditRecipe { crop: Some(c), shadows: 8., ..Default::default() };
        let mut req = request(&base, "recenter");
        req.fit_crop = &|next, action| {
            assert!(matches!(action, CropGesture::Pan(-0.125, 0.25)));
            next.crop = Some(Crop { left: 0.125, right: 0.625, top: 0.25, bottom: 0.75 });
            Ok(())
        };
        let point = json!({"step":"center_on","x":0.25,"y":1.0});
        let plan = |steps: Value| Plan::parse(&json!({"steps":steps}).to_string()).unwrap().stage(&req);
        let (next, turn, _) = plan(json!([point])).unwrap();
        assert_eq!(turn.crop, next.crop);
        assert_eq!(next.shadows, base.shadows);
        let pin = json!({"step":"center_on","x":0.5,"y":0.75,"place":{"x":0.75,"y":0.25}});
        assert_eq!(plan(json!([pin])).unwrap().0, next);
        let bad = json!({"step":"center_on","x":0.5,"y":0.5,"place":{"x":1.2,"y":0.5}});
        assert!(plan(json!([bad])).is_err());
        assert!(plan(json!([point, {"step":"frame","uncrop":true}])).is_err());
        assert!(plan(json!([{"step":"center_on","x":0.9,"y":-0.1}])).is_err());
        assert!(edit_schema(&request(&EditRecipe::default(), "all"))["properties"].get("center_on").is_none());
    }

    #[test]
    fn recomposing_can_recover_the_edges_without_losing_a_manual_edit() {
        let base = EditRecipe {
            crop: Some(Crop { left: 0.45, right: 0.95, ..FULL_FRAME }),
            shadows: 13.,
            ..Default::default()
        };
        let moved = Crop { left: 0.25, right: 0.75, ..FULL_FRAME };
        let plan = json!({"steps":[{"step":"frame","uncrop":true,"crop":moved}]});
        let (next, turn, _) = Plan::parse(&plan.to_string()).unwrap().stage(&request(&base, "pan")).unwrap();
        assert_eq!(turn.crop, Some(moved));
        assert_eq!(next, EditRecipe { crop: Some(moved), ..base });
    }

    #[test]
    fn pi_can_ask_for_a_reference_then_reply_without_editing() {
        let base = EditRecipe::default();
        let mut req = request(&base, "How do they compare?");
        req.read_reference = &|source| {
            assert!(matches!(source, ReferenceRequest::Approved));
            Ok(ReferenceView::Frame("frame".into()))
        };
        let result = serve(
            req,
            &AtomicBool::new(false),
            render,
            |_| panic!(),
            |report| match report {
                Report::Open { .. } => Ok(Command::Reference { source: ReferenceRequest::Approved }),
                Report::Reference { image, .. } => {
                    assert_eq!(image.as_deref(), Some("frame"));
                    Ok(Command::Reply { text: "Softer light".into() })
                }
                _ => panic!(),
            },
        )
        .unwrap();
        assert!(matches!(result, Outcome::Reply(s, _) if s == "Softer light"));
    }

    #[test]
    fn review_uses_the_actual_frames_and_a_revision_starts_again_at_the_live_edit() {
        let base = EditRecipe { exposure_ev: 0.4, contrast: 14., ..Default::default() };
        let mut calls = 0;
        let Outcome::Edit((next, turn, pixels)) = serve(
            request(&base, "brighten and check"),
            &AtomicBool::new(false),
            render,
            |_| {},
            |report| {
                calls += 1;
                match report {
                    Report::Open { task, before, max_calls, .. } => {
                        assert!(!task.to_string().contains(".ARW"));
                        assert_eq!(before, encode(&visible(render(&base), &base))?);
                        assert_eq!(max_calls, MAX_CALLS);
                        assert_eq!(task["current"]["contrast"], 14.);
                        assert_eq!(task["previous"], json!([]));
                        Ok(preview(exposure(0.8)))
                    }
                    Report::Preview { evidence, after, .. } => {
                        let delta =
                            evidence["applied"]["changes"][0]["add"]["exposure_ev"].as_f64().unwrap() as f32;
                        let mut actual = base.clone();
                        actual.exposure_ev += delta;
                        assert_eq!(after, encode(&visible(render(&actual), &actual))?);
                        assert_ne!(evidence["before"]["tones"], evidence["after"]["tones"]);
                        Ok(verify(if calls == 2 { "revise" } else { "accept" }))
                    }
                    Report::Revise { hint, .. } => {
                        assert_eq!(hint.as_deref(), Some("less lift"));
                        Ok(preview(exposure(0.2)))
                    }
                    Report::Invalid { .. } | Report::Reference { .. } | Report::Sample { .. } => panic!(),
                }
            },
        )
        .unwrap() else {
            panic!("expected edit")
        };
        assert_eq!(calls, 4);
        assert_eq!(turn.checks, Checks { plans: 2, reviews: 2, score: Some(89.) });
        assert_eq!(next.contrast, base.contrast);
        assert!((next.exposure_ev - 0.6).abs() < 0.001);
        assert!(pixels == render(&next));
        assert!((halve(&next, &turn, "half").unwrap().0.exposure_ev - 0.5).abs() < 0.001);
    }

    #[test]
    fn a_verdict_needs_a_candidate_and_a_candidate_cannot_skip_review() {
        let base = EditRecipe::default();
        for early in [true, false] {
            let err = serve(
                request(&base, "brighten and check"),
                &AtomicBool::new(false),
                render,
                |_| {},
                |_| Ok(if early { verify("accept") } else { preview(exposure(0.5)) }),
            )
            .unwrap_err();
            assert!(matches!(err.downcast_ref(), Some(Refusal::Review)));
        }
    }

    #[test]
    fn model_failures_keep_their_category_during_planning_and_review() {
        let base = EditRecipe::default();
        for reviewing in [false, true] {
            let error = serve(
                request(&base, "lift"),
                &AtomicBool::new(false),
                render,
                |_| {},
                |report| {
                    if reviewing && matches!(report, Report::Open { .. }) {
                        return Ok(preview(exposure(0.4)));
                    }
                    Ok(serde_json::from_str(r#"{"op":"failure","reason":{"service":429}}"#)?)
                },
            )
            .unwrap_err();
            assert!(matches!(error.downcast_ref(), Some(Refusal::Service(429))));
        }
        assert!(serde_json::from_str::<Command>(r#"{"op":"failure","reason":"raw response"}"#).is_err());
    }

    #[test]
    fn a_discarded_preview_only_returns_the_photographer_facing_explanation() {
        let base = EditRecipe::default();
        for (decision, final_check, stop) in [
            ("revise", false, None),
            ("reject", false, None),
            ("revise", true, None),
            ("revise", false, Some(Command::Invalid)),
            ("revise", false, Some(Command::Reply { text: "Applied".into() })),
        ] {
            let mut calls = 0;
            let stopped = stop.is_some();
            let mut stop = stop;
            let result = serve(
                request(&base, "lift"),
                &AtomicBool::new(false),
                render,
                |_| {},
                |report| {
                    calls += 1;
                    Ok(match report {
                        Report::Open { .. } => Command::Reference { source: ReferenceRequest::First },
                        Report::Reference { .. } => {
                            Command::Sample { points: vec![(0.32, 0.43)], inspect: vec![], native: vec![] }
                        }
                        Report::Sample { .. } => preview(exposure(0.4)),
                        Report::Revise { .. } => stop.take().unwrap_or_else(|| preview(exposure(0.2))),
                        Report::Preview { .. } => Command::Verify {
                            final_check,
                            judgement: json!({
                                "decision":decision, "critique":"private", "score":31, "hint":"internal",
                                "reply":"This would lose the cloud detail."
                            })
                            .to_string(),
                        },
                        _ => panic!(),
                    })
                },
            );
            assert_eq!(
                calls,
                if stopped {
                    5
                } else if decision == "revise" && !final_check {
                    MAX_CALLS
                } else {
                    4
                }
            );
            assert!(
                matches!(result.unwrap(), Outcome::Unapplied(text, _) if text == "This would lose the cloud detail.")
            );
        }
        assert_eq!(base, EditRecipe::default());
    }

    #[test]
    fn an_invalid_replacement_keeps_the_last_rendered_trial_and_its_explanation() {
        let base = EditRecipe::default();
        let plan = exposure(0.4);
        let result = serve(
            request(&base, "edit"),
            &AtomicBool::new(false),
            render,
            |_| {},
            |report| {
                Ok(match report {
                    Report::Open { .. } => preview(plan.clone()),
                    Report::Preview { .. } => Command::Verify {
                        final_check: false,
                        judgement: json!({"decision":"revise","score":22,"critique":"private",
                        "reply":"The edges still look harsh.","hint":"private"})
                        .to_string(),
                    },
                    Report::Revise { .. } => preview(exposure(0.)),
                    _ => panic!("the only review already explained the visible defect"),
                })
            },
        )
        .unwrap();
        let Outcome::Unapplied(text, Some(saved)) = result else { panic!() };
        assert_eq!(text, "The edges still look harsh.");
        assert_eq!(saved["discarded"]["plan"], plan);
        assert_eq!(base, EditRecipe::default());
    }

    #[test]
    fn an_interrupted_review_retains_a_reproducible_trial_but_never_lands() {
        let base = EditRecipe::default();
        for series in [true, false] {
            let mut req = request(&base, "adjust");
            req.series = series;
            let result = serve(
                req,
                &AtomicBool::new(false),
                render,
                |_| {},
                |packet| {
                    Ok(match packet {
                        Report::Open { .. } => preview(exposure(0.2)),
                        Report::Preview { .. } => Command::Unreviewed,
                        _ => panic!(),
                    })
                },
            );
            if series {
                assert!(matches!(result.unwrap_err().downcast_ref(), Some(Refusal::Review)));
            } else {
                let Outcome::Unreviewed(Some(tool)) = result.unwrap() else { panic!() };
                assert_eq!(tool["discarded"]["plan"], exposure(0.2));
                assert!(tool["discarded"]["image"].is_string());
            }
        }
    }

    #[test]
    fn a_rejected_malformed_or_exhausted_review_cannot_land() {
        let base = EditRecipe::default();
        for (reply, expected) in [(judgement("reject"), 2), ("{}".to_string(), 2), (judgement("revise"), 4)] {
            let mut calls = 0;
            let error = serve(
                request(&base, "lift"),
                &AtomicBool::new(false),
                render,
                |_| {},
                |state| {
                    calls += 1;
                    Ok(if matches!(state, Report::Preview { .. }) {
                        Command::Verify { judgement: reply.clone(), final_check: false }
                    } else {
                        preview(exposure(0.4 / calls as f32))
                    })
                },
            )
            .unwrap_err();
            assert!(matches!(error.downcast_ref(), Some(Refusal::Review)));
            assert_eq!(calls, expected);
        }
        assert_eq!(base, EditRecipe::default());
    }

    #[test]
    fn malformed_plans_can_be_repaired_but_a_network_error_or_cancellation_stops_the_loop() {
        let base = EditRecipe::default();
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let Outcome::Edit((_, turn, _)) = serve(
            request(&base, "raise exposure by 0.4 EV"),
            &cancel,
            render,
            |_| {},
            |report| {
                calls += 1;
                if calls == 1 {
                    return Ok(preview(r#"{"steps":[{"step":"write","path":"anything"}]}"#.into()));
                }
                if matches!(report, Report::Preview { .. }) {
                    return Ok(verify("accept"));
                }
                assert!(matches!(report, Report::Invalid { .. }));
                Ok(preview(exposure(0.4)))
            },
        )
        .unwrap() else {
            panic!("expected edit")
        };
        assert_eq!((calls, turn.checks.plans, turn.checks.reviews), (3, 2, 1));
        for stop in [false, true] {
            calls = 0;
            let result = serve(
                request(&base, "adjust"),
                &cancel,
                render,
                |_| {},
                |_| {
                    calls += 1;
                    if !stop {
                        bail!("disconnected");
                    }
                    cancel.store(true, Ordering::Relaxed);
                    Ok(preview(exposure(0.3)))
                },
            );
            assert!(result.is_err());
            assert_eq!(calls, 1);
        }
        assert!(serve(request(&base, "adjust"), &cancel, |_| panic!(), |_| panic!(), |_| panic!()).is_err());
    }

    fn stage_set(base: &EditRecipe, values: Value) -> Result<(EditRecipe, Turn)> {
        let plan = Plan::parse(&json!({"steps":[{"step":"set","values":values}]}).to_string())?;
        let (next, turn, _) = plan.stage(&request(base, "change only these"))?;
        Ok((next, turn))
    }

    #[test]
    fn every_offered_slider_has_a_matching_writer_and_unit() {
        let base = EditRecipe { as_shot_k: Some(5000.), ..Default::default() };
        let mut req = request(&base, "which controls?");
        let schema = edit_schema(&req);
        let global = &schema["properties"]["set_global_to"];
        let local = &schema["$defs"]["region"];
        assert_eq!(global["properties"]["exposure_ev"]["maximum"], 5.);
        assert_eq!(global["properties"]["tint"]["maximum"], 150.);
        let cold = EditRecipe { as_shot_k: Some(2500.), ..Default::default() };
        let cold_schema = edit_schema(&request(&cold, "cooler"));
        let low = cold_schema["properties"]["set_global_to"]["properties"]["warmth"]["minimum"].as_f64().unwrap();
        assert!((-33. ..-32.).contains(&low));
        assert!(stage_set(&cold, json!({"warmth":-50})).is_err());
        assert_eq!(local["properties"]["exposure_ev"]["maximum"], 3.);
        assert_eq!(local["properties"]["hue"]["maximum"], 180.);
        assert_eq!(schema["properties"]["sky"]["$ref"], "#/$defs/region");
        for (target, spec) in [("global", global), ("sky", local)] {
            let offered = spec["propertyNames"]["enum"].as_array().unwrap();
            assert!(!offered.is_empty());
            for name in offered {
                let key = name.as_str().unwrap();
                assert!(!matches!(key, "as_shot_k" | "temperature_k" | "temperature" | "mask" | "confidence"));
                let is_local = target != "global";
                if key == "invert" {
                    assert!(is_local);
                    assert_eq!(spec["properties"][key]["type"], "boolean");
                    continue;
                }
                let Field::Slider(range) = fields(is_local)[key] else { continue };
                let (lo, hi) = if is_local { delta_band(key, range, true) } else { range };
                let start = if is_local { 0. } else { value(&mut base.clone(), None, key, true).unwrap() };
                for edge in [lo, hi] {
                    if edge == start {
                        continue;
                    }
                    let (mut adjusted, index) = if is_local {
                        (apply(&base, &mut [change(target, key, edge)], Some(target), false).unwrap(), Some(0))
                    } else {
                        (stage_set(&base, json!({key:edge})).unwrap().0, None)
                    };
                    adjusted.clamp();
                    let actual = value(&mut adjusted, index, key, true).unwrap();
                    assert!((actual - edge).abs() < 0.001, "{target}.{key}: {edge} became {actual}");
                }
                let mut changes = [change(target, key, 0.5)];
                let mut edited = apply(&base, &mut changes, Some(target), false).unwrap();
                assert!((changes[0].add[key] - 0.5).abs() < 0.001, "{target}.{key}");
                let final_value = value(&mut edited, changes[0].index, key, false).unwrap();
                if target == "global" {
                    let (absolute, _) = stage_set(&base, json!({key:final_value})).unwrap();
                    assert_eq!(absolute, edited, "{target}.{key}");
                } else {
                    assert_eq!(edited.masks.len(), 1);
                    assert!((final_value - 0.5).abs() < 0.001, "{target}.{key}");
                }
            }
        }
        req.target = Some("sky");
        let sky = edit_schema(&req);
        assert_eq!(sky["properties"].as_object().unwrap().len(), 1);
        assert_eq!(sky["properties"]["sky"], schema["properties"]["sky"]);
        assert!(sky["$defs"]["region"]["properties"]["invert"].is_null());
        req.target = Some("global");
        let locked = edit_schema(&req);
        assert!(locked["properties"]["sky"].is_null() && locked["properties"]["preset"].is_null());
        assert_eq!(locked["properties"]["set_global_to"], *global);
        let full = EditRecipe { masks: vec![LocalAdjustment::default(); crate::recipe::MAX_MASKS], ..base };
        let mut req = request(&full, "all slots used");
        req.target = Some("sky");
        assert_eq!(edit_schema(&req)["properties"], json!({}));
        assert!(apply(&full, &mut [change("sky", "exposure_ev", -0.6)], None, false).is_err());
    }

    #[test]
    fn incremental_writers_keep_camera_values_other_bands_and_companion_defaults() {
        let mut base = EditRecipe { as_shot_k: Some(5100.), ..Default::default() };
        base.hsl.hue[0] = 37.;
        let mut expected = base.clone();
        expected.temperature_k = Some(base.kelvin_at_warmth(22.));
        expected.hsl.hue[5] = -8.;
        expected.set_resolved("grain_size", 0.);
        expected.set_resolved("post_crop_vignette_feather", 0.);
        expected.convert_to_grayscale = true;
        expected.gray_orange = 15.;
        expected.cal_blue_sat = -8.;
        let (result, turn) = stage_set(
            &base,
            json!({"warmth":22, "hue_blue":-8, "grain_size":0,
            "post_crop_vignette_feather":0, "convert_to_grayscale":true, "gray_orange":15, "cal_blue_sat":-8}),
        )
        .unwrap();
        assert_eq!(result, expected);
        assert_eq!(turn.changes[0].add["grain_size"], -base.resolved("grain_size"));
        assert!(!turn.can_halve());
        let (colour, _) = stage_set(&result, json!({"convert_to_grayscale":false})).unwrap();
        expected.convert_to_grayscale = false;
        assert_eq!(colour, expected);
        for raw in [true, false] {
            let mut req = request(&base, "detail");
            req.raw_source = raw;
            let mut changes = [change("global", "sharpening", 7.)];
            let mut edited = prepare(&base, &mut changes, &req).unwrap();
            assert_eq!(value(&mut edited, None, "sharpening", raw).unwrap(), base.capture_sharpening(raw) + 7.);
            let (state, _) = task(&req, &visible(render(&base), &base));
            assert_eq!(
                state["current"].get("sharpening").cloned(),
                raw.then(|| json!(base.capture_sharpening(raw)))
            );
            assert_eq!(state["current"]["grain_size"], base.resolved("grain_size"));
            for key in ["grain", "post_crop_vignette", "lens_vignette"] {
                assert_eq!(state["current"][key], 0.);
            }
        }
    }

    #[test]
    fn a_curve_and_a_partial_grade_preserve_the_remaining_recipe_and_session() {
        let channel = vec![CurvePoint { input: 0, output: 7 }, CurvePoint { input: 255, output: 251 }];
        let mut base = EditRecipe {
            crop: Some(crate::recipe::Crop { left: 0.1, top: 0.1, right: 0.9, bottom: 0.8 }),
            contrast: 18.,
            red_curve: channel.clone(),
            green_curve: channel.clone(),
            masks: vec![LocalAdjustment { texture: 12., ..Default::default() }],
            ..Default::default()
        };
        base.color_grade.highlight_hue = 54.;
        base.color_grade.highlight_sat = 18.;
        base.color_grade.balance = -5.;
        let (result, turn) = stage_set(
            &base,
            json!({
                "blue_curve":channel, "red_curve":[], "color_grade":{"shadow_hue":215, "shadow_sat":12},
                "exposure_ev":0.25,
            }),
        )
        .unwrap();
        let mut expected = base.clone();
        expected.blue_curve = channel.clone();
        expected.red_curve.clear();
        expected.color_grade.shadow_hue = 215.;
        expected.color_grade.shadow_sat = 12.;
        expected.exposure_ev = 0.25;
        assert_eq!(result, expected);
        assert_eq!(turn.adjustments().collect::<Vec<_>>(), [("global", "exposure_ev", 0.25)]);
        assert_eq!(turn.settings().count(), 3);
        assert!(turn.only_target("global") && !turn.can_halve());
        assert!(halve(&result, &turn, "half").is_err());
        let receipt = turn.receipt();
        assert_eq!(receipt["changes"][0]["set"]["blue_curve"], json!(channel));
        let restored = Turn::from_receipt(&receipt, "token").unwrap();
        assert_eq!(restored.receipt(), receipt);
        assert!(!restored.can_halve());
        let (local, local_turn, _) = Plan::parse(
            &json!({"steps":[
                {"step":"adjust","target":"sky","add":{"exposure_ev":-0.4},"set":{"main_curve":channel}},
                {"step":"adjust","target":"sky","add":{},"set":{"red_curve":channel}}
            ]})
            .to_string(),
        )
        .unwrap()
        .stage(&request(&result, "sky only"))
        .unwrap();
        assert_eq!(local.masks.len(), 2);
        assert_eq!(local.masks[0], base.masks[0]);
        assert_eq!(local.masks[1].red_curve, channel);
        assert_eq!(local.masks[1].main_curve, channel);
        assert_eq!(local.masks[1].exposure_ev, -0.4);
        assert!(local_turn.only_target("sky"));
        assert_eq!(local_turn.receipt()["indices"], json!([1]));
    }

    #[test]
    fn review_compares_brightness_in_the_same_part_of_the_same_frame() {
        let base = EditRecipe::default();
        let before = DynamicImage::ImageRgb8(render(&base));
        let after = DynamicImage::ImageRgb8(RgbImage::from_fn(24, 16, |_, y| {
            image::Rgb(
                [if y < 6 {
                    120
                } else if y > 9 {
                    85
                } else {
                    100
                }; 3],
            )
        }));
        let grid = luma_change(&base, &base, &before, &after).unwrap();
        assert_eq!(grid[0], [20; 3]);
        assert_eq!(grid[2], [-15; 3]);
        for moved in [
            EditRecipe { straighten_deg: 3., ..Default::default() },
            EditRecipe { lens_distortion: -15., ..Default::default() },
            EditRecipe { quarter_turns: 2, ..Default::default() },
            EditRecipe {
                crop: Some(crate::recipe::Crop { left: 0., top: 0., right: 0.9, bottom: 1. }),
                ..Default::default()
            },
        ] {
            assert!(luma_change(&base, &moved, &before, &after).is_none());
        }
    }

    #[test]
    fn inactive_settings_go_back_to_pi_without_an_undo_step_or_a_fake_review() {
        let base = EditRecipe::default();
        let mut calls = 0;
        let outcome = serve(
            request(&base, "larger grain"),
            &AtomicBool::new(false),
            render,
            |_| {},
            |report| {
                calls += 1;
                match report {
                    Report::Open { .. } => {
                        Ok(preview(json!({"steps":[{"step":"set","values":{"grain_size":42}}]}).to_string()))
                    }
                    Report::Invalid { reason, .. } => {
                        assert!(reason.contains("No visible change"));
                        Ok(Command::Reply { text: "Would you like to add grain?".into() })
                    }
                    _ => panic!("an inactive slider must not reach the reviewer"),
                }
            },
        )
        .unwrap();
        assert!(matches!(outcome, Outcome::Reply(..)));
        assert_eq!(calls, 2);
        assert_eq!(base, EditRecipe::default());
    }

    #[test]
    fn every_bad_field_aborts_the_candidate_and_pi_can_repair_or_ask() {
        let base = EditRecipe { contrast: 12., ..Default::default() };
        for (bad, path) in [
            (json!({"tone_curve":[{"input":1, "output":7}]}), "tone_curve"),
            (json!({"blue_curve":[{"input":1,"output":7},{"input":1,"output":8}]}), "blue_curve"),
            (json!({"red_curve":[{"input":12,"output":7},{"input":9,"output":8}]}), "red_curve"),
            (json!({"green_curve":[{"input":0,"output":300}]}), "green_curve"),
            (json!({"color_grade":{"shadow_hue":400}}), "color_grade.shadow_hue"),
            (json!({"color_grade":{"unknown":20}}), "color_grade.unknown"),
            (json!({"color_grade":{"shadow_sat":"heavy"}}), "color_grade.shadow_sat"),
            (json!({"convert_to_grayscale":1}), "convert_to_grayscale"),
            (json!({"post_crop_vignette_style":1.5}), "post_crop_vignette_style"),
            (json!({"post_crop_vignette_style":8}), "post_crop_vignette_style"),
            (json!({"as_shot_k":10000}), "as_shot_k"),
            (json!({"exposure_ev":5.1}), "exposure_ev"),
        ] {
            let err = stage_set(&base, bad).unwrap_err();
            assert!(err.to_string().contains(path), "{err}");
            assert!(matches!(err.downcast_ref(), Some(Refusal::Unsupported)));
        }
        let bad = json!({"steps":[{"step":"set","values":{"contrast":19}},
            {"step":"adjust","target":"sky","add":{"vibrance":8}}]})
        .to_string();
        for ask in [true, false] {
            let mut called = 0;
            let result = serve(
                request(&base, "  Is this right?  "),
                &AtomicBool::new(false),
                render,
                |_| {},
                |report| {
                    called += 1;
                    match report {
                        Report::Open { .. } => Ok(preview(bad.clone())),
                        Report::Invalid { reason, .. } => {
                            assert!(reason.contains("sky.vibrance"), "{reason}");
                            Ok(if ask {
                                Command::Reply { text: "Which area?".into() }
                            } else {
                                preview(exposure(0.3))
                            })
                        }
                        Report::Preview { .. } => Ok(verify("accept")),
                        _ => unreachable!(),
                    }
                },
            )
            .unwrap();
            if ask {
                assert!(matches!(result, Outcome::Reply(..)));
                assert_eq!(called, 2);
            } else {
                let Outcome::Edit((edited, turn, _)) = result else { panic!() };
                assert_eq!(edited, EditRecipe { exposure_ev: 0.3, ..base.clone() });
                assert_eq!(turn.request, "  Is this right?  ");
                assert_eq!(called, 3);
            }
        }
    }

    #[test]
    fn set_distinguishes_explicit_zero_from_the_camera_default_and_from_relative_changes() {
        let base = EditRecipe { contrast: 18., exposure_ev: 0.4, ..Default::default() };
        let req = request(&base, "set sharpening and contrast to zero and increase exposure by 0.6");
        let plan = Plan::parse(
            r#"{"steps":[{"step":"set","values":{"sharpening":0,"contrast":0}},
            {"step":"adjust","target":"global","add":{"exposure_ev":0.6}}]}"#,
        )
        .unwrap();
        let (result, turn, _) = plan.stage(&req).unwrap();
        assert_eq!(result.exposure_ev, 1.);
        assert_eq!(result.contrast, 0.);
        assert_eq!(result.capture_sharpening(true), 0.);
        let (half, _) = halve(&result, &turn, "half").unwrap();
        assert_eq!(half.contrast, 9.);
        assert_eq!(half.capture_sharpening(true), base.capture_sharpening(true) / 2.);
        let set = Plan::parse(r#"{"steps":[{"step":"set","values":{"exposure_ev":0.6}}]}"#).unwrap();
        assert_eq!(set.stage(&req).unwrap().0.exposure_ev, 0.6);
    }

    #[test]
    fn an_already_met_setting_does_not_cancel_an_independent_edit() {
        let base = EditRecipe { contrast: 100., convert_to_grayscale: true, ..Default::default() };
        let req = request(&base, "reframe");
        let crop = json!({"step":"frame","crop":{"left":0.1,"right":0.8,"top":0.2,"bottom":0.9}});
        let same = json!({"step":"set","values":{"contrast":100,"convert_to_grayscale":true}});
        let stage = |steps: Value| Plan::parse(&json!({"steps":steps}).to_string()).unwrap().stage(&req);
        let (edited, applied, _) = stage(json!([crop,same])).unwrap();
        assert_eq!(edited, stage(json!([crop])).unwrap().0);
        assert!(applied.crop.is_some() && applied.changes.is_empty());
        assert!(stage(json!([same])).is_err());
        assert!(stage(json!([crop,{"step":"set","values":{"contrast":150}}])).is_err());
        assert!(stage(json!([crop,{"step":"adjust","target":"global","add":{"contrast":5}}])).is_err());
    }

    #[test]
    fn review_can_see_a_slider_already_at_the_limit_beside_a_visible_change() {
        let base = EditRecipe { contrast: 100., ..Default::default() };
        let plan = json!({"steps":[{"step":"adjust","target":"global","add":{"contrast":10,"exposure_ev":0.3}}]});
        let Outcome::Edit((next, turn, _)) = serve(
            request(&base, "increase both"),
            &AtomicBool::new(false),
            render,
            |_| {},
            |report| match report {
                Report::Open { .. } => Ok(preview(plan.to_string())),
                Report::Preview { evidence, .. } => {
                    assert_eq!(evidence["applied"]["changes"][0]["limited"]["contrast"], 10.);
                    assert_eq!(evidence["verified"][0]["delta"]["contrast"], 0.);
                    assert_eq!(evidence["verified"][0]["final_values"]["contrast"], 100.);
                    Ok(verify("accept"))
                }
                _ => panic!("unexpected step"),
            },
        )
        .unwrap() else {
            panic!("expected edit")
        };
        assert_eq!(next.contrast, base.contrast);
        assert_eq!(turn.adjustments().collect::<Vec<_>>(), vec![("global", "exposure_ev", 0.3)]);
    }

    #[test]
    fn one_numeric_step_does_not_prove_that_the_entire_request_was_met() {
        let base = EditRecipe::default();
        let mut reviews = 0;
        let Outcome::Edit((result, turn, _)) = serve(
            request(&base, "全图曝光提高 0.3 EV，再暖一点"),
            &AtomicBool::new(false),
            render,
            |_| {},
            |report| {
                if matches!(report, Report::Preview { .. }) {
                    reviews += 1;
                    return Ok(verify(if reviews == 1 { "revise" } else { "accept" }));
                }
                if reviews == 0 {
                    return Ok(preview(exposure(0.3)));
                }
                assert!(matches!(report, Report::Revise { .. }));
                Ok(preview(
                    r#"{"steps":[{"step":"adjust","target":"global","add":{"exposure_ev":0.3,"warmth":10}}]}"#
                        .into(),
                ))
            },
        )
        .unwrap() else {
            panic!("expected edit")
        };
        assert_eq!((turn.checks.plans, turn.checks.reviews), (2, 2));
        assert_eq!(result.exposure_ev, 0.3);
        assert!(result.warmth() > base.warmth());
    }

    #[test]
    fn a_detail_reports_local_extrema_and_original_scale_without_assuming_subject_boundaries() {
        let frame = DynamicImage::ImageRgb8(RgbImage::from_fn(10, 8, |x, y| {
            image::Rgb([if (2..6).contains(&x) && (1..3).contains(&y) { 180 } else { 20 }; 3])
        }));
        let split = inspect_tones(&frame, (3, 5), (20, 16), Some((400, 320)));
        assert_eq!(split["min_max"], json!([20, 180]));
        assert_eq!(split["above"]["approx_full_px"], json!([80, 40]));
        assert_eq!(split["above"]["bounds"]["left"], 0.25);
        assert_eq!(split["at_or_below"]["approx_full_px"], json!([200, 160]));
        let flat = inspect_tones(&DynamicImage::new_rgb8(1, 1), (0, 0), (1, 1), None);
        assert!(flat["above"].is_null());
        assert!(flat["at_or_below"]["approx_full_px"].is_null());
    }

    #[test]
    fn change_map_uses_actual_colour_differences_and_combines_local_footprints() {
        let original = DynamicImage::ImageRgb8(RgbImage::from_pixel(3, 1, image::Rgb([80, 80, 80])));
        let mut map = [0; 3];
        for values in [[0, 18, 2], [0, 7, 12]] {
            let trial = DynamicImage::ImageRgb8(RgbImage::from_fn(3, 1, |x, _| {
                image::Rgb([80, 80, 80 - values[x as usize]])
            }));
            pixel_effect(&original, &trial, "mask", true, Some(&mut map)).unwrap();
        }
        assert_eq!(map, [0, 18, 12]);
        let marked = change_overlay(&original, &map).into_rgb8();
        assert_eq!(marked.get_pixel(0, 0).0, [80; 3]);
        assert!(marked.get_pixel(1, 0)[0] > marked.get_pixel(2, 0)[0]);
        assert!(marked.get_pixel(2, 0)[0] > marked.get_pixel(2, 0)[1]);
    }

    #[test]
    fn channel_spread_distinguishes_grey_subtle_tint_and_local_colour() {
        let mut frame = RgbImage::from_pixel(4, 4, image::Rgb([140; 3]));
        let measure = |f| measurements(&DynamicImage::ImageRgb8(f))["rgb_spread"].clone();
        assert_eq!(measure(frame.clone())["peak"], 0);
        frame.put_pixel(1, 0, image::Rgb([140, 139, 140]));
        let subtle = measure(frame.clone());
        assert_eq!(subtle["peak"], 1);
        assert!(subtle["bounds"].is_null());
        frame.put_pixel(2, 1, image::Rgb([148, 140, 144]));
        let local = measure(frame);
        assert_eq!(local["pixels_at_least_8"], 1);
        assert_eq!(local["nearest_band_counts"].as_object().unwrap().values().next().unwrap(), 1);
        let full = DynamicImage::ImageRgb8(RgbImage::from_fn(1400, 4, |x, y| {
            image::Rgb(if x == 21 && y == 2 { [255, 128, 80] } else { [20; 3] })
        }));
        let stats = measurements(&full);
        assert_eq!(stats["channel_255_pixels"], json!([1, 0, 0]));
        assert_eq!(stats["luma_min_max"], json!([20, 161]));
        assert_eq!(local["bounds"], json!({"left":0.5,"right":0.75,"top":0.25,"bottom":0.5}));
    }

    #[test]
    fn moving_a_flat_endpoint_is_distinct_from_restoring_tones() {
        let strip = |values: [u8; 8]| {
            DynamicImage::ImageRgb8(RgbImage::from_fn(8, 1, |x, _| image::Rgb([values[x as usize]; 3])))
        };
        let before = strip([0, 0, 0, 1, 254, 255, 255, 255]);
        let after = strip([8, 8, 12, 18, 202, 180, 180, 180]);
        assert!(endpoint_changes(&before, &before).is_empty());
        assert_eq!(
            endpoint_changes(&before, &after),
            [
                json!({"from":0,"pixels":3,"mode":8,"pixels_at_mode":2}),
                json!({"from":255,"pixels":3,"mode":180,"pixels_at_mode":3}),
            ]
        );
    }

    #[test]
    fn review_sees_the_visible_crop_even_when_the_full_frame_is_unchanged() {
        let base = EditRecipe::default();
        let mut req = request(&base, "crop to square");
        req.fit_crop = &|next, action| {
            assert!(matches!(action, CropGesture::Fit(1.)));
            next.crop = Some(crate::recipe::Crop { left: 1. / 6., top: 0., right: 5. / 6., bottom: 1. });
            Ok(())
        };
        let Outcome::Edit((next, turn, full)) = serve(
            req,
            &AtomicBool::new(false),
            render,
            |_| {},
            |report| {
                let dimensions = |b64: String| {
                    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
                    let image = image::load_from_memory(&bytes).unwrap();
                    (image.width(), image.height())
                };
                match report {
                    Report::Open { before, .. } => {
                        assert_eq!(dimensions(before), (24, 16));
                        Ok(preview(r#"{"steps":[{"step":"frame","aspect":"1:1"}]}"#.into()))
                    }
                    Report::Preview { after, .. } => {
                        assert_eq!(dimensions(after), (16, 16));
                        Ok(verify("accept"))
                    }
                    _ => panic!(),
                }
            },
        )
        .unwrap() else {
            panic!("expected edit")
        };
        assert_eq!(full, render(&base));
        assert_eq!(turn.checks.reviews, 1);
        assert_eq!(turn.aspect.as_deref(), Some("1:1"));
        assert!(halve(&next, &turn, "half").is_err());
    }

    #[test]
    fn repairs_use_visible_coordinates_and_each_must_change_the_picture_independently() {
        let base = EditRecipe { crop: Some(Crop { left: 0.5, ..FULL_FRAME }), ..Default::default() };
        let req = request(&base, "repair");
        let picture = |recipe: &EditRecipe| {
            let level = (120. + 20. * recipe.exposure_ev) as u8;
            let mut image = RgbImage::from_pixel(240, 160, image::Rgb([level; 3]));
            for (x, y) in [(150, 80), (210, 48)] {
                image.put_pixel(x, y, image::Rgb([7; 3]));
            }
            let spots = crate::render::retouch_spots(recipe, 240, 160);
            crate::retouch::heal_image(&mut image, &spots);
            image
        };
        let patch = |x: f32, y: f32, r: f32| json!({"step":"heal","x":x,"y":y,"radius":r});
        let plan = |second| {
            Plan::parse(
                &json!({"steps":[
                     patch(0.25,0.5,0.05),second,{"step":"adjust","target":"global","add":{"exposure_ev":0.5}}
                ]})
                .to_string(),
            )
            .unwrap()
        };
        let before = visible(picture(&base), &base);
        let check = |second| -> Result<_> {
            let (mut next, turn, _) = plan(second).stage(&req)?;
            let after = visible(picture(&next), &next);
            let (details, overlay) =
                verify_tools(&req, &turn, &mut next, None, (&before, &after), &picture, &AtomicBool::new(false))?;
            assert!(overlay.is_none());
            Ok((next, turn, details))
        };
        let (next, turn, details) = check(patch(0.75, 0.3, 0.05)).unwrap();
        let spots = crate::render::retouch_spots(&next, 240, 160);
        assert_eq!(spots.len(), 2);
        assert_eq!((spots[0].cx, spots[0].cy), (0.625, 0.5));
        let settings = req.settings(&next);
        let previous = &settings["recent_spots"][1];
        assert_eq!(previous["index"], 1);
        assert_eq!(previous["x"], 0.25);
        assert_eq!(previous["y"], 0.5);
        assert!((previous["approx_radius"].as_f64().unwrap() - 0.05).abs() < 0.001);
        let mut repair = request(&base, "repair");
        let develop = |r: &EditRecipe| Ok(visible(picture(r), r));
        repair.develop = &develop;
        let result = serve(
            repair,
            &AtomicBool::new(false),
            picture,
            |_| {},
            |message| {
                Ok(match message {
                    Report::Open { .. } => {
                        preview(json!({"steps":[patch(0.25,0.5,0.05),patch(0.75,0.3,0.05)]}).to_string())
                    }
                    Report::Preview { evidence, .. } => {
                        let pairs = evidence["native_pairs"].as_array().unwrap();
                        assert_eq!(pairs.len(), 2);
                        assert_eq!(pairs[0]["from"], json!([0.25, 0.5]));
                        assert_eq!(pairs[1]["patch_tones"].as_array().unwrap().len(), 2);
                        verify("accept")
                    }
                    _ => panic!("expected full resolution checks without separate zoom"),
                })
            },
        )
        .unwrap();
        assert!(matches!(result, Outcome::Edit(..)));
        assert!((spots[0].radius * 160. - 6.).abs() < 0.001);
        let pixels = picture(&next);
        for x in [(150, 80), (210, 48)] {
            assert!(pixels.get_pixel(x.0, x.1)[0] > 120);
        }
        assert_eq!(details.len(), 3);
        assert_eq!(details[1]["repair_index"], 0);
        assert_eq!(details[2]["repair_index"], 1);
        assert_eq!(details[2]["luma_span"], json!([123, 0]));
        let pair =
            base64::engine::general_purpose::STANDARD.decode(details[2]["detail_pair"].as_str().unwrap()).unwrap();
        let pair = image::load_from_memory(&pair).unwrap().into_luma8();
        assert_eq!(pair.dimensions(), (320, 320));
        let enhanced = image::imageops::crop_imm(&pair, 0, 160, 320, 160).to_image();
        assert!(*enhanced.as_raw().iter().max().unwrap() > 250);
        assert!(*enhanced.as_raw().iter().min().unwrap() < 5);
        assert!(image::imageops::crop_imm(&pair, 0, 0, 160, 160).to_image().as_raw().iter().min().unwrap() < &60);
        assert!(
            image::imageops::crop_imm(&pair, 160, 0, 160, 160).to_image().as_raw().iter().min().unwrap() > &100
        );
        assert!(details[1]["bounds"]["right"].as_f64().unwrap() < 0.5);
        assert!(details[2]["bounds"]["left"].as_f64().unwrap() > 0.5);
        assert!(!turn.only_target("global"));
        let saved = Turn::from_receipt(&turn.receipt(), "test").unwrap();
        assert_eq!(saved.repair_count(), 2);
        let (reduced, change) = halve(&next, &saved, "reduce").unwrap();
        assert_eq!(reduced.retouch, next.retouch);
        assert_eq!(change.repair_count(), 0);
        assert_eq!(controls(&next, true)["repair_count"], 2);
        let portable = preset_contents(&next, false);
        assert_eq!(portable["omitted"]["spot_repairs"], 2);
        assert_eq!(portable["global"]["exposure_ev"], 0.5);
        assert_eq!(portable["omitted"]["geometry"], true);
        assert!(crate::recipe_library::preset(&next).0.retouch.is_empty());
        assert!(check(patch(0.75, 0.9, 0.05)).is_err());
        assert!(check(patch(0.75, 0.3, 0.9)).is_err());
        assert!(check(patch(-0.1, 0.3, 0.05)).is_err());
        let mut locked = request(&base, "locked");
        locked.target = Some("global");
        assert!(edit_schema(&locked)["properties"]["heal_spots"].is_null());
        assert!(plan(patch(0.75, 0.3, 0.05)).stage(&locked).is_err());
    }

    #[test]
    fn preset_summary_follows_saved_white_balance_and_explicit_zeros() {
        let mut recipe = EditRecipe { temperature_k: Some(5000.), ..Default::default() };
        recipe.set_resolved("post_crop_vignette_mid", 0.);
        let absolute = preset_contents(&recipe, false);
        assert_eq!(absolute["relative_warmth"], false);
        assert_eq!(absolute["global"]["temperature_k"], 5000.);
        assert!(absolute["global"]["warmth"].is_null());
        assert_eq!(absolute["global"]["post_crop_vignette_mid"], 0);
        recipe.as_shot_k = Some(5000.);
        let relative = preset_contents(&recipe, false);
        assert_eq!(relative["relative_warmth"], true);
        assert_eq!(relative["global"]["warmth"], 0.);
        assert!(relative["global"]["temperature_k"].is_null());
    }

    #[test]
    fn faint_residue_is_visible_on_a_shared_scale_even_when_the_mark_survives() {
        let picture = |level| {
            DynamicImage::ImageRgb8(RgbImage::from_fn(24, 24, |x, y| {
                image::Rgb([if (10..14).contains(&x) && (10..14).contains(&y) { level } else { 125 }; 3])
            }))
        };
        let (pair, span, area, tones) = repair_detail(&picture(113), &picture(119), [10, 10, 14, 14]).unwrap();
        assert_eq!((area.left, area.bottom), (8. / 24., 16. / 24.));
        let (_, _, _, edge) = detail_window(&picture(113), 0, 23, 6);
        assert_eq!((edge.left, edge.top, edge.right, edge.bottom), (0., 0.75, 0.25, 1.));
        assert_eq!(span, [12, 6]);
        assert_eq!(tones[0]["dark"][0], 113);
        assert_eq!(tones[1]["dark"][0], 119);
        assert_eq!(tones[1]["mid"], 125);
        assert_eq!(tones[0]["dark"][1], tones[1]["dark"][1]);
        assert_eq!(tones[0]["dark"][2], tones[1]["dark"][2]);
        let bytes = base64::engine::general_purpose::STANDARD.decode(pair).unwrap();
        let img = image::load_from_memory(&bytes).unwrap().to_luma8();
        let center = |x, y| img.get_pixel(x, y)[0];
        assert!(center(80, 80).abs_diff(113) < 4 && center(240, 80).abs_diff(119) < 4);
        assert!(center(80, 240) < 4 && center(240, 240).abs_diff(127) < 4);
        assert!(center(17, 175) > 250 && center(177, 175) > 250);
    }

    #[test]
    fn measured_bounds_isolate_each_adjustment_in_the_visible_crop() {
        let base = EditRecipe {
            crop: Some(crate::recipe::Crop { left: 0.5, top: 0., right: 1., bottom: 1. }),
            ..Default::default()
        };
        let req = request(&base, "two changes");
        let mut turn = Turn::default();
        turn.group(change("subject", "exposure_ev", 0.6)).unwrap();
        turn.group(change("global", "contrast", 10.)).unwrap();
        let mut next = apply(&base, &mut turn.changes, None, false).unwrap();
        let render = |r: &EditRecipe| {
            RgbImage::from_fn(16, 8, |x, y| {
                let level = 100 + r.contrast as u8;
                let blue = if !r.masks.is_empty() && (10..12).contains(&x) && y >= 5 { 1 } else { 0 };
                image::Rgb([level, level, level + blue])
            })
        };
        let before = visible(render(&base), &base);
        let after = visible(render(&next), &next);
        let (results, overlay) =
            verify_tools(&req, &turn, &mut next, None, (&before, &after), &render, &AtomicBool::new(false))
                .unwrap();
        assert!(overlay.is_some());
        assert_eq!(results[0]["changed_pixels"], 6);
        assert_eq!(results[0]["mean_abs_rgb"], json!(1.0_f32 / 3.0));
        assert_eq!(results[0]["abs_rgb_3x3"][0], json!([0., 0., 0.]));
        assert_eq!(results[0]["abs_rgb_3x3"][2][0], json!(1.0_f32 / 9.0));
        assert_eq!(results[0]["abs_rgb_3x3"][1][2], json!(0.));
        assert_eq!(results[0]["active_after"], true);
        let colour = &results[0]["affected_colour"];
        assert_eq!(colour["without"]["rgb"], json!([110., 110., 110.]));
        assert!(colour["without"]["hue_deg"].is_null());
        assert!(colour["without"]["nearest_band"].is_null());
        assert_eq!(colour["with"]["nearest_band"], "Blue");
        assert_eq!(colour["with"]["rgb"], json!([110., 110., 111.]));
        assert!((colour["with"]["hue_deg"].as_f64().unwrap() - 240.).abs() < 0.01);
        assert_eq!(results[0]["bounds"], json!({"left":0.25,"top":0.625,"right":0.5,"bottom":1.0}));
        assert_eq!(results[1]["changed_pixels"], 64);
        assert_eq!(results[1]["abs_rgb_3x3"], json!(([[10.; 3]; 3])));
        assert_eq!(results[1]["bounds"], json!({"left":0.0,"top":0.0,"right":1.0,"bottom":1.0}));
    }

    #[test]
    fn a_change_outside_the_crop_does_not_pass_on_another_tools_pixels() {
        let base = EditRecipe {
            crop: Some(crate::recipe::Crop { left: 0., top: 0.5, right: 1., bottom: 1. }),
            ..Default::default()
        };
        let req = request(&base, "sky and contrast");
        let mut turn = Turn::default();
        turn.group(change("sky", "exposure_ev", -0.6)).unwrap();
        turn.group(change("global", "contrast", 10.)).unwrap();
        let mut next = apply(&base, &mut turn.changes, None, false).unwrap();
        let render = |r: &EditRecipe| {
            RgbImage::from_fn(24, 16, |_, y| {
                let level = 100. + r.contrast;
                let sky = if y < 8 && !r.masks.is_empty() { 15. } else { 0. };
                image::Rgb([(level - sky) as u8; 3])
            })
        };
        let before = visible(render(&base), &base);
        let after = visible(render(&next), &next);
        assert!(before != after);
        let error =
            verify_tools(&req, &turn, &mut next, None, (&before, &after), &render, &AtomicBool::new(false))
                .unwrap_err();
        assert!(matches!(error.downcast_ref(), Some(Refusal::Area)));
    }

    #[test]
    fn tools_cannot_write_save_retarget_or_open_an_arbitrary_file() {
        let base = EditRecipe::default();
        let preset = EditRecipe { contrast: 4., ..Default::default() };
        let mut req = request(&base, "set exposure to one stop and keep the crop");
        for bad in [
            r#"{"step":"frame","aspect":"0:1"}"#,
            r#"{"step":"preset","name":"unknown"}"#,
            r#"{"step":"set","values":{"exposure_ev":1}}"#,
            r#"{"step":"save"}"#,
            r#"{"step":"export","path":"out.jpg"}"#,
            r#"{"step":"adjust","target":"global","add":{"sharp":20}}"#,
            r#"{"step":"adjust","target":"global","add":{"exposure_ev":2},"index":0}"#,
        ] {
            let json =
                format!(r#"{{"steps":[{{"step":"adjust","target":"global","add":{{"exposure_ev":1}}}},{bad}]}}"#);
            assert!(Plan::parse(&json).and_then(|p| p.stage(&req)).is_err(), "{bad}");
        }
        let one = Plan::parse(r#"{"steps":[{"step":"set","values":{"contrast":170}}]}"#).unwrap();
        assert!(one.stage(&req).is_err());
        let lookup = |name: &str| {
            ensure!(name == "named", Refusal::Preset);
            Ok(preset.clone())
        };
        req.preset = &lookup;
        let plan = Plan::parse(r#"{"steps":[{"step":"preset","name":"named"}]}"#).unwrap();
        assert_eq!(plan.stage(&req).unwrap().0, preset);
        for name in ["other", "../named"] {
            let plan = Plan::parse(&json!({"steps":[{"step":"preset","name":name}]}).to_string()).unwrap();
            assert!(plan.stage(&req).is_err());
        }
        req.target = Some("sky");
        req.text = "crop to 4:5 and set contrast to 20";
        for plan in [
            r#"{"steps":[{"step":"frame","aspect":"4:5"}]}"#,
            r#"{"steps":[{"step":"preset","name":"named"}]}"#,
            r#"{"steps":[{"step":"set","values":{"contrast":20}}]}"#,
        ] {
            assert!(Plan::parse(plan).unwrap().stage(&req).is_err());
        }
        assert_eq!(base, EditRecipe::default());
    }

    #[test]
    fn a_named_look_reports_the_resolved_settings_even_with_no_slider_changes() {
        let base = EditRecipe::default();
        for extra in [false, true] {
            let mut req = request(&base, "use the saved look");
            req.preset = &|_| Ok(EditRecipe { exposure_ev: 0.5, ..Default::default() });
            let mut steps = vec![json!({"step":"preset","name":"named"})];
            if extra {
                steps.push(json!({"step":"adjust","target":"global","add":{"exposure_ev":0.25}}));
            }
            let outcome = serve(
                req,
                &AtomicBool::new(false),
                render,
                |_| {},
                |report| match report {
                    Report::Open { .. } => Ok(preview(json!({"steps":steps}).to_string())),
                    Report::Preview { evidence, .. } => {
                        assert_eq!(evidence["applied"]["preset"], "named");
                        assert_eq!(evidence["preset_result"]["exposure_ev"], if extra { 0.75 } else { 0.5 });
                        assert_eq!(evidence["verified"].as_array().unwrap().len(), usize::from(extra));
                        Ok(verify("accept"))
                    }
                    _ => panic!("unexpected step"),
                },
            )
            .unwrap();
            assert!(matches!(outcome, Outcome::Edit(_)));
        }
    }

    #[test]
    fn only_explicit_editor_state_constrains_a_tool() {
        let base = EditRecipe { contrast: -10., ..Default::default() };
        for text in ["把全图对比度设为 18", "Crop to 4:5", "没有感觉"] {
            let mut req = request(&base, text);
            let make_plan = || Plan::parse(r#"{"steps":[{"step":"set","values":{"contrast":20}}]}"#).unwrap();
            assert_eq!(make_plan().stage(&req).unwrap().0.contrast, 20.);
            req.target = Some("sky");
            assert!(make_plan().stage(&req).is_err());
        }
    }

    #[test]
    fn a_question_or_an_identical_revision_is_not_an_edit() {
        let base = EditRecipe::default();
        let mut calls = 0;
        let result = serve(
            request(&base, "lighter"),
            &AtomicBool::new(false),
            render,
            |_| {},
            |report| {
                calls += 1;
                Ok(match report {
                    Report::Open { .. } | Report::Revise { .. } => preview(exposure(0.3)),
                    Report::Preview { .. } => verify("revise"),
                    Report::Invalid { exhausted: true, reason } => {
                        assert!(reason.contains("already discarded"));
                        Command::Reply { text: "Which area?".into() }
                    }
                    _ => panic!("identical preview cannot be submitted a third time"),
                })
            },
        );
        assert!(matches!(result.unwrap(), Outcome::Unapplied(text, _) if text == "Which area?"));
        assert_eq!(calls, 4);
        assert!(Plan::parse(r#"{"steps":[],"ask":"Which area?\n"}"#).is_err());
    }

    #[test]
    fn half_uses_the_effective_delta_and_leaves_the_other_edits_alone() {
        let base = EditRecipe {
            exposure_ev: 0.7,
            contrast: 93.,
            masks: vec![LocalAdjustment::default()],
            ..Default::default()
        };
        let mut changes = [change("global", "contrast", 20.), change("face", "exposure_ev", 0.6)];
        let adjusted = apply(&base, &mut changes, None, false).unwrap();
        assert_eq!(adjusted.contrast, 100.);
        assert_eq!(changes[0].limited["contrast"], 20.);
        assert_eq!(changes[0].add["contrast"], 7.);
        let turn = Turn { request: "a".into(), changes: changes.to_vec(), ..Default::default() };
        let (half, turn) = halve(&adjusted, &turn, "half").unwrap();
        assert_eq!(half.contrast, 96.5);
        assert!(turn.adjustments().any(|(t, k, d)| t == "global" && k == "contrast" && d == -3.5));
        assert_eq!(half.exposure_ev, base.exposure_ev);
        assert_eq!(half.masks[0], base.masks[0]);
        assert_eq!(half.masks[1].exposure_ev, 0.3);
        let (quarter, _) = halve(&half, &turn, "half").unwrap();
        assert_eq!(quarter.masks[1].exposure_ev, 0.15);
        assert_eq!(quarter.contrast, 94.75);
    }

    #[test]
    fn halve_observes_the_skin_guard_when_it_limits_a_face_edit() {
        let base = EditRecipe::default();
        let mut changes = vec![change("face", "warmth", 90.)];
        let next = apply(&base, &mut changes, Some("face"), true).unwrap();
        let added = next.masks[0].temperature;
        assert!(added > 0. && added < 90.);
        let turn = Turn { request: "warm".into(), changes, ..Default::default() };
        assert_eq!(turn.adjustments().next(), Some(("face", "warmth", added)));
        let (half, _) = halve(&next, &turn, "half").unwrap();
        assert_eq!(half.masks[0].temperature, added * 0.5);
    }

    #[test]
    fn inverting_a_new_mask_cannot_retarget_a_locked_or_existing_layer() {
        let base = EditRecipe::default();
        let mut sky = change("sky", "shadows", 10.);
        sky.invert = true;
        assert!(apply(&base, &mut [sky.clone()], Some("sky"), false).is_err());
        let mut changes = vec![sky.clone()];
        let next = apply(&base, &mut changes, None, false).unwrap();
        assert!(next.masks[0].net_inverted());
        let mut turn = Turn { changes, ..Default::default() };
        assert!(turn.inverted("sky"));
        assert!(!turn.only_target("sky"));
        assert!(turn.group(change("sky", "contrast", 3.)).is_err());
        let (half, _) = halve(&next, &turn, "half").unwrap();
        assert!(half.masks[0].net_inverted());
        assert_eq!(half.masks[0].shadows, 5.);
        sky.target = "global".into();
        assert!(apply(&base, &mut [sky.clone()], None, false).is_err());
        sky.target = "layer 1".into();
        sky.index = Some(0);
        assert!(apply(&next, &mut [sky], None, false).is_err());
    }

    #[test]
    fn separate_dials_on_one_area_share_a_single_mask_and_never_stack_twice() {
        let mut turn = Turn::default();
        turn.group(change("sky", "warmth", 10.)).unwrap();
        turn.group(change("sky", "highlights", -25.)).unwrap();
        let adjusted = apply(&EditRecipe::default(), &mut turn.changes, Some("sky"), false).unwrap();
        assert_eq!(adjusted.masks.len(), 1);
        assert_eq!(adjusted.masks[0].temperature, 10.);
        assert_eq!(adjusted.masks[0].highlights, -25.);
        assert!(turn.group(change("sky", "warmth", 20.)).is_err());
    }

    #[test]
    fn model_cannot_replace_geometry_name_a_file_or_escape_a_locked_target() {
        let base = EditRecipe::default();
        for (target, key, value) in [
            ("global", "crop", 1.),
            ("face", "path", 1.),
            ("eyes", "vibrance", 5.),
            ("global", "contrast", f32::NAN),
            ("global", "exposure_ev", 5.),
            ("photo", "temperature", 25.),
        ] {
            assert!(apply(&base, &mut [change(target, key, value)], None, false).is_err());
        }
        assert!(apply(&base, &mut [change("global", "exposure_ev", 0.3)], Some("face"), false).is_err());
        assert!(apply(&base, &mut [], None, false).is_err());
        assert!(
            serde_json::from_value::<Plan>(
                json!({"steps":[{"step":"adjust","target":"global","add":{"contrast":5},"index":1}]})
            )
            .is_err()
        );
        let mut changes = [change("background", "warmth", 10.)];
        let next = apply(&base, &mut changes, Some("background"), false).unwrap();
        assert!(next.masks[0].inverted);
        assert_eq!(next.masks[0].temperature, 10.);
        assert!(next.temperature_k.is_none());
    }
}
