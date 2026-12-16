#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use common::{Env, json};

#[test]
fn list_shows_builtins() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "template", "list"]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["command"], "template list");
    let list = v["data"]["templates"].as_array().unwrap();
    assert_eq!(list.len(), 6, "{v}");
    assert!(list.iter().all(|t| t["source"] == "builtin"));
}

#[test]
fn validate_ok_and_invalid() {
    let env = Env::new();
    let good = env.base.join("good.toml");
    fs::write(
        &good,
        "name = \"g\"\n[[rules]]\nmatch = { category = [\"image\"] }\npath = \"{category}\"\n",
    )
    .unwrap();
    let (code, v) = json(
        env.cmd()
            .args(["--json", "template", "validate"])
            .arg(&good),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["valid"], true);

    let bad = env.base.join("bad.toml");
    fs::write(
        &bad,
        "name = \"b\"\n[[rules]]\nmatch = { glob = \"[a\" }\npath = \"{nope}\"\n",
    )
    .unwrap();
    let (code, v) = json(env.cmd().args(["--json", "template", "validate"]).arg(&bad));
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["error"]["code"], "template_invalid");
    let codes: Vec<&str> = v["error"]["details"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"invalid_glob"), "{codes:?}");
    assert!(codes.contains(&"undeclared_variable"), "{codes:?}");
}

#[test]
fn validate_builtin_by_name() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "template", "validate", "photos"]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["valid"], true);
}

#[test]
fn new_then_list_shows_user_template() {
    let env = Env::new();
    let (code, v) = json(
        env.cmd()
            .args(["--json", "template", "new", "mine", "--from", "photos"]),
    );
    assert_eq!(code, 0, "{v}");
    let path = v["data"]["path"].as_str().unwrap();
    assert!(path.ends_with("mine.toml"), "{path}");
    let (_, v) = json(env.cmd().args(["--json", "template", "list"]));
    let mine = v["data"]["templates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "mine")
        .cloned()
        .expect("mine listed");
    assert_eq!(mine["source"], "user");
    let (code, v) = json(env.cmd().args(["--json", "template", "new", "mine"]));
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["error"]["code"], "already_exists");
}

#[test]
fn new_rejects_path_names() {
    let env = Env::new();
    for name in ["../x", "con"] {
        let (code, v) = json(env.cmd().args(["--json", "template", "new", name]));
        assert_eq!(code, 2, "{name}: {v}");
        assert_eq!(v["error"]["code"], "usage_error");
    }
}

#[test]
fn show_unknown_is_not_found() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "template", "show", "nope"]));
    assert_eq!(code, 1);
    assert_eq!(v["error"]["code"], "template_not_found");
}

#[test]
fn show_builtin_returns_toml() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "template", "show", "by-type"]));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["name"], "by-type");
    assert_eq!(v["data"]["source"], "builtin");
    assert!(v["data"]["toml"].as_str().unwrap().contains("[[rules]]"));
}

#[test]
fn template_path_is_in_config_dir() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "template", "path"]));
    assert_eq!(code, 0);
    assert!(
        v["data"]["path"]
            .as_str()
            .unwrap()
            .starts_with(env.config_dir().to_str().unwrap())
    );
}

#[test]
fn bad_template_subcommand_is_labelled() {
    let env = Env::new();
    let (code, v) = json(env.cmd().args(["--json", "template", "frobnicate"]));
    assert_eq!(code, 2);
    assert_eq!(v["command"], "template");
}
