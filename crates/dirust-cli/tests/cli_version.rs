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

fn help(args: &[&str]) -> String {
    let out = assert_cmd::Command::cargo_bin("dirust")
        .unwrap()
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn help_mentions_scan_and_assign() {
    let top = help(&["--help"]);
    assert!(
        top.lines().any(|l| l.trim_start().starts_with("scan ")),
        "{top}"
    );
    let organize = help(&["organize", "--help"]);
    for example in [
        "dirust organize DIR -t NAME --leftovers",
        "dirust organize DIR -t NAME --assign assign.json",
        "--include-hand-placed",
    ] {
        assert!(organize.contains(example), "{example}: {organize}");
    }
    assert!(help(&["scan", "--help"]).contains("--no-examples"));
}
