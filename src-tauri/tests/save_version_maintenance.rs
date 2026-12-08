mod common;

use common::mock_baidu::TempDir;
use gamesaver_next_lib::{
    app_state::AppState,
    commands::save_version_commands::{
        delete_versions_task_in, ensure_version_exists, format_restore_confirmation_message,
        load_version_context, release_maintenance, reserve_maintenance, restore_version_task_in,
        versions_to_remove,
    },
    domain::{
        AppStore, Game, GameLifecycle, GameRuntime, GameRuntimeStatus, SaveProfile, SaveRootType,
        SaveScope, SaveVersion, TaskCategory, UnknownFilePolicy,
    },
    repositories::{release_pending_objects, GameRepository, SaveRepository},
    services::TaskService,
};
use std::{collections::HashMap, fs, os::windows::fs::OpenOptionsExt, path::Path};

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

struct MaintenanceFixture {
    _dir: TempDir,
    data_dir: std::path::PathBuf,
    save_dir: std::path::PathBuf,
    state: AppState,
    game: Game,
    profile: SaveProfile,
}

impl MaintenanceFixture {
    fn new(name: &str, keep_versions: usize) -> Self {
        let dir = TempDir::new(name);
        let data_dir = dir.path().join("app-data");
        let library_root = dir.path().join("library");
        let games_root = library_root.join("games");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::create_dir_all(&games_root).expect("create games root");

        let mut game = Game::new_pending("Chrono", String::new(), "game.exe");
        game.game_key = "chrono".to_string();
        game.lifecycle = GameLifecycle::Active;
        let managed_path = games_root.join(&game.game_uid);
        let save_dir = managed_path.join("saves");
        game.managed_path = managed_path.to_string_lossy().into_owned();
        write_file(&managed_path.join("game.exe"), b"exe");
        fs::create_dir_all(&save_dir).expect("create save dir");

        let mut scope = SaveScope::new_manual(save_dir.to_string_lossy().into_owned());
        scope.root_type = SaveRootType::ManagedGame;
        scope.confirmed_files = vec!["slot1.dat".to_string(), "extra.dat".to_string()];
        scope.unknown_file_policy = UnknownFilePolicy::Protect;

        let mut profile = SaveProfile::new(
            game.game_uid.clone(),
            "exe-hash".to_string(),
            vec![scope],
            100,
            "1700000000".to_string(),
        );
        profile.keep_versions = keep_versions;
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
            save_dir,
            state,
            game,
            profile,
        }
    }

    fn commit_current_save(&mut self, created_at: &str) -> SaveVersion {
        let latest = self.latest_version();
        let mut version = SaveRepository::commit_in(
            &self.state,
            &self.game,
            &self.profile,
            latest.as_ref(),
            |_, _| {},
        )
        .expect("commit_in")
        .expect("expected changes to commit");
        version.created_at = created_at.to_string();
        let saved = version.clone();
        self.state
            .with_store_mut(|store| {
                store.save_versions.push(version.clone());
                store.games[0].latest_save_version_id = Some(version.version_id.clone());
                GameRepository::persist_in(&self.data_dir, store)
            })
            .expect("persist committed save");
        release_pending_objects(&saved);
        self.game.latest_save_version_id = Some(saved.version_id.clone());
        saved
    }

    fn latest_version(&self) -> Option<SaveVersion> {
        let store = self.state.store.lock().expect("lock store");
        let latest_id = store.games[0].latest_save_version_id.as_deref()?;
        store
            .save_versions
            .iter()
            .find(|v| v.version_id == latest_id)
            .cloned()
    }
}

#[test]
fn restore_protects_dirty_save_preserves_target_under_tight_keep_limit_and_reports_removed_files() {
    let mut fx = MaintenanceFixture::new("save-maint-restore", 1);

    // v1: only slot1.dat
    write_file(&fx.save_dir.join("slot1.dat"), b"save-v1");
    let v1 = fx.commit_current_save("1700000100");

    // v2: slot1.dat + extra.dat
    write_file(&fx.save_dir.join("slot1.dat"), b"save-v2");
    write_file(&fx.save_dir.join("extra.dat"), b"extra-v2");
    let _v2 = fx.commit_current_save("1700000200");

    // Dirty unsaved edits on disk before restoring v1
    write_file(&fx.save_dir.join("slot1.dat"), b"dirty-unsaved");
    write_file(&fx.save_dir.join("extra.dat"), b"dirty-extra");

    reserve_maintenance(&fx.state, &fx.game.game_uid).expect("reserve maintenance");
    let (game, profile, version, latest) =
        load_version_context(&fx.state, &fx.game.game_uid, &v1.version_id)
            .expect("load_version_context");
    let task_id = TaskService::create(
        &fx.state,
        "restore_save_version",
        TaskCategory::SaveRestore,
        Some(game.game_uid.clone()),
        "准备恢复保存版本",
    )
    .expect("create task");

    let mut confirmation_text = String::new();
    let summary = restore_version_task_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &game,
        &profile,
        &version,
        latest.as_ref(),
        |plan| {
            confirmation_text = format_restore_confirmation_message(&game, plan);
            Ok(())
        },
    )
    .expect("restore_version_task_in must succeed");
    release_maintenance(&fx.state, &game.game_uid);

    // 1. Confirmation text contains display name and write/remove counts
    assert!(confirmation_text.contains("Chrono"));
    assert!(confirmation_text.contains("写入 1 个文件，移除 1 个目标版本不包含的受保护文件"));
    // 2. Summary reports removedFileCount == 1
    assert_eq!(summary["versionId"], v1.version_id);
    assert_eq!(summary["removedFileCount"], 1);
    // 3. Disk restored to v1 and extra.dat removed
    assert_eq!(
        fs::read(fx.save_dir.join("slot1.dat")).expect("read restored save"),
        b"save-v1"
    );
    assert!(!fx.save_dir.join("extra.dat").exists());
    // 4. Target v1 survived tight keep_versions=1 pruning, dirty save was protected as a version,
    //    and store latest_save_version_id now points to v1
    let persisted = GameRepository::load_in(&fx.data_dir).expect("reload store");
    assert_eq!(
        persisted.games[0].latest_save_version_id.as_deref(),
        Some(v1.version_id.as_str())
    );
    assert!(persisted
        .save_versions
        .iter()
        .any(|v| v.version_id == v1.version_id));
    assert!(
        persisted.save_versions.len() >= 2,
        "must preserve target v1 plus protected pre-restore snapshot"
    );
}

#[test]
fn restore_cancelled_at_confirmation_leaves_disk_and_store_untouched() {
    let mut fx = MaintenanceFixture::new("save-maint-cancel", 5);
    write_file(&fx.save_dir.join("slot1.dat"), b"save-v1");
    let v1 = fx.commit_current_save("1700000100");
    write_file(&fx.save_dir.join("slot1.dat"), b"dirty-current");

    let (game, profile, version, latest) =
        load_version_context(&fx.state, &fx.game.game_uid, &v1.version_id).expect("context");
    let task_id = TaskService::create(
        &fx.state,
        "restore_save_version",
        TaskCategory::SaveRestore,
        Some(game.game_uid.clone()),
        "准备恢复保存版本",
    )
    .expect("create task");

    let err = restore_version_task_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &game,
        &profile,
        &version,
        latest.as_ref(),
        |_| Err("任务已取消".to_string()),
    )
    .expect_err("cancelled confirmation must abort restore");
    assert_eq!(err, "任务已取消");

    // Disk and store remain untouched (no spurious protection snapshot created)
    assert_eq!(
        fs::read(fx.save_dir.join("slot1.dat")).expect("read save"),
        b"dirty-current"
    );
    let persisted = GameRepository::load_in(&fx.data_dir).expect("reload store");
    assert_eq!(persisted.save_versions.len(), 1);
}

#[test]
fn restore_rolls_back_disk_when_store_persist_fails_under_file_lock() {
    let mut fx = MaintenanceFixture::new("save-maint-rollback", 5);
    write_file(&fx.save_dir.join("slot1.dat"), b"save-v1");
    let v1 = fx.commit_current_save("1700000100");

    write_file(&fx.save_dir.join("slot1.dat"), b"save-v2");
    write_file(&fx.save_dir.join("extra.dat"), b"extra-v2");
    let v2 = fx.commit_current_save("1700000200");

    // Disk matches v2 (so protection commit_in is a no-op and returns None),
    // then lock store.json exclusively so persisting the restore result fails!
    let store_path = GameRepository::store_path_in(&fx.data_dir);
    let _locked_store = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&store_path)
        .expect("lock store.json");

    let (game, profile, version, latest) =
        load_version_context(&fx.state, &fx.game.game_uid, &v1.version_id).expect("context");
    let task_id = TaskService::create(
        &fx.state,
        "restore_save_version",
        TaskCategory::SaveRestore,
        Some(game.game_uid.clone()),
        "准备恢复保存版本",
    )
    .expect("create task");

    let err = restore_version_task_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &game,
        &profile,
        &version,
        latest.as_ref(),
        |_| Ok(()),
    )
    .expect_err("locked store.json must fail restore and trigger rollback");
    assert!(
        err.contains("保存恢复结果失败，已回滚存档"),
        "unexpected error: {err}"
    );

    // Disk must be rolled back to v2 and no pending restore journal left behind
    assert_eq!(
        fs::read(fx.save_dir.join("slot1.dat")).expect("read rolled back slot1"),
        b"save-v2"
    );
    assert_eq!(
        fs::read(fx.save_dir.join("extra.dat")).expect("read rolled back extra"),
        b"extra-v2"
    );
    assert!(
        !SaveRepository::has_pending_restore_in(&fx.data_dir, &game.game_uid)
            .expect("check pending restore")
    );
    assert_eq!(
        fx.state.store.lock().expect("lock").games[0]
            .latest_save_version_id
            .as_deref(),
        Some(v2.version_id.as_str())
    );
}

#[test]
fn delete_and_prune_protect_current_baseline_and_reclaim_unreferenced_objects() {
    let mut fx = MaintenanceFixture::new("save-maint-delete-prune", 10);

    write_file(&fx.save_dir.join("slot1.dat"), b"unique-payload-v1");
    let v1 = fx.commit_current_save("1700000100");
    write_file(&fx.save_dir.join("slot1.dat"), b"unique-payload-v2");
    let v2 = fx.commit_current_save("1700000200");
    write_file(&fx.save_dir.join("slot1.dat"), b"unique-payload-v3");
    let v3 = fx.commit_current_save("1700000300");

    // Simulate user restored older v1 as current local baseline
    fx.state
        .with_store_mut(|store| {
            store.games[0].latest_save_version_id = Some(v1.version_id.clone());
            GameRepository::persist_in(&fx.data_dir, store)
        })
        .expect("set baseline to v1");

    // 1. Deleting active baseline v1 is forbidden by both pre-check and task
    assert!(ensure_version_exists(&fx.state, &fx.game.game_uid, &v1.version_id)
        .expect_err("cannot delete baseline")
        .contains("不能删除当前本地存档对应的版本"));
    let bad_task = TaskService::create(
        &fx.state,
        "delete_save_version",
        TaskCategory::Maintenance,
        Some(fx.game.game_uid.clone()),
        "删除",
    )
    .expect("task");
    assert!(delete_versions_task_in(
        &fx.data_dir,
        &fx.state,
        &bad_task,
        &fx.game.game_uid,
        std::slice::from_ref(&v1.version_id),
    )
    .expect_err("task must also reject deleting baseline")
    .contains("不能删除当前本地存档对应的版本"));

    // 2. Pruning with keep_versions=1 keeps newest (v3) AND protects baseline (v1), so only v2 is removed
    let to_remove = versions_to_remove(&fx.state, &fx.game.game_uid, 1).expect("versions_to_remove");
    assert_eq!(to_remove, vec![v2.version_id.clone()]);

    let v2_hash = v2.files[0].object_hash.clone().expect("v2 hash");
    let v1_hash = v1.files[0].object_hash.clone().expect("v1 hash");
    let v3_hash = v3.files[0].object_hash.clone().expect("v3 hash");
    assert!(SaveRepository::object_exists_in(&fx.state, &v2_hash));

    let prune_task = TaskService::create(
        &fx.state,
        "prune_save_versions",
        TaskCategory::Maintenance,
        Some(fx.game.game_uid.clone()),
        "清理旧版本",
    )
    .expect("task");
    let summary = delete_versions_task_in(
        &fx.data_dir,
        &fx.state,
        &prune_task,
        &fx.game.game_uid,
        &to_remove,
    )
    .expect("delete_versions_task_in");
    assert_eq!(summary["removedVersions"], 1);
    assert_eq!(summary["removedObjects"], 1);
    assert!(summary.get("garbageCollectionError").is_none());

    // 3. v2 object reclaimed; v1 (baseline) and v3 objects preserved; baseline pointer preserved
    assert!(!SaveRepository::object_exists_in(&fx.state, &v2_hash));
    assert!(SaveRepository::object_exists_in(&fx.state, &v1_hash));
    assert!(SaveRepository::object_exists_in(&fx.state, &v3_hash));
    let persisted = GameRepository::load_in(&fx.data_dir).expect("reload store");
    assert_eq!(
        persisted.games[0].latest_save_version_id.as_deref(),
        Some(v1.version_id.as_str())
    );
    assert_eq!(persisted.save_versions.len(), 2);
}

#[test]
fn maintenance_rejects_running_game_double_reservation_and_body_update_and_releases_cleanly() {
    let mut fx = MaintenanceFixture::new("save-maint-concurrency", 5);
    write_file(&fx.save_dir.join("slot1.dat"), b"save-v1");
    let v1 = fx.commit_current_save("1700000100");

    // 1. Running game blocks both reserve_maintenance and delete/restore tasks
    fx.state.running_games.lock().expect("lock").insert(
        fx.game.game_uid.clone(),
        GameRuntime {
            game_uid: fx.game.game_uid.clone(),
            status: GameRuntimeStatus::Running,
            pid: Some(4242),
            started_at: Some("1700000500".into()),
            task_id: None,
        },
    );
    assert!(reserve_maintenance(&fx.state, &fx.game.game_uid)
        .expect_err("running game must block reserve")
        .contains("游戏运行中"));

    let task_id = TaskService::create(
        &fx.state,
        "delete_save_version",
        TaskCategory::Maintenance,
        Some(fx.game.game_uid.clone()),
        "删除",
    )
    .expect("task");
    assert!(delete_versions_task_in(
        &fx.data_dir,
        &fx.state,
        &task_id,
        &fx.game.game_uid,
        std::slice::from_ref(&v1.version_id),
    )
    .expect_err("running game must block delete_versions_task_in")
    .contains("游戏运行中"));

    fx.state
        .running_games
        .lock()
        .expect("lock")
        .remove(&fx.game.game_uid);

    // 2. Concurrent double maintenance and body update conflict
    reserve_maintenance(&fx.state, &fx.game.game_uid).expect("first reserve succeeds");
    assert!(
        reserve_maintenance(&fx.state, &fx.game.game_uid).is_err(),
        "second concurrent maintenance must be rejected"
    );
    assert!(
        fx.state
            .claim_game_update(&fx.game.game_uid, false)
            .is_err(),
        "body update must be rejected while maintenance holds lock"
    );
    release_maintenance(&fx.state, &fx.game.game_uid);

    // 3. After release, body update and subsequent maintenance can both claim cleanly
    fx.state
        .claim_game_update(&fx.game.game_uid, false)
        .expect("body update succeeds after maintenance release");
    assert!(
        reserve_maintenance(&fx.state, &fx.game.game_uid).is_err(),
        "maintenance must be rejected while body update holds lock"
    );
    fx.state.finish_game_update(&fx.game.game_uid, false);

    reserve_maintenance(&fx.state, &fx.game.game_uid)
        .expect("maintenance succeeds after body update finishes");
    release_maintenance(&fx.state, &fx.game.game_uid);
}
