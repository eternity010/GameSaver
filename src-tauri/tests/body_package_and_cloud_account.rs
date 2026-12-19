mod common;

use common::mock_baidu::{MockBaiduServer, TempDir};
use gamesaver_next_lib::{
    app_state::AppState,
    commands::game_body_commands::{delete_game_body_package_task_in, package_game_body_task_in},
    domain::{
        AppStore, Game, GameLifecycle, SaveProfile, SaveRootType, SaveScope, TaskCategory,
        UnknownFilePolicy,
    },
    repositories::GameRepository,
    services::{
        cloud_account_service::merge_profile, CloudAccountService, TaskService,
    },
};
use std::{collections::HashMap, fs, path::Path};

#[test]
fn package_game_body_excludes_saves_records_pending_upload_and_deletes_cleanly() {
    let dir = TempDir::new("body-pkg-delete");
    let app_data_dir = dir.join("app-data");
    let library_root = dir.join("library");
    let managed = library_root.join("games").join("pkg-game");
    fs::create_dir_all(&app_data_dir).unwrap();
    fs::create_dir_all(managed.join("data")).unwrap();
    fs::create_dir_all(managed.join("saves")).unwrap();
    fs::write(managed.join("Game.exe"), b"MZ-executable").unwrap();
    fs::write(managed.join("data/assets.pak"), b"pak-payload-bytes").unwrap();
    fs::write(managed.join("saves/slot1.sav"), b"protected-user-save").unwrap();

    let mut game = Game::new_pending("Package RPG", managed.to_string_lossy().into_owned(), "Game.exe");
    game.lifecycle = GameLifecycle::Active;
    game.mark_body_upload_pending();
    let game_uid = game.game_uid.clone();

    let mut store = AppStore::default();
    store.games.push(game.clone());
    GameRepository::persist_in(&app_data_dir, &store).unwrap();

    let state = AppState::new(
        store,
        library_root.clone(),
        HashMap::new(),
        app_data_dir.join("tasks.json"),
    );

    // 1. 创建本体 ZIP 包，排除 saves 目录
    let task_id = TaskService::create(
        &state,
        "package_game_body",
        TaskCategory::BodyTransfer,
        Some(game_uid.clone()),
        "创建本体包",
    )
    .unwrap();
    let summary = package_game_body_task_in(
        &app_data_dir,
        &state,
        &task_id,
        &game,
        &["saves".to_string()],
    )
    .expect("package_game_body_task_in should succeed");

    let version_id = summary["versionId"].as_str().unwrap().to_string();
    let package_path = Path::new(summary["packagePath"].as_str().unwrap()).to_path_buf();
    assert!(package_path.is_file(), "body ZIP must exist on disk");
    assert_eq!(summary["fileCount"].as_u64(), Some(2));

    // 校验 ZIP 内部包含本体文件、不含受保护存档
    {
        let file = fs::File::open(&package_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().to_string())
            .collect();
        assert!(names.iter().any(|n| n.ends_with("Game.exe")));
        assert!(names.iter().any(|n| n.ends_with("assets.pak")));
        assert!(
            names.iter().all(|n| !n.contains("slot1.sav")),
            "protected saves must be excluded from body package, got: {names:?}"
        );
    }

    let persisted = GameRepository::load_in(&app_data_dir).unwrap();
    assert_eq!(persisted.body_versions.len(), 1);
    assert!(persisted.games[0].pending_body_upload.is_some());

    // 2. 删除本地本体包 ZIP：删除磁盘文件并清理 store.json 记录
    let del_task = TaskService::create(
        &state,
        "delete_game_body_package",
        TaskCategory::BodyTransfer,
        Some(game_uid.clone()),
        "删除本体包",
    )
    .unwrap();
    let del_summary = delete_game_body_package_task_in(
        &app_data_dir,
        &state,
        &del_task,
        &persisted.body_versions[0],
        &library_root,
    )
    .expect("delete_game_body_package_task_in should succeed");
    assert_eq!(del_summary["versionId"].as_str(), Some(version_id.as_str()));
    assert!(!package_path.exists(), "ZIP file should be removed from disk");

    let after_del = GameRepository::load_in(&app_data_dir).unwrap();
    assert!(after_del.body_versions.is_empty());

    // 3. 已预先取消的任务不得残留半截 ZIP
    let cancel_task = TaskService::create(
        &state,
        "package_game_body",
        TaskCategory::BodyTransfer,
        Some(game_uid),
        "取消打包",
    )
    .unwrap();
    TaskService::cancel(&state, &cancel_task).unwrap();
    let cancel_err = package_game_body_task_in(
        &app_data_dir,
        &state,
        &cancel_task,
        &game,
        &["saves".to_string()],
    )
    .expect_err("cancelled package task must fail cleanly");
    assert_eq!(cancel_err, "任务已取消");
}

#[test]
fn cloud_account_profile_roundtrip_over_mock_baidu_and_idempotent_new_machine_merge() {
    let server = MockBaiduServer::start();
    let dir = TempDir::new("cloud-account-sync");
    let machine_a_data = dir.join("machine-a-data");
    let machine_b_data = dir.join("machine-b-data");
    let machine_b_games = dir.join("machine-b-library").join("games");
    fs::create_dir_all(&machine_a_data).unwrap();
    fs::create_dir_all(&machine_b_data).unwrap();
    fs::create_dir_all(&machine_b_games).unwrap();

    // 1. Machine A 构建包含活跃游戏 + 存档配置的云端账号清单并上传到 Mock Baidu
    let mut active_game = Game::new_pending("Chrono Saga", r"E:\OldLib\games\uid-a", "Chrono.exe");
    active_game.lifecycle = GameLifecycle::Active;
    let mut scope = SaveScope::new_manual(r"E:\OldLib\games\uid-a\saves".to_string());
    scope.root_type = SaveRootType::ManagedGame;
    scope.confirmed_files = vec!["slot1.sav".to_string()];
    scope.unknown_file_policy = UnknownFilePolicy::Protect;
    let save_profile = SaveProfile::new(
        active_game.game_uid.clone(),
        "a".repeat(64),
        vec![scope],
        95,
        "1000".to_string(),
    );
    active_game.save_profile_id = Some(save_profile.profile_id.clone());

    // PendingSetup 游戏绝不能被上传进云端账号清单
    let pending_game = Game::new_pending("Unfinished Draft", r"E:\OldLib\games\uid-p", "Draft.exe");

    let mut store_a = AppStore::default();
    store_a.games = vec![active_game, pending_game];
    store_a.save_profiles = vec![save_profile];
    let built = CloudAccountService::build(&store_a, true);
    assert_eq!(built.games.len(), 1);
    assert_eq!(built.games[0].display_name, "Chrono Saga");
    assert_eq!(built.save_profiles.len(), 1);
    assert!(built.settings.auto_upload_body);

    let client_a = server.client(machine_a_data.clone());
    CloudAccountService::write(&client_a, &built, &machine_a_data.join("tmp"))
        .expect("upload cloud account profile");

    // 2. Machine B 从 Mock Baidu 读取账号清单并合并到本地空 store
    let client_b = server.client(machine_b_data.clone());
    let remote_files = client_b
        .list(CloudAccountService::remote_directory())
        .expect("list remote account directory");
    let downloaded = CloudAccountService::read(&client_b, &remote_files, &machine_b_data.join("tmp"))
        .expect("read cloud account profile")
        .expect("profile should exist");
    assert_eq!(downloaded.games.len(), 1);
    assert_eq!(downloaded.save_profiles.len(), 1);

    let mut store_b = AppStore::default();
    let merged_first =
        merge_profile(&mut store_b, &machine_b_games, downloaded.clone()).expect("first merge");
    assert_eq!(merged_first, 1);
    assert_eq!(store_b.games.len(), 1);
    assert_eq!(store_b.save_profiles.len(), 1);
    assert!(
        Path::new(&store_b.games[0].managed_path).starts_with(&machine_b_games),
        "merged game managed_path should be rebound under machine B library: {}",
        store_b.games[0].managed_path
    );
    assert!(
        Path::new(&store_b.save_profiles[0].scopes[0].root_path).starts_with(&machine_b_games),
        "merged ManagedGame save scope should be rebound under machine B library: {}",
        store_b.save_profiles[0].scopes[0].root_path
    );

    // 3. 重复合并具备幂等性（0 新增、不重复产生游戏或规则）
    let merged_second =
        merge_profile(&mut store_b, &machine_b_games, downloaded).expect("second merge");
    assert_eq!(merged_second, 0);
    assert_eq!(store_b.games.len(), 1);
    assert_eq!(store_b.save_profiles.len(), 1);
}
