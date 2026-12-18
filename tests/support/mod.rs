//! Binary and integration tests link the normal library, so a default
//! inside the library's unit-test module would miss those callers.

const STORE: &str = "AUTOSHADE_DATA_DIR";
const DEFAULT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/test-scratch/", env!("CARGO_CRATE_NAME"), "-store");

ctor::declarative::ctor! {
    #[ctor(unsafe)]
    fn isolate_store() {
        if std::env::var_os(STORE).is_none_or(|path| path.is_empty()) {
            // SAFETY: this runs once before the test harness starts threads.
            // Spawned children inherit the same store.
            unsafe { std::env::set_var(STORE, DEFAULT) };
        }
    }
}

#[test]
fn a_test_process_always_has_a_store_override() {
    use std::process::Command;
    const EXPECTED: &str = "AUTOSHADE_EXPECT_TEST_STORE";
    if let Some(path) = std::env::var_os(EXPECTED) {
        assert_eq!(std::env::var_os(STORE), Some(path));
        return;
    }

    let exe = std::env::current_exe().unwrap();
    for explicit in [None, Some("custom-test-store")] {
        let mut child = Command::new(&exe);
        child.arg("a_test_process_always_has_a_store_override").env_remove(STORE);
        if let Some(path) = explicit {
            child.env(STORE, path);
        }
        let result = child.env(EXPECTED, explicit.unwrap_or(DEFAULT)).output().unwrap();
        let report = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success() && report.contains("1 passed"), "{report}");
    }
}
