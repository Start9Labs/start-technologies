use std::path::Path;
use std::process::Command;

use clap::Parser;

use super::{ContextConfig, IoFormat, ServerConfig};

#[test]
fn scratch_directory_uses_server_config_precedence() {
    assert!(ServerConfig::default().db_arena_dir.is_none());
    let from_file: ServerConfig = IoFormat::Yaml
        .from_reader("db-arena-dir: /file-scratch\n".as_bytes())
        .unwrap();
    let mut config = ServerConfig::default();
    config.merge_with(from_file.clone());
    assert_eq!(
        config.db_arena_dir.as_deref(),
        Some(Path::new("/file-scratch"))
    );

    let mut config =
        ServerConfig::try_parse_from(["startd", "--db-arena-dir", "/flag-scratch"]).unwrap();
    config.merge_with(from_file);
    assert_eq!(
        config.db_arena_dir.as_deref(),
        Some(Path::new("/flag-scratch"))
    );
}

fn run_worker(case: &str, dir: Option<&Path>) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "context::config::arena_tests::initialization_worker",
            "--nocapture",
        ])
        .env("STARTOS_ARENA_TEST_CASE", case)
        .env_remove("STARTOS_ARENA_TEST_DIR");
    if let Some(dir) = dir {
        command.env("STARTOS_ARENA_TEST_DIR", dir);
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn missing_option_uses_anonymous_memory() {
    run_worker("anonymous", None);
}

#[test]
#[ignore = "requires disposable ext4 scratch storage in TMPDIR"]
fn explicit_scratch_survives_repeated_initialization() {
    let dir = tempfile::tempdir().unwrap();
    run_worker("file", Some(dir.path()));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn rejected_scratch_keeps_anonymous_memory() {
    let dir = tempfile::tempdir().unwrap();
    run_worker("rejected", Some(&dir.path().join("missing")));
    run_worker("rejected", Some(Path::new("")));
}

#[test]
fn tmpfs_scratch_keeps_anonymous_memory() {
    let dir = tempfile::tempdir_in("/dev/shm").unwrap();
    run_worker("rejected", Some(dir.path()));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn initialization_worker() {
    let Ok(case) = std::env::var("STARTOS_ARENA_TEST_CASE") else {
        return;
    };
    let config = ServerConfig {
        db_arena_dir: std::env::var_os("STARTOS_ARENA_TEST_DIR").map(Into::into),
        ..Default::default()
    };
    let result = config.init_db_arena();
    if case == "rejected" {
        assert!(result.is_err());
    } else {
        result.unwrap();
    }
    let value = imbl_value::ord_json!({"label": "arena-config", "samples": [1, 2, 3]});
    assert_eq!(value["label"].as_str(), Some("arena-config"));
    let backed = imbl_value::arena::backing_len();
    if case == "file" {
        assert!(backed > 0);
    } else {
        assert_eq!(backed, 0);
    }
    if case != "rejected" {
        config.init_db_arena().unwrap();
        assert_eq!(imbl_value::arena::backing_len(), backed);
    }
}
