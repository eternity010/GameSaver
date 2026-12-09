mod common;

use common::fake_game::{
    cmd_args_script, cmd_args_wait_seconds, install_fake_game_exe, wait_until_directory_idle,
    ProcessCleanupGuard,
};
use gamesaver_next_lib::{
    domain::{
        Game, GameHealth, GameLifecycle, SaveCandidateEvidenceLevel, SaveRootType, SaveScope,
        ScanRoot, UnknownFilePolicy,
    },
    services::SaveLearningService,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// 位于 `CARGO_TARGET_TMPDIR` 下的独立临时目录。
///
/// 刻意不放在 `%TEMP%`（`AppData\Local\Temp`）：`save_candidate::should_ignore_event_path`
/// 会把 `\appdata\local\temp\` 整棵路径树当作系统临时噪音过滤，存档学习测试必须跑在
/// 非系统 Temp 路径下才能真实验证候选识别与噪音过滤规则。
struct TargetTmpDir {
    path: PathBuf,
}

impl TargetTmpDir {
    fn new(label: &str) -> Self {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let unique = format!(
            "learning-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let path = base.join(unique);
        fs::create_dir_all(&path).expect("create target tmp dir");
        Self { path }
    }

    fn join(&self, relative: &str) -> PathBuf {
        self.path.join(relative)
    }
}

impl Drop for TargetTmpDir {
    fn drop(&mut self) {
        for attempt in 0..15 {
            match fs::remove_dir_all(&self.path) {
                Ok(()) => return,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) if attempt + 1 < 15 => {
                    std::thread::sleep(Duration::from_millis(30));
                }
                Err(_) => return,
            }
        }
    }
}

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

fn build_game(name: &str, game_dir: &Path, args: Vec<String>) -> Game {
    let mut game = Game::new_pending(
        name,
        game_dir.to_string_lossy().into_owned(),
        "fake-game.exe",
    );
    game.lifecycle = GameLifecycle::Active;
    game.health = GameHealth::Ready;
    game.launch.arguments = args;
    game
}

#[test]
fn preview_infers_managed_save_draft_without_launching_game() {
    let dir = TargetTmpDir::new("preview");
    let game_dir = dir.join("my-rpg");
    install_fake_game_exe(&game_dir, "fake-game.exe");
    write_file(&game_dir.join("saves/slot1.sav"), b"save-slot-1");
    write_file(&game_dir.join("saves/autosave.dat"), b"autosave-data");
    write_file(&game_dir.join("logs/runtime.log"), b"log noise");
    write_file(&game_dir.join("cache/shader.tmp"), b"temp cache noise");

    let game = build_game("My RPG", &game_dir, Vec::new());
    let result = SaveLearningService::preview(&game).expect("preview");

    assert!(
        !result.scope_drafts.is_empty(),
        "preview should infer at least one managed save scope draft"
    );
    assert!(
        result
            .scope_drafts
            .iter()
            .all(|d| d.evidence_level == SaveCandidateEvidenceLevel::Review),
        "preview drafts without runtime writes must be Review level"
    );

    let saves_draft = result
        .scope_drafts
        .iter()
        .find(|d| {
            d.scope.root_type == SaveRootType::ManagedGame
                && d.scope.root_path.to_ascii_lowercase().ends_with("saves")
        })
        .expect("should find managed saves draft");

    let all_files: Vec<String> = saves_draft
        .scope
        .confirmed_files
        .iter()
        .chain(saves_draft.proposed_files.iter())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    assert!(
        all_files.iter().any(|f| f.contains("slot1.sav")),
        "expected slot1.sav in draft files, got: {all_files:?}"
    );
    assert!(
        result
            .scope_drafts
            .iter()
            .all(|d| !d.scope.root_path.to_ascii_lowercase().contains("logs")
                && !d.scope.root_path.to_ascii_lowercase().contains("cache")),
        "noise directories logs/cache must not become save scope drafts"
    );
}

#[test]
fn learning_session_captures_real_save_writes_and_filters_noise_and_ime() {
    let dir = TargetTmpDir::new("capture-filter");
    let game_dir = dir.join("action-rpg");
    install_fake_game_exe(&game_dir, "fake-game.exe");
    let _guard = ProcessCleanupGuard::new(game_dir.clone());

    let script = concat!(
        "mkdir saves 2>NUL & ",
        "mkdir logs 2>NUL & ",
        "mkdir cache 2>NUL & ",
        "mkdir WeType 2>NUL & ",
        "echo progress-v1> saves\\slot1.sav & ",
        "echo profile-v1> saves\\profile.dat & ",
        "echo noisy-log> logs\\debug.log & ",
        "echo shader-tmp> cache\\shader.tmp & ",
        "echo xlog-noise> WeType\\mm_tip_20261207.xlog & ",
        "echo ime-state> WeType\\user_dict.state"
    );
    let game = build_game("Action RPG", &game_dir, cmd_args_script(script));
    let canonical_root = game_dir.canonicalize().expect("canonicalize game dir");
    let roots = vec![ScanRoot {
        root_type: SaveRootType::ManagedGame,
        physical_path: canonical_root,
    }];

    let session = SaveLearningService::start_with_roots_without_etw(
        &game,
        roots,
        false,
        |_, _| {},
        || false,
    )
    .expect("start learning without etw");

    wait_until_directory_idle(&game_dir, Duration::from_secs(10));
    SaveLearningService::ensure_session_game_exited(&session, &game_dir)
        .expect("game should have exited");

    let result = SaveLearningService::finish_session(&session, &game, |_, _| {}, || false)
        .expect("finish learning session");

    assert_eq!(result.event_capture_mode, "snapshot");
    let lower_changed: Vec<String> = result
        .changed_files
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    assert!(
        lower_changed.iter().any(|p| p.ends_with("slot1.sav")),
        "expected slot1.sav in changed_files, got: {lower_changed:?}"
    );
    assert!(
        lower_changed.iter().any(|p| p.ends_with("profile.dat")),
        "expected profile.dat in changed_files, got: {lower_changed:?}"
    );
    for forbidden in [".log", ".tmp", ".xlog", "wetype"] {
        assert!(
            lower_changed.iter().all(|p| !p.contains(forbidden)),
            "noise matching '{forbidden}' must be filtered out, got: {lower_changed:?}"
        );
    }

    assert!(
        result.scope_drafts.iter().any(|d| {
            d.scope.root_type == SaveRootType::ManagedGame
                && d.scope.root_path.to_ascii_lowercase().ends_with("saves")
                && d.scope
                    .confirmed_files
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case("slot1.sav"))
        }),
        "expected confirmed saves scope draft with slot1.sav, got: {:?}",
        result.scope_drafts
    );
    assert!(
        result
            .scope_drafts
            .iter()
            .all(|d| !d.scope.root_path.to_ascii_lowercase().contains("wetype")),
        "WeType IME directory must never appear in scope_drafts"
    );
}

#[test]
fn ensure_session_game_exited_blocks_finish_while_process_is_still_running() {
    let dir = TargetTmpDir::new("exit-guard");
    let game_dir = dir.join("long-running-game");
    install_fake_game_exe(&game_dir, "fake-game.exe");
    let _guard = ProcessCleanupGuard::new(game_dir.clone());

    let game = build_game("Long Running", &game_dir, cmd_args_wait_seconds(1));
    let canonical_root = game_dir.canonicalize().expect("canonicalize game dir");
    let roots = vec![ScanRoot {
        root_type: SaveRootType::ManagedGame,
        physical_path: canonical_root,
    }];

    let session = SaveLearningService::start_with_roots_without_etw(
        &game,
        roots,
        false,
        |_, _| {},
        || false,
    )
    .expect("start learning session");

    // While the fake game (or its child ping.exe) is still alive, ensure_session_game_exited MUST block.
    let blocked = SaveLearningService::ensure_session_game_exited(&session, &game_dir);
    assert!(
        blocked.is_err(),
        "ensure_session_game_exited must error while fake-game.exe is running"
    );

    // Wait for both fake-game.exe and its child process to exit naturally, then verify guard passes.
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    loop {
        if SaveLearningService::ensure_session_game_exited(&session, &game_dir).is_ok() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for fake-game.exe process tree to exit"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    SaveLearningService::stop_session_tracker(&session);
}

#[test]
fn candidate_verification_only_observes_selected_scopes_and_confirms_writes() {
    let dir = TargetTmpDir::new("candidate-verify");
    let game_dir = dir.join("verify-game");
    let selected_dir = game_dir.join("saves");
    let unselected_dir = game_dir.join("other_saves");
    fs::create_dir_all(&selected_dir).unwrap();
    fs::create_dir_all(&unselected_dir).unwrap();
    install_fake_game_exe(&game_dir, "fake-game.exe");
    let _guard = ProcessCleanupGuard::new(game_dir.clone());

    let script = concat!(
        "echo verified-slot> saves\\slot2.sav & ",
        "echo outside-selected> other_saves\\ignored.sav"
    );
    let game = build_game("Verify Game", &game_dir, cmd_args_script(script));

    let mut selected_scope = SaveScope::new_manual(selected_dir.to_string_lossy().into_owned());
    selected_scope.root_type = SaveRootType::ManagedGame;

    let session = SaveLearningService::start_candidate_verification_without_etw(
        &game,
        &[selected_scope],
        |_, _| {},
        || false,
    )
    .expect("start candidate verification");

    wait_until_directory_idle(&game_dir, Duration::from_secs(10));
    SaveLearningService::ensure_session_game_exited(&session, &game_dir)
        .expect("game exited");

    let result = SaveLearningService::finish_session(&session, &game, |_, _| {}, || false)
        .expect("finish candidate verification");

    let lower_changed: Vec<String> = result
        .changed_files
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    assert!(
        lower_changed.iter().any(|p| p.ends_with("slot2.sav")),
        "selected candidate scope write slot2.sav should be detected, got: {lower_changed:?}"
    );
    assert!(
        lower_changed.iter().all(|p| !p.contains("ignored.sav")),
        "unselected directory write ignored.sav must not be scanned during candidate verification, got: {lower_changed:?}"
    );
}

#[test]
fn learning_filters_txt_logs_zero_byte_files_and_proposes_explicit_root_siblings() {
    let dir = TargetTmpDir::new("recognition-optimizations");
    let game_dir = dir.join("tyrano-rpg");
    install_fake_game_exe(&game_dir, "fake-game.exe");
    write_file(&game_dir.join("tyrano_quick.sav"), b"existing-quick-save");
    write_file(&game_dir.join("icudtl.dat"), b"runtime-asset");
    let _guard = ProcessCleanupGuard::new(game_dir.clone());

    let script = concat!(
        "mkdir GameSave 2>NUL & ",
        "mkdir Analytics 2>NUL & ",
        "echo main-save> tyrano_data.sav & ",
        "echo slot-1> GameSave\\1.s & ",
        "type nul > GameSave\\empty.sav & ",
        "echo log-line> GameSave\\GameLog_2026-12-06_19-51-14.txt & ",
        "echo telemetry> Analytics\\events.dat"
    );
    let game = build_game("Tyrano RPG", &game_dir, cmd_args_script(script));
    let canonical_root = game_dir.canonicalize().expect("canonicalize game dir");
    let roots = vec![ScanRoot {
        root_type: SaveRootType::ManagedGame,
        physical_path: canonical_root,
    }];

    let session = SaveLearningService::start_with_roots_without_etw(
        &game,
        roots,
        false,
        |_, _| {},
        || false,
    )
    .expect("start learning without etw");

    wait_until_directory_idle(&game_dir, Duration::from_secs(10));
    SaveLearningService::ensure_session_game_exited(&session, &game_dir)
        .expect("game should have exited");

    let result = SaveLearningService::finish_session(&session, &game, |_, _| {}, || false)
        .expect("finish learning session");

    let game_save_draft = result
        .scope_drafts
        .iter()
        .find(|d| d.scope.root_path.to_ascii_lowercase().ends_with("gamesave"))
        .expect("expected dedicated GameSave draft");
    assert_eq!(game_save_draft.scope.unknown_file_policy, UnknownFilePolicy::Protect);
    assert_eq!(game_save_draft.scope.confirmed_files, vec!["1.s".to_string()]);
    assert!(game_save_draft.scope.exclude_directories.iter().any(|d| d == "analytics"));

    let mixed_root_draft = result
        .scope_drafts
        .iter()
        .find(|d| d.scope.root_path.to_ascii_lowercase().ends_with("tyrano-rpg"))
        .expect("expected mixed game root draft");
    assert_eq!(mixed_root_draft.scope.unknown_file_policy, UnknownFilePolicy::Ignore);
    assert_eq!(mixed_root_draft.scope.confirmed_files, vec!["tyrano_data.sav".to_string()]);
    assert_eq!(mixed_root_draft.proposed_files, vec!["tyrano_quick.sav".to_string()]);

    for draft in &result.scope_drafts {
        for file in draft.scope.confirmed_files.iter().chain(draft.proposed_files.iter()) {
            let lower = file.to_ascii_lowercase();
            assert!(!lower.contains("gamelog_"), "txt log must be filtered: {file}");
            assert!(!lower.contains("empty.sav"), "0-byte file must be filtered: {file}");
            assert!(!lower.contains("icudtl.dat"), "non-save asset must not be proposed: {file}");
        }
        assert!(
            !draft.scope.root_path.to_ascii_lowercase().contains("analytics"),
            "Analytics dir must never become a save scope draft"
        );
    }
}

#[test]
fn preview_uses_unreal_engine_fingerprint_for_deep_portable_save_games() {
    let dir = TargetTmpDir::new("engine-fp-unreal-preview");
    let game_dir = dir.join("stellar-odyssey");
    install_fake_game_exe(&game_dir, "fake-game.exe");
    fs::create_dir_all(game_dir.join("Engine").join("Binaries")).unwrap();
    fs::create_dir_all(game_dir.join("ProjectNebula").join("Content").join("Paks")).unwrap();
    // 放在第 5 层（ManagedGame 默认 max_depth=4 扫不到），验证引擎指纹补充的扫描根能精准命中
    write_file(
        &game_dir.join("ProjectNebula/Saved/SaveGames/Slot01/save.sav"),
        b"deep-ue-save",
    );
    write_file(
        &game_dir.join("ProjectNebula/Saved/Config/WindowsNoEditor/GameUserSettings.ini"),
        b"[ScalabilityGroups]",
    );
    write_file(
        &game_dir.join("ProjectNebula/Saved/Logs/ProjectNebula.log"),
        b"ue-log",
    );

    let game = build_game("Stellar Odyssey", &game_dir, Vec::new());
    let result = SaveLearningService::preview(&game).expect("preview with unreal fingerprint");

    let save_games_draft = result
        .scope_drafts
        .iter()
        .find(|d| d.scope.root_path.to_ascii_lowercase().ends_with("savegames"))
        .expect("Unreal fingerprint should locate deep portable SaveGames scope");
    assert_eq!(save_games_draft.evidence_level, SaveCandidateEvidenceLevel::Review);
    assert_eq!(
        save_games_draft.scope.unknown_file_policy,
        UnknownFilePolicy::Protect
    );
    assert!(
        save_games_draft
            .scope
            .confirmed_files
            .iter()
            .any(|f| f.eq_ignore_ascii_case("Slot01/save.sav")),
        "expected deep Slot01/save.sav in confirmed_files, got: {:?}",
        save_games_draft.scope.confirmed_files
    );
    assert!(
        result.notes.iter().any(|n| n.contains("Unreal")),
        "expected Unreal engine fingerprint note, got: {:?}",
        result.notes
    );
    for draft in &result.scope_drafts {
        for file in &draft.scope.confirmed_files {
            assert!(!file.to_ascii_lowercase().contains("gameusersettings.ini"));
            assert!(!file.to_ascii_lowercase().ends_with(".log"));
        }
    }
}

#[test]
fn preview_uses_goldberg_portable_local_save_and_kirikiri_cf_exepath() {
    let dir = TargetTmpDir::new("engine-fp-goldberg-kirikiri");

    // 1. Goldberg local_save.txt 指向深层便携目录
    let gse_game_dir = dir.join("gse-portable");
    install_fake_game_exe(&gse_game_dir, "fake-game.exe");
    write_file(&gse_game_dir.join("steam_settings/steam_appid.txt"), b"2050650\n");
    write_file(&gse_game_dir.join("steam_settings/local_save.txt"), b"custom_emu/sub/saves\n");
    write_file(
        &gse_game_dir.join("custom_emu/sub/saves/remote/slot01.sav"),
        b"gse-portable-save",
    );
    let gse_game = build_game("Goldberg Portable", &gse_game_dir, Vec::new());
    let gse_result = SaveLearningService::preview(&gse_game).expect("preview goldberg");
    assert!(
        gse_result.scope_drafts.iter().any(|d| {
            d.scope.unknown_file_policy == UnknownFilePolicy::Protect
                && d.scope
                    .confirmed_files
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case("slot01.sav"))
        }),
        "Goldberg local_save.txt should locate deep portable saves: {:?}",
        gse_result.scope_drafts
    );
    assert!(
        gse_result.notes.iter().any(|n| n.contains("Steam 模拟器")),
        "expected Steam emulator note, got: {:?}",
        gse_result.notes
    );

    // 2. KiriKiri .cf $(exepath) 指向自定义子目录
    let krkr_dir = dir.join("krkr-portable");
    install_fake_game_exe(&krkr_dir, "fake-game.exe");
    write_file(&krkr_dir.join("data.xp3"), b"xp3");
    write_file(
        &krkr_dir.join("fake-game.cf"),
        b"datapath=$(exepath)\\nested\\deep\\custom_slots\\savedata\r\n",
    );
    write_file(
        &krkr_dir.join("nested/deep/custom_slots/savedata/data00.ksd"),
        b"krkr-save",
    );
    let krkr_game = build_game("KiriKiri Portable", &krkr_dir, Vec::new());
    let krkr_result = SaveLearningService::preview(&krkr_game).expect("preview kirikiri");
    assert!(
        krkr_result.scope_drafts.iter().any(|d| {
            d.scope.root_path.to_ascii_lowercase().ends_with("savedata")
                && d.scope.unknown_file_policy == UnknownFilePolicy::Protect
                && d.scope
                    .confirmed_files
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case("data00.ksd"))
        }),
        "KiriKiri .cf should locate deep portable savedata: {:?}",
        krkr_result.scope_drafts
    );
    assert!(
        krkr_result.notes.iter().any(|n| n.contains("KiriKiri")),
        "expected KiriKiri note, got: {:?}",
        krkr_result.notes
    );
}
