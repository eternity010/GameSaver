mod common;

use common::mock_baidu::TempDir;
use gamesaver_next_lib::{
    app_state::{AppState, CloudOperationClaim},
    domain::{
        AppStore, Game, GameLifecycle, GameRuntime, GameRuntimeStatus, SaveProfile, SaveRootType,
        SaveScope, TaskCategory, TaskStatus, UnknownFilePolicy,
    },
    repositories::{release_pending_objects, GameRepository, SaveRepository},
    services::TaskService,
};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::Arc,
    thread,
};

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

fn empty_state(dir: &Path) -> AppState {
    let data_dir = dir.join("app-data");
    let library_root = dir.join("library");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(library_root.join("games")).unwrap();
    AppState::new(
        AppStore::default(),
        library_root,
        HashMap::new(),
        data_dir.join("tasks.json"),
    )
}

#[test]
fn app_state_concurrency_matrix_enforces_same_game_exclusion_and_cross_game_isolation() {
    let dir = TempDir::new("p1-concurrency-matrix");
    let state = empty_state(dir.path());
    let game_a = "game-a";
    let game_b = "game-b";

    // 1. Running Game A blocks body update, body package, removal, cloud restore, global migration & account restore,
    //    while Game B remains completely unblocked for per-game operations!
    state
        .begin_runtime(GameRuntime {
            game_uid: game_a.into(),
            status: GameRuntimeStatus::Running,
            pid: Some(1001),
            started_at: Some("1700000000".into()),
            task_id: None,
        })
        .expect("begin runtime A");
    assert!(state.claim_game_update(game_a, false).is_err());
    assert!(state.claim_body_package(game_a).is_err());
    assert!(state.claim_game_removal(game_a, false).is_err());
    assert!(CloudOperationClaim::claim_restore(&state, game_a).is_err());
    assert!(state.claim_library_migration(false).is_err());
    assert!(state.claim_account_restore().is_err());

    // Game B is unaffected by Game A running
    let pkg_b = state
        .claim_body_package(game_b)
        .expect("Game B package claim must not be blocked by Game A");
    state.release_operation(&pkg_b);
    state
        .claim_game_update(game_b, false)
        .expect("Game B update must not be blocked by Game A");
    state.finish_game_update(game_b, false);

    state.running_games.lock().unwrap().remove(game_a);

    // 2. CloudOperationClaim::claim blocks update/removal/second cloud claim on Game A,
    //    allows Game B, and auto-releases on Drop!
    {
        let _cloud_a = CloudOperationClaim::claim(&state, game_a).expect("cloud claim A");
        assert!(CloudOperationClaim::claim(&state, game_a).is_err());
        assert!(state.claim_game_update(game_a, false).is_err());
        assert!(state.claim_game_removal(game_a, false).is_err());
        assert!(state.claim_library_migration(false).is_err());
        assert!(state.claim_account_restore().is_err());

        let _cloud_b = CloudOperationClaim::claim(&state, game_b)
            .expect("Game B cloud claim must run concurrently with Game A");
    }
    // After Drop, locks are automatically released
    assert!(state.save_operations.lock().unwrap().is_empty());

    // 3. CloudOperationClaim::claim_restore blocks body package, update, and operation on Game A
    {
        let _restore_a =
            CloudOperationClaim::claim_restore(&state, game_a).expect("cloud restore claim A");
        assert!(state.claim_body_package(game_a).is_err());
        assert!(state.claim_game_update(game_a, false).is_err());
        assert!(state.claim_operation(game_a, "busy").is_err());
    }
    assert!(state.save_operations.lock().unwrap().is_empty());

    // 4. Pending removal lock keeps normal ops blocked until resume=true clears it
    state
        .claim_game_removal(game_a, false)
        .expect("claim removal A");
    assert!(state.claim_game_update(game_a, false).is_err());
    state.finish_game_removal(game_a, true);
    assert!(
        state.claim_game_removal(game_a, false).is_err(),
        "pending removal must reject non-resume removal"
    );
    assert!(
        state.claim_game_update(game_a, false).is_err(),
        "pending removal must reject normal body update"
    );
    state
        .claim_game_removal(game_a, true)
        .expect("resume=true removal must succeed");
    state.finish_game_removal(game_a, false);
    assert!(state.save_operations.lock().unwrap().is_empty());

    // 5. Global locks (library migration & account restore) block ALL games and release cleanly
    state
        .claim_account_restore()
        .expect("claim global account restore");
    assert!(state.claim_game_update(game_a, false).is_err());
    assert!(state.claim_body_package(game_b).is_err());
    assert!(state.claim_library_migration(false).is_err());
    state.release_operation(AppState::ACCOUNT_RESTORE_KEY);

    state
        .claim_library_migration(false)
        .expect("claim global library migration");
    assert!(state.claim_game_update(game_a, false).is_err());
    assert!(state.claim_body_package(game_b).is_err());
    assert!(state.claim_account_restore().is_err());
    state.finish_library_migration(false);

    // 6. Active background task blocks global library migration & account restore
    let task_id = TaskService::create(
        &state,
        "upload_cloud_save",
        TaskCategory::BodyTransfer,
        Some(game_a.into()),
        "同步中",
    )
    .expect("create running task");
    assert!(state.claim_library_migration(false).is_err());
    assert!(state.claim_account_restore().is_err());
    TaskService::finish(&state, &task_id, TaskStatus::Success, 100, "done", None, None);

    state
        .claim_account_restore()
        .expect("account restore allowed once background task finishes");
    state.release_operation(AppState::ACCOUNT_RESTORE_KEY);
    assert!(state.save_operations.lock().unwrap().is_empty());
}

#[test]
fn store_crash_recovery_salvages_bak_and_tmp_and_rejects_corrupted_store_json() {
    // --- Case A: store.json missing, .bak-<uuid> left from interrupted atomic_replace ---
    let dir_a = TempDir::new("p1-store-bak-recovery");
    let data_a = dir_a.path().join("app-data");
    fs::create_dir_all(&data_a).unwrap();

    let mut original = AppStore::default();
    let mut game = Game::new_pending("Recovered Game", "C:\\Games\\rec", "game.exe");
    game.lifecycle = GameLifecycle::Active;
    original.games.push(game.clone());
    GameRepository::persist_in(&data_a, &original).expect("persist original");

    let store_path_a = GameRepository::store_path_in(&data_a);
    let bak_path_a = data_a.join(".store.json.bak-11111111111111111111111111111111");
    fs::rename(&store_path_a, &bak_path_a).expect("simulate crash leaving only .bak");
    assert!(!store_path_a.exists());

    let recovered_a = GameRepository::load_in(&data_a).expect("load_in must recover from .bak");
    assert_eq!(recovered_a.games.len(), 1);
    assert_eq!(recovered_a.games[0].display_name, "Recovered Game");
    assert!(
        store_path_a.exists(),
        "load_in must restore primary store.json after recovery"
    );

    // --- Case B: store.json missing, .tmp-<uuid> left from interrupted atomic_replace ---
    let dir_b = TempDir::new("p1-store-tmp-recovery");
    let data_b = dir_b.path().join("app-data");
    fs::create_dir_all(&data_b).unwrap();
    GameRepository::persist_in(&data_b, &original).expect("persist original B");
    let store_path_b = GameRepository::store_path_in(&data_b);
    let tmp_path_b = data_b.join(".store.json.tmp-22222222222222222222222222222222");
    fs::rename(&store_path_b, &tmp_path_b).expect("simulate crash leaving only .tmp");

    let recovered_b = GameRepository::load_in(&data_b).expect("load_in must recover from .tmp");
    assert_eq!(recovered_b.games.len(), 1);
    assert_eq!(recovered_b.games[0].game_uid, game.game_uid);

    // --- Case C: Corrupted/truncated store.json with no valid backup must error, NOT silently wipe ---
    let dir_c = TempDir::new("p1-store-corrupt");
    let data_c = dir_c.path().join("app-data");
    fs::create_dir_all(&data_c).unwrap();
    write_file(&GameRepository::store_path_in(&data_c), b"{\"games\": [{\"broken");

    let err = GameRepository::load_in(&data_c)
        .expect_err("corrupted store.json must fail loudly rather than returning empty library");
    assert!(!err.is_empty());
}

#[test]
fn restore_journal_crash_recovery_rolls_back_uncommitted_and_finalizes_committed_restores() {
    let dir = TempDir::new("p1-restore-journal-crash");
    let data_dir = dir.path().join("app-data");
    let library_root = dir.path().join("library");
    let games_root = library_root.join("games");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&games_root).unwrap();

    let mut game = Game::new_pending("Disco", String::new(), "game.exe");
    game.game_key = "disco".into();
    game.lifecycle = GameLifecycle::Active;
    let managed_path = games_root.join(&game.game_uid);
    let save_dir = managed_path.join("saves");
    game.managed_path = managed_path.to_string_lossy().into_owned();
    write_file(&managed_path.join("game.exe"), b"exe");
    fs::create_dir_all(&save_dir).unwrap();

    let mut scope = SaveScope::new_manual(save_dir.to_string_lossy().into_owned());
    scope.root_type = SaveRootType::ManagedGame;
    scope.confirmed_files = vec!["slot1.dat".into(), "extra.dat".into()];
    scope.unknown_file_policy = UnknownFilePolicy::Protect;

    let profile = SaveProfile::new(
        game.game_uid.clone(),
        "hash".into(),
        vec![scope],
        100,
        "1700000000".into(),
    );
    game.save_profile_id = Some(profile.profile_id.clone());

    let mut store = AppStore::default();
    store.games.push(game.clone());
    store.save_profiles.push(profile.clone());
    GameRepository::persist_in(&data_dir, &store).unwrap();
    let state = AppState::new(
        store,
        library_root,
        HashMap::new(),
        data_dir.join("tasks.json"),
    );

    // Commit v1 (slot1 only) and v2 (slot1 + extra)
    write_file(&save_dir.join("slot1.dat"), b"save-v1");
    let v1 = SaveRepository::commit_in(&state, &game, &profile, None, |_, _| {})
        .unwrap()
        .unwrap();
    state
        .with_store_mut(|s| {
            s.save_versions.push(v1.clone());
            s.games[0].latest_save_version_id = Some(v1.version_id.clone());
            GameRepository::persist_in(&data_dir, s)
        })
        .unwrap();
    release_pending_objects(&v1);

    write_file(&save_dir.join("slot1.dat"), b"save-v2");
    write_file(&save_dir.join("extra.dat"), b"extra-v2");
    let v2 = SaveRepository::commit_in(&state, &game, &profile, Some(&v1), |_, _| {})
        .unwrap()
        .unwrap();
    state
        .with_store_mut(|s| {
            s.save_versions.push(v2.clone());
            s.games[0].latest_save_version_id = Some(v2.version_id.clone());
            GameRepository::persist_in(&data_dir, s)
        })
        .unwrap();
    release_pending_objects(&v2);

    // --- Scenario A: Process crashes AFTER writing v1 to disk, BEFORE store commit ---
    let plan_a = SaveRepository::plan_restore_in(&state, &game, &profile, &v1).unwrap();
    let receipt_a = SaveRepository::restore_confirmed_in(
        &data_dir,
        &state,
        &game,
        &profile,
        plan_a,
        Some(&v2),
        |_, _| {},
    )
    .unwrap();
    // Disk currently has v1, and restore journal is pending
    assert_eq!(fs::read(save_dir.join("slot1.dat")).unwrap(), b"save-v1");
    assert!(!save_dir.join("extra.dat").exists());
    // Simulate hard crash before record_commit / finalize_restore
    std::mem::forget(receipt_a);

    assert!(SaveRepository::has_pending_restore_in(&data_dir, &game.game_uid).unwrap());
    assert!(SaveRepository::ensure_no_pending_restore_in(&data_dir, &game.game_uid).is_err());

    // Simulate startup recovery
    let mut reloaded_a = GameRepository::load_in(&data_dir).unwrap();
    SaveRepository::recover_restore_journals(&data_dir, &mut reloaded_a)
        .expect("startup recovery must roll back uncommitted restore");
    assert!(!SaveRepository::has_pending_restore_in(&data_dir, &game.game_uid).unwrap());
    assert_eq!(
        fs::read(save_dir.join("slot1.dat")).unwrap(),
        b"save-v2",
        "uncommitted restore must roll back to v2"
    );
    assert_eq!(
        fs::read(save_dir.join("extra.dat")).unwrap(),
        b"extra-v2",
        "removed file must be restored on rollback"
    );

    // --- Scenario B: Process crashes AFTER record_commit + store persist, BEFORE finalize_restore ---
    let plan_b = SaveRepository::plan_restore_in(&state, &game, &profile, &v1).unwrap();
    let receipt_b = SaveRepository::restore_confirmed_in(
        &data_dir,
        &state,
        &game,
        &profile,
        plan_b,
        Some(&v2),
        |_, _| {},
    )
    .unwrap();
    state
        .with_store_mut(|s| {
            s.games[0].latest_save_version_id = Some(v1.version_id.clone());
            receipt_b.record_commit(s);
            GameRepository::persist_in(&data_dir, s)
        })
        .unwrap();
    // Simulate crash right after store.json commit, before journal cleanup
    std::mem::forget(receipt_b);
    assert!(SaveRepository::has_pending_restore_in(&data_dir, &game.game_uid).unwrap());

    let mut reloaded_b = GameRepository::load_in(&data_dir).unwrap();
    SaveRepository::recover_restore_journals(&data_dir, &mut reloaded_b)
        .expect("startup recovery must finalize committed restore");
    assert!(!SaveRepository::has_pending_restore_in(&data_dir, &game.game_uid).unwrap());
    assert_eq!(
        fs::read(save_dir.join("slot1.dat")).unwrap(),
        b"save-v1",
        "committed restore must remain on v1 after startup recovery"
    );
    assert!(!save_dir.join("extra.dat").exists());
}

#[test]
fn multithreaded_operation_claims_and_store_updates_never_deadlock_or_leak_locks() {
    let dir = TempDir::new("p1-multithreaded-contention");
    let data_dir = dir.path().join("app-data");
    let state = Arc::new(empty_state(dir.path()));

    // Seed 3 games
    state
        .with_store_mut(|store| {
            for idx in 0..3 {
                let mut g = Game::new_pending(
                    format!("Game {idx}"),
                    format!("C:\\Games\\g{idx}"),
                    "game.exe",
                );
                g.game_uid = format!("mt-game-{idx}");
                g.lifecycle = GameLifecycle::Active;
                store.games.push(g);
            }
            GameRepository::persist_in(&data_dir, store)
        })
        .unwrap();

    let mut handles = Vec::new();
    for worker in 0..6 {
        let state = Arc::clone(&state);
        let data_dir = data_dir.clone();
        handles.push(thread::spawn(move || {
            let uid = format!("mt-game-{}", worker % 3);
            for round in 0..15 {
                if let Ok(claim) = CloudOperationClaim::claim(&state, &uid) {
                    let task_id = TaskService::create(
                        &state,
                        "upload_cloud_save",
                        TaskCategory::BodyTransfer,
                        Some(uid.clone()),
                        &format!("worker {worker} round {round}"),
                    )
                    .expect("create task");
                    TaskService::update(&state, &task_id, TaskStatus::Running, 50, "working", None);
                    TaskService::finish(
                        &state,
                        &task_id,
                        TaskStatus::Success,
                        100,
                        "ok",
                        None,
                        None,
                    );
                    drop(claim);
                }
                if state.claim_game_update(&uid, false).is_ok() {
                    let _ = state.with_store_mut(|store| {
                        if let Some(g) = store.games.iter_mut().find(|g| g.game_uid == uid) {
                            g.display_name = format!("Game {} r{round}", worker % 3);
                        }
                        GameRepository::persist_in(&data_dir, store)
                    });
                    state.finish_game_update(&uid, false);
                }
            }
        }));
    }

    for h in handles {
        h.join().expect("worker thread must not panic");
    }

    // Zero leaked locks and valid persisted store.json
    assert!(state.save_operations.lock().unwrap().is_empty());
    let final_store = GameRepository::load_in(&data_dir).expect("persisted store must stay valid");
    assert_eq!(final_store.games.len(), 3);
}
