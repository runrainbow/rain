//! The tests' own folders (tests/tmp): gone when the test passed.

mod tmp;

/// Makes the folder `name` with a file in it on a thread of its own, as
/// libtest runs a test, which panics when `fails`; whether it's there after.
fn left(name: &'static str, fails: bool) -> bool {
    let folder = tmp::root().join(name);
    let ended = std::thread::spawn(move || {
        let dir = tmp::fresh(name);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/app"), "x").unwrap();
        assert!(!fails, "a test that fails, on purpose");
    })
    .join();
    assert_eq!(ended.is_err(), fails);
    folder.join("bin/app").exists()
}

#[test]
fn a_test_that_passes_takes_its_folder_with_it() {
    let keep = std::env::var_os("RAIN_KEEP_TEST_FILES").is_some_and(|v| v == "1");
    assert_eq!(left("tmp_folders/passes", false), keep);
}

#[test]
fn a_test_that_fails_leaves_its_folder() {
    // This test's own, so it goes when this one passes.
    let _all = tmp::fresh("tmp_folders/fails");
    assert!(left("tmp_folders/fails", true));
}

#[test]
fn a_shared_folder_stays_when_the_test_that_made_it_ends() {
    let folder = std::thread::spawn(|| {
        let dir = tmp::shared("tmp_folders/shared");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    })
    .join()
    .unwrap();
    assert!(folder.is_dir());
    std::fs::remove_dir_all(folder).unwrap();
}
