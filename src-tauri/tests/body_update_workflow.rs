mod common;

use common::mock_baidu::TempDir;
use gamesaver_next_lib::{
    app_state::AppState,
    domain::{
        AppStore, AppTask, Game, GameBodyVersion, GameLifecycle, SaveProfile, SaveRootType,
        SaveScope, TaskCategory, TaskRetry, TaskStatus, UnknownFilePolicy,
    },
    repositories::GameRepository,
    services::{
        game_body_update_service::{
            finish_update_task_in, pending_updates_at_startup, record_pending_updates_in,
            retry_update_in, run_update_in,
        },
        GameBodyUpdateService, TaskService,
    },
};
use std::{collections::HashMap, fs, os::windows::fs::OpenOptionsExt, path::Path};

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

struct WorkflowFixture {
    _dir: TempDir,
    data_dir: std::path::PathBuf,
    games_root: std::path::PathBuf,
    managed_path: std::path::PathBuf,
    source_v2: std::path::PathBuf,
    state: AppState,
    game: Game,
    profile: SaveProfile,
}

impl WorkflowFixture {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let data_dir = dir.path().join("app-data");
        let library_root = dir.path().join("library");
        let games_root = library_root.join("games");
        let mut game = Game::new_pending("Alpha", String::new(), "game.exe");
        game.game_key = "alpha".to_string();
        game.lifecycle = GameLifecycle::Active;
        let managed_path = games_root.join(&game.game_uid);
        game.managed_path = managed_path.to_string_lossy().into_owned();
        let source_v2 = dir.path().join("source-v2");

        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::create_dir_all(&games_root).expect("create games root");

        // Initial managed v1 game + local save inside managed dir
        write_file(&managed_path.join("game.exe"), b"exe-v1");
        write_file(&managed_path.join("assets/core.pak"), b"assets-v1");
        write_file(&managed_path.join("saves/slot1.dat"), b"progress-v1");

        // New v2 source directory with updated exe, new asset, and a default save
        write_file(&source_v2.join("game.exe"), b"exe-v2");
        write_file(&source_v2.join("assets/core.pak"), b"assets-v2");
        write_file(&source_v2.join("assets/dlc.pak"), b"dlc-v2");
        write_file(&source_v2.join("saves/slot1.dat"), b"fresh-default-save");

        let mut scope = SaveScope::new_manual(
            managed_path.join("saves").to_string_lossy().into_owned(),
        );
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
            library_root,
            HashMap::new(),
            data_dir.join("tasks.json"),
        );

        Self {
            _dir: dir,
            data_dir,
            games_root,
            managed_path,
            source_v2,
            state,
            game,
            profile,
        }
    }
}

#[test]
fn update_workflow_swaps_body_protects_and_restores_managed_save_and_clears_journal() {
    let fx = WorkflowFixture::new("body-update-happy");

    fx.state
        .claim_game_update(&fx.game.game_uid, false)
        .expect("claim game update lock");
    let task_id = TaskService::create(
        &fx.state,
        "update_game_body",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "准备更新游戏本体",
    )
    .expect("create task");

    let result = run_update_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &fx.game,
        Some(&fx.profile),
        None,
        &fx.source_v2,
    );
    assert!(result.is_ok(), "run_update_in failed: {result:?}");

    let finished = finish_update_task_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &fx.game.game_uid,
        result,
    );
    assert!(finished, "finish_update_task_in should report success");

    // 1. New body files are live
    assert_eq!(
        fs::read(fx.managed_path.join("game.exe")).expect("read exe"),
        b"exe-v2"
    );
    assert_eq!(
        fs::read(fx.managed_path.join("assets/dlc.pak")).expect("read dlc"),
        b"dlc-v2"
    );
    // 2. Managed save was protected before swap and restored after swap (not overwritten by fresh-default)
    assert_eq!(
        fs::read(fx.managed_path.join("saves/slot1.dat")).expect("read save"),
        b"progress-v1"
    );
    // 3. Journal cleaned, temporary archive settled/pruned, protected save version persisted
    assert!(
        !GameBodyUpdateService::has_pending_update(&fx.games_root, &fx.game.game_uid)
            .expect("check pending update")
    );
    let persisted = GameRepository::load_in(&fx.data_dir).expect("reload persisted store");
    assert!(
        persisted.body_versions.is_empty(),
        "temporary local archive entry should be pruned once settled"
    );
    assert_eq!(persisted.save_versions.len(), 1);
    assert_eq!(
        persisted.games[0].latest_save_version_id.as_deref(),
        Some(persisted.save_versions[0].version_id.as_str())
    );
    assert!(persisted.games[0].pending_body_upload.is_some());

    // 4. Task marked Success and update lock released
    let task = TaskService::get(&fx.state, &task_id).expect("get task");
    assert_eq!(task.status, TaskStatus::Success);
    fx.state
        .claim_game_update(&fx.game.game_uid, false)
        .expect("update lock should be released after finish");
    fx.state.finish_game_update(&fx.game.game_uid, false);
}

#[test]
fn update_workflow_pre_commit_cancel_cleans_staging_and_releases_lock() {
    let fx = WorkflowFixture::new("body-update-cancel");

    fx.state
        .claim_game_update(&fx.game.game_uid, false)
        .expect("claim game update lock");
    let task_id = TaskService::create(
        &fx.state,
        "update_game_body",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "准备更新游戏本体",
    )
    .expect("create task");
    TaskService::cancel(&fx.state, &task_id).expect("cancel task");

    let result = run_update_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &fx.game,
        Some(&fx.profile),
        None,
        &fx.source_v2,
    );
    assert_eq!(result.as_ref().err().map(String::as_str), Some("任务已取消"));

    let finished = finish_update_task_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &fx.game.game_uid,
        result,
    );
    assert!(!finished);

    // Original v1 game body and save remain intact
    assert_eq!(
        fs::read(fx.managed_path.join("game.exe")).expect("read exe"),
        b"exe-v1"
    );
    assert_eq!(
        fs::read(fx.managed_path.join("saves/slot1.dat")).expect("read save"),
        b"progress-v1"
    );
    assert!(
        !GameBodyUpdateService::has_pending_update(&fx.games_root, &fx.game.game_uid)
            .expect("check pending update")
    );

    let task = TaskService::get(&fx.state, &task_id).expect("get task");
    assert_eq!(task.status, TaskStatus::Cancelled);
    fx.state
        .claim_game_update(&fx.game.game_uid, false)
        .expect("lock must be released after cancel");
    fx.state.finish_game_update(&fx.game.game_uid, false);
}

#[test]
fn update_workflow_rolls_back_body_and_save_when_persist_fails_after_swap() {
    let fx = WorkflowFixture::new("body-update-rollback");

    // Simulate store.json persist failure after body swap & save restore by holding an
    // exclusive Windows file lock (share_mode = 0) on store.json so atomic rename fails.
    let store_path = GameRepository::store_path_in(&fx.data_dir);
    let _locked_store = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&store_path)
        .expect("lock store.json exclusively");

    fx.state
        .claim_game_update(&fx.game.game_uid, false)
        .expect("claim game update lock");
    let task_id = TaskService::create(
        &fx.state,
        "update_game_body",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "准备更新游戏本体",
    )
    .expect("create task");

    let result = run_update_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &fx.game,
        Some(&fx.profile),
        None,
        &fx.source_v2,
    );
    let err = result.as_ref().expect_err("persist failure must fail update");
    assert!(
        err.contains("保存本体更新记录失败"),
        "unexpected error: {err}"
    );

    let finished = finish_update_task_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &fx.game.game_uid,
        result,
    );
    assert!(!finished);

    // Body and managed save must both be rolled back to original v1 state
    assert_eq!(
        fs::read(fx.managed_path.join("game.exe")).expect("read rolled back exe"),
        b"exe-v1"
    );
    assert!(!fx.managed_path.join("assets/dlc.pak").exists());
    assert_eq!(
        fs::read(fx.managed_path.join("saves/slot1.dat")).expect("read rolled back save"),
        b"progress-v1"
    );
    // Journal cleaned up and game unlocked because rollback succeeded cleanly
    assert!(
        !GameBodyUpdateService::has_pending_update(&fx.games_root, &fx.game.game_uid)
            .expect("check pending update")
    );
    let task = TaskService::get(&fx.state, &task_id).expect("get task");
    assert_eq!(task.status, TaskStatus::Failed);
    fx.state
        .claim_game_update(&fx.game.game_uid, false)
        .expect("lock must be released when rollback succeeded cleanly");
    fx.state.finish_game_update(&fx.game.game_uid, false);
}

#[test]
fn crash_recovery_at_startup_handles_uncommitted_committed_and_unreadable_root() {
    // --- Case A: Uncommitted crash after swap (store.json never recorded body_version) ---
    let fx_a = WorkflowFixture::new("body-update-crash-uncommitted");
    write_file(&fx_a.source_v2.join("game.exe"), b"exe-v2-crashed");
    let plan_a = GameBodyUpdateService::validate_source_with(
        &fx_a.source_v2,
        &fx_a.game,
        |_, _| {},
        || false,
    )
    .expect("validate source A");
    let staging_a = GameBodyUpdateService::copy_to_staging(
        &plan_a,
        &fx_a.games_root,
        &fx_a.game.game_uid,
        |_, _| {},
        || false,
    )
    .expect("copy to staging A");
    let archive_a = fx_a
        .games_root
        .join(".versions")
        .join(&fx_a.game.game_uid)
        .join("ver-uncommitted");
    GameBodyUpdateService::write_journal(
        &fx_a.games_root,
        &fx_a.game.game_uid,
        &fx_a.managed_path,
        &staging_a,
        &archive_a,
    )
    .expect("write crash journal");
    GameBodyUpdateService::swap(&fx_a.managed_path, &staging_a, &archive_a)
        .expect("simulate crash after swap");
    assert_eq!(
        fs::read(fx_a.managed_path.join("game.exe")).expect("swapped exe"),
        b"exe-v2-crashed"
    );

    let pending_a = pending_updates_at_startup(&fx_a.games_root, &HashMap::new());
    assert_eq!(pending_a, vec![fx_a.game.game_uid.clone()]);

    record_pending_updates_in(&fx_a.data_dir, &fx_a.state, pending_a);
    // Game must be locked for normal updates while pending recovery, but allowed with resume=true
    assert!(
        fx_a.state
            .claim_game_update(&fx_a.game.game_uid, false)
            .is_err(),
        "pending crash update must lock normal game update"
    );

    let retry_task_a = TaskService::list(&fx_a.state)
        .expect("list tasks")
        .into_iter()
        .find(|t| {
            t.game_uid.as_deref() == Some(fx_a.game.game_uid.as_str())
                && t.retry
                    .as_ref()
                    .is_some_and(|r| r.operation == "retry_game_body_update")
        })
        .expect("record_pending_updates_in must attach retry metadata");
    assert_eq!(retry_task_a.status, TaskStatus::Failed);

    fx_a.state
        .claim_game_update(&fx_a.game.game_uid, true)
        .expect("resume=true should be allowed for pending recovery");
    let retry_exec_a = TaskService::create(
        &fx_a.state,
        "retry_game_body_update",
        TaskCategory::BodyTransfer,
        Some(fx_a.game.game_uid.clone()),
        "重试恢复更新事务",
    )
    .expect("create retry task");
    let res_a = retry_update_in(
        &fx_a.data_dir,
        &fx_a.state,
        &retry_exec_a,
        &fx_a.game.game_uid,
    );
    assert_eq!(res_a.as_ref().expect("retry_update_in ok")["committed"], false);
    assert!(finish_update_task_in(
        &fx_a.data_dir,
        &fx_a.state,
        &retry_exec_a,
        &fx_a.game.game_uid,
        res_a,
    ));
    // Rolled back to original v1 body and unlocked
    assert_eq!(
        fs::read(fx_a.managed_path.join("game.exe")).expect("restored v1 exe"),
        b"exe-v1"
    );
    assert!(
        !GameBodyUpdateService::has_pending_update(&fx_a.games_root, &fx_a.game.game_uid)
            .expect("journal cleared")
    );
    fx_a.state
        .claim_game_update(&fx_a.game.game_uid, false)
        .expect("game unlocked after recovery");
    fx_a.state.finish_game_update(&fx_a.game.game_uid, false);

    // --- Case B: Committed crash after swap + store persist (crashed before cleanup) ---
    let fx_b = WorkflowFixture::new("body-update-crash-committed");
    write_file(&fx_b.source_v2.join("game.exe"), b"exe-v2-committed");
    let plan_b = GameBodyUpdateService::validate_source_with(
        &fx_b.source_v2,
        &fx_b.game,
        |_, _| {},
        || false,
    )
    .expect("validate source B");
    let staging_b = GameBodyUpdateService::copy_to_staging(
        &plan_b,
        &fx_b.games_root,
        &fx_b.game.game_uid,
        |_, _| {},
        || false,
    )
    .expect("copy to staging B");
    let archive_b = fx_b
        .games_root
        .join(".versions")
        .join(&fx_b.game.game_uid)
        .join("ver-committed");
    GameBodyUpdateService::write_journal(
        &fx_b.games_root,
        &fx_b.game.game_uid,
        &fx_b.managed_path,
        &staging_b,
        &archive_b,
    )
    .expect("write crash journal");
    let swap_b = GameBodyUpdateService::swap(&fx_b.managed_path, &staging_b, &archive_b)
        .expect("simulate crash after swap");
    fx_b.state
        .with_store_mut(|store| {
            store.body_versions.push(GameBodyVersion {
                version_id: "ver-committed".into(),
                game_uid: fx_b.game.game_uid.clone(),
                created_at: "1700000100".into(),
                archive_path: swap_b.archive_path.to_string_lossy().to_string(),
                file_count: 1,
                total_bytes: 16,
                package_path: None,
                sha256: None,
                excluded_items: Vec::new(),
                upload_status: None,
                remote_path: None,
                remote_fs_id: None,
                remote_size: None,
            });
            GameRepository::persist_in(&fx_b.data_dir, store)
        })
        .expect("persist committed body version");

    let pending_b = pending_updates_at_startup(&fx_b.games_root, &HashMap::new());
    assert_eq!(pending_b, vec![fx_b.game.game_uid.clone()]);
    let retry_exec_b = TaskService::create(
        &fx_b.state,
        "retry_game_body_update",
        TaskCategory::BodyTransfer,
        Some(fx_b.game.game_uid.clone()),
        "重试恢复更新事务",
    )
    .expect("create retry task");
    let res_b = retry_update_in(
        &fx_b.data_dir,
        &fx_b.state,
        &retry_exec_b,
        &fx_b.game.game_uid,
    );
    assert_eq!(res_b.as_ref().expect("retry_update_in ok")["committed"], true);
    assert!(finish_update_task_in(
        &fx_b.data_dir,
        &fx_b.state,
        &retry_exec_b,
        &fx_b.game.game_uid,
        res_b,
    ));
    // Committed v2 body is preserved and journal is cleared
    assert_eq!(
        fs::read(fx_b.managed_path.join("game.exe")).expect("v2 exe preserved"),
        b"exe-v2-committed"
    );
    assert!(
        !GameBodyUpdateService::has_pending_update(&fx_b.games_root, &fx_b.game.game_uid)
            .expect("journal cleared")
    );

    // --- Case C: Unreadable games_root falls back to scanning interrupted/retryable tasks ---
    let blocked_root = fx_b.data_dir.join("not-a-dir-file");
    write_file(&blocked_root, b"file");
    let mut tasks = HashMap::new();
    tasks.insert(
        "t1".to_string(),
        AppTask {
            task_id: "t1".into(),
            task_type: "update_game_body".into(),
            category: Some(TaskCategory::BodyTransfer),
            game_uid: Some("game-interrupted".into()),
            status: TaskStatus::Interrupted,
            progress: 95,
            message: "interrupted".into(),
            created_at: "1".into(),
            result: None,
            error: None,
            retry: None,
            cancel_requested: false,
            cancellable: Some(false),
        },
    );
    tasks.insert(
        "t2".to_string(),
        AppTask {
            task_id: "t2".into(),
            task_type: "retry_game_body_update".into(),
            category: Some(TaskCategory::BodyTransfer),
            game_uid: Some("game-retryable".into()),
            status: TaskStatus::Failed,
            progress: 99,
            message: "failed".into(),
            created_at: "2".into(),
            result: None,
            error: Some("err".into()),
            retry: Some(TaskRetry {
                operation: "retry_game_body_update".into(),
                game_uid: "game-retryable".into(),
                game_key: None,
                version_id: None,
                remote_path: None,
                remote_fs_id: None,
            }),
            cancel_requested: false,
            cancellable: Some(false),
        },
    );
    let fallback = pending_updates_at_startup(&blocked_root, &tasks);
    assert_eq!(
        fallback,
        vec!["game-interrupted".to_string(), "game-retryable".to_string()]
    );
}
