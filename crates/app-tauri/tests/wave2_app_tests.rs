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

#[tokio::test]
async fn uninstalled_managed_body_caches_cover_suppresses_empty_diff_blocks_empty_commit_and_reinstall_skips_zero_pre_restore()
{
    use gamesaver_app_lib::commands::{
        commit_snapshot_inner, get_cover_inner, get_workbench_inner, install_remote_body_inner,
        package_game_inner,
    };
    use gamesaver_rule_engine::{
        FileScopePolicy, FileScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
        RULE_SCHEMA_VERSION,
    };
    use gamesaver_save_vault::{CommitSnapshotRequest, SnapshotKind};

    let tmp = TempDir::new().unwrap();
    let cloud_root = tmp.path().join("cloud-repo");
    fs::create_dir_all(&cloud_root).unwrap();

    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    let managed_root = tmp.path().join("ManagedLib");
    state.settings.lock().unwrap().managed_library_root =
        Some(managed_root.to_string_lossy().into_owned());

    let sealed = state
        .seal_remote_config(&StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
            root: cloud_root.to_string_lossy().into_owned(),
        }))
        .unwrap();
    state
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "cloud-1".into(),
            name: "Local Cloud".into(),
            driver: "fs".into(),
            config_encrypted: sealed,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();

    let game_dir = managed_root.join("rpgm-demo");
    fs::create_dir_all(game_dir.join("save")).unwrap();
    fs::create_dir_all(game_dir.join("img/titles1")).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ-body").unwrap();
    fs::write(game_dir.join("save/file1.rmmzsave"), b"save-slot-1").unwrap();
    let mut title_png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    title_png.resize(5000, 0x42);
    fs::write(game_dir.join("img/titles1/title.png"), &title_png).unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "rpgm-demo".into(),
            display_name: "RPGM Demo".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();
    state
        .vault
        .set_active_rule(
            "rpgm-demo",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "rpgm-demo".into(),
                source: RuleSource::EnginePlugin,
                confidence: 88,
                steam_id_format: None,
                scopes: vec![ScopeRule::File(FileScopeRule {
                    id: "rpgm-save".into(),
                    root: "<gameRoot>/save".into(),
                    policy: FileScopePolicy::IncludeGlobs,
                    include: vec!["*.rmmzsave".into()],
                    exclude: vec![],
                    max_file_bytes: 64 * 1024 * 1024,
                    max_file_count: 1000,
                })],
                notes: vec![],
            },
        )
        .unwrap();
    state
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "rpgm-demo".into(),
            kind: SnapshotKind::Manual,
            device_id: "dev-1".into(),
            note: Some("baseline".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();

    let manifest = package_game_inner(&state, "cloud-1", "rpgm-demo")
        .await
        .unwrap();

    // 1. Uninstall managed body: game_dir cover must be persisted locally so it survives restart!
    uninstall_managed_body_inner(&state, "rpgm-demo").unwrap();
    assert!(!game_dir.exists());
    let persisted_cover = get_cover_inner(&state, "rpgm-demo").unwrap();
    assert!(
        persisted_cover.is_some(),
        "game_dir cover must be cached locally before deleting install_root"
    );

    // 2. Workbench reports local_body_present=false, suppresses false 'deleted saves' diff, and blocks empty snapshot commits
    let wb_uninstalled = get_workbench_inner(&state, "rpgm-demo").unwrap();
    assert!(!wb_uninstalled.local_body_present);
    assert!(
        wb_uninstalled.workspace_diff.is_none(),
        "uninstalled game must not report false 'removed files' workspaceDiff"
    );
    let commit_err = commit_snapshot_inner(&state, "rpgm-demo", None, false, false).unwrap_err();
    assert_eq!(commit_err.code, "VALIDATION_ERROR");

    // 3. Reinstall pure body from cloud: restores save/file1.rmmzsave WITHOUT creating a junk 0-file pre_restore snapshot!
    let installed = install_remote_body_inner(
        &state,
        "cloud-1",
        "rpgm-demo",
        &manifest.version_id,
        None,
    )
    .await
    .unwrap();
    assert!(installed.saves_restored);
    assert_eq!(
        fs::read(game_dir.join("save/file1.rmmzsave")).unwrap(),
        b"save-slot-1"
    );
    let wb_reinstalled = get_workbench_inner(&state, "rpgm-demo").unwrap();
    assert!(wb_reinstalled.local_body_present);
    assert_eq!(
        wb_reinstalled.snapshots.len(),
        1,
        "fresh pure-body reinstall onto empty save dir must skip creating a 0-file pre_restore snapshot, got: {:?}",
        wb_reinstalled
            .snapshots
            .iter()
            .map(|s| (&s.kind, s.file_count))
            .collect::<Vec<_>>()
    );
    assert!(!wb_reinstalled.workspace_diff.unwrap().has_changes);
}

#[tokio::test]
async fn reinstalling_dual_scope_body_with_renamed_exe_syncs_exe_rel_and_keeps_timeline_clean() {
    use gamesaver_app_lib::commands::{
        get_workbench_inner, install_remote_body_inner, package_game_inner,
    };
    use gamesaver_rule_engine::{
        FileScopePolicy, FileScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
        RULE_SCHEMA_VERSION,
    };
    use gamesaver_save_vault::{CommitSnapshotRequest, SnapshotKind};

    let tmp = TempDir::new().unwrap();
    let app_data = tmp.path().join("app-data");
    let managed_root = tmp.path().join("ManagedLib");
    let cloud_root = tmp.path().join("CloudRemote");
    let extra_save_dir = tmp.path().join("ExternalProfileDir");
    fs::create_dir_all(&managed_root).unwrap();
    fs::create_dir_all(&cloud_root).unwrap();
    fs::create_dir_all(&extra_save_dir).unwrap();

    let state = DesktopAppState::initialize(app_data).unwrap();
    state.settings.lock().unwrap().managed_library_root =
        Some(managed_root.to_string_lossy().into_owned());
    let remote_cfg = StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
        root: cloud_root.to_string_lossy().into_owned(),
    });
    state
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "cloud-1".into(),
            name: "LocalCloud".into(),
            driver: "fs".into(),
            config_encrypted: state.seal_remote_config(&remote_cfg).unwrap(),
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();

    // 1. 准备带双作用域（<gameRoot>/save + 外部配置目录）的托管单机游戏，上传 v1（Game_v1.exe）
    let game_dir = managed_root.join("dual-reinstall-demo");
    fs::create_dir_all(game_dir.join("save")).unwrap();
    fs::write(game_dir.join("Game_v1.exe"), b"MZ-v1").unwrap();
    fs::write(game_dir.join("save/slot0.sav"), b"slot-zero-progress").unwrap();
    fs::write(extra_save_dir.join("global.cfg"), b"external-settings").unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "dual-reinstall-demo".into(),
            display_name: "Dual Reinstall Demo".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game_v1.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();
    state
        .vault
        .set_active_rule(
            "dual-reinstall-demo",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "dual-reinstall-demo".into(),
                source: RuleSource::EnginePlugin,
                confidence: 90,
                steam_id_format: None,
                scopes: vec![
                    ScopeRule::File(FileScopeRule {
                        id: "game-save".into(),
                        root: "<gameRoot>/save".into(),
                        policy: FileScopePolicy::WholeSubtree,
                        include: vec![],
                        exclude: vec![],
                        max_file_bytes: 64 * 1024 * 1024,
                        max_file_count: 1000,
                    }),
                    ScopeRule::File(FileScopeRule {
                        id: "ext-cfg".into(),
                        root: extra_save_dir.to_string_lossy().into_owned(),
                        policy: FileScopePolicy::WholeSubtree,
                        include: vec![],
                        exclude: vec![],
                        max_file_bytes: 64 * 1024 * 1024,
                        max_file_count: 1000,
                    }),
                ],
                notes: vec![],
            },
        )
        .unwrap();
    state
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "dual-reinstall-demo".into(),
            kind: SnapshotKind::Manual,
            device_id: "dev-1".into(),
            note: Some("dual-scope baseline".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();

    // 2. 另一台设备上传改名后的新版本体 v2（Game_v2.exe）
    let state_b = DesktopAppState::initialize(tmp.path().join("app-data-b")).unwrap();
    state_b
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "cloud-1".into(),
            name: "LocalCloud".into(),
            driver: "fs".into(),
            config_encrypted: state_b.seal_remote_config(&remote_cfg).unwrap(),
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();
    let v2_src = tmp.path().join("SrcV2");
    fs::create_dir_all(&v2_src).unwrap();
    fs::write(v2_src.join("Game_v2.exe"), b"MZ-v2-renamed").unwrap();
    state_b
        .vault
        .register_game(RegisterGameRequest {
            game_id: "dual-reinstall-demo".into(),
            display_name: "Dual Reinstall Demo".into(),
            install_root: v2_src,
            executable_rel: "Game_v2.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();
    let v2_manifest = package_game_inner(&state_b, "cloud-1", "dual-reinstall-demo")
        .await
        .unwrap();

    // 3. 本机卸载旧本体（保留外部配置目录），然后从云商店重装新版 v2
    uninstall_managed_body_inner(&state, "dual-reinstall-demo").unwrap();
    assert!(!game_dir.exists());

    let installed = install_remote_body_inner(
        &state,
        "cloud-1",
        "dual-reinstall-demo",
        &v2_manifest.version_id,
        None,
    )
    .await
    .unwrap();
    assert!(installed.saves_restored);
    assert_eq!(
        fs::read(game_dir.join("save/slot0.sav")).unwrap(),
        b"slot-zero-progress"
    );

    // 4. executable_rel 必须自动同步为 Game_v2.exe，local_body_present=true，且时间线无冗余缺文件 pre_restore
    let wb = get_workbench_inner(&state, "dual-reinstall-demo").unwrap();
    assert_eq!(wb.game.executable_rel.to_string_lossy(), "Game_v2.exe");
    assert!(
        wb.local_body_present,
        "reinstalling version with renamed executable must update executable_rel so local_body_present is true"
    );
    assert_eq!(
        wb.snapshots.len(),
        1,
        "dual-scope reinstall with unchanged external scope must not create a partial pre_restore snapshot"
    );
    assert!(!wb.workspace_diff.unwrap().has_changes);
}
