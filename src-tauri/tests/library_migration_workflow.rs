mod common;

use common::mock_baidu::TempDir;
use gamesaver_next_lib::{
    app_state::AppState,
    commands::{
        library_commands::{
            library_settings_in, library_storage_overview_in, run_migration_worker_in,
        },
        save_version_commands::{release_maintenance, reserve_maintenance},
    },
    domain::{
        AppStore, Game, GameLifecycle, SaveProfile, SaveRootType, SaveScope, TaskCategory,
        TaskStatus, UnknownFilePolicy,
    },
    repositories::{release_pending_objects, GameRepository, SaveRepository},
    services::{library_service::LibraryMigration, TaskService},
};
use std::{
    collections::HashMap,
    fs,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

struct LibraryFixture {
    _dir: TempDir,
    data_dir: PathBuf,
    source_root: PathBuf,
    target_root: PathBuf,
    state: AppState,
    game: Game,
}

impl LibraryFixture {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let data_dir = dir.path().join("app-data");
        let source_root = dir.path().join("library-old");
        let target_root = dir.path().join("library-new");
        let games_root = source_root.join("games");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::create_dir_all(&games_root).expect("create games root");

        let mut game = Game::new_pending("Hollow", String::new(), "game.exe");
        game.game_key = "hollow".to_string();
        game.lifecycle = GameLifecycle::Active;
        let managed_path = games_root.join(&game.game_uid);
        let save_dir = managed_path.join("saves");
        game.managed_path = managed_path.to_string_lossy().into_owned();
        write_file(&managed_path.join("game.exe"), b"hollow-exe");
        write_file(&managed_path.join("assets.pak"), b"hollow-assets-bytes");
        write_file(&save_dir.join("slot1.dat"), b"hollow-save-data");

        let mut scope = SaveScope::new_manual(save_dir.to_string_lossy().into_owned());
        scope.root_type = SaveRootType::ManagedGame;
        scope.confirmed_files = vec!["slot1.dat".to_string()];
        scope.unknown_file_policy = UnknownFilePolicy::Protect;

        let profile = SaveProfile::new(
            game.game_uid.clone(),
            "exe-hash".to_string(),
            vec![scope],
            100,
            "1700000000".to_string(),
        );
        game.save_profile_id = Some(profile.profile_id.clone());

        let mut store = AppStore::default();
        store.games.push(game.clone());
        store.save_profiles.push(profile.clone());
        GameRepository::persist_in(&data_dir, &store).expect("persist initial store");

        let state = AppState::new(
            store,
            source_root.clone(),
            HashMap::new(),
            data_dir.join("tasks.json"),
        );

        // Commit one save so saves/objects also get migrated across library roots
        let version = SaveRepository::commit_in(&state, &game, &profile, None, |_, _| {})
            .expect("commit save")
            .expect("save version created");
        state
            .with_store_mut(|s| {
                s.save_versions.push(version.clone());
                s.games[0].latest_save_version_id = Some(version.version_id.clone());
                GameRepository::persist_in(&data_dir, s)
            })
            .expect("persist store with save");
        release_pending_objects(&version);

        Self {
            _dir: dir,
            data_dir,
            source_root,
            target_root,
            state,
            game,
        }
    }
}

#[test]
fn library_migration_moves_files_rewrites_store_paths_and_cleans_old_root() {
    let fx = LibraryFixture::new("lib-mig-happy");

    let before_settings = library_settings_in(&fx.state, &fx.data_dir).expect("settings");
    assert!(before_settings.games_bytes > 0);
    assert!(before_settings.saves_bytes > 0);
    assert!(before_settings.migration_warning.is_none());

    let overview = library_storage_overview_in(&fx.state).expect("overview");
    let overview_json = serde_json::to_value(&overview).expect("serialize overview");
    assert!(overview_json["totalBytes"].as_u64().unwrap_or(0) > 0);

    fx.state
        .claim_library_migration(false)
        .expect("claim migration");
    let task_id = TaskService::create(
        &fx.state,
        "set_library_root",
        TaskCategory::Maintenance,
        None,
        "准备迁移游戏库",
    )
    .expect("create task");

    let outcome = run_migration_worker_in(
        &fx.state,
        &task_id,
        &fx.data_dir,
        Some(&fx.target_root),
    )
    .expect("migration must succeed");
    assert!(!outcome.pending);
    assert!(outcome.warning.is_none());

    // 1. New library has game files and old root was removed
    let new_managed = fx.target_root.join("games").join(&fx.game.game_uid);
    assert_eq!(
        fs::read(new_managed.join("game.exe")).expect("new exe"),
        b"hollow-exe"
    );
    assert_eq!(
        fs::read(new_managed.join("saves/slot1.dat")).expect("new save"),
        b"hollow-save-data"
    );
    assert!(!fx.source_root.join("games").exists());

    // 2. Store paths rewritten on disk and state.library_root updated
    let persisted = GameRepository::load_in(&fx.data_dir).expect("reload store");
    assert!(persisted.games[0]
        .managed_path
        .to_ascii_lowercase()
        .contains("library-new"));
    assert!(persisted.save_profiles[0].scopes[0]
        .root_path
        .to_ascii_lowercase()
        .contains("library-new"));
    assert!(fx
        .state
        .library_root_path()
        .expect("root")
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains("library-new"));

    // 3. Task succeeded and lock released
    assert_eq!(
        TaskService::get(&fx.state, &task_id).expect("task").status,
        TaskStatus::Success
    );
    reserve_maintenance(&fx.state, &fx.game.game_uid)
        .expect("normal operations unlocked after migration");
    release_maintenance(&fx.state, &fx.game.game_uid);
}

#[test]
fn library_migration_cancel_during_copy_aborts_staging_and_preserves_source_root() {
    let fx = LibraryFixture::new("lib-mig-cancel");

    fx.state
        .claim_library_migration(false)
        .expect("claim migration");
    let task_id = TaskService::create(
        &fx.state,
        "set_library_root",
        TaskCategory::Maintenance,
        None,
        "准备迁移游戏库",
    )
    .expect("create task");
    TaskService::cancel(&fx.state, &task_id).expect("cancel task");

    let err = run_migration_worker_in(
        &fx.state,
        &task_id,
        &fx.data_dir,
        Some(&fx.target_root),
    )
    .expect_err("cancelled copy must return Err");
    assert_eq!(err, "任务已取消");

    // Journal & staging cleaned up, source intact, target absent, operations unlocked
    assert!(LibraryMigration::pending(&fx.data_dir)
        .expect("pending")
        .is_none());
    assert!(fx
        .source_root
        .join("games")
        .join(&fx.game.game_uid)
        .join("game.exe")
        .exists());
    assert!(!fx.target_root.exists());
    assert_eq!(
        TaskService::get(&fx.state, &task_id).expect("task").status,
        TaskStatus::Cancelled
    );
    reserve_maintenance(&fx.state, &fx.game.game_uid)
        .expect("operations must be unlocked after cancelled copy");
    release_maintenance(&fx.state, &fx.game.game_uid);
}

#[test]
fn library_migration_commit_failure_blocks_operations_and_resume_completes_cleanly() {
    let fx = LibraryFixture::new("lib-mig-commit-fail-resume");

    // Lock store.json exclusively so copy succeeds, staging moves into target,
    // and persisting rewritten store.json fails mid-commit!
    let store_path = GameRepository::store_path_in(&fx.data_dir);
    let locked_store = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&store_path)
        .expect("lock store.json");

    fx.state
        .claim_library_migration(false)
        .expect("claim migration");
    let fail_task = TaskService::create(
        &fx.state,
        "set_library_root",
        TaskCategory::Maintenance,
        None,
        "准备迁移游戏库",
    )
    .expect("create task");

    let err = run_migration_worker_in(
        &fx.state,
        &fail_task,
        &fx.data_dir,
        Some(&fx.target_root),
    )
    .expect_err("locked store.json must fail commit");
    assert!(
        !err.is_empty(),
        "commit failure must produce diagnostic error"
    );

    // 1. Pending non-cleanup migration exists -> operations MUST stay blocked
    let pending = LibraryMigration::pending(&fx.data_dir)
        .expect("pending")
        .expect("migration must remain pending");
    assert!(!pending.cleanup_only());
    assert!(
        reserve_maintenance(&fx.state, &fx.game.game_uid).is_err(),
        "normal game operations must remain blocked while commit is incomplete"
    );
    let settings = library_settings_in(&fx.state, &fx.data_dir).expect("settings");
    assert_eq!(
        settings.migration_warning.as_deref(),
        Some("游戏库迁移尚未完成，请继续恢复后再操作游戏。")
    );
    assert_eq!(
        TaskService::get(&fx.state, &fail_task).expect("task").status,
        TaskStatus::Failed
    );

    // 2. Release store.json lock and resume migration (target = None)
    drop(locked_store);
    fx.state
        .claim_library_migration(true)
        .expect("resume claim must succeed");
    let resume_task = TaskService::create(
        &fx.state,
        "resume_library_migration",
        TaskCategory::Maintenance,
        None,
        "恢复游戏库迁移",
    )
    .expect("create resume task");
    let outcome = run_migration_worker_in(&fx.state, &resume_task, &fx.data_dir, None)
        .expect("resume migration must complete");
    assert!(!outcome.pending);
    assert!(LibraryMigration::pending(&fx.data_dir)
        .expect("pending")
        .is_none());

    // 3. New library active, store rewritten, and operations unlocked again
    let persisted = GameRepository::load_in(&fx.data_dir).expect("reload store");
    assert!(persisted.games[0]
        .managed_path
        .to_ascii_lowercase()
        .contains("library-new"));
    assert_eq!(
        TaskService::get(&fx.state, &resume_task)
            .expect("task")
            .status,
        TaskStatus::Success
    );
    reserve_maintenance(&fx.state, &fx.game.game_uid)
        .expect("operations must unlock after resume succeeds");
    release_maintenance(&fx.state, &fx.game.game_uid);
}

#[test]
fn library_migration_cleanup_failure_activates_new_root_without_blocking_and_resume_cleans_source() {
    let fx = LibraryFixture::new("lib-mig-cleanup-retry");

    // Hold an exclusive handle on a file inside the OLD source root so commit succeeds
    // and activates the new library, while cleanup_source cannot delete the old directory yet.
    let old_exe = fx
        .source_root
        .join("games")
        .join(&fx.game.game_uid)
        .join("game.exe");
    // Open with share_mode(FILE_SHARE_READ) so copy can read it, but remove_dir_all cannot delete it!
    let locked_old_file = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ (no DELETE sharing)
        .open(&old_exe)
        .expect("lock old exe against deletion");

    fx.state
        .claim_library_migration(false)
        .expect("claim migration");
    let task_id = TaskService::create(
        &fx.state,
        "set_library_root",
        TaskCategory::Maintenance,
        None,
        "准备迁移游戏库",
    )
    .expect("create task");

    let outcome = run_migration_worker_in(
        &fx.state,
        &task_id,
        &fx.data_dir,
        Some(&fx.target_root),
    )
    .expect("migration commits new root even when old cleanup fails");
    assert!(outcome.pending, "cleanup must still be marked pending");
    assert!(outcome.warning.is_some());

    // New library is live, warning is cleanup-only, and game operations are NOT blocked!
    let pending = LibraryMigration::pending(&fx.data_dir)
        .expect("pending")
        .expect("cleanup record exists");
    assert!(pending.cleanup_only());
    let settings = library_settings_in(&fx.state, &fx.data_dir).expect("settings");
    assert!(settings
        .migration_warning
        .as_deref()
        .unwrap_or("")
        .contains("新游戏库已启用，旧目录尚未清理完成"));
    reserve_maintenance(&fx.state, &fx.game.game_uid)
        .expect("cleanup-only pending state must NOT block normal game operations");
    release_maintenance(&fx.state, &fx.game.game_uid);

    // Release old file handle and retry cleanup via resume
    drop(locked_old_file);
    fx.state
        .claim_library_migration(true)
        .expect("claim cleanup resume");
    let cleanup_task = TaskService::create(
        &fx.state,
        "resume_library_migration",
        TaskCategory::Maintenance,
        None,
        "清理旧游戏库",
    )
    .expect("create cleanup task");
    let final_outcome = run_migration_worker_in(&fx.state, &cleanup_task, &fx.data_dir, None)
        .expect("cleanup retry must succeed");
    assert!(!final_outcome.pending);
    assert!(LibraryMigration::pending(&fx.data_dir)
        .expect("pending")
        .is_none());
    assert!(!fx.source_root.join("games").exists());
}

#[test]
fn library_migration_rejects_when_game_maintenance_holds_lock() {
    let fx = LibraryFixture::new("lib-mig-concurrency");
    reserve_maintenance(&fx.state, &fx.game.game_uid).expect("reserve maintenance");
    assert!(
        fx.state.claim_library_migration(false).is_err(),
        "migration must be rejected while game maintenance holds lock"
    );
    release_maintenance(&fx.state, &fx.game.game_uid);
    fx.state
        .claim_library_migration(false)
        .expect("migration allowed after maintenance release");
    fx.state.finish_library_migration(false);
}
