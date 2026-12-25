//! Single integration-test harness: every sibling test file is one module,
//! so the whole suite links once instead of once per file. `snapshot.rs`
//! stays its own target to keep insta snapshot filenames stable. Run one
//! module with `cargo test --test all your_cards::`.

use kamishibai::tui;

mod agent_contract;
mod agent_onboarding;
mod anki;
mod anki_history;
mod assets;
mod audio;
mod batch_sentence_settings;
mod cache;
mod change_something;
mod config;
mod config_cli;
mod done;
mod embedded_workflow;
#[path = "common/example.rs"]
mod example;
mod explanation;
mod failure_recovery;
mod gemini;
mod gemini_look;
mod illustration;
mod input;
mod keyboard;
mod language_context;
mod language_flow;
mod learning_target;
mod new_languages;
mod pace;
mod paths;
mod plugged_parts;
mod profile;
mod pty;
mod public_generation;
mod reference_contract;
mod report;
mod retry_inline;
mod scene;
mod sentence_labels;
mod sentence_labels_editor;
mod sentence_settings;
mod separation;
mod session;
mod session_contracts;
mod session_engine;
mod sessions;
mod state_machine;
mod ui_catalog;
mod ui_recording;
mod what_i_understood;
mod your_cards;
mod your_words;

/// Guard the CI roster: with `autotests = false` a test target exists only
/// where `Cargo.toml` declares one, and a workflow step naming any other name
/// aborts the whole job with `no test target named ...` before a single test
/// runs. That is how the Windows step kept asking for `--test config` after
/// those files became modules of this harness.
#[test]
fn every_test_target_named_by_ci_exists() {
    let manifest = include_str!("../Cargo.toml");
    let workflows = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.github/workflows"));
    let mut missing: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(workflows).expect("the workflow directory must be readable") {
        let path = entry.expect("directory entry must be readable").path();
        let text = std::fs::read_to_string(&path).expect("each workflow must be readable");
        for named in text.split("--test ").skip(1) {
            let target = named.split_whitespace().next().unwrap_or_default();
            if !manifest.contains(&format!("name = \"{target}\"")) {
                missing.push(format!("{}: {target}", path.display()));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "CI asks cargo for test targets no manifest declares: {missing:?}"
    );
}

/// Guard the workflow syntax: a plain YAML scalar cannot carry `": "`, so a
/// one-line `run:` that does makes GitHub reject the whole file and fail the
/// run before a single job starts — which is what a cargo filter written as
/// `-- config:: paths::` did the moment it went in unquoted.
#[test]
fn every_single_line_ci_command_survives_its_yaml_scalar() {
    let workflows = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.github/workflows"));
    let mut broken: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(workflows).expect("the workflow directory must be readable") {
        let path = entry.expect("directory entry must be readable").path();
        let text = std::fs::read_to_string(&path).expect("each workflow must be readable");
        for line in text.lines() {
            let trimmed = line.trim_start();
            let Some(command) = trimmed
                .strip_prefix("- run:")
                .or_else(|| trimmed.strip_prefix("run:"))
            else {
                continue;
            };
            let command = command.trim();
            if command.starts_with(['|', '>', '"', '\'']) || !command.contains(": ") {
                continue;
            }
            broken.push(format!("{}: {command}", path.display()));
        }
    }
    assert!(
        broken.is_empty(),
        "a one-line CI command carries a YAML mapping separator and must be quoted: {broken:?}"
    );
}

/// Guard the harness roster: with `autotests = false` a test file missing
/// from the module list above would silently stop running.
#[test]
fn every_sibling_test_file_is_declared_in_the_harness() {
    let harness = include_str!("all.rs");
    let missing: Vec<String> = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests"))
        .expect("the tests directory must be readable")
        .filter_map(|entry| {
            let name = entry.expect("directory entry must be readable").file_name();
            let name = name.to_string_lossy().into_owned();
            let stem = name.strip_suffix(".rs")?.to_string();
            (stem != "all" && stem != "snapshot" && !harness.contains(&format!("mod {stem};")))
                .then_some(name)
        })
        .collect();
    assert!(
        missing.is_empty(),
        "test files never run because the harness does not declare them: {missing:?}"
    );
}

mod external_models;

mod session_checkpoints;
mod visual_resume;
