mod common;

use common::mock_baidu::TempDir;
use gamesaver_next_lib::{
    app_state::AppState,
    commands::{
        add_game_commands::inspect_add_game_source,
        game_commands::{query_game_detail_view, rename_game_in},
        save_commands::{
            confirm_save_profile_in, finish_add_game_without_save_protection_in,
            rebind_save_scope_in, update_save_profile_keep_versions_in,
        },
        save_version_commands::backup_save_now_in,
    },
    domain::{
        AppStore, Game, GameLifecycle, GameRuntime, GameRuntimeStatus, SaveRootType, SaveScope,
        UnknownFilePolicy,
    },
    repositories::{GameRepository, SaveRepository},
};
use std::{collections::HashMap, fs, path::PathBuf};

struct OpsFixture {
    _dir: TempDir,
    app_data_dir: PathBuf,
    managed_path: PathBuf,
    save_dir: PathBuf,
    game_uid: String,
    state: AppState,
}

impl OpsFixture {
    fn new_pending(label: &str) -> Self {
        let dir = TempDir::new(label);
        let app_data_dir = dir.join("app-data");
        let library_root = dir.join("library");
        let managed_path = library_root.join("games").join("pending-game");
        let save_dir = managed_path.join("saves");
        fs::create_dir_all(&app_data_dir).unwrap();
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(managed_path.join("Game.exe"), b"MZ-fake-game-exe").unwrap();
        fs::write(save_dir.join("slot1.sav"), b"save-slot-1").unwrap();

        let game = Game::new_pending(
            "Pending RPG",
            managed_path.to_string_lossy().into_owned(),
            "Game.exe",
        );
        let game_uid = game.game_uid.clone();

        let mut store = AppStore::default();
        store.games.push(game);
        GameRepository::persist_in(&app_data_dir, &store).unwrap();

        let state = AppState::new(
            store,
            library_root,
            HashMap::new(),
            app_data_dir.join("tasks.json"),
        );

        Self {
            _dir: dir,
            app_data_dir,
            managed_path,
            save_dir,
            game_uid,
            state,
        }
    }
}

#[test]
fn confirm_save_profile_validates_scopes_hashes_exe_and_activates_pending_game() {
    let fixture = OpsFixture::new_pending("confirm-profile");

    // 1. 空范围、缺失目录、重复目录、Ignore 但无 confirmed_files 均应拒绝
    assert!(confirm_save_profile_in(
        &fixture.app_data_dir,
        &fixture.state,
        fixture.game_uid.clone(),
        Vec::new(),
        80,
        None,
    )
    .is_err());

    let missing_scope = SaveScope::new_manual(
        fixture
            .managed_path
            .join("non-existent-dir")
            .to_string_lossy()
            .into_owned(),
    );
    assert!(confirm_save_profile_in(
        &fixture.app_data_dir,
        &fixture.state,
        fixture.game_uid.clone(),
        vec![missing_scope],
        80,
        None,
    )
    .is_err());

    let mut invalid_ignore = SaveScope::new_manual(fixture.save_dir.to_string_lossy().into_owned());
    invalid_ignore.unknown_file_policy = UnknownFilePolicy::Ignore;
    assert!(confirm_save_profile_in(
        &fixture.app_data_dir,
        &fixture.state,
        fixture.game_uid.clone(),
        vec![invalid_ignore],
        80,
        None,
    )
    .is_err());

    // 2. 合法范围（初始标为 Custom，应自动归类为 ManagedGame）成功激活并持久化
    let mut scope = SaveScope::new_manual(fixture.save_dir.to_string_lossy().into_owned());
    scope.confirmed_files = vec!["slot1.sav".to_string()];
    let profile = confirm_save_profile_in(
        &fixture.app_data_dir,
        &fixture.state,
        fixture.game_uid.clone(),
        vec![scope],
        92,
        Some("etw".to_string()),
    )
    .expect("confirm_save_profile_in should succeed");

    assert_eq!(profile.scopes.len(), 1);
    assert_eq!(profile.scopes[0].root_type, SaveRootType::ManagedGame);
    assert_eq!(profile.confidence, 92);
    assert!(profile.detection_evidence.iter().any(|e| e == "etw_write"));
    assert_eq!(profile.executable_hash.len(), 64);

    let reloaded = GameRepository::load_in(&fixture.app_data_dir).unwrap();
    assert_eq!(reloaded.games[0].lifecycle, GameLifecycle::Active);
    assert_eq!(
        reloaded.games[0].save_profile_id.as_deref(),
        Some(profile.profile_id.as_str())
    );
    assert!(!reloaded.games[0].save_protection_skipped);

    // 3. 已启用存档保护的活跃游戏不可重复调用 confirm_save_profile_in
    let dup_scope = SaveScope::new_manual(fixture.save_dir.to_string_lossy().into_owned());
    assert!(confirm_save_profile_in(
        &fixture.app_data_dir,
        &fixture.state,
        fixture.game_uid.clone(),
        vec![dup_scope],
        80,
        None,
    )
    .is_err());
}

#[test]
fn skip_save_protection_can_later_upgrade_and_keep_versions_prunes_old_objects() {
    let fixture = OpsFixture::new_pending("skip-then-upgrade");

    // 1. 先跳过存档保护完成添加
    let skipped_game = finish_add_game_without_save_protection_in(
        &fixture.app_data_dir,
        &fixture.state,
        &fixture.game_uid,
    )
    .expect("finish without save protection");
    assert_eq!(skipped_game.lifecycle, GameLifecycle::Active);
    assert!(skipped_game.save_protection_skipped);
    assert!(skipped_game.save_profile_id.is_none());

    // 2. 后续随时可为未保护游戏补设存档保护
    let mut scope = SaveScope::new_manual(fixture.save_dir.to_string_lossy().into_owned());
    scope.confirmed_files = vec!["slot1.sav".to_string()];
    let profile = confirm_save_profile_in(
        &fixture.app_data_dir,
        &fixture.state,
        fixture.game_uid.clone(),
        vec![scope],
        75,
        Some("snapshot".to_string()),
    )
    .expect("upgrade skipped game to protected");
    assert!(profile.enabled);

    // 3. 连续手动备份 3 个不同版本，然后下调 keep_versions=1，验证剪枝 + GC 且保留当前基线
    let v1_id = backup_save_now_in(&fixture.app_data_dir, &fixture.state, &fixture.game_uid)
        .unwrap()
        .expect("v1");
    fs::write(fixture.save_dir.join("slot1.sav"), b"save-slot-2-unique").unwrap();
    let v2_id = backup_save_now_in(&fixture.app_data_dir, &fixture.state, &fixture.game_uid)
        .unwrap()
        .expect("v2");
    fs::write(fixture.save_dir.join("slot1.sav"), b"save-slot-3-unique").unwrap();
    let v3_id = backup_save_now_in(&fixture.app_data_dir, &fixture.state, &fixture.game_uid)
        .unwrap()
        .expect("v3");

    let (h1, h2, h3) = {
        let store = fixture.state.store.lock().unwrap();
        let hash_of = |id: &str| {
            store
                .save_versions
                .iter()
                .find(|v| v.version_id == id)
                .unwrap()
                .files[0]
                .object_hash
                .clone()
                .unwrap()
        };
        (hash_of(&v1_id), hash_of(&v2_id), hash_of(&v3_id))
    };

    let updated = update_save_profile_keep_versions_in(
        &fixture.app_data_dir,
        &fixture.state,
        &fixture.game_uid,
        1,
    )
    .expect("update keep_versions to 1");
    assert_eq!(updated.keep_versions, 1);

    let reloaded = GameRepository::load_in(&fixture.app_data_dir).unwrap();
    // 剪枝契约：除当前基线版本 (v3) 外保留 keep_versions (1) 个历史版本，其余立即回收孤儿对象
    assert_eq!(reloaded.save_versions.len(), 2);
    assert!(reloaded.save_versions.iter().any(|v| v.version_id == v3_id));
    assert!(SaveRepository::object_exists_in(&fixture.state, &h3));
    let kept_v1 = reloaded.save_versions.iter().any(|v| v.version_id == v1_id);
    let kept_v2 = reloaded.save_versions.iter().any(|v| v.version_id == v2_id);
    assert_ne!(kept_v1, kept_v2, "exactly one of v1/v2 should be pruned");
    assert_eq!(SaveRepository::object_exists_in(&fixture.state, &h1), kept_v1);
    assert_eq!(SaveRepository::object_exists_in(&fixture.state, &h2), kept_v2);
}

#[test]
fn rebind_save_scope_tracks_transitive_bindings_and_enforces_boundaries() {
    let fixture = OpsFixture::new_pending("rebind-scope");
    let dir_b = fixture.managed_path.join("saves_v2");
    let dir_c = fixture.managed_path.join("saves_v3");
    let outside_dir = fixture._dir.join("outside-saves");
    fs::create_dir_all(&dir_b).unwrap();
    fs::create_dir_all(&dir_c).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    let scope = SaveScope::new_manual(fixture.save_dir.to_string_lossy().into_owned());
    let profile = confirm_save_profile_in(
        &fixture.app_data_dir,
        &fixture.state,
        fixture.game_uid.clone(),
        vec![scope],
        85,
        None,
    )
    .unwrap();
    let root_a = profile.scopes[0].root_path.clone();

    // 1. ManagedGame 范围禁止改绑到受管目录之外
    let outside_err = rebind_save_scope_in(
        &fixture.app_data_dir,
        &fixture.state,
        &fixture.game_uid,
        0,
        &root_a,
        &outside_dir.to_string_lossy(),
    )
    .expect_err("ManagedGame scope must reject outside directory");
    assert!(outside_err.contains("当前游戏目录内"));

    // 2. 游戏运行中必须拒绝改绑
    fixture
        .state
        .begin_runtime(GameRuntime {
            game_uid: fixture.game_uid.clone(),
            status: GameRuntimeStatus::Running,
            pid: Some(4242),
            started_at: Some("1000".into()),
            task_id: None,
        })
        .unwrap();
    assert!(rebind_save_scope_in(
        &fixture.app_data_dir,
        &fixture.state,
        &fixture.game_uid,
        0,
        &root_a,
        &dir_b.to_string_lossy(),
    )
    .is_err());
    fixture.state.remove_runtime(&fixture.game_uid);

    // 3. 连续改绑 A -> B -> C，验证传递绑定落盘且旧 expected_root_path 被拒绝
    let after_b = rebind_save_scope_in(
        &fixture.app_data_dir,
        &fixture.state,
        &fixture.game_uid,
        0,
        &root_a,
        &dir_b.to_string_lossy(),
    )
    .expect("rebind A -> B");
    let root_b = after_b.scopes[0].root_path.clone();
    assert!(rebind_save_scope_in(
        &fixture.app_data_dir,
        &fixture.state,
        &fixture.game_uid,
        0,
        &root_a,
        &dir_c.to_string_lossy(),
    )
    .is_err());

    let after_c = rebind_save_scope_in(
        &fixture.app_data_dir,
        &fixture.state,
        &fixture.game_uid,
        0,
        &root_b,
        &dir_c.to_string_lossy(),
    )
    .expect("rebind B -> C");
    assert!(after_c.scopes[0].root_path.ends_with("saves_v3"));

    // 确认持久化后的 store.json 记录了 root_bindings
    let raw_store = fs::read_to_string(fixture.app_data_dir.join("store.json")).unwrap();
    assert!(raw_store.contains("rootBindings"));
    assert!(raw_store.contains("saves_v3"));
}

#[test]
fn rename_game_and_inspect_add_game_source_validate_inputs_and_rank_executables() {
    let fixture = OpsFixture::new_pending("rename-inspect");

    assert!(rename_game_in(&fixture.app_data_dir, &fixture.state, &fixture.game_uid, "   ").is_err());
    assert!(rename_game_in(
        &fixture.app_data_dir,
        &fixture.state,
        &fixture.game_uid,
        "Bad\nName"
    )
    .is_err());

    let renamed = rename_game_in(
        &fixture.app_data_dir,
        &fixture.state,
        &fixture.game_uid,
        "  Renamed Chronicle  ",
    )
    .expect("rename_game_in");
    assert_eq!(renamed.display_name, "Renamed Chronicle");

    let store = fixture.state.store.lock().unwrap();
    let detail = query_game_detail_view(&store, &HashMap::new(), &fixture.game_uid).unwrap();
    assert_eq!(detail.precheck.game_uid, fixture.game_uid);
    drop(store);

    // 验证 inspect_add_game_source 在存在崩溃上报器/卸载器时优先挑选真实主程序
    let source = fixture._dir.join("source-rank");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("UnityCrashHandler64.exe"), vec![0u8; 64]).unwrap();
    fs::write(source.join("unins000.exe"), vec![0u8; 64]).unwrap();
    fs::write(source.join("MyChronicle.exe"), vec![0u8; 2048]).unwrap();

    let inspection =
        tauri::async_runtime::block_on(inspect_add_game_source(source.to_string_lossy().into_owned()))
            .expect("inspect_add_game_source");
    let expected_exe = source.join("MyChronicle.exe");
    assert_eq!(
        inspection.selected_executable.as_deref(),
        Some(expected_exe.to_string_lossy().as_ref())
    );
    assert_eq!(
        inspection.candidates.first().map(|c| c.relative_path.as_str()),
        Some("MyChronicle.exe")
    );
}
