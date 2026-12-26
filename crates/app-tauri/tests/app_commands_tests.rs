use gamesaver_app_lib::commands::{
    bind_remote_game_inner, get_cover_inner, probe_paths_inner, probe_single_path,
    save_manual_rule_inner, set_cover_file_inner,
};
use gamesaver_app_lib::state::{DesktopAppState, StoredRemoteConfig};
use gamesaver_rule_engine::{
    FileScopePolicy, FileScopeRule, PlatformSource, RegistryScopeRule, RuleSource, ScopeRule,
};
use gamesaver_save_vault::{
    CommitSnapshotRequest, RegisterGameRequest, SnapshotKind, SyncRemoteRecord,
};
use gamesaver_sync_engine::{BaiduAdapterConfig, OpenDalDriverConfig, SyncCoordinator};
use std::fs;
use tempfile::TempDir;

#[test]
fn probe_paths_detects_steam_acf_unreal_binaries_deduplicates_and_rejects_non_exe() {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();

    // 1. 构造真实 Steam 目录结构 + appmanifest_*.acf + Unity 特征目录
    let steamapps = tmp.path().join("Steam/steamapps");
    let unity_game = steamapps.join("common/Probably Stolen");
    fs::create_dir_all(unity_game.join("Probably Stolen_Data")).unwrap();
    let unity_exe = unity_game.join("Probably Stolen.exe");
    fs::write(&unity_exe, b"MZ").unwrap();
    fs::write(unity_game.join("UnityPlayer.dll"), b"MZ").unwrap();
    fs::write(
        steamapps.join("appmanifest_3123450.acf"),
        "\"AppState\"\n{\n\t\"appid\"\t\t\"3123450\"\n\t\"name\"\t\t\"Probably Stolen\"\n\t\"installdir\"\t\t\"Probably Stolen\"\n}\n",
    )
    .unwrap();

    // 2. 构造 Unreal 嵌套目录 <GameRoot>/Binaries/Win64/Game-Win64-Shipping.exe
    let unreal_root = tmp.path().join("Games/MyUnrealAction");
    let unreal_bin = unreal_root.join("Binaries/Win64");
    fs::create_dir_all(&unreal_bin).unwrap();
    let unreal_exe = unreal_bin.join("MyUnrealAction-Win64-Shipping.exe");
    fs::write(&unreal_exe, b"MZ").unwrap();

    // 3. 混拖重复项（同一游戏的 .exe + 游戏根目录）与 Unreal .exe，校验去重、Steam 关联与根目录回溯
    let previews = probe_paths_inner(
        &state,
        &[
            unity_exe.to_string_lossy().into_owned(),
            unity_game.to_string_lossy().into_owned(),
            unreal_exe.to_string_lossy().into_owned(),
        ],
    )
    .unwrap();

    assert_eq!(previews.len(), 2, "同一游戏 .exe 与目录混拖必须去重");

    let steam_item = previews
        .iter()
        .find(|p| p.display_name == "Probably Stolen")
        .expect("应识别出 Steam 游戏 Probably Stolen");
    assert_eq!(steam_item.platform_source, PlatformSource::Steam);
    assert_eq!(steam_item.platform_app_id.as_deref(), Some("3123450"));
    assert_eq!(steam_item.executable_rel, "Probably Stolen.exe");

    let unreal_item = previews
        .iter()
        .find(|p| p.display_name == "MyUnrealAction")
        .expect("Unreal 嵌套 exe 应自动回溯到游戏根目录");
    assert_eq!(
        unreal_item.executable_rel,
        "Binaries/Win64/MyUnrealAction-Win64-Shipping.exe"
    );

    // 4. 拖入非 .exe 文本文件应返回清晰的校验错误
    let bad_file = tmp.path().join("readme.txt");
    fs::write(&bad_file, b"hello").unwrap();
    let err = probe_single_path(&state, &bad_file).unwrap_err();
    assert_eq!(err.code, "VALIDATION_ERROR");
}

#[test]
fn desktop_state_seals_baidu_oauth_config_via_dpapi_and_deletes_remote_cleanly() {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();

    let cfg = StoredRemoteConfig::Baidu(BaiduAdapterConfig {
        access_token: "tok-live".into(),
        remote_root: "/apps/GameSaver/v2".into(),
        app_key: Some("ak-test".into()),
        secret_key: Some("sk-test".into()),
        refresh_token: Some("rt-test".into()),
        expires_at_unix: Some(1_800_000_000),
        ..BaiduAdapterConfig::default()
    });
    let sealed = state.seal_remote_config(&cfg).unwrap();
    let unsealed = state.unseal_remote_config(&sealed).unwrap();
    match unsealed {
        StoredRemoteConfig::Baidu(b) => {
            assert_eq!(b.access_token, "tok-live");
            assert_eq!(b.app_key.as_deref(), Some("ak-test"));
            assert_eq!(b.refresh_token.as_deref(), Some("rt-test"));
        }
        _ => panic!("expected Baidu remote config"),
    }

    state
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "r-baidu".into(),
            name: "百度网盘".into(),
            driver: "baidu".into(),
            config_encrypted: sealed,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();
    assert_eq!(state.vault.list_sync_remotes().unwrap().len(), 1);

    state.vault.delete_sync_remote("r-baidu").unwrap();
    assert!(state.vault.list_sync_remotes().unwrap().is_empty());
}

#[test]
fn save_manual_rule_abstracts_paths_normalizes_hkcu_and_validates_inputs() {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    let game_dir = tmp.path().join("Games/ObscureIndie");
    let save_dir = game_dir.join("SaveData");
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(game_dir.join("Indie.exe"), b"MZ").unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "obscure-indie".into(),
            display_name: "Obscure Indie".into(),
            install_root: game_dir.clone(),
            executable_rel: "Indie.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();

    // 1. 传入真实本地绝对路径（位于游戏安装目录内）和标准 HKCU 注册表路径 -> 自动转换为跨机可移植变量
    let saved = save_manual_rule_inner(
        &state,
        "obscure-indie",
        vec![
            ScopeRule::File(FileScopeRule {
                id: String::new(),
                root: save_dir.to_string_lossy().into_owned(),
                policy: FileScopePolicy::WholeSubtree,
                include: Vec::new(),
                exclude: vec![" **/*.log ".into(), String::new()],
                max_file_bytes: 64 * 1024 * 1024,
                max_file_count: 2000,
            }),
            ScopeRule::Registry(RegistryScopeRule {
                id: String::new(),
                root: r"HKEY_CURRENT_USER\Software\ObscureStudio\Indie".into(),
                include_values: Vec::new(),
                exclude_values: vec!["Screenmanager *".into()],
                exclude_subkeys: Vec::new(),
            }),
        ],
    )
    .unwrap();

    assert_eq!(saved.source, RuleSource::UserManual);
    assert_eq!(saved.confidence, 100);
    assert_eq!(saved.scopes.len(), 2);
    match &saved.scopes[0] {
        ScopeRule::File(f) => {
            assert_eq!(f.id, "manual-file-1");
            assert_eq!(f.root, "<gameRoot>/SaveData");
            assert_eq!(f.exclude, vec!["**/*.log"]);
        }
        other => panic!("expected file scope, got {other:?}"),
    }
    match &saved.scopes[1] {
        ScopeRule::Registry(r) => {
            assert_eq!(r.id, "manual-reg-1");
            assert_eq!(r.root, r"<hkcu>\Software\ObscureStudio\Indie");
        }
        other => panic!("expected registry scope, got {other:?}"),
    }

    // 2. 空范围或 include_globs 缺少 include 必须返回清晰校验错误
    assert_eq!(
        save_manual_rule_inner(&state, "obscure-indie", Vec::new())
            .unwrap_err()
            .code,
        "VALIDATION_ERROR"
    );
    assert_eq!(
        save_manual_rule_inner(
            &state,
            "obscure-indie",
            vec![ScopeRule::File(FileScopeRule {
                id: "bad".into(),
                root: "<gameRoot>/SaveData".into(),
                policy: FileScopePolicy::IncludeGlobs,
                include: Vec::new(),
                exclude: Vec::new(),
                max_file_bytes: 64 * 1024 * 1024,
                max_file_count: 2000,
            })],
        )
        .unwrap_err()
        .code,
        "VALIDATION_ERROR"
    );
}

#[tokio::test]
async fn multi_machine_catalog_sync_transfers_manual_rule_and_saves_to_renamed_machine_b() {
    let tmp = TempDir::new().unwrap();
    let cloud_root = tmp.path().join("shared-cloud");
    fs::create_dir_all(&cloud_root).unwrap();

    // --- 机器 A：冷门中文游戏，手配规则 + 提交快照 + 推送存档与平台目录 ---
    let state_a = DesktopAppState::initialize(tmp.path().join("pc-a-data")).unwrap();
    let game_a = tmp.path().join("PC_A_Games/救生员狂热_1.5");
    fs::create_dir_all(game_a.join("SaveSlot")).unwrap();
    fs::write(game_a.join("Game.exe"), b"MZ").unwrap();
    fs::write(game_a.join("SaveSlot/slot01.dat"), b"pc-a-chapter-5").unwrap();

    let preview_a = probe_single_path(&state_a, &game_a.join("Game.exe")).unwrap();
    state_a
        .vault
        .register_game(RegisterGameRequest {
            game_id: preview_a.suggested_game_id.clone(),
            display_name: preview_a.display_name.clone(),
            install_root: game_a.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    save_manual_rule_inner(
        &state_a,
        &preview_a.suggested_game_id,
        vec![ScopeRule::File(FileScopeRule {
            id: String::new(),
            root: game_a.join("SaveSlot").to_string_lossy().into_owned(),
            policy: FileScopePolicy::WholeSubtree,
            include: Vec::new(),
            exclude: vec!["**/*.log".into()],
            max_file_bytes: 64 * 1024 * 1024,
            max_file_count: 1000,
        })],
    )
    .unwrap();
    state_a
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: preview_a.suggested_game_id.clone(),
            kind: SnapshotKind::Manual,
            device_id: "pc-a".into(),
            note: Some("pc-a progress".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();

    let cfg_fs = StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
        root: cloud_root.to_string_lossy().into_owned(),
    });
    let sealed_a = state_a.seal_remote_config(&cfg_fs).unwrap();
    state_a
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "r-nas".into(),
            name: "SharedNAS".into(),
            driver: "fs".into(),
            config_encrypted: sealed_a,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();
    let (storage_a, codec_a) = state_a.get_or_open_plain_remote("r-nas").unwrap();
    let coord_a = SyncCoordinator::new(
        "r-nas",
        state_a.vault.clone(),
        storage_a,
        codec_a,
        state_a.device_identity(),
    );
    coord_a
        .sync_game_auto(&preview_a.suggested_game_id, "main")
        .await
        .unwrap();
    assert_eq!(coord_a.publish_device_catalog().await.unwrap(), 1);

    // --- 机器 B：全新空库，目录改成了完全不同的名字和盘符位置，通过云端目录绑定导入 ---
    let state_b = DesktopAppState::initialize(tmp.path().join("pc-b-data")).unwrap();
    let sealed_b = state_b.seal_remote_config(&cfg_fs).unwrap();
    state_b
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "r-nas".into(),
            name: "SharedNAS".into(),
            driver: "fs".into(),
            config_encrypted: sealed_b,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();

    let game_b = tmp.path().join("PC_B_OtherDrive/Lifeguard_Remastered_v1.6");
    fs::create_dir_all(&game_b).unwrap();
    fs::write(game_b.join("Game.exe"), b"MZ").unwrap();

    let rep = bind_remote_game_inner(
        &state_b,
        "r-nas",
        &preview_a.suggested_game_id,
        Some(&game_b.join("Game.exe").to_string_lossy()),
        true,
        true,
    )
    .await
    .unwrap();

    assert!(rep.registered_new);
    assert!(rep.rule_applied);
    assert!(rep.saves_restored);
    assert_eq!(rep.game_id, preview_a.suggested_game_id);
    // B 机直接复用了 A 机的 <gameRoot>/SaveSlot 规则并成功把 A 机存档恢复到 B 机新目录！
    assert_eq!(
        fs::read(game_b.join("SaveSlot/slot01.dat")).unwrap(),
        b"pc-a-chapter-5"
    );
}

#[test]
fn cover_auto_discovers_steam_cache_and_rpgm_title_and_persists_custom_override() {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();

    // 构造合法最小 JPEG / PNG 魔数载荷（> 4 KB 以通过缩略图标过滤阈值）
    let mut fake_jpg = vec![0xFFu8, 0xD8, 0xFF, 0xE0];
    fake_jpg.resize(5000, 0x11);
    let mut fake_png = b"\x89PNG\r\n\x1a\n".to_vec();
    fake_png.resize(5000, 0x22);

    // 1. Steam 游戏：自动发现本机 Steam appcache/librarycache/<appid>/<hash>/library_header_schinese.jpg
    let steam_root = tmp.path().join("Steam");
    let steam_game = steam_root.join("steamapps/common/Probably Stolen");
    fs::create_dir_all(&steam_game).unwrap();
    fs::write(steam_game.join("Probably Stolen.exe"), b"MZ").unwrap();
    let cache_dir = steam_root.join("appcache/librarycache/4348910/abc123");
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(cache_dir.join("library_header_schinese.jpg"), &fake_jpg).unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "steam-4348910".into(),
            display_name: "Probably Stolen".into(),
            install_root: steam_game.clone(),
            executable_rel: "Probably Stolen.exe".into(),
            platform_source: PlatformSource::Steam,
            platform_app_id: Some("4348910".into()),
        })
        .unwrap();

    let steam_cover = get_cover_inner(&state, "steam-4348910")
        .unwrap()
        .expect("should auto-discover Steam library_header cache");
    assert_eq!(steam_cover.source, "steam_cache");
    assert!(steam_cover.data_url.starts_with("data:image/jpeg;base64,"));

    // 2. 冷门 RPG Maker 游戏：自动发现 img/titles1/*.png 标题图
    let rpgm_dir = tmp.path().join("Games/ObscureRPG");
    fs::create_dir_all(rpgm_dir.join("img/titles1")).unwrap();
    fs::write(rpgm_dir.join("Game.exe"), b"MZ").unwrap();
    fs::write(rpgm_dir.join("img/titles1/Castle.png"), &fake_png).unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "rpgm-obscure".into(),
            display_name: "Obscure RPG".into(),
            install_root: rpgm_dir,
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();

    let rpgm_cover = get_cover_inner(&state, "rpgm-obscure")
        .unwrap()
        .expect("should auto-discover RPGM title image");
    assert_eq!(rpgm_cover.source, "game_dir");
    assert!(rpgm_cover.data_url.starts_with("data:image/png;base64,"));

    // 2b. 加密资源的 RPG Maker MZ 游戏：读取 data/System.json 的 title1Name + encryptionKey，
    //     精准解码 `title.png_` 而绝不误抓体积更大的 `titleTrueEnd.png_` 剧透图！
    let enc_rpgm = tmp.path().join("Games/EncryptedRpgmMz");
    fs::create_dir_all(enc_rpgm.join("data")).unwrap();
    fs::create_dir_all(enc_rpgm.join("img/titles1")).unwrap();
    fs::write(enc_rpgm.join("Game.exe"), b"MZ").unwrap();
    let enc_key_hex = "e2900616a041e37ec08c44a5e638659a";
    let enc_key: [u8; 16] = [
        0xe2, 0x90, 0x06, 0x16, 0xa0, 0x41, 0xe3, 0x7e, 0xc0, 0x8c, 0x44, 0xa5, 0xe6, 0x38, 0x65,
        0x9a,
    ];
    fs::write(
        enc_rpgm.join("data/System.json"),
        format!(
            "\u{feff}{{\"gameTitle\":\"EncryptedMZ\",\"title1Name\":\"title\",\"hasEncryptedImages\":true,\"encryptionKey\":\"{enc_key_hex}\"}}"
        ),
    )
    .unwrap();
    let make_rpgmv_png = |fill_byte: u8, total_len: usize| -> Vec<u8> {
        let mut plain = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        plain.resize(total_len, fill_byte);
        let mut encrypted = b"RPGMV\x00\x00\x00\x00\x03\x01\x00\x00\x00\x00\x00".to_vec();
        for (i, b) in plain.iter().enumerate() {
            encrypted.push(if i < 16 { *b ^ enc_key[i] } else { *b });
        }
        encrypted
    };
    fs::write(
        enc_rpgm.join("img/titles1/title.png_"),
        make_rpgmv_png(0x33, 5000),
    )
    .unwrap();
    fs::write(
        enc_rpgm.join("img/titles1/titleTrueEnd.png_"),
        make_rpgmv_png(0x99, 9000),
    )
    .unwrap();
    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "rpgm-enc-mz".into(),
            display_name: "Encrypted MZ".into(),
            install_root: enc_rpgm,
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    let enc_cover = get_cover_inner(&state, "rpgm-enc-mz")
        .unwrap()
        .expect("should decrypt RPG Maker MZ .png_ title cover");
    assert_eq!(enc_cover.source, "game_dir");
    assert!(enc_cover.data_url.starts_with("data:image/png;base64,"));
    // 5000 字节 PNG 的 base64 长度约 6668，绝非 9000 字节的 titleTrueEnd.png_（~12000）
    assert!(
        enc_cover.data_url.len() < 8000,
        "must pick System.json title1Name (title.png_) rather than larger titleTrueEnd.png_"
    );

    // 3. 用户设置自定义封面 -> 覆盖自动识别并持久化，且拒绝非法非图片文件
    let custom_src = tmp.path().join("my-custom.png");
    fs::write(&custom_src, &fake_png).unwrap();
    let custom = set_cover_file_inner(&state, "steam-4348910", &custom_src.to_string_lossy()).unwrap();
    assert_eq!(custom.source, "custom");
    assert!(custom.data_url.starts_with("data:image/png;base64,"));

    // 原图删除后，持久化在 data_root/covers/ 里的封面依然完好可读
    fs::remove_file(&custom_src).unwrap();
    let reloaded = get_cover_inner(&state, "steam-4348910").unwrap().unwrap();
    assert_eq!(reloaded.source, "custom");

    let bad_file = tmp.path().join("not-image.txt");
    fs::write(&bad_file, b"plain text not image").unwrap();
    assert_eq!(
        set_cover_file_inner(&state, "steam-4348910", &bad_file.to_string_lossy())
            .unwrap_err()
            .code,
        "VALIDATION_ERROR"
    );
}

#[test]
fn get_snapshot_detail_lists_manifest_files_resolved_roots_and_total_bytes() {
    use gamesaver_app_lib::commands::get_snapshot_detail_inner;
    use gamesaver_rule_engine::{
        FileScopePolicy, FileScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
        RULE_SCHEMA_VERSION,
    };
    use gamesaver_save_vault::{CommitSnapshotRequest, SnapshotKind};

    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    let game_dir = tmp.path().join("Games/LovelyMoment");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();
    fs::write(game_dir.join("tyranoproject_sf.sav"), vec![1u8; 1_129]).unwrap();
    fs::write(game_dir.join("tyranoproject_tyrano_data.sav"), vec![2u8; 4_096]).unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "lovelymoment-test".into(),
            display_name: "LovelyMoment".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    state
        .vault
        .set_active_rule(
            "lovelymoment-test",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "lovelymoment-test".into(),
                source: RuleSource::EnginePlugin,
                confidence: 88,
                steam_id_format: None,
                scopes: vec![ScopeRule::File(FileScopeRule {
                    id: "portable-root-saves-1".into(),
                    root: "<gameRoot>".into(),
                    policy: FileScopePolicy::IncludeGlobs,
                    include: vec!["*.sav".into()],
                    exclude: vec![],
                    max_file_bytes: 64 * 1024 * 1024,
                    max_file_count: 1000,
                })],
                notes: vec![],
            },
        )
        .unwrap();

    let snap = state
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "lovelymoment-test".into(),
            kind: SnapshotKind::Exit,
            device_id: "dev-test".into(),
            note: None,
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .expect("snapshot committed");

    let detail = get_snapshot_detail_inner(&state, &snap.snapshot_id).unwrap();
    assert_eq!(detail.snapshot_id, snap.snapshot_id);
    assert_eq!(detail.files.len(), 2);
    assert_eq!(detail.total_logical_bytes, 1_129 + 4_096);
    assert_eq!(detail.files[0].scope_root_template, "<gameRoot>");
    assert!(detail.files[0].resolved_root.as_deref().unwrap().contains("LovelyMoment"));
    let names: Vec<&str> = detail.files.iter().map(|f| f.rel_path.as_str()).collect();
    assert_eq!(names, vec!["tyranoproject_sf.sav", "tyranoproject_tyrano_data.sav"]);
}

#[test]
fn restore_guard_blocks_during_active_session_and_force_stop_releases_it() {
    use gamesaver_app_lib::commands::{ensure_game_not_running, force_stop_session_inner};
    use gamesaver_ipc_proto::{DaemonToAgent, SessionCaptureMode};

    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    let game_dir = tmp.path().join("Games/GuardTest");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "guard-test".into(),
            display_name: "GuardTest".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();

    // 1. 注入存活进程（当前测试进程自身 PID）-> 恢复前守卫必须返回 GAME_RUNNING
    let live_pid = std::process::id();
    state
        .orchestrator
        .lock()
        .unwrap()
        .handle_daemon_event(
            DaemonToAgent::GameSessionStarted {
                session_id: "sess-guard-1".into(),
                game_id: "guard-test".into(),
                root_pid: live_pid,
                image_path: game_dir.join("Game.exe").to_string_lossy().into_owned(),
                started_at_ms: 1_797_955_000_000,
                mode: SessionCaptureMode::FullLearning,
            },
            1_797_955_000_000,
        )
        .unwrap();

    let err = ensure_game_not_running(&state, "guard-test", "恢复快照").unwrap_err();
    assert_eq!(err.code, "GAME_RUNNING");

    // 2. 点击「结束守护」强制收尾后 -> 会话清空，恢复守卫放行
    assert!(force_stop_session_inner(None, &state, "guard-test").unwrap());
    assert!(!force_stop_session_inner(None, &state, "guard-test").unwrap());
    assert!(ensure_game_not_running(&state, "guard-test", "恢复快照").is_ok());
}

#[tokio::test]
async fn catalog_fingerprint_dedups_repeated_publish_and_batches_cover_sync() {
    use gamesaver_app_lib::commands::{publish_catalog_and_covers_if_changed, set_cover_file_inner};
    use gamesaver_sync_engine::{FaultInjectableMemoryStorage, PlainCodec, RemoteStorage};
    use std::sync::Arc;

    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();
    let game_dir = tmp.path().join("Games/FastSync");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();

    state
        .vault
        .register_game(RegisterGameRequest {
            game_id: "fast-sync-game".into(),
            display_name: "FastSync".into(),
            install_root: game_dir,
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();

    let storage_mem = Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let storage: Arc<dyn RemoteStorage> = storage_mem.clone();
    let codec: Arc<dyn gamesaver_sync_engine::PayloadCodec> = Arc::new(PlainCodec);

    // 1. 首次发布：上传设备目录
    assert!(
        publish_catalog_and_covers_if_changed(&state, "r-baidu", storage.clone(), codec.clone(), true)
            .await
    );
    let writes_after_first = storage_mem.write_count();
    assert_eq!(writes_after_first, 1);

    // 2. 未改目录/规则/封面再次调用：直接命中指纹跳过，零网络写入！
    assert!(
        !publish_catalog_and_covers_if_changed(&state, "r-baidu", storage.clone(), codec.clone(), true)
            .await
    );
    assert_eq!(storage_mem.write_count(), writes_after_first);

    // 3. 更换自定义封面后指纹变化 -> 重新发布目录并批量补传封面
    let cover_src = tmp.path().join("cover.png");
    let png_magic = [
        0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
    ];
    fs::write(&cover_src, png_magic).unwrap();
    set_cover_file_inner(&state, "fast-sync-game", &cover_src.to_string_lossy()).unwrap();

    assert!(
        publish_catalog_and_covers_if_changed(&state, "r-baidu", storage.clone(), codec.clone(), true)
            .await
    );
    assert!(storage_mem
        .all_paths()
        .iter()
        .any(|p| p == "gamesaver-v2/covers/fast-sync-game.png"));
}
