// One part of the GUI's tests (src/bin/gui/tests.rs includes it): the update
// check's rules — the env switch, the once-a-day spacing, the remembered newer
// version, and what a landed answer does to the row and the notice. No
// network requests are made.

use crate::update_check::{AUTO_SPACING_SECS, CheckKind, UpdatePrefs, UpdateRow, UpdateState, switched_off};
use autoshade::update::{CheckError, Release, Version};

fn rel(major: u64, minor: u64, patch: u64) -> Release {
    Release { version: Version { major, minor, patch }, page: "https://example.invalid/releases/latest".to_owned() }
}

fn v(major: u64, minor: u64, patch: u64) -> Version {
    Version { major, minor, patch }
}

/// The env rule: set to ANYTHING non-empty turns the automatic check off.
#[test]
fn the_env_switch_is_set_and_non_empty() {
    assert!(switched_off(Some(std::ffi::OsStr::new("1"))));
    assert!(switched_off(Some(std::ffi::OsStr::new("x"))));
    assert!(!switched_off(Some(std::ffi::OsStr::new(""))), "an empty value is not a switch");
    assert!(!switched_off(None), "absent is not a switch");
}

/// The spacing: never checked = due; within the day = not due; at the day =
/// due; a clock set backwards counts as due, once (the check re-stamps it).
#[test]
fn the_automatic_check_is_due_once_a_day() {
    let mut u = UpdateState::default();
    assert!(u.auto_due(1_000), "never checked: due");
    u.prefs.last_auto_check = 1_000;
    assert!(!u.auto_due(1_000 + AUTO_SPACING_SECS - 1), "within the spacing: not due");
    assert!(u.auto_due(1_000 + AUTO_SPACING_SECS), "at the spacing: due");
    assert!(u.auto_due(500), "a clock set back counts as due, once");
}

/// The remembered newer version shows in Settings only while this build has
/// not reached it; once reached, it is dropped on load.
#[test]
fn a_remembered_newer_version_shows_only_while_it_is_newer() {
    let mut u = UpdateState::default();
    u.current = v(1, 0, 0);
    u.restore(UpdatePrefs { known_newer: Some("1.2.0".to_owned()), ..Default::default() });
    match &u.row {
        UpdateRow::Newer(rel) => assert_eq!(rel.version, v(1, 2, 0)),
        _ => panic!("a remembered newer version must show"),
    }
    let mut u2 = UpdateState::default();
    u2.current = v(1, 2, 0);
    u2.restore(UpdatePrefs { known_newer: Some("1.2.0".to_owned()), ..Default::default() });
    assert!(matches!(u2.row, UpdateRow::NotChecked));
    assert!(u2.prefs.known_newer.is_none(), "a version this build has reached is dropped");
}

/// A landed newer version: the row says so, the remembered version is stored,
/// and the automatic check notifies once — unless the user skipped it or a
/// person started the check (they are looking at the row).
#[test]
fn a_landed_newer_version_notifies_only_when_not_skipped() {
    let mut app = AutoShadeApp::default();
    app.update_mut().current = v(1, 0, 0);
    app.commands().land_update_check(CheckKind::Auto, Ok(rel(1, 1, 0)));
    assert!(matches!(app.update_mut().row, UpdateRow::Newer(_)));
    assert_eq!(app.update_mut().notice, Some(v(1, 1, 0)));
    assert_eq!(app.update_mut().prefs.known_newer.as_deref(), Some("1.1.0"));

    let mut manual = AutoShadeApp::default();
    manual.update_mut().current = v(1, 0, 0);
    manual.commands().land_update_check(CheckKind::Manual, Ok(rel(1, 1, 0)));
    assert!(manual.update_mut().notice.is_none(), "a manual check never notifies");

    let mut skipped = AutoShadeApp::default();
    skipped.update_mut().current = v(1, 0, 0);
    skipped.commands().skip_update_version(v(1, 1, 0));
    skipped.commands().land_update_check(CheckKind::Auto, Ok(rel(1, 1, 0)));
    assert!(matches!(skipped.update_mut().row, UpdateRow::Newer(_)), "the row still names it");
    assert!(skipped.update_mut().notice.is_none(), "a skipped version never notifies");
}

/// A landed up-to-date answer clears the remembered version and says so.
#[test]
fn a_landed_up_to_date_answer_clears_the_remembered_version() {
    let mut app = AutoShadeApp::default();
    app.update_mut().current = v(1, 1, 0);
    app.update_mut().prefs.known_newer = Some("1.2.0".to_owned());
    app.commands().land_update_check(CheckKind::Auto, Ok(rel(1, 1, 0)));
    assert!(matches!(app.update_mut().row, UpdateRow::UpToDate(_)));
    assert!(app.update_mut().prefs.known_newer.is_none());
}

/// A failed check speaks only when a person asked; the automatic one is
/// silent and leaves the row as it was.
#[test]
fn a_failed_check_speaks_only_when_a_person_asked() {
    let mut app = AutoShadeApp::default();
    app.commands().land_update_check(CheckKind::Auto, Err(CheckError::Offline));
    assert!(matches!(app.update_mut().row, UpdateRow::NotChecked), "the automatic check is silent");
    app.commands().land_update_check(CheckKind::Manual, Err(CheckError::Refused));
    assert!(matches!(app.update_mut().row, UpdateRow::Failed(CheckError::Refused)));
}

/// The prefs round trip, and an OLDER prefs file (every key missing) loads
/// the defaults: the switch ON, the clock never, nothing remembered.
#[test]
fn the_prefs_round_trip_and_an_older_file_load_the_defaults() {
    let p = crate::model::Prefs::default();
    let s = serde_json::to_string(&p).unwrap();
    let q: crate::model::Prefs = serde_json::from_str(&s).unwrap();
    assert_eq!(q.update_check, p.update_check);
    assert!(q.update_check.auto);

    let empty: crate::model::Prefs = serde_json::from_str("{}").unwrap();
    assert!(empty.update_check.auto, "an older prefs file loads the switch ON");
    assert_eq!(empty.update_check.last_auto_check, 0);
    assert!(empty.update_check.skipped.is_none());
    assert!(empty.update_check.known_newer.is_none());
}