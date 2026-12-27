use gamesaver_app_lib::commands::{
    apply_body_update_inner, package_game_with_label_inner, preview_body_update_inner,
    register_games_inner, resolve_existing_install_dir_inner, uninstall_managed_body_inner,
    BodyUpdateApplyRequest, BodyUpdateMode, RegisterGameInput,
};
use gamesaver_app_lib::state::{DesktopAppState, StoredRemoteConfig};
use gamesaver_rule_engine::{
    FileScopePolicy, FileScopeRule, PlatformSource, RuleSource, SaveRuleDocument, ScopeRule,
    DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILE_COUNT, RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{CommitSnapshotRequest, SnapshotKind, SyncRemoteRecord};
use gamesaver_sync_engine::OpenDalDriverConfig;
use std::fs;
use tempfile::TempDir;

fn make_rpgm_rule(game_id: &str) -> SaveRuleDocument {
    SaveRuleDocument {
        schema_version: RULE_SCHEMA_VERSION,
        game_id: game_id.to_string(),
        source: RuleSource::UserManual,
        confidence: 100,
        steam_id_format: None,
        scopes: vec![ScopeRule::File(FileScopeRule {
            id: "rpgm-save".to_string(),
            root: "<gameRoot>/www/save".to_string(),
            policy: FileScopePolicy::WholeSubtree,
            include: Vec::new(),
            exclude: Vec::new(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_file_count: DEFAULT_MAX_FILE_COUNT,
        })],
        notes: vec!["custom-manual-rule".to_string()],
    }
}

fn setup_state_with_managed_rpgm() -> (TempDir, DesktopAppState, String) {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("appdata")).unwrap();
    let managed_root = tmp.path().join("ManagedLib");
    fs::create_dir_all(&managed_root).unwrap();
    {
        let mut s = state.settings.lock().unwrap();
        s.managed_library_root = Some(managed_root.to_string_lossy().into_owned());
    }

    let src_v1 = tmp.path().join("Downloads/MyGame_v1");
    fs::create_dir_all(src_v1.join("www/save")).unwrap();
    fs::create_dir_all(src_v1.join("www/data")).unwrap();
    fs::write(src_v1.join("Game.exe"), b"MZ-V1-EXE").unwrap();
    fs::write(src_v1.join("version.txt"), b"1.0").unwrap();
    fs::write(src_v1.join("www/data/Map001.json"), b"{\"v\":1}").unwrap();
    fs::write(src_v1.join("www/save/file1.rpgsave"), b"PLAYER_SAVE_V1").unwrap();

    let gid = "mygame-rpgm-1".to_string();
    register_games_inner(
        &state,
        vec![RegisterGameInput {
            game_id: gid.clone(),
            display_name: "测试物语 v1.0".to_string(),
            install_root: src_v1.to_string_lossy().into_owned(),
            executable_rel: "Game.exe".to_string(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
            initial_rule: Some(make_rpgm_rule(&gid)),
            import_to_managed_library: true,
        }],
    )
    .unwrap();

    // 模拟游玩后产生了尚未提交的脏存档进度
    let managed_dir = managed_root.join(&gid);
    fs::write(
        managed_dir.join("www/save/file1.rpgsave"),
        b"PLAYER_PROGRESS_DIRTY_BEFORE_UPDATE",
    )
    .unwrap();

    (tmp, state, gid)
}

#[tokio::test]
async fn full_replace_unwraps_nested_dir_strips_author_saves_restores_player_saves_and_keeps_source() {
    let (tmp, state, gid) = setup_state_with_managed_rpgm();
    let managed_dir = tmp.path().join("ManagedLib").join(&gid);

    // 新版文件夹带外层单层套娃，且资源站打包者夹带了测试存档
    let src_v2_outer = tmp.path().join("Downloads/MyGame_v1.2_Archive");
    let src_v2_inner = src_v2_outer.join("MyGame_v1.2");
    fs::create_dir_all(src_v2_inner.join("www/save")).unwrap();
    fs::create_dir_all(src_v2_inner.join("www/data")).unwrap();
    fs::write(src_v2_inner.join("Game.exe"), b"MZ-V2-EXE").unwrap();
    fs::write(src_v2_inner.join("version.txt"), b"1.2").unwrap();
    fs::write(src_v2_inner.join("www/data/Map001.json"), b"{\"v\":2}").unwrap();
    fs::write(src_v2_inner.join("www/save/file1.rpgsave"), b"AUTHOR_FAKE_SAVE").unwrap();
    fs::write(src_v2_inner.join("www/save/slot99.rpgsave"), b"AUTHOR_CG_SAVE").unwrap();

    let preview = preview_body_update_inner(
        &state,
        &gid,
        &src_v2_outer.to_string_lossy(),
        None,
    )
    .unwrap();
    assert!(preview.can_apply);
    assert!(preview.unwrapped_nested_dir);
    assert_eq!(preview.recommended_mode, BodyUpdateMode::FullReplace);
    assert_eq!(preview.skipped_save_files, 2);
    assert!(preview.identity_warning.is_none());

    let report = apply_body_update_inner(
        None,
        &state,
        &gid,
        BodyUpdateApplyRequest {
            source_path: src_v2_outer.to_string_lossy().into_owned(),
            mode: BodyUpdateMode::FullReplace,
            executable_rel_override: None,
            new_display_name: Some("测试物语 v1.2".to_string()),
            confirm_identity_mismatch: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(report.mode, BodyUpdateMode::FullReplace);
    assert_eq!(report.display_name, "测试物语 v1.2");
    assert_eq!(report.skipped_save_files, 2);
    assert!(report.safety_snapshot_id.is_some());
    assert!(report.saves_restored);

    // 1. 新版本体已原子切入
    assert_eq!(fs::read(managed_dir.join("version.txt")).unwrap(), b"1.2");
    assert_eq!(fs::read(managed_dir.join("Game.exe")).unwrap(), b"MZ-V2-EXE");
    // 2. 玩家更新前未提交的脏进度已完整回填，打包者自带假存档被彻底拦截
    assert_eq!(
        fs::read(managed_dir.join("www/save/file1.rpgsave")).unwrap(),
        b"PLAYER_PROGRESS_DIRTY_BEFORE_UPDATE"
    );
    assert!(!managed_dir.join("www/save/slot99.rpgsave").exists());
    // 3. 用户下载的原始文件夹完整保留不动
    assert_eq!(
        fs::read(src_v2_inner.join("www/save/slot99.rpgsave")).unwrap(),
        b"AUTHOR_CG_SAVE"
    );
    assert_eq!(fs::read(src_v2_inner.join("version.txt")).unwrap(), b"1.2");
    // 4. 用户原有的手工自定义规则完整保留不被覆盖
    let active_rule = state.vault.get_active_rule(&gid).unwrap();
    assert_eq!(active_rule.source, RuleSource::UserManual);
    assert!(active_rule.notes.iter().any(|n| n == "custom-manual-rule"));
}

#[tokio::test]
async fn overlay_patch_updates_only_changed_files_skips_protected_saves_and_guards_exe_changes() {
    let (tmp, state, gid) = setup_state_with_managed_rpgm();
    let managed_dir = tmp.path().join("ManagedLib").join(&gid);

    // 1. 增量补丁包（无主 .exe，仅含 www/data 改动与误夹带的存档文件）
    let patch_dir = tmp.path().join("Downloads/CN_Patch");
    fs::create_dir_all(patch_dir.join("www/data")).unwrap();
    fs::create_dir_all(patch_dir.join("www/save")).unwrap();
    fs::write(patch_dir.join("www/data/Map001.json"), b"{\"v\":\"1.0-cn\"}").unwrap();
    fs::write(patch_dir.join("www/data/PatchNotes.txt"), b"cn-translation").unwrap();
    fs::write(patch_dir.join("www/save/file1.rpgsave"), b"PATCH_CLOBBER_BAD").unwrap();

    let preview = preview_body_update_inner(&state, &gid, &patch_dir.to_string_lossy(), None)
        .unwrap();
    assert!(preview.can_apply);
    assert_eq!(preview.recommended_mode, BodyUpdateMode::OverlayPatch);
    assert_eq!(preview.overwrite_file_count, 1);
    assert_eq!(preview.added_file_count, 1);
    assert_eq!(preview.skipped_save_files, 1);

    let report = apply_body_update_inner(
        None,
        &state,
        &gid,
        BodyUpdateApplyRequest {
            source_path: patch_dir.to_string_lossy().into_owned(),
            mode: BodyUpdateMode::OverlayPatch,
            executable_rel_override: None,
            new_display_name: None,
            confirm_identity_mismatch: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(report.overwritten_files, 1);
    assert_eq!(report.added_files, 1);
    assert_eq!(report.skipped_save_files, 1);
    assert_eq!(
        fs::read(managed_dir.join("www/data/Map001.json")).unwrap(),
        b"{\"v\":\"1.0-cn\"}"
    );
    assert_eq!(
        fs::read(managed_dir.join("www/data/PatchNotes.txt")).unwrap(),
        b"cn-translation"
    );
    // 主程序与玩家存档均完好无损
    assert_eq!(fs::read(managed_dir.join("Game.exe")).unwrap(), b"MZ-V1-EXE");
    assert_eq!(
        fs::read(managed_dir.join("www/save/file1.rpgsave")).unwrap(),
        b"PLAYER_PROGRESS_DIRTY_BEFORE_UPDATE"
    );

    // 2. 启动程序改名触发跨游戏/启动器变更告警：未勾选确认必须被拦截，确认后成功更新 executable_rel
    let renamed_exe_dir = tmp.path().join("Downloads/RenamedExeV2");
    fs::create_dir_all(&renamed_exe_dir).unwrap();
    fs::write(renamed_exe_dir.join("MyGameDX.exe"), b"MZ-V2-RENAMED").unwrap();

    let warn_preview = preview_body_update_inner(
        &state,
        &gid,
        &renamed_exe_dir.to_string_lossy(),
        Some(BodyUpdateMode::FullReplace),
    )
    .unwrap();
    assert!(warn_preview.identity_warning.is_some());
    assert!(warn_preview.executable_changed);

    let rejected = apply_body_update_inner(
        None,
        &state,
        &gid,
        BodyUpdateApplyRequest {
            source_path: renamed_exe_dir.to_string_lossy().into_owned(),
            mode: BodyUpdateMode::FullReplace,
            executable_rel_override: None,
            new_display_name: None,
            confirm_identity_mismatch: false,
        },
    )
    .await;
    assert!(rejected.is_err());

    let accepted = apply_body_update_inner(
        None,
        &state,
        &gid,
        BodyUpdateApplyRequest {
            source_path: renamed_exe_dir.to_string_lossy().into_owned(),
            mode: BodyUpdateMode::FullReplace,
            executable_rel_override: None,
            new_display_name: None,
            confirm_identity_mismatch: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(accepted.executable_rel, "MyGameDX.exe");
    assert_eq!(
        state.vault.get_game(&gid).unwrap().executable_rel.to_string_lossy(),
        "MyGameDX.exe"
    );
}

#[tokio::test]
async fn uninstalled_managed_game_updates_directly_and_cloud_upload_preserves_version_label() {
    let (tmp, state, gid) = setup_state_with_managed_rpgm();
    let managed_dir = tmp.path().join("ManagedLib").join(&gid);

    // 先手动提交快照再卸载本地本体，模拟云端归档状态
    state
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: gid.clone(),
            kind: SnapshotKind::Manual,
            device_id: "dev-a".to_string(),
            note: Some("pre-uninstall".to_string()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();
    uninstall_managed_body_inner(&state, &gid).unwrap();
    assert!(!managed_dir.exists());

    // 卸载状态下选增量补丁会被拦截
    let src_v2 = tmp.path().join("Downloads/FreshV2");
    fs::create_dir_all(&src_v2).unwrap();
    fs::write(src_v2.join("Game.exe"), b"MZ-FRESH-V2").unwrap();
    let patch_preview = preview_body_update_inner(
        &state,
        &gid,
        &src_v2.to_string_lossy(),
        Some(BodyUpdateMode::OverlayPatch),
    )
    .unwrap();
    assert!(!patch_preview.can_apply);

    // 用完整新版直接装回托管库并自动还原卸载前存档
    let rep = apply_body_update_inner(
        None,
        &state,
        &gid,
        BodyUpdateApplyRequest {
            source_path: src_v2.to_string_lossy().into_owned(),
            mode: BodyUpdateMode::FullReplace,
            executable_rel_override: None,
            new_display_name: None,
            confirm_identity_mismatch: false,
        },
    )
    .await
    .unwrap();
    assert!(rep.saves_restored);
    assert_eq!(
        fs::read(managed_dir.join("www/save/file1.rpgsave")).unwrap(),
        b"PLAYER_PROGRESS_DIRTY_BEFORE_UPDATE"
    );

    // 验证云端纯净本体上传支持持久化 version_label
    let remote_root = tmp.path().join("RemoteFS");
    fs::create_dir_all(&remote_root).unwrap();
    let sealed = state
        .seal_remote_config(&StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
            root: remote_root.to_string_lossy().into_owned(),
        }))
        .unwrap();
    state
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "remote-label-test".to_string(),
            name: "Local Cloud".to_string(),
            driver: "fs".to_string(),
            config_encrypted: sealed,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();

    let manifest = package_game_with_label_inner(
        &state,
        "remote-label-test",
        &gid,
        Some("v2.0 含中文补丁".to_string()),
    )
    .await
    .unwrap();
    assert_eq!(manifest.version_label.as_deref(), Some("v2.0 含中文补丁"));

    // 验证 Steam 官方平台游戏被安全拦截，禁止本地本体覆盖
    let steam_dir = tmp.path().join("SteamLib/HollowKnight");
    fs::create_dir_all(&steam_dir).unwrap();
    fs::write(steam_dir.join("hollow_knight.exe"), b"MZ").unwrap();
    register_games_inner(
        &state,
        vec![RegisterGameInput {
            game_id: "steam-367520".to_string(),
            display_name: "Hollow Knight".to_string(),
            install_root: steam_dir.to_string_lossy().into_owned(),
            executable_rel: "hollow_knight.exe".to_string(),
            platform_source: PlatformSource::Steam,
            platform_app_id: Some("367520".to_string()),
            initial_rule: None,
            import_to_managed_library: false,
        }],
    )
    .unwrap();
    let steam_err =
        preview_body_update_inner(&state, "steam-367520", &src_v2.to_string_lossy(), None);
    assert!(steam_err.is_err());
}

#[test]
fn detects_small_patch_with_exe_warns_on_zero_overwrite_and_validates_open_install_dir() {
    let (tmp, state, gid) = setup_state_with_managed_rpgm();
    let managed_dir = tmp.path().join("ManagedLib").join(&gid);

    // 充实旧版文件数（共 9 个非存档本体文件）
    for i in 1..=6 {
        fs::write(managed_dir.join(format!("www/data/Asset{i}.json")), b"old-asset").unwrap();
    }

    // 1. 打开游戏目录预检：存在时返回托管路径
    let resolved_dir = resolve_existing_install_dir_inner(&state, &gid).unwrap();
    assert_eq!(resolved_dir, managed_dir);

    // 2. 带主 .exe 的小体积补丁（仅 2 个文件 vs 旧版 9 个文件）应自动推荐 OverlayPatch，切完整替换必须亮告警
    let exe_patch = tmp.path().join("Downloads/HotfixWithExe");
    fs::create_dir_all(exe_patch.join("www/data")).unwrap();
    fs::write(exe_patch.join("Game.exe"), b"MZ-HOTFIX-EXE").unwrap();
    fs::write(exe_patch.join("www/data/Map001.json"), b"{\"v\":\"1.0.1\"}").unwrap();

    let patch_rec = preview_body_update_inner(&state, &gid, &exe_patch.to_string_lossy(), None).unwrap();
    assert_eq!(patch_rec.recommended_mode, BodyUpdateMode::OverlayPatch);
    assert_eq!(patch_rec.overwrite_file_count, 2);
    assert!(patch_rec.patch_alignment_warning.is_none());

    let forced_full = preview_body_update_inner(
        &state,
        &gid,
        &exe_patch.to_string_lossy(),
        Some(BodyUpdateMode::FullReplace),
    )
    .unwrap();
    assert!(
        forced_full
            .identity_warning
            .as_deref()
            .unwrap_or("")
            .contains("增量补丁包"),
        "forcing full_replace on a tiny exe-bearing patch must warn: {:?}",
        forced_full.identity_warning
    );

    // 3. 目录层级没对齐的散装补丁（覆盖 0 个旧文件）应给出补丁层级错位提醒
    let misaligned_patch = tmp.path().join("Downloads/LooseFilesPatch");
    fs::create_dir_all(&misaligned_patch).unwrap();
    fs::write(misaligned_patch.join("Map001.json"), b"{\"loose\":true}").unwrap();

    let align_preview =
        preview_body_update_inner(&state, &gid, &misaligned_patch.to_string_lossy(), None).unwrap();
    assert_eq!(align_preview.recommended_mode, BodyUpdateMode::OverlayPatch);
    assert_eq!(align_preview.overwrite_file_count, 0);
    assert_eq!(align_preview.added_file_count, 1);
    assert!(align_preview.patch_alignment_warning.is_some());

    // 4. 卸载后打开游戏目录应返回明确校验错误
    uninstall_managed_body_inner(&state, &gid).unwrap();
    assert!(resolve_existing_install_dir_inner(&state, &gid).is_err());
}
