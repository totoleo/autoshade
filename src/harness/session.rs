//! Desktop projection of the active pi branch. The editor sends a receipt
//! after it accepts an edit. Restoring a branch has no path to apply edits.

use super::{EditRecipe, PiChild, find_named_script, node_command, node_exe};
use crate::{sha256::sha256_hex, store};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Photo {
    pub key: String,
    pub label: String,
    pub version: String,
    pub look: String,
}

pub fn label(path: &Path) -> String {
    let date = path.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    format!("{date}/{stem}")
}

impl Photo {
    pub fn of(
        path: &Path,
        version: &str,
        source: Option<&Path>,
        stamp: Option<(std::time::SystemTime, u64)>,
        recipe: &EditRecipe,
    ) -> Self {
        let key = store::photo_key(path);
        let origin = source.map(store::photo_key);
        let stamp = stamp.map(|(time, size)| (time.duration_since(std::time::UNIX_EPOCH).ok(), size));
        let look = sha256_hex(&serde_json::to_vec(&(origin, stamp, recipe)).expect("serializable edit"));
        let label = label(path);
        let version = if version.is_empty() { "source" } else { version }.to_owned();
        Self { key, label, version, look }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub token: String,
    pub photo: Photo,
    pub kind: &'static str,
    pub request: String,
    pub reply: String,
    pub tool: Option<Value>,
    pub preview: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Line {
    pub token: String,
    #[serde(default)]
    pub undone: bool,
    pub id: String,
    pub time: String,
    pub photo: Photo,
    pub request: String,
    pub reply: String,
    pub kind: String,
    pub frame: Option<String>,
    pub tool: Option<Value>,
}

impl Line {
    pub fn interrupted(&self) -> bool {
        matches!(self.kind.as_str(), "cancelled" | "failed" | "conflict")
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Summary {
    pub id: String,
    pub title: String,
    pub time: String,
}

#[derive(Default, Debug, Deserialize)]
pub struct View {
    pub yesterday: String,
    pub id: String,
    pub lines: Vec<Line>,
    pub sessions: Option<Vec<Summary>>,
}

impl View {
    // Keep historical attempts separate from the live undo head. Only explicit
    // reference requests get pixels or context from a different photograph.
    fn recent<'a>(&'a self, current: &'a Photo) -> impl Iterator<Item = (usize, &'a Line)> {
        // Preserve the turn's position in this branch as the context window
        // moves. A retry or a visit to another photo must not renumber it.
        self.lines
            .iter()
            .enumerate()
            .rev()
            .filter(move |(_, line)| line.photo.key == current.key && !line.interrupted())
            .take(8)
    }

    pub fn matching_turns(&self, current: &Photo) -> Vec<usize> {
        self.recent(current).filter(|(_, line)| line.photo == *current).map(|(index, _)| index + 1).collect()
    }

    pub fn context(&self, current: &Photo) -> Vec<Value> {
        let mut context = self
            .recent(current)
            .map(|(index, line)| {
                json!({
                    "turn":index+1,
                    "request": line.request, "result": line.reply,
                    "kind": line.kind, "undone": line.undone,
                    "preset_form": line.tool.as_ref().and_then(|data| data["preset_form"].as_str()),
                    "visual_goal": line.tool.as_ref().and_then(|data| data["visual_goal"].as_str()),
                    "matches_current_view": line.photo == *current,
                    "samples": line.tool.as_ref().filter(|_| line.photo.version == current.version)
                        .and_then(|data| data.get("samples")),
                    "discarded": line.tool.as_ref().filter(|_| line.photo == *current && line.kind == "unapplied")
                        .and_then(|data| data.get("discarded")),
                })
            })
            .collect::<Vec<_>>();
        context.reverse();
        context
    }

    fn saved<'a>(&'a self, current: &Photo) -> impl Iterator<Item = (usize, &'a Line, &'a Value)> {
        self.lines.iter().enumerate().filter_map(move |(i, line)| {
            let saved = line.tool.as_ref()?.get("saved")?;
            (matches!(line.kind.as_str(), "edited" | "approved")
                && line.photo.key == current.key
                && line.photo.version == current.version
                && line.frame.is_some())
            .then_some((i + 1, line, saved))
        })
    }

    pub fn versions(&self, current: &Photo, source: &str) -> Vec<Value> {
        let mut results = std::collections::HashMap::new();
        self.saved(current)
            .filter(|(_, _, saved)| saved["source"] == source)
            .map(|(turn, line, saved)| {
                let mut item = json!({
                    "turn": turn, "kind": line.kind, "current": line.photo == *current,
                    "before": saved["before"].is_string(), "after": saved["after"].is_string(),
                });
                if let Some(start) = saved["start"].as_str() {
                    if start == current.look {
                        item["before_current"] = json!(true);
                    }
                    if let Some(previous) = results.get(start) {
                        item["before_matches_turn"] = json!(previous);
                    }
                }
                if let Some(previous) = results.get(line.photo.look.as_str()) {
                    item["matches_turn"] = json!(previous);
                } else if saved["after"].is_string() {
                    results.insert(line.photo.look.as_str(), turn);
                }
                item
            })
            .collect()
    }

    pub fn recipe(
        &self,
        raw: &Path,
        current: &Photo,
        turn: usize,
        before: bool,
        photo: impl Fn(&EditRecipe) -> Photo,
    ) -> Result<EditRecipe> {
        let (_, line, saved) = self.saved(current).find(|(index, _, _)| *index == turn).context("unknown turn")?;
        let key = saved[if before { "before" } else { "after" }].as_str().context("no saved recipe")?;
        let recipe = read_recipe(&directory()?.join("recipes"), &store::develop_dir(raw), key)?;
        let look = if before { saved["start"].as_str().context("no starting look")? } else { &line.photo.look };
        ensure!(photo(&recipe).look == look, "different source or revision");
        Ok(recipe)
    }

    pub fn current_edit(&self, current: &Photo) -> Option<super::dialogue::Turn> {
        let line = self
            .lines
            .iter()
            .rev()
            .find(|line| !line.undone && line.kind == "edited" && line.photo == *current)?;
        super::dialogue::Turn::from_receipt(line.tool.as_ref()?, &line.token)
    }

    /// Resolve a typed tool argument within this session. A stem alone may
    /// match multiple dates, so a non-unique lookup must not pick a file.
    pub fn reference(&self, query: &super::dialogue::ReferenceRequest, current: &Photo) -> Option<&str> {
        use super::dialogue::ReferenceRequest::*;
        let mut usable = self.lines.iter().rev().filter(|l| !l.undone && l.frame.is_some());
        let line = match query {
            Previous => usable.find(|l| l.photo.key != current.key),
            Approved => usable.find(|l| l.kind == "approved" && l.photo.key != current.key),
            First => {
                let first = &self.lines.first()?.photo.key;
                usable.find(|l| l.photo.key == *first)
            }
            Yesterday => {
                let mut matches = usable.filter(|l| l.time == self.yesterday && l.kind == "approved");
                let first = matches.next()?;
                if matches.any(|line| line.photo.key != first.photo.key || line.frame != first.frame) {
                    return None;
                }
                Some(first)
            }
            Photo { name } => {
                let name = name.trim().replace('\\', "/").replace(" / ", "/");
                let mut matches = usable.filter(|l| {
                    let label = &l.photo.label;
                    let stem = label.rsplit('/').next().unwrap_or(label);
                    [label.as_str(), stem].iter().any(|value| {
                        name.eq_ignore_ascii_case(value)
                            || name.rsplit_once('.').is_some_and(|(base, _)| base.eq_ignore_ascii_case(value))
                    })
                });
                let first = matches.next()?;
                if matches.any(|line| line.photo.key != first.photo.key) {
                    return None;
                }
                Some(first)
            }
            Original | BeforeLast | Layer { .. } | Preset { .. } | Version { .. } => None,
        }?;
        line.frame.as_deref()
    }
}

fn directory() -> Result<PathBuf> {
    let (root, trust) = store::store_root_with_trust();
    ensure!(trust == store::RootTrust::PerUser, "no private data directory");
    Ok(root.join("harness").join("photo-sessions"))
}

// The pi branch owns the turn numbers. The local editor alone can read
// the full recipe, which can include mask names and other private metadata.
fn resources(recipe: &mut EditRecipe, base: &Path) -> Result<Vec<String>> {
    let mut hashes = Vec::new();
    for name in recipe.raster_paths_mut() {
        ensure!(Path::new(name).file_name().and_then(|n| n.to_str()) == Some(name), "foreign raster");
        let path = base.join(name);
        ensure!(path.symlink_metadata()?.is_file(), "invalid raster");
        hashes.push(crate::describe::frame_digest(&path)?);
    }
    Ok(hashes)
}

pub fn save_recipe(raw: &Path, recipe: &EditRecipe) -> Result<String> {
    save_recipe_in(&directory()?.join("recipes"), &store::develop_dir(raw), recipe)
}

fn save_recipe_in(dir: &Path, base: &Path, recipe: &EditRecipe) -> Result<String> {
    let mut local = recipe.clone();
    store::relativize_mask_paths(&mut local, base);
    let rasters = resources(&mut local, base)?;
    let bytes = serde_json::to_vec(&(&local, rasters))?;
    let key = sha256_hex(&bytes);
    ensure!(bytes.len() <= 32 * 1024 * 1024, "large recipe");
    std::fs::create_dir_all(dir)?;
    ensure!(dir.symlink_metadata()?.is_dir(), "invalid session recipes directory");
    let file = dir.join(format!("{key}.json"));
    match file.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "invalid recipe file");
            if meta.len() == bytes.len() as u64 && crate::describe::frame_digest(&file)? == key {
                return Ok(key);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    store::durable_write(&file, &bytes)?;
    Ok(key)
}

fn read_recipe(dir: &Path, base: &Path, key: &str) -> Result<EditRecipe> {
    ensure!(key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()), "invalid recipe key");
    let file = dir.join(format!("{key}.json"));
    ensure!(dir.symlink_metadata()?.is_dir() && file.symlink_metadata()?.is_file(), "invalid recipe file");
    let bytes = store::read_bytes_capped(&file, 32 * 1024 * 1024)?;
    ensure!(sha256_hex(&bytes) == key, "saved recipe changed");
    let (mut recipe, hashes): (EditRecipe, Vec<String>) = serde_json::from_slice(&bytes)?;
    ensure!(resources(&mut recipe, base)? == hashes, "saved recipe resources changed");
    store::resolve_mask_paths(&mut recipe, base);
    Ok(recipe)
}

pub fn frame(key: &str) -> Result<String> {
    ensure!(key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()), "invalid frame key");
    let frames = directory()?.join("frames");
    let file = frames.join(format!("{key}.jpg"));
    ensure!(frames.symlink_metadata()?.is_dir() && file.symlink_metadata()?.is_file(), "bad frame");
    let bytes = store::read_bytes_capped(&file, 1024 * 1024)?;
    ensure!(sha256_hex(&bytes) == key, "reference frame has changed");
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Operation {
    Read,
    List { id: Option<String> },
    Select { id: String },
    Append { id: String, events: Vec<Event> },
}

pub fn exists() -> bool {
    directory().is_ok_and(|dir| dir.exists())
}

pub fn run(op: &Operation) -> Result<View> {
    let dir = directory()?;
    if !dir.exists() && matches!(op, Operation::Read | Operation::List { .. }) {
        return Ok(View::default());
    }
    std::fs::create_dir_all(&dir)?;
    ensure!(dir.symlink_metadata()?.is_dir(), "invalid session directory");
    // An append-only handle cannot be locked on Windows.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join("session.lock"))?;
    lock.try_lock().context("session in use")?;
    let script = find_named_script("session.mjs").context("cannot find pi session bridge")?;
    let mut cmd = node_command(&node_exe());
    cmd.arg(script).arg(&dir).stdin(Stdio::piped()).stdout(Stdio::piped());
    cmd.env_remove("OPENAI_API_KEY").env_remove("DEEPSEEK_API_KEY");
    let mut pi = PiChild::start(&mut cmd)?;
    let mut input = pi.child.stdin.take().context("missing session input")?;
    let output = pi.child.stdout.take().context("missing session output")?;
    std::thread::scope(|scope| {
        let send = scope.spawn(move || -> Result<()> {
            input.write_all(&serde_json::to_vec(op)?)?;
            Ok(())
        });
        let receive = scope.spawn(move || -> Result<_> {
            let mut body = Vec::new();
            output.take(32 * 1024 * 1024).read_to_end(&mut body)?;
            Ok(body)
        });
        let status = pi.wait_for(Some(Duration::from_secs(20)));
        drop(pi);
        ensure!(status?.success(), "pi could not open the session");
        send.join().expect("session send")?;
        let bytes = receive.join().expect("session read")?;
        Ok(serde_json::from_slice(&bytes)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(day: &str, key: &str, token: &str) -> Line {
        let photo = Photo {
            key: key.into(),
            label: format!("{key}/DSC0001"),
            version: "original".into(),
            look: token.into(),
        };
        Line {
            token: token.into(),
            id: token.into(),
            time: day.into(),
            photo,
            request: "颜色对了".into(),
            reply: "ok".into(),
            kind: "approved".into(),
            frame: Some(token.into()),
            tool: None,
            undone: false,
        }
    }

    #[test]
    fn saved_results_are_content_checked_and_cannot_import_different_resources() {
        use crate::recipe::{LocalAdjustment, MaskGeometry};
        let base = crate::test_dir("session-recipes");
        let dir = base.join("recipes");
        let mask = base.join("selection.png");
        let mut recipe = EditRecipe { exposure_ev: 0.35, ..Default::default() };
        recipe.masks.push(LocalAdjustment {
            mask: MaskGeometry::Bitmap { path: mask.to_string_lossy().into_owned() },
            ..Default::default()
        });
        assert!(save_recipe_in(&dir, &base, &recipe).is_err());
        std::fs::write(&mask, b"one").unwrap();
        let key = save_recipe_in(&dir, &base, &recipe).unwrap();
        let get = || read_recipe(&dir, &base, &key);
        assert_eq!(get().unwrap(), recipe);
        let file = dir.join(format!("{key}.json"));
        let data = std::fs::read_to_string(&file).unwrap();
        assert!(!data.contains("session-recipes"));
        std::fs::write(&mask, b"two").unwrap();
        assert!(get().is_err());
        std::fs::remove_file(&mask).unwrap();
        assert!(get().is_err());
        std::fs::write(&mask, b"one").unwrap();
        std::fs::write(&file, data + " ").unwrap();
        assert!(get().is_err());
        assert_eq!(save_recipe_in(&dir, &base, &recipe).unwrap(), key);
        assert_eq!(get().unwrap(), recipe);
        std::fs::remove_file(&file).unwrap();
        assert!(get().is_err());
        std::fs::create_dir(&file).unwrap();
        assert!(save_recipe_in(&dir, &base, &recipe).is_err());
        assert!(file.is_dir());
        *recipe.raster_paths_mut()[0] = Path::new("..").join("foreign.png").to_string_lossy().into_owned();
        assert!(save_recipe_in(&dir, &base, &recipe).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn versions_stay_in_their_session_photo_and_source_without_disclosing_storage_keys() {
        let mut saved = line("day", "one", "earlier");
        let current = saved.photo.clone();
        saved.tool = Some(json!({"saved":{"source":"origin","before":"private_key","after":"other_key"}}));
        let legacy = line("day", "one", "legacy");
        let mut view = View { lines: vec![legacy, saved], ..Default::default() };
        let versions = view.versions(&current, "origin");
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0]["turn"], 2);
        assert_eq!(versions[0]["after"], true);
        assert_eq!(versions[0]["before"], true);
        assert!(!json!([versions, view.context(&current)]).to_string().contains("_key"));
        assert!(view.versions(&current, "changed").is_empty());
        let mut next = line("day", "one", "later");
        next.tool = Some(json!({"saved":{"source":"origin","start":"earlier","before":"a","after":"b"}}));
        let mut restored = line("day", "one", "earlier");
        restored.tool = Some(json!({"saved":{"source":"origin","start":"later","before":"b","after":"a"}}));
        view.lines.extend([next, restored]);
        let versions = view.versions(&current, "origin");
        assert_eq!(versions[1]["before_current"], true);
        assert_eq!(versions[1]["before_matches_turn"], 2);
        assert_eq!(versions[2]["before_matches_turn"], 3);
        assert_eq!(versions[2]["matches_turn"], 2);
        assert_eq!(versions[2]["current"], true);
        view.lines.truncate(2);
        for different in
            [Photo { key: "two".into(), ..current.clone() }, Photo { version: "other".into(), ..current.clone() }]
        {
            assert!(view.versions(&different, "origin").is_empty());
        }
        view.lines[1].kind = "unapplied".into();
        assert!(view.versions(&current, "origin").is_empty());
    }

    #[test]
    fn trial_receipts_are_bound_to_a_view_and_sample_points_to_a_version() {
        let mut attempt = line("today", "first", "trial");
        attempt.kind = "unapplied".into();
        attempt.tool = Some(json!({"discarded":{"plan":"local"},"samples":{"spots":[]}}));
        let mut current = attempt.photo.clone();
        let view = View { lines: vec![attempt], ..Default::default() };
        assert!(view.context(&current)[0]["discarded"].is_object());
        current.look = "different".into();
        assert!(view.matching_turns(&current).is_empty());
        assert!(view.context(&current)[0]["discarded"].is_null());
        assert!(view.context(&current)[0]["samples"].is_object());
        current.version = "copy".into();
        assert!(view.context(&current)[0]["samples"].is_null());
        current.key = "second".into();
        assert!(view.context(&current).is_empty());
    }

    #[test]
    fn repeated_interruptions_stay_in_the_session_without_crowding_out_the_edit() {
        let mut edit = line("today", "day-a", "edit");
        edit.kind = "edited".into();
        let photo = edit.photo.clone();
        let mut view = View { lines: vec![edit], ..Default::default() };
        for i in 0..15 {
            let mut attempt = line("today", "day-a", &i.to_string());
            attempt.kind = ["cancelled", "failed", "conflict"][i % 3].into();
            view.lines.push(attempt);
        }
        let mut reply = line("today", "day-a", "reply");
        reply.kind = "reply".into();
        reply.photo = photo.clone();
        reply.reply = "Stop".into();
        view.lines.push(reply);
        let context = view.context(&photo);
        assert_eq!(context.len(), 2);
        assert_eq!(context[0]["kind"], "edited");
        assert_eq!(context[1]["result"], "Stop");
        assert_eq!(context[1]["turn"], 17);
        assert_eq!(view.matching_turns(&photo), [17, 1]);
        assert_eq!(view.lines.len(), 17);
    }

    #[test]
    fn recent_turns_keep_complete_messages_including_the_end_of_a_long_request() {
        let mut entry = line("today", "day-a", "last");
        let photo = entry.photo.clone();
        entry.request = format!("  {}\n保留高光。  ", "光".repeat(2400));
        entry.reply = format!("{}\n  End.", "word ".repeat(350));
        let view = View { lines: vec![entry], ..Default::default() };
        let context = view.context(&photo);
        assert_eq!(context.len(), 1);
        assert_eq!(context[0]["request"], view.lines[0].request);
        assert_eq!(context[0]["result"], view.lines[0].reply);
    }

    #[test]
    fn references_are_bound_to_a_photo_and_a_revision() {
        use super::super::dialogue::ReferenceRequest as Pick;
        let mut view = View { yesterday: "past".into(), ..Default::default() };
        let current = line("today", "day-c", "c").photo;
        let previous = line("today", "day-b", "b").photo;
        let named = |s: &str| Pick::Photo { name: s.into() };
        view.lines.push(line("past", "day-a", "a"));
        assert_eq!(view.reference(&named("day-a/DSC00010"), &current), None);
        assert_eq!(view.reference(&named("day-z/DSC0001"), &current), None);
        assert_eq!(view.reference(&named("DSC0001.ARW"), &current), Some("a"));
        assert_eq!(view.reference(&named("day-a / DSC0001"), &current), Some("a"));
        view.lines.push(line("today", "day-b", "b"));
        assert_eq!(view.reference(&Pick::Yesterday, &current), Some("a"));
        assert_eq!(view.reference(&named("day-a/DSC0001"), &current), Some("a"));
        assert_eq!(view.reference(&Pick::Previous, &current), Some("b"));
        assert_eq!(view.reference(&Pick::First, &current), Some("a"));
        assert_eq!(view.reference(&Pick::Approved, &current), Some("b"));
        assert_eq!(view.reference(&named("DSC0001"), &current), None);
        view.lines.push(line("past", "day-b", "b2"));
        assert_eq!(view.reference(&Pick::Yesterday, &current), None);
        view.lines[2].undone = true;
        assert_eq!(view.reference(&Pick::Yesterday, &current), Some("a"));
        assert!(view.context(&current).is_empty());
        assert_eq!(view.context(&previous).len(), 2);
    }
}
