use std::fs;
use std::process::Command;
use tempfile::TempDir;

#[test]
fn cli_end_to_end_scan_register_snapshot_branch_restore_verify_and_export() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let game_dir = tmp.path().join("Games/DungeonMZ");
    fs::create_dir_all(game_dir.join("js")).unwrap();
    fs::create_dir_all(game_dir.join("save")).unwrap();
    fs::write(game_dir.join("Game.exe"), vec![0u8; 4096]).unwrap();
    fs::write(game_dir.join("js/rmmz_core.js"), b"// rmmz").unwrap();
    fs::write(game_dir.join("save/file1.rmmzsave"), b"chapter-1-save").unwrap();

    let bin = env!("CARGO_BIN_EXE_gamesaver-cli");

    let run = |args: &[&str]| -> serde_json::Value {
        let out = Command::new(bin)
            .arg("--vault")
            .arg(&vault_dir)
            .arg("--json")
            .args(args)
            .output()
            .expect("spawn gamesaver-cli");
        assert!(
            out.status.success(),
            "cli {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("valid json output")
    };

    // 1. scan
    let scanned = run(&["scan", game_dir.to_str().unwrap()]);
    assert_eq!(scanned.as_array().unwrap().len(), 1);
    assert_eq!(scanned[0]["recognition"]["tier"], "l1_engine_plugin");

    // 2. register
    let reg = run(&["register", game_dir.to_str().unwrap(), "--id", "dungeon-mz"]);
    assert_eq!(reg["game"]["game_id"], "dungeon-mz");
    assert!(reg["ruleId"].as_str().is_some());

    // 3. snapshot v1
    let snap1 = run(&["snapshot", "dungeon-mz", "--note", "ch1"]);
    let snap1_id = snap1["snapshot_id"].as_str().unwrap().to_string();

    // 4. create & switch branch ng-plus
    run(&["branch", "dungeon-mz", "create", "ng-plus"]);
    run(&["branch", "dungeon-mz", "switch", "ng-plus"]);
    fs::write(game_dir.join("save/file1.rmmzsave"), b"ng-plus-save").unwrap();
    run(&["snapshot", "dungeon-mz", "--note", "ng1"]);

    // 5. switch back to main and verify file restored
    run(&["branch", "dungeon-mz", "switch", "main"]);
    assert_eq!(
        fs::read(game_dir.join("save/file1.rmmzsave")).unwrap(),
        b"chapter-1-save"
    );

    // 6. restore snap1 & verify --gc
    run(&["restore", "dungeon-mz", &snap1_id]);
    let verify = run(&["verify", "--gc"]);
    assert!(verify["scrub"]["corrupted_objects"].as_array().unwrap().is_empty());

    // 7. export-rule (Ludusavi YAML)
    let export_out = Command::new(bin)
        .arg("--vault")
        .arg(&vault_dir)
        .args(["export-rule", "dungeon-mz"])
        .output()
        .unwrap();
    assert!(export_out.status.success());
    let yaml = String::from_utf8_lossy(&export_out.stdout);
    assert!(yaml.contains("<base>/save/*.rmmzsave"));
}
