mod common;

use common::{
    fake_game::{
        cmd_args_script, install_fake_game_exe, wait_for_runtime_running, wait_for_task_terminal,
        wait_until_directory_idle, ProcessCleanupGuard,
    },
    mock_baidu::TempDir,
};
use gamesaver_next_lib::{
    app_state::AppState,
    domain::{
        AppStore, Game, GameHealth, GameLifecycle, SaveProfile, SaveRootType, SaveScope,
        SaveVersion, TaskStatus, UnknownFilePolicy,
    },
    repositories::{
        release_pending_objects, BaiduConfig, BaiduConfigRepository, GameRepository, SaveRepository,
    },
    services::{
        process_service, AddGameService, BaiduNetdiskClient, BaiduToken, GameRemovalService,
        LaunchService, LibraryService, RemovalKind, TaskService,
    },
};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct LocalGameFixture {
    _guard: ProcessCleanupGuard,
    _dir: TempDir,
    app_data_dir: PathBuf,
    library_root: PathBuf,
    managed_path: PathBuf,
    save_dir: PathBuf,
    game_uid: String,
    state: Arc<AppState>,
}

impl LocalGameFixture {
    fn new(label: &str, exe_args: Vec<String>, keep_versions: usize) -> Self {
        let dir = TempDir::new(label);
        let app_data_dir = dir.join("app-data");
        let library_root = dir.join("library");
        let games_root = library_root.join("games");
        fs::create_dir_all(&app_data_dir).unwrap();
        fs::create_dir_all(&games_root).unwrap();

        let game_uid = format!("uid-{label}");
        let managed_path = games_root.join(&game_uid);
        let save_dir = managed_path.join("saves");
        install_fake_game_exe(&managed_path, "fake-game.exe");
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(managed_path.join("assets.bin"), b"game-assets-payload").unwrap();

        let mut game = Game::new_pending(
            "Lifecycle Game",
            managed_path.to_string_lossy().into_owned(),
            "fake-game.exe",
        );
        game.game_uid = game_uid.clone();
        game.game_key = label.to_string();
        game.lifecycle = GameLifecycle::Active;
        game.health = GameHealth::Ready;
        game.launch.arguments = exe_args;

        let mut scope = SaveScope::new_manual(save_dir.to_string_lossy().into_owned());
        scope.root_type = SaveRootType::ManagedGame;
        scope.confirmed_files = vec!["slot1.sav".to_string()];
        scope.unknown_file_policy = UnknownFilePolicy::Protect;

        let mut profile = SaveProfile::new(
            game.game_uid.clone(),
            "exe-hash".to_string(),
            vec![scope],
            100,
            "100".to_string(),
        );
        profile.keep_versions = keep_versions;
        game.save_profile_id = Some(profile.profile_id.clone());

        let mut store = AppStore::default();
        store.games.push(game);
        store.save_profiles.push(profile);
        GameRepository::persist_in(&app_data_dir, &store).expect("persist initial store");

        let state = Arc::new(AppState::new(
            store,
            library_root.clone(),
            HashMap::new(),
            app_data_dir.join("tasks.json"),
        ));

        let guard = ProcessCleanupGuard::new(managed_path.clone());
        Self {
            _guard: guard,
            _dir: dir,
            app_data_dir,
            library_root,
            managed_path,
            save_dir,
            game_uid,
            state,
        }
    }

    fn commit_manual_save(&self, content: &[u8], created_at_override: Option<&str>) -> SaveVersion {
        fs::write(self.save_dir.join("slot1.sav"), content).unwrap();
        let (game, profile, latest) = {
            let store = self.state.store.lock().unwrap();
            let game = store.games[0].clone();
            let profile = store.save_profiles[0].clone();
            let latest = game.latest_save_version_id.as_deref().and_then(|id| {
                store
                    .save_versions
                    .iter()
                    .find(|v| v.version_id == id)
                    .cloned()
            });
            (game, profile, latest)
        };
        let mut version =
            SaveRepository::commit_in(&self.state, &game, &profile, latest.as_ref(), |_, _| {})
                .expect("commit_in")
                .expect("new version created");
        let pending = version.clone();
        if let Some(ts) = created_at_override {
            version.created_at = ts.to_string();
        }
        let persist_res = self.state.with_store_mut(|store| {
            store.save_versions.push(version.clone());
            store.games[0].latest_save_version_id = Some(version.version_id.clone());
            GameRepository::persist_in(&self.app_data_dir, store)
        });
        release_pending_objects(&pending);
        persist_res.expect("persist committed version");
        version
    }
}

#[test]
fn import_launch_write_save_and_auto_commit_on_exit() {
    let dir = TempDir::new("lifecycle-import-launch");
    let app_data_dir = dir.join("app-data");
    let library_root = dir.join("library");
    let games_root = library_root.join("games");
    let source_dir = dir.join("source-game");
    fs::create_dir_all(&app_data_dir).unwrap();

    let source_exe = install_fake_game_exe(&source_dir, "fake-game.exe");
    fs::create_dir_all(source_dir.join("data")).unwrap();
    fs::write(source_dir.join("data/level.pak"), b"pak-bytes").unwrap();

    let rel_exe = AddGameService::validate_source(&source_dir, &source_exe).expect("validate_source");
    assert_eq!(rel_exe, "fake-game.exe");

    let game_uid = "uid-imported-game".to_string();
    let copy_result = AddGameService::copy_to_managed_with_commit(
        &source_dir,
        &games_root,
        &game_uid,
        rel_exe.clone(),
        false,
        |_, _| {},
        || false,
        || Ok(()),
    )
    .expect("copy_to_managed_with_commit");
    assert!(copy_result.managed_path.join("fake-game.exe").is_file());
    assert!(copy_result.managed_path.join("data/level.pak").is_file());

    let _guard = ProcessCleanupGuard::new(copy_result.managed_path.clone());
    let save_dir = copy_result.managed_path.join("saves");
    fs::create_dir_all(&save_dir).unwrap();

    let mut game = Game::new_pending(
        "Imported Game",
        copy_result.managed_path.to_string_lossy().into_owned(),
        rel_exe,
    );
    game.game_uid = game_uid.clone();
    game.lifecycle = GameLifecycle::Active;
    game.health = GameHealth::Ready;
    game.launch.arguments = cmd_args_script("echo save-from-process-v1> saves\\slot1.sav");

    let mut scope = SaveScope::new_manual(save_dir.to_string_lossy().into_owned());
    scope.root_type = SaveRootType::ManagedGame;
    scope.confirmed_files = vec!["slot1.sav".to_string()];
    scope.unknown_file_policy = UnknownFilePolicy::Protect;
    let profile = SaveProfile::new(
        game_uid.clone(),
        "exe-hash".to_string(),
        vec![scope],
        100,
        "100".to_string(),
    );
    game.save_profile_id = Some(profile.profile_id.clone());

    let mut store = AppStore::default();
    store.games.push(game);
    store.save_profiles.push(profile);
    GameRepository::persist_in(&app_data_dir, &store).expect("persist store");

    // Seed configured Baidu credentials + valid non-expired token so should_auto_sync_save() returns true.
    BaiduConfigRepository::update(&app_data_dir, |_| {
        Ok(BaiduConfig {
            app_key: "test-key".to_string(),
            secret_key: "test-secret".to_string(),
            auto_sync_save: true,
            auto_upload_body: false,
            check_cloud_save_on_launch: true,
            cloud_save_keep_limit: 10,
        })
    })
    .expect("save baidu config");
    let future_expires_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 60 * 60 * 1000;
    BaiduNetdiskClient::store_configured_token(
        &app_data_dir,
        BaiduToken {
            access_token: "valid-token".to_string(),
            expires_at: Some(future_expires_ms),
            refresh_token: Some("refresh".to_string()),
        },
    )
    .expect("store configured token");

    let precheck = LaunchService::precheck(&store, &game_uid).expect("precheck");
    assert!(precheck.can_launch, "issues: {:?}", precheck.issues);
    assert!(precheck.save_profile_ready);

    let state = Arc::new(AppState::new(
        store,
        library_root,
        HashMap::new(),
        app_data_dir.join("tasks.json"),
    ));

    let synced = Arc::new(Mutex::new(None::<(String, String)>));
    let synced_clone = Arc::clone(&synced);
    let task_id = LaunchService::launch_in_with_auto_sync(
        app_data_dir.clone(),
        Arc::clone(&state),
        game_uid.clone(),
        move |uid, version_id| {
            *synced_clone.lock().unwrap() = Some((uid, version_id));
        },
    )
    .expect("launch_in_with_auto_sync");

    let task = wait_for_task_terminal(&state, &task_id, Duration::from_secs(15));
    assert_eq!(task.status, TaskStatus::Success, "task error: {:?}", task.error);
    let summary = task.result.expect("session summary");
    assert_eq!(summary["created"], serde_json::json!(true));
    let created_version_id = summary["versionId"].as_str().unwrap().to_string();

    assert!(state.runtime_of(&game_uid).is_none());

    let persisted = GameRepository::load_in(&app_data_dir).expect("reload store.json");
    assert_eq!(persisted.save_versions.len(), 1);
    assert_eq!(
        persisted.games[0].latest_save_version_id.as_deref(),
        Some(created_version_id.as_str())
    );
    assert!(persisted.games[0].last_played_at.is_some());

    let hash = persisted.save_versions[0].files[0]
        .object_hash
        .as_deref()
        .expect("object hash");
    let object_bytes = SaveRepository::read_object_in(&state, hash).expect("read committed object");
    assert!(
        String::from_utf8_lossy(&object_bytes).contains("save-from-process-v1"),
        "unexpected committed save payload: {:?}",
        String::from_utf8_lossy(&object_bytes)
    );
    let sync_deadline = Instant::now() + Duration::from_secs(2);
    while synced.lock().unwrap().is_none() && Instant::now() < sync_deadline {
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        synced.lock().unwrap().as_ref(),
        Some(&(game_uid, created_version_id))
    );
}

#[test]
fn mid_session_keep_versions_update_prunes_and_gcs_old_objects_on_exit() {
    let fixture = LocalGameFixture::new(
        "lifecycle-prune-gc",
        cmd_args_script("ping -n 3 127.0.0.1 >NUL & echo payload-v3-final> saves\\slot1.sav"),
        5,
    );

    let v1 = fixture.commit_manual_save(b"payload-v1-unique-alpha", Some("1000"));
    let v2 = fixture.commit_manual_save(b"payload-v2-unique-beta", Some("2000"));
    let v1_hash = v1.files[0].object_hash.clone().unwrap();
    let v2_hash = v2.files[0].object_hash.clone().unwrap();
    assert!(SaveRepository::object_exists_in(&fixture.state, &v1_hash));
    assert!(SaveRepository::object_exists_in(&fixture.state, &v2_hash));

    let task_id = LaunchService::launch_in(
        fixture.app_data_dir.clone(),
        Arc::clone(&fixture.state),
        fixture.game_uid.clone(),
    )
    .expect("launch_in");

    // Wait until the real child process is live, then lower keep_versions to 1 mid-session.
    let _pid = wait_for_runtime_running(&fixture.state, &fixture.game_uid, Duration::from_secs(10));
    fixture
        .state
        .with_store_mut(|store| {
            store.save_profiles[0].keep_versions = 1;
            GameRepository::persist_in(&fixture.app_data_dir, store)
        })
        .expect("update keep_versions mid-session");

    let task = wait_for_task_terminal(&fixture.state, &task_id, Duration::from_secs(15));
    assert_eq!(task.status, TaskStatus::Success, "task error: {:?}", task.error);

    let persisted = GameRepository::load_in(&fixture.app_data_dir).expect("reload store");
    // keep_versions=1 preserves current baseline (v3) plus 1 historical version (v2), pruning oldest v1.
    assert_eq!(
        persisted.save_versions.len(),
        2,
        "post-exit commit should reload updated keep_versions=1 (current + 1 history) and prune oldest v1"
    );
    assert!(persisted.save_versions.iter().all(|v| v.version_id != v1.version_id));
    let latest_id = persisted.games[0].latest_save_version_id.as_deref().unwrap();
    let v3 = persisted
        .save_versions
        .iter()
        .find(|v| v.version_id == latest_id)
        .expect("latest v3 present");
    let v3_hash = v3.files[0].object_hash.as_deref().unwrap();
    assert!(SaveRepository::object_exists_in(&fixture.state, v3_hash));
    assert!(SaveRepository::object_exists_in(&fixture.state, &v2_hash));
    assert!(
        !SaveRepository::object_exists_in(&fixture.state, &v1_hash),
        "pruned v1 object should be garbage collected"
    );
}

#[test]
fn cancelling_running_game_session_terminates_process_tree_without_committing_save() {
    let fixture = LocalGameFixture::new(
        "lifecycle-cancel",
        cmd_args_script(
            "echo dirty-mid-session> saves\\slot1.sav & for /L %i in (1,1,10000000) do @rem",
        ),
        5,
    );
    let v1 = fixture.commit_manual_save(b"clean-before-cancel", Some("1000"));

    let auto_synced = Arc::new(AtomicBool::new(false));
    let auto_synced_clone = Arc::clone(&auto_synced);
    let task_id = LaunchService::launch_in_with_auto_sync(
        fixture.app_data_dir.clone(),
        Arc::clone(&fixture.state),
        fixture.game_uid.clone(),
        move |_, _| {
            auto_synced_clone.store(true, Ordering::SeqCst);
        },
    )
    .expect("launch_in_with_auto_sync");

    let pid = wait_for_runtime_running(&fixture.state, &fixture.game_uid, Duration::from_secs(10));

    // Wait until the game has actually modified the save file before cancelling.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if fs::read_to_string(fixture.save_dir.join("slot1.sav"))
            .is_ok_and(|text| text.contains("dirty-mid-session"))
        {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    TaskService::cancel(&fixture.state, &task_id).expect("cancel running session task");
    let task = wait_for_task_terminal(&fixture.state, &task_id, Duration::from_secs(15));
    assert_eq!(task.status, TaskStatus::Cancelled);

    wait_until_directory_idle(&fixture.managed_path, Duration::from_secs(5));
    assert!(
        !process_service::is_process_running(pid),
        "cancelled game root process should be terminated"
    );
    assert!(fixture.state.runtime_of(&fixture.game_uid).is_none());
    assert!(
        !auto_synced.load(Ordering::SeqCst),
        "cancelled session must never trigger auto cloud sync"
    );

    let store = fixture.state.store.lock().unwrap();
    assert_eq!(
        store.save_versions.len(),
        1,
        "cancelled session must not commit a half-written save version"
    );
    assert_eq!(
        store.games[0].latest_save_version_id.as_deref(),
        Some(v1.version_id.as_str())
    );
}

#[test]
fn fast_cancel_terminates_freshly_spawned_external_child_process_and_releases_dir_handle() {
    // `cmd.exe /C "... & ping -n 30 ..."` immediately spawns an external System32 child (`ping.exe`)
    // whose working directory is `managed_path`. Cancelling within <200ms (before the 1s periodic
    // process-tree scan) must still refresh the process tree and kill BOTH root and `ping.exe`.
    let fixture = LocalGameFixture::new(
        "lifecycle-fast-cancel-child",
        cmd_args_script("echo child-spawned> saves\\slot1.sav & ping -n 30 127.0.0.1 >NUL"),
        5,
    );

    let task_id = LaunchService::launch_in(
        fixture.app_data_dir.clone(),
        Arc::clone(&fixture.state),
        fixture.game_uid.clone(),
    )
    .expect("launch_in");

    let pid = wait_for_runtime_running(&fixture.state, &fixture.game_uid, Duration::from_secs(10));

    // Wait just until the script has started executing and spawned ping.exe (well under 1s).
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if fs::read_to_string(fixture.save_dir.join("slot1.sav"))
            .is_ok_and(|text| text.contains("child-spawned"))
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    // Brief moment so cmd.exe finishes spawning ping.exe right after the echo completes.
    thread::sleep(Duration::from_millis(80));

    TaskService::cancel(&fixture.state, &task_id).expect("cancel fast-running session");
    let task = wait_for_task_terminal(&fixture.state, &task_id, Duration::from_secs(15));
    assert_eq!(task.status, TaskStatus::Cancelled);

    assert!(
        !process_service::is_process_running(pid),
        "root fake-game.exe process must be terminated"
    );
    wait_until_directory_idle(&fixture.managed_path, Duration::from_secs(5));

    // If orphan `ping.exe` survived, Windows would reject removing its current working directory.
    fs::remove_dir_all(&fixture.managed_path).expect(
        "managed_path should be immediately removable with zero orphan child holding CWD handle",
    );
}

#[test]
fn restore_previous_version_rolls_back_disk_and_storage_overview_accounts_bytes() {
    let fixture = LocalGameFixture::new("lifecycle-restore-storage", Vec::new(), 5);
    let v1 = fixture.commit_manual_save(b"chapter-1-state", Some("1000"));
    let v2 = fixture.commit_manual_save(b"chapter-2-state-extended", Some("2000"));
    assert_eq!(
        fs::read(fixture.save_dir.join("slot1.sav")).unwrap(),
        b"chapter-2-state-extended"
    );

    let (game, profile) = {
        let store = fixture.state.store.lock().unwrap();
        (store.games[0].clone(), store.save_profiles[0].clone())
    };
    let plan = SaveRepository::plan_restore_in(&fixture.state, &game, &profile, &v1)
        .expect("plan_restore_in");
    let receipt = SaveRepository::restore_confirmed_in(
        &fixture.app_data_dir,
        &fixture.state,
        &game,
        &profile,
        plan,
        Some(&v2),
        |_, _| {},
    )
    .expect("restore_confirmed_in");

    fixture
        .state
        .with_store_mut(|store| {
            store.games[0].latest_save_version_id = Some(v1.version_id.clone());
            receipt.record_commit(store);
            GameRepository::persist_in(&fixture.app_data_dir, store)?;
            SaveRepository::finalize_restore(receipt, store);
            Ok(())
        })
        .expect("finalize restore");

    assert_eq!(
        fs::read(fixture.save_dir.join("slot1.sav")).unwrap(),
        b"chapter-1-state"
    );

    let usage = LibraryService::usage(&fixture.library_root).expect("library usage");
    assert!(usage.games_bytes > 0);
    assert!(usage.saves_bytes > 0);

    let store_snapshot = fixture.state.store.lock().unwrap().clone();
    let overview = LibraryService::storage_overview(&fixture.library_root, &store_snapshot)
        .expect("storage_overview");
    let overview_json = serde_json::to_value(&overview).expect("serialize storage overview");
    assert!(overview_json["totalBytes"].as_u64().unwrap_or(0) > 0);
    let games_json = overview_json["games"].as_array().expect("games array");
    assert_eq!(games_json.len(), 1);
    assert_eq!(games_json[0]["gameUid"].as_str(), Some(fixture.game_uid.as_str()));
    assert!(games_json[0]["gameBytes"].as_u64().unwrap_or(0) > 0);
    assert!(games_json[0]["saveBytes"].as_u64().unwrap_or(0) > 0);
}

#[test]
fn game_removal_abort_preserves_body_and_commit_cleanup_removes_everything() {
    let fixture = LocalGameFixture::new("lifecycle-removal", Vec::new(), 5);
    let v1 = fixture.commit_manual_save(b"save-owned-by-removed-game", Some("1000"));
    let v1_hash = v1.files[0].object_hash.clone().unwrap();
    assert!(SaveRepository::object_exists_in(&fixture.state, &v1_hash));

    // 1. Prepare + Abort must preserve body and clear pending state.
    let game = fixture.state.store.lock().unwrap().games[0].clone();
    let abort_plan =
        GameRemovalService::prepare(&fixture.library_root, &game, RemovalKind::Uninstall)
            .expect("prepare abortable uninstall");
    GameRemovalService::abort(&fixture.library_root, &abort_plan).expect("abort removal");
    assert!(fixture.managed_path.join("fake-game.exe").is_file());
    assert!(GameRemovalService::pending_game_uids(&fixture.library_root)
        .unwrap()
        .is_empty());

    // 2. Prepare + Commit + Cleanup (Delete) must remove record, body directory, and GC save objects.
    let mut delete_plan =
        GameRemovalService::prepare(&fixture.library_root, &game, RemovalKind::Delete)
            .expect("prepare delete");
    let mut store = fixture.state.store.lock().unwrap().clone();
    let warn = GameRemovalService::commit(
        &fixture.library_root,
        &mut delete_plan,
        &mut store,
        |candidate| GameRepository::persist_in(&fixture.app_data_dir, candidate),
    )
    .expect("commit delete");
    assert!(warn.is_none());
    *fixture.state.store.lock().unwrap() = store.clone();

    let outcome = GameRemovalService::cleanup(
        &fixture.library_root,
        &delete_plan,
        || SaveRepository::collect_garbage_in(&fixture.state, &store.save_versions),
        |_, _| {},
    )
    .expect("cleanup delete");

    assert!(outcome.failed_paths.is_empty(), "failed_paths: {:?}", outcome.failed_paths);
    assert!(!fixture.managed_path.exists());
    assert!(outcome.removed_objects >= 1);
    assert!(!SaveRepository::object_exists_in(&fixture.state, &v1_hash));

    let reloaded = GameRepository::load_in(&fixture.app_data_dir).expect("reload store after delete");
    assert!(reloaded.games.is_empty());
    assert!(reloaded.save_versions.is_empty());
}

#[test]
fn launch_protects_dirty_uncommitted_disk_save_before_starting_game() {
    let fixture = LocalGameFixture::new(
        "lifecycle-prelaunch-dirty",
        cmd_args_script("echo post-launch-progress> saves\\slot1.sav"),
        5,
    );

    // 1. 已有基线版本 v1
    let v1 = fixture.commit_manual_save(b"baseline-v1", Some("1000"));

    // 2. 模拟用户在 GameSaver 外部游玩/修改了存档（未提交）
    fs::write(fixture.save_dir.join("slot1.sav"), b"dirty-outside-progress").unwrap();

    // 3. 启动游戏并正常退出：启动前应先自动为 dirty-outside-progress 建保护快照，
    // 退出后再为 post-launch-progress 建新版本，且血缘链 v1 -> v_pre -> v_post 完整连续
    let task_id = LaunchService::launch_in(
        fixture.app_data_dir.clone(),
        Arc::clone(&fixture.state),
        fixture.game_uid.clone(),
    )
    .expect("launch_in");

    let task = wait_for_task_terminal(&fixture.state, &task_id, Duration::from_secs(15));
    assert_eq!(task.status, TaskStatus::Success, "task error: {:?}", task.error);

    let persisted = GameRepository::load_in(&fixture.app_data_dir).expect("reload store");
    assert_eq!(
        persisted.save_versions.len(),
        3,
        "应保留 v1、启动前脏档保护快照、退出后新版本共 3 个版本"
    );
    let pre_launch = &persisted.save_versions[1];
    let post_exit = &persisted.save_versions[2];
    assert_eq!(
        pre_launch.parent_version_id.as_deref(),
        Some(v1.version_id.as_str())
    );
    assert_eq!(
        post_exit.parent_version_id.as_deref(),
        Some(pre_launch.version_id.as_str())
    );
    let pre_bytes = SaveRepository::read_object_in(
        &fixture.state,
        pre_launch.files[0].object_hash.as_deref().unwrap(),
    )
    .expect("read pre-launch protected save");
    assert_eq!(pre_bytes, b"dirty-outside-progress");
    let post_bytes = SaveRepository::read_object_in(
        &fixture.state,
        post_exit.files[0].object_hash.as_deref().unwrap(),
    )
    .expect("read post-exit save");
    assert!(String::from_utf8_lossy(&post_bytes).contains("post-launch-progress"));
}
