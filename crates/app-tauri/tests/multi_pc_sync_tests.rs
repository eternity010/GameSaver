use gamesaver_app_lib::commands::{
    get_workbench_inner, install_remote_body_inner, package_game_with_label_inner,
    register_games_inner, run_game_sync_inner, run_pre_launch_cloud_sync,
    uninstall_managed_body_inner, RegisterGameInput,
};
use gamesaver_app_lib::state::{DesktopAppState, StoredRemoteConfig};
use gamesaver_rule_engine::{
    FileScopePolicy, FileScopeRule, PlatformSource, RuleSource, SaveRuleDocument, ScopeRule,
    DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILE_COUNT, RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{CommitSnapshotRequest, SnapshotKind, SyncRemoteRecord};
use gamesaver_sync_engine::{OpenDalDriverConfig, SyncCoordinator};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn make_save_rule(game_id: &str) -> SaveRuleDocument {
    SaveRuleDocument {
        schema_version: RULE_SCHEMA_VERSION,
        game_id: game_id.to_string(),
        source: RuleSource::EnginePlugin,
        confidence: 95,
        steam_id_format: None,
        scopes: vec![ScopeRule::File(FileScopeRule {
            id: "portable-save".to_string(),
            root: "<gameRoot>/save".to_string(),
            policy: FileScopePolicy::WholeSubtree,
            include: Vec::new(),
            exclude: Vec::new(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_file_count: DEFAULT_MAX_FILE_COUNT,
        })],
        notes: Vec::new(),
    }
}

fn attach_shared_remote(state: &DesktopAppState, remote_root: &Path, device_name: &str) {
    {
        let mut s = state.settings.lock().unwrap();
        s.device_name = device_name.to_string();
    }
    let sealed = state
        .seal_remote_config(&StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
            root: remote_root.to_string_lossy().into_owned(),
        }))
        .unwrap();
    state
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "shared-cloud".to_string(),
            name: "SharedCloud".to_string(),
            driver: "fs".to_string(),
            config_encrypted: sealed,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();
}

async fn push_or_sync(state: &DesktopAppState, game_id: &str) {
    let (storage, codec) = state.get_or_open_plain_remote("shared-cloud").unwrap();
    let coord = SyncCoordinator::new(
        "shared-cloud".to_string(),
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    coord.sync_game_auto(game_id, "main").await.unwrap();
}

#[tokio::test]
async fn pre_launch_auto_sync_fast_forwards_newer_pc_a_save_and_blocks_on_dirty_conflict() {
    let tmp = TempDir::new().unwrap();
    let cloud_root = tmp.path().join("CloudRepo");
    fs::create_dir_all(&cloud_root).unwrap();

    let pc_a = DesktopAppState::initialize(tmp.path().join("pc_a_data")).unwrap();
    let pc_b = DesktopAppState::initialize(tmp.path().join("pc_b_data")).unwrap();
    attach_shared_remote(&pc_a, &cloud_root, "LAPTOP-A");
    attach_shared_remote(&pc_b, &cloud_root, "DESKTOP-B");

    let gid = "multi-pc-rpg";
    let dir_a = tmp.path().join("pc_a_game");
    let dir_b = tmp.path().join("pc_b_game");
    fs::create_dir_all(dir_a.join("save")).unwrap();
    fs::create_dir_all(dir_b.join("save")).unwrap();
    fs::write(dir_a.join("Game.exe"), b"MZ").unwrap();
    fs::write(dir_b.join("Game.exe"), b"MZ").unwrap();
    fs::write(dir_a.join("save/slot1.sav"), b"CH1_START").unwrap();

    for (st, dir) in [(&pc_a, &dir_a), (&pc_b, &dir_b)] {
        register_games_inner(
            st,
            vec![RegisterGameInput {
                game_id: gid.to_string(),
                display_name: "Multi-PC RPG".to_string(),
                install_root: dir.to_string_lossy().into_owned(),
                executable_rel: "Game.exe".to_string(),
                platform_source: PlatformSource::Local,
                platform_app_id: None,
                initial_rule: Some(make_save_rule(gid)),
                import_to_managed_library: false,
            }],
        )
        .unwrap();
    }

    // PC A 提交 CH1 并推云 -> PC B 同步拿到 CH1
    pc_a.vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: gid.to_string(),
            kind: SnapshotKind::Manual,
            device_id: pc_a.device_identity().device_id,
            note: Some("ch1".to_string()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();
    push_or_sync(&pc_a, gid).await;
    push_or_sync(&pc_b, gid).await;
    assert_eq!(fs::read(dir_b.join("save/slot1.sav")).unwrap(), b"CH1_START");

    // PC A 继续玩到 CH5 并推送到云端
    fs::write(dir_a.join("save/slot1.sav"), b"CH5_FROM_PC_A").unwrap();
    pc_a.vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: gid.to_string(),
            kind: SnapshotKind::Exit,
            device_id: pc_a.device_identity().device_id,
            note: Some("ch5".to_string()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();
    push_or_sync(&pc_a, gid).await;

    // 1. 切回 PC B：关闭开关时跳过同步
    pc_b.settings.lock().unwrap().auto_sync_before_launch = false;
    let (skipped, blocked) = run_pre_launch_cloud_sync(None, &pc_b, gid).await;
    assert_eq!(skipped.status, "skipped");
    assert!(blocked.is_none());
    assert_eq!(fs::read(dir_b.join("save/slot1.sav")).unwrap(), b"CH1_START");

    // 2. 开启开关（默认）：PC B 启动前自动快进拉取 PC A 的 CH5 存档到磁盘
    pc_b.settings.lock().unwrap().auto_sync_before_launch = true;
    let (pulled, blocked2) = run_pre_launch_cloud_sync(None, &pc_b, gid).await;
    assert_eq!(pulled.status, "pulled");
    assert_eq!(pulled.from_device.as_deref(), Some("LAPTOP-A"));
    assert!(blocked2.is_none());
    assert_eq!(
        fs::read(dir_b.join("save/slot1.sav")).unwrap(),
        b"CH5_FROM_PC_A"
    );

    // 3. 双边同时改动（PC A 推送 CH8，PC B 离线改了脏档 CH6_LOCAL）：启动前必须自动拦截分叉，绝不覆盖本地
    fs::write(dir_a.join("save/slot1.sav"), b"CH8_FROM_PC_A").unwrap();
    pc_a.vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: gid.to_string(),
            kind: SnapshotKind::Exit,
            device_id: pc_a.device_identity().device_id,
            note: Some("ch8".to_string()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();
    push_or_sync(&pc_a, gid).await;

    fs::write(dir_b.join("save/slot1.sav"), b"CH6_OFFLINE_DIRTY_B").unwrap();
    let (conflict_summary, conflict_branches) = run_pre_launch_cloud_sync(None, &pc_b, gid).await;
    assert_eq!(conflict_summary.status, "conflict");
    assert!(
        conflict_branches.as_ref().is_some_and(|v| !v.is_empty()),
        "expected conflict branch to block launch"
    );
    assert_eq!(
        fs::read(dir_b.join("save/slot1.sav")).unwrap(),
        b"CH6_OFFLINE_DIRTY_B"
    );
}

#[tokio::test]
async fn installed_body_meta_tracks_upload_install_upgrade_and_clears_on_uninstall() {
    let tmp = TempDir::new().unwrap();
    let cloud_root = tmp.path().join("CloudRepo");
    fs::create_dir_all(&cloud_root).unwrap();

    let pc_a = DesktopAppState::initialize(tmp.path().join("pc_a_data")).unwrap();
    let pc_b = DesktopAppState::initialize(tmp.path().join("pc_b_data")).unwrap();
    attach_shared_remote(&pc_a, &cloud_root, "LAPTOP-A");
    attach_shared_remote(&pc_b, &cloud_root, "DESKTOP-B");

    let lib_a = tmp.path().join("LibA");
    let lib_b = tmp.path().join("LibB");
    fs::create_dir_all(&lib_a).unwrap();
    fs::create_dir_all(&lib_b).unwrap();
    pc_a.settings.lock().unwrap().managed_library_root = Some(lib_a.to_string_lossy().into_owned());
    pc_b.settings.lock().unwrap().managed_library_root = Some(lib_b.to_string_lossy().into_owned());

    let src = tmp.path().join("SrcV1");
    fs::create_dir_all(src.join("save")).unwrap();
    fs::write(src.join("Game.exe"), b"MZ-V1").unwrap();
    fs::write(src.join("save/slot1.sav"), b"S1").unwrap();

    let gid = "managed-body-meta-test";
    register_games_inner(
        &pc_a,
        vec![RegisterGameInput {
            game_id: gid.to_string(),
            display_name: "Meta Game".to_string(),
            install_root: src.to_string_lossy().into_owned(),
            executable_rel: "Game.exe".to_string(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            initial_rule: Some(make_save_rule(gid)),
            import_to_managed_library: true,
        }],
    )
    .unwrap();

    // PC A 上传 v1.0 纯净本体 -> PC A 本地立即记录 installed_body_meta
    let m1 = package_game_with_label_inner(&pc_a, "shared-cloud", gid, Some("v1.0".into()))
        .await
        .unwrap();
    let wb_a = get_workbench_inner(&pc_a, gid).unwrap();
    assert_eq!(
        wb_a.installed_body_meta.as_ref().map(|m| m.version_id.as_str()),
        Some(m1.version_id.as_str())
    );
    assert_eq!(
        wb_a.installed_body_meta
            .as_ref()
            .and_then(|m| m.version_label.as_deref()),
        Some("v1.0")
    );

    // PC B 从云端安装 v1.0 -> PC B 也记录相同 version_id
    install_remote_body_inner(&pc_b, "shared-cloud", gid, &m1.version_id, None)
        .await
        .unwrap();
    let wb_b = get_workbench_inner(&pc_b, gid).unwrap();
    assert_eq!(
        wb_b.installed_body_meta.as_ref().map(|m| m.version_id.as_str()),
        Some(m1.version_id.as_str())
    );

    // PC B 卸载后 installed_body_meta 清空
    uninstall_managed_body_inner(&pc_b, gid).unwrap();
    assert!(pc_b.vault.get_installed_body_meta(gid).unwrap().is_none());
}

#[tokio::test]
async fn clean_pull_skips_duplicate_pre_restore_records_device_names_and_keeps_cloud_anchor_on_branch_tip() {
    let tmp = TempDir::new().unwrap();
    let cloud_root = tmp.path().join("CloudRepo");
    fs::create_dir_all(&cloud_root).unwrap();

    let pc_a = DesktopAppState::initialize(tmp.path().join("pc_a_data")).unwrap();
    let pc_b = DesktopAppState::initialize(tmp.path().join("pc_b_data")).unwrap();
    attach_shared_remote(&pc_a, &cloud_root, "LAPTOP-A");
    attach_shared_remote(&pc_b, &cloud_root, "DESKTOP-B");

    let gid = "timeline-clarity-rpg";
    let dir_a = tmp.path().join("pc_a_game");
    let dir_b = tmp.path().join("pc_b_game");
    fs::create_dir_all(dir_a.join("save")).unwrap();
    fs::create_dir_all(dir_b.join("save")).unwrap();
    fs::write(dir_a.join("Game.exe"), b"MZ").unwrap();
    fs::write(dir_b.join("Game.exe"), b"MZ").unwrap();
    fs::write(dir_a.join("save/slot1.sav"), b"A_OLD_V1").unwrap();

    for (st, dir) in [(&pc_a, &dir_a), (&pc_b, &dir_b)] {
        register_games_inner(
            st,
            vec![RegisterGameInput {
                game_id: gid.to_string(),
                display_name: "Timeline Clarity RPG".to_string(),
                install_root: dir.to_string_lossy().into_owned(),
                executable_rel: "Game.exe".to_string(),
                platform_source: PlatformSource::Local,
                platform_app_id: None,
                initial_rule: Some(make_save_rule(gid)),
                import_to_managed_library: false,
            }],
        )
        .unwrap();
    }

    // 1. PC A 提交 s1 并推云，PC B 拉取 s1 后继续游玩并提交 s2（新增 slot2.sav）后推云
    let s1 = pc_a
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: gid.to_string(),
            kind: SnapshotKind::Exit,
            device_id: pc_a.device_identity().device_id,
            note: None,
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;
    run_game_sync_inner(None, &pc_a, "shared-cloud", gid, "main", false)
        .await
        .unwrap();
    run_game_sync_inner(None, &pc_b, "shared-cloud", gid, "main", false)
        .await
        .unwrap();

    fs::write(dir_b.join("save/slot2.sav"), b"B_NEW_SLOT2").unwrap();
    let s2 = pc_b
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: gid.to_string(),
            kind: SnapshotKind::Exit,
            device_id: pc_b.device_identity().device_id,
            note: None,
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;
    run_game_sync_inner(None, &pc_b, "shared-cloud", gid, "main", false)
        .await
        .unwrap();

    // 2. 回到 PC A（工作区干净匹配 s1）执行同步：应直接快进到 s2，绝不生成冗余 pre_restore 快照，且记录 DESKTOP-B 设备名
    run_game_sync_inner(None, &pc_a, "shared-cloud", gid, "main", false)
        .await
        .unwrap();
    let wb_after_pull = get_workbench_inner(&pc_a, gid).unwrap();
    assert_eq!(
        wb_after_pull.snapshots.len(),
        2,
        "clean fast-forward pull must not create a duplicate pre_restore snapshot: {:?}",
        wb_after_pull
            .snapshots
            .iter()
            .map(|s| (&s.snapshot_id[..8], &s.kind, &s.note))
            .collect::<Vec<_>>()
    );
    assert!(
        wb_after_pull
            .snapshots
            .iter()
            .all(|s| s.kind != SnapshotKind::PreRestore),
        "no redundant PreRestore snapshot should exist"
    );
    assert_eq!(wb_after_pull.game.head_snapshot_id.as_deref(), Some(s2.as_str()));
    assert_eq!(
        wb_after_pull
            .device_names
            .get(&pc_b.device_identity().device_id)
            .map(String::as_str),
        Some("DESKTOP-B")
    );
    assert_eq!(
        wb_after_pull
            .device_names
            .get(&pc_a.device_identity().device_id)
            .map(String::as_str),
        Some("LAPTOP-A")
    );

    // 3. 若 PC A 手动回退到旧快照 s1（工作区干净匹配 s2），随后再次点击「同步当前分支」返回 UpToDate：
    //    既不应生成冗余 pre_restore，也绝不可把 sync_refs.remote_tip_id 误改成 s1，云端最新锚点必须保持在分支最新 s2！
    let rep = pc_a
        .vault
        .restore_snapshot_for_device(gid, &s1, &pc_a.device_identity().device_id)
        .unwrap();
    assert_eq!(rep.pre_restore_snapshot_id, s2);
    run_game_sync_inner(None, &pc_a, "shared-cloud", gid, "main", false)
        .await
        .unwrap();

    let wb_after_rollback = get_workbench_inner(&pc_a, gid).unwrap();
    assert_eq!(wb_after_rollback.snapshots.len(), 2);
    assert_eq!(
        wb_after_rollback.game.head_snapshot_id.as_deref(),
        Some(s1.as_str())
    );
    assert_eq!(
        wb_after_rollback.sync_refs[0].remote_tip_id.as_deref(),
        Some(s2.as_str()),
        "UpToDate sync must keep cloud remote_tip_id anchored on branch tip s2, not rolled-back head s1"
    );
    assert!(wb_after_rollback.sync_refs[0].in_sync_with_head);
}
