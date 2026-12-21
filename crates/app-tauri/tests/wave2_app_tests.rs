use gamesaver_app_lib::commands::uninstall_managed_body_inner;
use gamesaver_app_lib::state::{DesktopAppState, StoredRemoteConfig};
use gamesaver_rule_engine::PlatformSource;
use gamesaver_save_vault::{RegisterGameRequest, SyncRemoteRecord};
use gamesaver_sync_engine::{
    init_or_open_remote_repo, KdfParams, OpenDalDriverConfig, OpenDalStorage,
};
use std::fs;
use tempfile::TempDir;

#[test]
fn game_op_lock_blocks_concurrent_mutation_and_readonly_uninstall_succeeds() {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    let managed_root = tmp.path().join("ManagedLib");
    state.settings.lock().unwrap().managed_library_root =
        Some(managed_root.to_string_lossy().into_owned());

    // 1. P1-1: per-game_id try_lock_game_op blocks overlapping operations with GAME_BUSY
    let guard = state.try_lock_game_op("lock-game", "恢复快照").unwrap();
    let err = state.try_lock_game_op("lock-game", "切换分支").unwrap_err();
    assert_eq!(err.code, "GAME_BUSY");
    // Different game_id is unaffected
    let other_guard = state.try_lock_game_op("other-game", "恢复快照").unwrap();
    drop(other_guard);
    drop(guard);
    assert!(state.try_lock_game_op("lock-game", "恢复快照").is_ok());

    // 2. P1-5: uninstalling a managed body containing read-only files clears attributes and succeeds
    let game_dir = managed_root.join("ro-body");
    fs::create_dir_all(game_dir.join("assets")).unwrap();
    let ro_file = game_dir.join("assets/pack.pak");
    fs::write(&ro_file, b"readonly-body-asset").unwrap();
    let mut perms = fs::metadata(&ro_file).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro_file, perms).unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "ro-body".into(),
            display_name: "RO Body".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();

    let report = uninstall_managed_body_inner(&state, "ro-body").unwrap();
    assert!(report.reclaimed_bytes >= 19);
    assert!(!game_dir.exists());
}

#[tokio::test]
async fn plain_remote_verification_rejects_encrypted_remote_repo_json_and_live_settings_sync() {
    let tmp = TempDir::new().unwrap();
    let cloud_root = tmp.path().join("encrypted-cloud");
    fs::create_dir_all(&cloud_root).unwrap();

    // Initialize remote repo WITH E2E encryption enabled
    let storage = OpenDalStorage::from_config(&OpenDalDriverConfig::Fs {
        root: cloud_root.to_string_lossy().into_owned(),
    })
    .unwrap();
    init_or_open_remote_repo(&storage, Some("strong-secret"), KdfParams::fast_for_test())
        .await
        .unwrap();

    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    let sealed = state
        .seal_remote_config(&StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
            root: cloud_root.to_string_lossy().into_owned(),
        }))
        .unwrap();
    state
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "plain-mismatch".into(),
            name: "Plain Mismatch".into(),
            driver: "fs".into(),
            config_encrypted: sealed,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();

    // P1-8: Opening an E2E-encrypted remote with plaintext config MUST be rejected!
    let res = state.ensure_plain_remote_verified("plain-mismatch").await;
    assert!(
        res.is_err(),
        "plaintext remote client must refuse to write into an E2E-encrypted remote repo.json"
    );

    // P1-14: save_settings persists and updates orchestrator live without restart
    let mut updated = state.settings.lock().unwrap().clone();
    updated.hot_snapshot_enabled = false;
    updated.hot_snapshot_cooldown_sec = 180;
    updated.device_name = "LivingRoom-PC".into();
    state.save_settings(updated).unwrap();
    assert!(!state.settings.lock().unwrap().hot_snapshot_enabled);
    assert_eq!(state.settings.lock().unwrap().hot_snapshot_cooldown_sec, 180);
}
