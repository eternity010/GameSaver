use gamesaver_app_lib::commands::{
    delete_remote_version_inner, install_remote_body_inner, list_store_catalog_inner,
    migrate_game_to_managed_inner, package_game_inner, register_games_inner, rename_game_inner,
    save_manual_rule_inner, set_cover_file_inner, uninstall_managed_body_inner, RegisterGameInput,
};
use gamesaver_app_lib::state::{DesktopAppState, StoredRemoteConfig};
use gamesaver_rule_engine::{FileScopePolicy, FileScopeRule, PlatformSource, ScopeRule};
use gamesaver_save_vault::{
    CommitSnapshotRequest, RegisterGameRequest, SnapshotKind, SyncRemoteRecord,
};
use gamesaver_sync_engine::{OpenDalDriverConfig, SyncCoordinator};
use std::fs;
use tempfile::TempDir;

#[test]
fn managed_library_copy_import_preserves_original_and_uninstall_enforces_safety_guard() {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    let managed_root = tmp.path().join("ManagedLibrary");
    state.settings.lock().unwrap().managed_library_root =
        Some(managed_root.to_string_lossy().into_owned());

    // 1. 准备一款散落磁盘的非官方单机游戏与一款 Steam 官方游戏
    let standalone_src = tmp.path().join("Downloads/PortableRPG");
    fs::create_dir_all(standalone_src.join("saves")).unwrap();
    fs::write(standalone_src.join("RPG.exe"), b"MZ-standalone").unwrap();
    fs::write(standalone_src.join("saves/slot1.sav"), b"save-v1").unwrap();

    let steam_src = tmp.path().join("Steam/steamapps/common/OfficialGame");
    fs::create_dir_all(&steam_src).unwrap();
    fs::write(steam_src.join("Official.exe"), b"MZ-steam").unwrap();

    // 2. 同时纳管两者并勾选复制到统一托管库：单机复制进托管库且原目录保留，Steam 保持原地零拷贝
    let registered = register_games_inner(
        &state,
        vec![
            RegisterGameInput {
                game_id: "portable-rpg".into(),
                display_name: "Portable RPG".into(),
                install_root: standalone_src.to_string_lossy().into_owned(),
                executable_rel: "RPG.exe".into(),
                platform_source: PlatformSource::Local,
                platform_app_id: None,
                initial_rule: None,
                import_to_managed_library: true,
            },
            RegisterGameInput {
                game_id: "steam-official".into(),
                display_name: "Official Game".into(),
                install_root: steam_src.to_string_lossy().into_owned(),
                executable_rel: "Official.exe".into(),
                platform_source: PlatformSource::Steam,
                platform_app_id: Some("999999".into()),
                initial_rule: None,
                import_to_managed_library: true,
            },
        ],
    )
    .unwrap();

    let managed_rec = registered
        .iter()
        .find(|r| r.game_id == "portable-rpg")
        .unwrap();
    assert_eq!(managed_rec.platform_source, "managed_body");
    assert_eq!(managed_rec.install_root, managed_root.join("portable-rpg"));
    assert!(managed_rec.install_root.join("RPG.exe").is_file());
    assert!(
        standalone_src.join("RPG.exe").is_file(),
        "复制到统一托管库后必须保留原目录备份"
    );

    let steam_rec = registered
        .iter()
        .find(|r| r.game_id == "steam-official")
        .unwrap();
    assert_eq!(steam_rec.platform_source, "steam");
    assert_eq!(steam_rec.install_root, steam_src);

    // 3. 官方 Steam 游戏绝不允许迁移或卸载本体
    assert!(migrate_game_to_managed_inner(&state, "steam-official").is_err());
    let uninstall_steam_err = uninstall_managed_body_inner(&state, "steam-official").unwrap_err();
    assert_eq!(uninstall_steam_err.code, "VALIDATION_ERROR");
    assert!(steam_src.join("Official.exe").is_file());

    // 4. 为托管单机游戏配置存档规则并写入新进度，然后卸载本地托管副本
    save_manual_rule_inner(
        &state,
        "portable-rpg",
        vec![ScopeRule::File(FileScopeRule {
            id: "saves".into(),
            root: "<gameRoot>/saves".into(),
            policy: FileScopePolicy::WholeSubtree,
            include: vec![],
            exclude: vec![],
            max_file_bytes: 64 * 1024 * 1024,
            max_file_count: 1000,
        })],
    )
    .unwrap();
    fs::write(
        managed_rec.install_root.join("saves/slot1.sav"),
        b"save-before-uninstall",
    )
    .unwrap();

    let report = uninstall_managed_body_inner(&state, "portable-rpg").unwrap();
    assert!(report.reclaimed_bytes > 0);
    assert!(
        report.safety_snapshot_id.is_some(),
        "卸载前工作区有未提交存档时必须先自动创建安全快照"
    );
    assert!(!managed_rec.install_root.exists());
    assert!(
        standalone_src.join("RPG.exe").is_file(),
        "卸载托管副本不得影响用户的原始备份目录"
    );
}

#[tokio::test]
async fn cloud_body_store_uploads_with_cover_lists_cards_installs_with_rule_and_saves_and_deletes_version() {
    let tmp = TempDir::new().unwrap();
    let shared_cloud_dir = tmp.path().join("SharedCloudRemote");
    fs::create_dir_all(&shared_cloud_dir).unwrap();

    // --- 机器 A：安装单机游戏、设置封面、配置规则、提交存档、上传纯净本体到云商店 ---
    let state_a = DesktopAppState::initialize(tmp.path().join("machine-a-data")).unwrap();
    let game_a_dir = tmp.path().join("MachineA/RJ01234567_Game");
    fs::create_dir_all(game_a_dir.join("www/save")).unwrap();
    fs::write(game_a_dir.join("Game.exe"), b"MZ-body-binary").unwrap();
    fs::write(game_a_dir.join("assets.pak"), b"pure-game-assets").unwrap();
    fs::write(game_a_dir.join("www/save/file1.rpgsave"), b"machine-a-save-progress").unwrap();

    let cover_src = tmp.path().join("cover.png");
    let png_bytes: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R',
    ];
    fs::write(&cover_src, png_bytes).unwrap();

    state_a
        .vault
        .register_game(RegisterGameRequest {
            game_id: "dlsite-rj01234567".into(),
            display_name: "救生员狂热".into(),
            install_root: game_a_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    set_cover_file_inner(
        &state_a,
        "dlsite-rj01234567",
        &cover_src.to_string_lossy(),
    )
    .unwrap();
    save_manual_rule_inner(
        &state_a,
        "dlsite-rj01234567",
        vec![ScopeRule::File(FileScopeRule {
            id: "rpgm-save".into(),
            root: "<gameRoot>/www/save".into(),
            policy: FileScopePolicy::WholeSubtree,
            include: vec![],
            exclude: vec![],
            max_file_bytes: 64 * 1024 * 1024,
            max_file_count: 1000,
        })],
    )
    .unwrap();

    state_a
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "dlsite-rj01234567".into(),
            kind: SnapshotKind::Manual,
            device_id: state_a.device_identity().device_id,
            note: Some("机器A进度".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();

    let remote_cfg = StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
        root: shared_cloud_dir.to_string_lossy().into_owned(),
    });
    let register_remote = |st: &DesktopAppState| {
        st.vault
            .upsert_sync_remote(&SyncRemoteRecord {
                remote_id: "cloud-1".into(),
                name: "Shared Cloud".into(),
                driver: "fs".into(),
                config_encrypted: st.seal_remote_config(&remote_cfg).unwrap(),
                e2e_enabled: false,
                enabled: true,
            })
            .unwrap();
    };
    register_remote(&state_a);

    // 同步存档到云端，然后上传纯净本体（会自动顺手发布目录与封面）
    let (storage_a, codec_a) = state_a.get_or_open_plain_remote("cloud-1").unwrap();
    let coord_a = SyncCoordinator::new(
        "cloud-1",
        state_a.vault.clone(),
        storage_a,
        codec_a,
        state_a.device_identity(),
    );
    coord_a
        .sync_game_auto("dlsite-rj01234567", "main")
        .await
        .unwrap();

    let manifest = package_game_inner(&state_a, "cloud-1", "dlsite-rj01234567")
        .await
        .unwrap();
    assert_eq!(manifest.file_count, 2, "本体包应仅包含 Game.exe 与 assets.pak，剔除存档目录");

    // --- 机器 B：全新空库 + 已配置统一单机库目录，在商店看到带封面的卡片并一键安装 ---
    let state_b = DesktopAppState::initialize(tmp.path().join("machine-b-data")).unwrap();
    let b_managed_root = tmp.path().join("MachineB/GameSaverLibrary");
    state_b.settings.lock().unwrap().managed_library_root =
        Some(b_managed_root.to_string_lossy().into_owned());
    register_remote(&state_b);

    let cards = list_store_catalog_inner(&state_b, "cloud-1").await.unwrap();
    assert_eq!(cards.len(), 1);
    let card = &cards[0];
    assert_eq!(card.game_id, "dlsite-rj01234567");
    assert_eq!(card.display_name, "救生员狂热");
    assert!(!card.in_local_library);
    assert!(!card.local_body_present);
    assert!(card.cover.is_some(), "商店列表应自动从云端拉取并展示封面");

    // 不传 target_dir，自动安装到机器 B 的统一托管库，并自动恢复规则 + 存档
    let installed = install_remote_body_inner(
        &state_b,
        "cloud-1",
        "dlsite-rj01234567",
        &manifest.version_id,
        None,
    )
    .await
    .unwrap();
    assert!(installed.registered_in_library);
    assert!(installed.rule_imported);
    assert!(installed.saves_restored);
    assert_eq!(
        installed.install.install_dir,
        b_managed_root.join("dlsite-rj01234567")
    );
    assert_eq!(
        fs::read(installed.install.install_dir.join("Game.exe")).unwrap(),
        b"MZ-body-binary"
    );
    assert_eq!(
        fs::read(installed.install.install_dir.join("www/save/file1.rpgsave")).unwrap(),
        b"machine-a-save-progress",
        "一键安装本体后应自动恢复机器 A 的最新云端存档"
    );

    // 重新列出商店：状态已变为「已在游戏库」
    let cards_after = list_store_catalog_inner(&state_b, "cloud-1").await.unwrap();
    assert!(cards_after[0].in_local_library);
    assert!(cards_after[0].local_body_present);

    // 删除该云端本体版本后，商店列表清空
    delete_remote_version_inner(&state_b, "cloud-1", "dlsite-rj01234567", &manifest.version_id)
        .await
        .unwrap();
    assert!(list_store_catalog_inner(&state_b, "cloud-1")
        .await
        .unwrap()
        .is_empty());
}

#[test]
fn body_archive_store_defaults_enabled_for_fresh_and_legacy_settings_but_respects_explicit_off() {
    let tmp = TempDir::new().unwrap();

    // 1. 全新安装默认开启本体云库
    let fresh = DesktopAppState::initialize(tmp.path().join("fresh")).unwrap();
    assert!(fresh.settings.lock().unwrap().body_archive_extension_enabled);

    // 2. 旧版 settings.json（无 managedLibraryRoot 字段且旧默认 false）升级时自动迁移为开启
    let legacy_dir = tmp.path().join("legacy");
    fs::create_dir_all(&legacy_dir).unwrap();
    fs::write(
        legacy_dir.join("settings.json"),
        r#"{
  "hotSnapshotEnabled": true,
  "hotSnapshotCooldownSec": 60,
  "retentionPolicy": { "keep_versions_per_branch": 20, "keep_autosaves_per_game": 2 },
  "bodyArchiveExtensionEnabled": false,
  "customEnginePluginsDir": null,
  "deviceId": "legacy-dev",
  "deviceName": "Legacy-PC"
}"#,
    )
    .unwrap();
    let migrated = DesktopAppState::initialize(legacy_dir.clone()).unwrap();
    assert!(migrated.settings.lock().unwrap().body_archive_extension_enabled);

    // 3. 新版中用户明确关闭本体云库时，重启后尊重用户选择
    let explicit_off_dir = tmp.path().join("explicit-off");
    fs::create_dir_all(&explicit_off_dir).unwrap();
    fs::write(
        explicit_off_dir.join("settings.json"),
        r#"{
  "hotSnapshotEnabled": true,
  "hotSnapshotCooldownSec": 60,
  "retentionPolicy": { "keep_versions_per_branch": 20, "keep_autosaves_per_game": 2 },
  "bodyArchiveExtensionEnabled": false,
  "managedLibraryRoot": null,
  "customEnginePluginsDir": null,
  "deviceId": "modern-dev",
  "deviceName": "Modern-PC"
}"#,
    )
    .unwrap();
    let respected = DesktopAppState::initialize(explicit_off_dir).unwrap();
    assert!(!respected.settings.lock().unwrap().body_archive_extension_enabled);
}

#[test]
fn manual_relative_rule_normalizes_to_gameroot_and_survives_managed_migration() {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    let managed_root = tmp.path().join("ManagedLib");
    state.settings.lock().unwrap().managed_library_root =
        Some(managed_root.to_string_lossy().into_owned());

    let src_dir = tmp.path().join("Downloads/ZombieGame");
    fs::create_dir_all(src_dir.join("GameSave")).unwrap();
    fs::write(src_dir.join("Zombie.exe"), b"MZ").unwrap();
    fs::write(src_dir.join("GameSave/savefile.savedata"), b"v1").unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "zombie-rel".into(),
            display_name: "尸姬之梦".into(),
            install_root: src_dir.clone(),
            executable_rel: "Zombie.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();

    // 1. 手动规则直接填裸相对路径 `GameSave` 应自动标准化为 `<gameRoot>/GameSave`
    let saved = save_manual_rule_inner(
        &state,
        "zombie-rel",
        vec![ScopeRule::File(FileScopeRule {
            id: String::new(),
            root: "GameSave".into(),
            policy: FileScopePolicy::WholeSubtree,
            include: vec![],
            exclude: vec![],
            max_file_bytes: 64 * 1024 * 1024,
            max_file_count: 1000,
        })],
    )
    .unwrap();
    assert!(matches!(
        &saved.scopes[0],
        ScopeRule::File(f) if f.root == "<gameRoot>/GameSave"
    ));

    // 2. 即使规则里原本存了旧目录的绝对路径，迁移进统一托管库时也应自动转为 `<gameRoot>/GameSave`
    let mut abs_rule = saved.clone();
    if let ScopeRule::File(f) = &mut abs_rule.scopes[0] {
        f.root = src_dir.join("GameSave").to_string_lossy().into_owned();
    }
    state.vault.set_active_rule("zombie-rel", abs_rule).unwrap();

    let migrated = migrate_game_to_managed_inner(&state, "zombie-rel").unwrap();
    assert_eq!(migrated.install_root, managed_root.join("zombie-rel"));
    let post_rule = state.vault.get_active_rule("zombie-rel").unwrap();
    assert!(matches!(
        &post_rule.scopes[0],
        ScopeRule::File(f) if f.root == "<gameRoot>/GameSave"
    ));

    // 3. 验证重命名游戏仅更新 display_name，不影响 game_id 与目录路径
    let renamed = rename_game_inner(&state, "zombie-rel", "尸姬之梦·完整版").unwrap();
    assert_eq!(renamed.display_name, "尸姬之梦·完整版");
    assert_eq!(renamed.game_id, "zombie-rel");
    assert_eq!(renamed.install_root, managed_root.join("zombie-rel"));

    // 4. 验证非法 game_id（含空格/路径分隔符）在注册阶段即被拒绝
    let bad = register_games_inner(
        &state,
        vec![RegisterGameInput {
            game_id: "../bad id".into(),
            display_name: "Bad".into(),
            install_root: src_dir.to_string_lossy().into_owned(),
            executable_rel: "Zombie.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            initial_rule: None,
            import_to_managed_library: false,
        }],
    );
    assert_eq!(bad.unwrap_err().code, "VALIDATION_ERROR");
}

#[test]
fn desktop_state_recovers_interrupted_body_transfers_enforces_lock_and_discards_staging() {
    use gamesaver_app_lib::commands::{discard_transfer_inner, list_transfers_inner};
    use gamesaver_body_archive_ext::{
        BodyTransferDirection, BodyTransferPhase, BodyTransferRecord, BodyTransferStatus,
        StagingStore,
    };

    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().join("app-data");
    let staging_store = StagingStore::new(data_root.join("staging").join("body-transfers"));
    let payload_dir = tmp.path().join("staging-disk/.gamesaver-staging/tx-crash-1");
    fs::create_dir_all(&payload_dir).unwrap();
    let staged_zip = payload_dir.join("archive.zip");
    fs::write(&staged_zip, vec![0x55u8; 4096]).unwrap();

    // 模拟崩溃前残留的 Running 任务
    staging_store
        .save_record(&BodyTransferRecord {
            transfer_id: "tx-crash-1".into(),
            game_id: "crashed-game".into(),
            game_name: "Crashed Game".into(),
            remote_id: "baidu".into(),
            direction: BodyTransferDirection::Upload,
            status: BodyTransferStatus::Running,
            phase: BodyTransferPhase::Uploading,
            stage: "uploading".into(),
            percent: 60,
            done_bytes: 2048,
            total_bytes: 4096,
            speed_bytes_per_sec: 0,
            done_files: 10,
            total_files: 10,
            source_dir: None,
            executable_rel: None,
            target_dir: None,
            version_id: Some("v-1".into()),
            version_label: None,
            payload_dir: Some(payload_dir.clone()),
            archive_path: Some(staged_zip.clone()),
            archive_ready: true,
            archive_bytes: 4096,
            total_raw_bytes: 8192,
            archive_blake3: Some("abc".into()),
            excluded_patterns: vec![],
            uploaded_volumes: vec![],
            multipart_resume: None,
            staging_bytes: 4096,
            error_message: None,
            created_at: 100,
            updated_at: 100,
        })
        .unwrap();

    // 同时写入一条旧会话已完成且暂存为 0 的历史记录：启动恢复时必须自动清理，绝不反复复活
    staging_store
        .save_record(&BodyTransferRecord {
            transfer_id: "tx-done-old".into(),
            game_id: "finished-game".into(),
            game_name: "Finished Game".into(),
            remote_id: "baidu".into(),
            direction: BodyTransferDirection::Upload,
            status: BodyTransferStatus::Completed,
            phase: BodyTransferPhase::Done,
            stage: "纯净本体上传完成".into(),
            percent: 100,
            done_bytes: 4096,
            total_bytes: 4096,
            speed_bytes_per_sec: 0,
            done_files: 10,
            total_files: 10,
            source_dir: None,
            executable_rel: None,
            target_dir: None,
            version_id: Some("v-done".into()),
            version_label: None,
            payload_dir: None,
            archive_path: None,
            archive_ready: false,
            archive_bytes: 4096,
            total_raw_bytes: 4096,
            archive_blake3: Some("def".into()),
            excluded_patterns: vec![],
            uploaded_volumes: vec![],
            multipart_resume: None,
            staging_bytes: 0,
            error_message: None,
            created_at: 90,
            updated_at: 95,
        })
        .unwrap();

    // 重启初始化 DesktopAppState：自动清理旧已完成记录，同时恢复崩溃任务为 Interrupted 并报告真实暂存字节数
    let state = DesktopAppState::initialize(data_root.clone()).unwrap();
    let listed = list_transfers_inner(&state);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].transfer_id, "tx-crash-1");
    assert_eq!(listed[0].status, "interrupted");
    assert!(listed[0].can_retry);
    assert!(listed[0].can_discard);
    assert_eq!(listed[0].staging_bytes, 4096);
    assert!(!data_root.join("staging/body-transfers/tx-done-old").exists());

    // 验证单游戏防重入互斥锁
    let _flag = state
        .body_transfers
        .acquire("crashed-game", "tx-live-1")
        .unwrap();
    let dup = state
        .body_transfers
        .acquire("crashed-game", "tx-live-2")
        .unwrap_err();
    assert_eq!(dup.code, "TRANSFER_ALREADY_RUNNING");
    state.body_transfers.release("crashed-game", "tx-live-1");

    // 清理暂存任务：释放磁盘空间并移除记录
    let disc = discard_transfer_inner(&state, "tx-crash-1").unwrap();
    assert!(disc.reclaimed_bytes >= 4096);
    assert!(!staged_zip.exists());
    assert!(list_transfers_inner(&state).is_empty());
}

#[test]
fn desktop_state_auto_migrates_legacy_unity_player_session_registry_exclusion() {
    use gamesaver_rule_engine::{RegistryScopeRule, RuleSource, SaveRuleDocument, RULE_SCHEMA_VERSION};

    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().join("app-data");
    let game_dir = tmp.path().join("UnityGame");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();

    // 先写入带旧版 `unity.player_session_*` 排除项的激活规则
    {
        let state1 = DesktopAppState::initialize(data_root.clone()).unwrap();
        state1
            .vault
            .register_game(gamesaver_save_vault::RegisterGameRequest {
                game_id: "unity-legacy".into(),
                display_name: "Unity Legacy".into(),
                install_root: game_dir.clone(),
                executable_rel: "Game.exe".into(),
                platform_source: PlatformSource::Local,
                platform_app_id: None,
            })
            .unwrap();
        state1
            .vault
            .set_active_rule(
                "unity-legacy",
                SaveRuleDocument {
                    schema_version: RULE_SCHEMA_VERSION,
                    game_id: "unity-legacy".into(),
                    source: RuleSource::EnginePlugin,
                    confidence: 88,
                    steam_id_format: None,
                    scopes: vec![ScopeRule::Registry(RegistryScopeRule {
                        id: "unity-player-prefs".into(),
                        root: "<hkcu>\\Software\\Studio\\Game".into(),
                        include_values: vec![],
                        exclude_values: vec![
                            "Screenmanager *".into(),
                            "unity.player_session_*".into(),
                        ],
                        exclude_subkeys: vec![],
                    })],
                    notes: vec![],
                },
            )
            .unwrap();
    }

    // 重启初始化：自动收口为 `unity.player_session*`（同时覆盖 session_count 与 sessionid）
    let state2 = DesktopAppState::initialize(data_root).unwrap();
    let migrated = state2.vault.get_active_rule("unity-legacy").unwrap();
    match &migrated.scopes[0] {
        ScopeRule::Registry(reg) => {
            assert!(reg.exclude_values.iter().any(|v| v == "unity.player_session*"));
            assert!(!reg.exclude_values.iter().any(|v| v == "unity.player_session_*"));
        }
        other => panic!("expected registry scope, got {other:?}"),
    }
}

#[tokio::test]
async fn auto_sync_on_exit_respects_toggle_pushes_unpushed_head_and_skips_when_already_in_sync() {
    use gamesaver_app_lib::commands::{auto_sync_game_on_exit_inner, game_needs_exit_cloud_sync};
    use gamesaver_rule_engine::{
        FileScopePolicy, FileScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
        RULE_SCHEMA_VERSION,
    };
    use gamesaver_save_vault::{CommitSnapshotRequest, SnapshotKind};

    let tmp = TempDir::new().unwrap();
    let cloud_root = tmp.path().join("cloud-fs");
    fs::create_dir_all(&cloud_root).unwrap();
    let game_dir = tmp.path().join("GameExitSync");
    fs::create_dir_all(game_dir.join("GameSave")).unwrap();
    fs::write(game_dir.join("Hero.exe"), b"MZ").unwrap();
    fs::write(game_dir.join("GameSave/slot1.sav"), b"save-v1").unwrap();

    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    assert!(
        state.settings.lock().unwrap().auto_sync_on_exit,
        "关闭游戏自动同步云端默认应为开启"
    );

    // 注册远端存储与游戏规则
    let sealed = state
        .seal_remote_config(&StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
            root: cloud_root.to_string_lossy().into_owned(),
        }))
        .unwrap();
    state
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "cloud-exit".into(),
            name: "Local Cloud".into(),
            driver: "fs".into(),
            config_encrypted: sealed,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();
    state
        .vault
        .register_game(gamesaver_save_vault::RegisterGameRequest {
            game_id: "exit-sync-game".into(),
            display_name: "Exit Sync Game".into(),
            install_root: game_dir.clone(),
            executable_rel: "Hero.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    state
        .vault
        .set_active_rule(
            "exit-sync-game",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "exit-sync-game".into(),
                source: RuleSource::UserManual,
                confidence: 100,
                steam_id_format: None,
                scopes: vec![ScopeRule::File(FileScopeRule {
                    id: "saves".into(),
                    root: "<gameRoot>/GameSave".into(),
                    policy: FileScopePolicy::WholeSubtree,
                    include: vec![],
                    exclude: vec![],
                    max_file_bytes: 64 * 1024 * 1024,
                    max_file_count: 1000,
                })],
                notes: vec![],
            },
        )
        .unwrap();

    // 提交一份本地快照（模拟局内热备或退出快照）
    state
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "exit-sync-game".into(),
            kind: SnapshotKind::Exit,
            device_id: "dev-1".into(),
            note: Some("退出快照".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();

    // 1. 当关闭自动同步开关时，应跳过云端同步
    state.settings.lock().unwrap().auto_sync_on_exit = false;
    assert!(!game_needs_exit_cloud_sync(&state, "exit-sync-game", true));
    let skipped = auto_sync_game_on_exit_inner(None, &state, "exit-sync-game", "main").await;
    assert!(skipped.is_empty());

    // 2. 开启开关后，即使本次退出无新增改动但本地 head 领先云端，也应触发推送
    state.settings.lock().unwrap().auto_sync_on_exit = true;
    assert!(game_needs_exit_cloud_sync(&state, "exit-sync-game", false));
    let res = auto_sync_game_on_exit_inner(None, &state, "exit-sync-game", "main").await;
    assert_eq!(res.len(), 1);
    assert!(matches!(
        res[0].1.as_ref().unwrap().outcome,
        gamesaver_sync_engine::SyncExecutionOutcome::Pushed { .. }
    ));

    // 3. 同步完成且无新改动退出时，不再触发多余云端请求
    assert!(!game_needs_exit_cloud_sync(&state, "exit-sync-game", false));
}

#[tokio::test]
async fn reinstalling_pure_body_preserves_gameroot_saves_and_blocks_traversal_and_dedups_scope_ids() {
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
            remote_id: "cloud-reinstall".into(),
            name: "Local Cloud".into(),
            driver: "fs".into(),
            config_encrypted: sealed,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();

    // 1. 注册游戏并验证重复 scope.id 在服务端被自动去重（P0-7）
    let game_dir = managed_root.join("reinstall-rpg");
    fs::create_dir_all(game_dir.join("GameSave")).unwrap();
    fs::create_dir_all(game_dir.join("ExtraSave")).unwrap();
    fs::write(game_dir.join("Hero.exe"), b"MZ-v1").unwrap();
    fs::write(game_dir.join("GameSave/slot1.sav"), b"save-initial").unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "reinstall-rpg".into(),
            display_name: "Reinstall RPG".into(),
            install_root: game_dir.clone(),
            executable_rel: "Hero.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();

    let saved_rule = save_manual_rule_inner(
        &state,
        "reinstall-rpg",
        vec![
            ScopeRule::File(FileScopeRule {
                id: "manual-file-2".into(),
                root: "<gameRoot>/GameSave".into(),
                policy: FileScopePolicy::WholeSubtree,
                include: vec![],
                exclude: vec![],
                max_file_bytes: 64 * 1024 * 1024,
                max_file_count: 1000,
            }),
            ScopeRule::File(FileScopeRule {
                id: "manual-file-2".into(),
                root: "<gameRoot>/ExtraSave".into(),
                policy: FileScopePolicy::WholeSubtree,
                include: vec![],
                exclude: vec![],
                max_file_bytes: 64 * 1024 * 1024,
                max_file_count: 1000,
            }),
        ],
    )
    .unwrap();
    let ids: Vec<&str> = saved_rule
        .scopes
        .iter()
        .map(|s| match s {
            ScopeRule::File(f) => f.id.as_str(),
            ScopeRule::Registry(r) => r.id.as_str(),
        })
        .collect();
    assert_eq!(ids, vec!["manual-file-2", "manual-file-2-2"]);

    // 2. 提交基线快照并上传纯净本体（不含 GameSave）
    state
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "reinstall-rpg".into(),
            kind: SnapshotKind::Manual,
            device_id: "dev-1".into(),
            note: Some("baseline".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();
    let (storage, codec) = state.get_or_open_plain_remote("cloud-reinstall").unwrap();
    let coord = SyncCoordinator::new(
        "cloud-reinstall",
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    coord.sync_game_auto("reinstall-rpg", "main").await.unwrap();
    let manifest = package_game_inner(&state, "cloud-reinstall", "reinstall-rpg")
        .await
        .unwrap();

    // 3. 本地产生未提交新存档（触发 safety_snapshot -> Ahead），再重装纯净本体：绝不可清空 <gameRoot>/GameSave！（P0-1）
    fs::write(game_dir.join("GameSave/slot1.sav"), b"save-precious-local").unwrap();
    let res_ahead = install_remote_body_inner(
        &state,
        "cloud-reinstall",
        "reinstall-rpg",
        &manifest.version_id,
        None,
    )
    .await
    .unwrap();
    assert!(res_ahead.safety_snapshot_id.is_some());
    assert!(res_ahead.saves_restored);
    assert_eq!(
        fs::read(game_dir.join("GameSave/slot1.sav")).unwrap(),
        b"save-precious-local",
        "reinstalling pure body when Ahead must restore <gameRoot> saves after directory swap"
    );

    // 4. 工作区干净且与云端完全一致（UpToDate）时再次重装纯净本体：同样必须保留 <gameRoot>/GameSave！
    let res_uptodate = install_remote_body_inner(
        &state,
        "cloud-reinstall",
        "reinstall-rpg",
        &manifest.version_id,
        None,
    )
    .await
    .unwrap();
    assert!(res_uptodate.saves_restored);
    assert_eq!(
        fs::read(game_dir.join("GameSave/slot1.sav")).unwrap(),
        b"save-precious-local",
        "reinstalling pure body when UpToDate must restore <gameRoot> saves after directory swap"
    );

    // 5. 卸载托管本体必须拦截含 `..` 路径穿越的 install_root（P0-8）
    let victim_dir = tmp.path().join("VictimOutside");
    fs::create_dir_all(&victim_dir).unwrap();
    fs::write(victim_dir.join("important.txt"), b"DO-NOT-DELETE").unwrap();
    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "evil-traversal".into(),
            display_name: "Evil".into(),
            install_root: managed_root.join("..").join("VictimOutside"),
            executable_rel: "Evil.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();
    let err = uninstall_managed_body_inner(&state, "evil-traversal").unwrap_err();
    assert_eq!(err.code, "VALIDATION_ERROR");
    assert_eq!(
        fs::read(victim_dir.join("important.txt")).unwrap(),
        b"DO-NOT-DELETE"
    );
}

#[tokio::test]
async fn body_store_disk_cache_hydrates_offline_and_batch_cover_pull_uses_single_list() {
    use bytes::Bytes;
    use gamesaver_app_lib::commands::{
        get_cached_store_catalog_inner, get_cover_inner, pull_missing_remote_covers_batch,
    };
    use gamesaver_sync_engine::{FaultInjectableMemoryStorage, RemoteStorage};
    use std::sync::Arc;

    let tmp = TempDir::new().unwrap();
    let shared_cloud = tmp.path().join("SharedCloudCacheTest");
    fs::create_dir_all(&shared_cloud).unwrap();

    let state_a = DesktopAppState::initialize(tmp.path().join("state-a")).unwrap();
    let game_dir = tmp.path().join("Games/CacheGame");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ-cache").unwrap();
    state_a
        .vault
        .register_game(RegisterGameRequest {
            game_id: "cache-game".into(),
            display_name: "Cache Game".into(),
            install_root: game_dir,
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();

    let remote_cfg = StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
        root: shared_cloud.to_string_lossy().into_owned(),
    });
    let bind_remote = |st: &DesktopAppState| {
        st.vault
            .upsert_sync_remote(&SyncRemoteRecord {
                remote_id: "cloud-cache".into(),
                name: "Cache Remote".into(),
                driver: "fs".into(),
                config_encrypted: st.seal_remote_config(&remote_cfg).unwrap(),
                e2e_enabled: false,
                enabled: true,
            })
            .unwrap();
    };
    bind_remote(&state_a);
    let manifest = package_game_inner(&state_a, "cloud-cache", "cache-game")
        .await
        .unwrap();

    // 机器 B：首次拉取前本地磁盘缓存为空；首次拉取后缓存自动落盘，即使删除远端也能 0 网络瞬时回填
    let state_b = DesktopAppState::initialize(tmp.path().join("state-b")).unwrap();
    bind_remote(&state_b);
    assert!(get_cached_store_catalog_inner(&state_b, "cloud-cache").is_empty());

    let fresh = list_store_catalog_inner(&state_b, "cloud-cache")
        .await
        .unwrap();
    assert_eq!(fresh.len(), 1);

    // 删掉远端连接配置验证缓存读取完全离线零网络
    state_b.vault.delete_sync_remote("cloud-cache").unwrap();
    let cached = get_cached_store_catalog_inner(&state_b, "cloud-cache");
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].game_id, "cache-game");
    assert_eq!(cached[0].latest_version_id, manifest.version_id);

    // 验证删除远端版本同时更新本地缓存
    bind_remote(&state_b);
    delete_remote_version_inner(&state_b, "cloud-cache", "cache-game", &manifest.version_id)
        .await
        .unwrap();
    assert!(get_cached_store_catalog_inner(&state_b, "cloud-cache").is_empty());

    // 验证批量封面拉取仅发起 1 次 list("gamesaver-v2/covers")、0 次 head()，且二次调用 0 网络开销
    let fault_storage = Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let png_bytes: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R',
    ];
    let jpg_bytes: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    fault_storage
        .write("gamesaver-v2/covers/g1.png", Bytes::from_static(png_bytes))
        .await
        .unwrap();
    fault_storage
        .write("gamesaver-v2/covers/g2.jpg", Bytes::from_static(jpg_bytes))
        .await
        .unwrap();

    let pulled = pull_missing_remote_covers_batch(
        None,
        &state_b,
        fault_storage.clone(),
        vec!["g1".into(), "g2".into(), "g3".into()],
    )
    .await;
    assert_eq!(pulled, 2);
    assert_eq!(fault_storage.list_count(), 1, "批量拉取应仅 list 一次 covers 目录");
    assert_eq!(fault_storage.head_count(), 0, "批量拉取不应发起任何串行 head() 探测");
    assert_eq!(fault_storage.full_read_count(), 2, "仅下载实际存在的 2 张封面");
    assert!(get_cover_inner(&state_b, "g1").unwrap().is_some());
    assert!(get_cover_inner(&state_b, "g2").unwrap().is_some());
    assert!(get_cover_inner(&state_b, "g3").ok().flatten().is_none());

    // 对已落盘封面再次调用：0 次 list、0 次 read
    let pulled_again = pull_missing_remote_covers_batch(
        None,
        &state_b,
        fault_storage.clone(),
        vec!["g1".into(), "g2".into()],
    )
    .await;
    assert_eq!(pulled_again, 0);
    assert_eq!(fault_storage.list_count(), 1);
    assert_eq!(fault_storage.full_read_count(), 2);
}
