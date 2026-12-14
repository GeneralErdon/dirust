#![allow(clippy::unwrap_used, clippy::expect_used)]

#[test]
fn prints_version() {
    assert_cmd::Command::cargo_bin("dirust")
        .unwrap()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicates::str::starts_with("dirust 0.1.0"));
}
