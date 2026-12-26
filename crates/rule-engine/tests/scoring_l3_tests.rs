use gamesaver_ipc_proto::{
    FileSemanticOp, NormalizedFileEvent, NormalizedRegistryEvent, RegistrySemanticOp,
};
use gamesaver_rule_engine::{
    score_learning_session, CandidateVerdict, DefaultPathResolver, FileScopePolicy,
    LearningTraceSession, MachinePathContext, PathVar, ScopeRule, SteamIdConfig,
};
use std::fs;
use tempfile::TempDir;

fn test_resolver(tmp: &TempDir) -> DefaultPathResolver {
    let ctx = MachinePathContext::default()
        .with_root(PathVar::WinAppData, tmp.path().join("AppData/Roaming"))
        .with_root(PathVar::WinLocalAppData, tmp.path().join("AppData/Local"))
        .with_root(
            PathVar::WinLocalAppDataLow,
            tmp.path().join("AppData/LocalLow"),
        )
        .with_root(PathVar::WinDocuments, tmp.path().join("Documents"))
        .with_root(PathVar::SteamUserData, tmp.path().join("Steam/userdata"))
        .with_steam_ids(SteamIdConfig {
            primary_steam3_id: Some("12345678".to_string()),
            primary_steam64_id: Some("76561197972611406".to_string()),
            emulator_fallback_ids: vec![],
        });
    DefaultPathResolver::new(ctx)
}

#[test]
fn l3_scoring_separates_boot_noise_shaders_logs_from_real_saves_and_registry() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_root = tmp.path().join("Games/MysteryRPG");
    let save_dir = tmp.path().join("AppData/Roaming/MysteryStudio/MysteryRPG/Saves");
    let shader_dir = tmp.path().join("AppData/Local/MysteryStudio/MysteryRPG/ShaderCache");
    let log_dir = tmp.path().join("AppData/Roaming/MysteryStudio/MysteryRPG");
    fs::create_dir_all(&game_root).unwrap();
    fs::create_dir_all(&save_dir).unwrap();
    fs::create_dir_all(&shader_dir).unwrap();
    fs::create_dir_all(&log_dir).unwrap();

    // 真实文件落盘，测试 512B 魔数探针与 0 字节否决
    let real_save = save_dir.join("slot01.sav");
    fs::write(&real_save, br#"{"chapter":4,"hp":120,"inventory":["sword"]}"#).unwrap();

    let dxbc_shader = log_dir.join("pipeline_cache.bin");
    fs::write(&dxbc_shader, b"DXBC\x01\x02\x03\x04shader-bytecode").unwrap();

    let empty_lock = save_dir.join("empty.dat");
    fs::write(&empty_lock, b"").unwrap();

    let debug_txt = log_dir.join("debug_output.txt");
    fs::write(&debug_txt, b"[INFO] boot ok\n").unwrap();

    let boot_only_cfg = log_dir.join("settings.ini");
    fs::write(&boot_only_cfg, b"vsync=1\n").unwrap();

    let t0 = 1_700_000_000_000i64;
    // 会话总长 180 秒 -> t_warm = t0 + 45s
    let t_end = t0 + 180_000;

    let session = LearningTraceSession {
        game_id: "mystery-rpg".to_string(),
        install_root: game_root,
        started_at_ms: t0,
        ended_at_ms: t_end,
        prior_hint_roots: vec!["<winAppData>/MysteryStudio/MysteryRPG".to_string()],
        file_events: vec![
            // 启动噪音：ShaderCache 目录、DXBC 魔数、0 字节空文件、debug_output.txt、仅启动期 settings.ini
            NormalizedFileEvent {
                ts_ms: t0 + 2_000,
                pid: 100,
                dos_path: shader_dir.join("pso.cache").to_string_lossy().into_owned(),
                op: FileSemanticOp::CreateAndWrite,
                write_bytes: 512_000,
                was_read_before_write: false,
            },
            NormalizedFileEvent {
                ts_ms: t0 + 5_000,
                pid: 100,
                dos_path: dxbc_shader.to_string_lossy().into_owned(),
                op: FileSemanticOp::CreateAndWrite,
                write_bytes: 4096,
                was_read_before_write: false,
            },
            NormalizedFileEvent {
                ts_ms: t0 + 6_000,
                pid: 100,
                dos_path: empty_lock.to_string_lossy().into_owned(),
                op: FileSemanticOp::CreateAndWrite,
                write_bytes: 0,
                was_read_before_write: false,
            },
            NormalizedFileEvent {
                ts_ms: t0 + 8_000,
                pid: 100,
                dos_path: debug_txt.to_string_lossy().into_owned(),
                op: FileSemanticOp::ModifyInPlace,
                write_bytes: 256,
                was_read_before_write: false,
            },
            NormalizedFileEvent {
                ts_ms: t0 + 10_000,
                pid: 100,
                dos_path: boot_only_cfg.to_string_lossy().into_owned(),
                op: FileSemanticOp::CreateAndWrite,
                write_bytes: 64,
                was_read_before_write: false,
            },
            // 真正存档：稳定期 2 次间隔 > 15s 的原子替换保存 + 退出前 3s 自动落盘
            NormalizedFileEvent {
                ts_ms: t0 + 70_000,
                pid: 100,
                dos_path: real_save.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 1024,
                was_read_before_write: true,
            },
            NormalizedFileEvent {
                ts_ms: t_end - 3_000,
                pid: 100,
                dos_path: real_save.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 1088,
                was_read_before_write: true,
            },
        ],
        registry_events: vec![
            // 纯分辨率键（应降级 ConfigOnly）
            NormalizedRegistryEvent {
                ts_ms: t0 + 3_000,
                pid: 100,
                template_key_path: "<hkcu>\\Software\\MysteryStudio\\DisplayOnly".to_string(),
                value_name: "Screenmanager Resolution Width".to_string(),
                value_type: 4,
                data_len: 4,
                op: RegistrySemanticOp::SetValue,
            },
            // 游戏进度注册表键（应确认为 ConfirmedSave）
            NormalizedRegistryEvent {
                ts_ms: t0 + 90_000,
                pid: 100,
                template_key_path: "<hkcu>\\Software\\MysteryStudio\\MysteryRPG".to_string(),
                value_name: "UnlockedChapters".to_string(),
                value_type: 4,
                data_len: 4,
                op: RegistrySemanticOp::SetValue,
            },
        ],
    };

    let proposal = score_learning_session(&session, &resolver);
    assert!(proposal.overall_confidence >= 85);
    assert!(proposal.filtered_noise_count >= 4);
    assert!(proposal.shared_root_downgrades.is_empty());

    // 精确验证只生成了 1 个专属文件范围 + 1 个进度注册表范围
    assert_eq!(proposal.suggested_rule.scopes.len(), 2);
    assert!(proposal.suggested_rule.scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f)
            if f.root == "<winAppData>/MysteryStudio/MysteryRPG/Saves"
            && f.policy == FileScopePolicy::WholeSubtree
    )));
    assert!(proposal.suggested_rule.scopes.iter().any(|s| matches!(
        s,
        ScopeRule::Registry(r) if r.root == "<hkcu>\\Software\\MysteryStudio\\MysteryRPG"
    )));

    // 验证纯分辨率注册表被归类为 ConfigOnly
    let disp = proposal
        .registry_evaluations
        .iter()
        .find(|r| r.template_key_path.ends_with("DisplayOnly"))
        .unwrap();
    assert_eq!(disp.verdict, CandidateVerdict::ConfigOnly);
}

#[test]
fn shared_root_guard_forces_explicit_files_for_scattered_top_level_saves() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_root = tmp.path().join("Games/FlatIndie");
    let my_games = tmp.path().join("Documents/My Games");
    fs::create_dir_all(&game_root).unwrap();
    fs::create_dir_all(&my_games).unwrap();

    let scattered_root_save = game_root.join("save01.sav");
    let scattered_my_games_save = my_games.join("flat_progress.sav");
    fs::write(&scattered_root_save, b"{\"level\":3}").unwrap();
    fs::write(&scattered_my_games_save, b"{\"score\":999}").unwrap();

    let t0 = 1_700_000_000_000i64;
    let session = LearningTraceSession {
        game_id: "flat-indie".to_string(),
        install_root: game_root,
        started_at_ms: t0,
        ended_at_ms: t0 + 120_000,
        prior_hint_roots: vec![],
        file_events: vec![
            NormalizedFileEvent {
                ts_ms: t0 + 60_000,
                pid: 200,
                dos_path: scattered_root_save.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 128,
                was_read_before_write: true,
            },
            NormalizedFileEvent {
                ts_ms: t0 + 80_000,
                pid: 200,
                dos_path: scattered_my_games_save.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 128,
                was_read_before_write: true,
            },
        ],
        registry_events: vec![],
    };

    let proposal = score_learning_session(&session, &resolver);
    assert_eq!(proposal.shared_root_downgrades.len(), 2);
    assert!(proposal.overall_confidence <= 84);

    // 两个共享根都必须被强制降级为 ExplicitFiles，绝不能 WholeSubtree 递归整个游戏根或 My Games
    for scope in &proposal.suggested_rule.scopes {
        match scope {
            ScopeRule::File(f) => {
                assert_eq!(f.policy, FileScopePolicy::ExplicitFiles);
                assert_eq!(f.include.len(), 1);
            }
            _ => panic!("unexpected registry scope"),
        }
    }
}

#[test]
fn nwjs_chromium_shell_windows_spelling_and_ime_noise_produce_zero_false_save_suggestions() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_root = tmp.path().join("Games/RpgmMzGame");
    let nw_user_data = tmp.path().join("AppData/Local/rmmz-game/User Data");
    let nw_default = nw_user_data.join("Default");
    let wetype_dir = tmp.path().join("AppData/LocalLow/Tencent/WeType");

    let noisy_files = vec![
        nw_user_data.join("Local State"),
        nw_user_data.join("Module Info Cache"),
        nw_user_data.join("chrome_shutdown_ms.txt"),
        nw_default.join("Preferences"),
        nw_default.join("Secure Preferences"),
        nw_default.join("History"),
        nw_default.join("QuotaManager"),
        nw_default.join("Web Data"),
        nw_default.join("Current Session"),
        nw_default.join("Current Tabs"),
        nw_default.join("old_GPUCache_014"),
        nw_default.join("data_reduction_proxy_leveldb/CURRENT"),
        nw_default.join("data_reduction_proxy_leveldb/LOG"),
        nw_default.join("data_reduction_proxy_leveldb/LOG.old"),
        nw_default.join("data_reduction_proxy_leveldb/MANIFEST-000172"),
        nw_default.join("shared_proto_db/LOG.old"),
        nw_default.join("shared_proto_db/metadata/LOG.old"),
        nw_default.join("Web Applications/_nwjs_abc/rmmz-game.ico"),
        nw_default.join("IndexedDB/chrome-extension_abc_0.indexeddb.leveldb/LOG"),
        wetype_dir.join("MM_TIP_20261221.xlog"),
    ];
    for p in &noisy_files {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, br#"{"chromium":"runtime-state"}"#).unwrap();
    }

    let t0 = 1_700_000_000_000i64;
    let file_events: Vec<NormalizedFileEvent> = noisy_files
        .iter()
        .map(|p| NormalizedFileEvent {
            ts_ms: t0 + 25_000,
            pid: 300,
            dos_path: p.to_string_lossy().into_owned(),
            op: FileSemanticOp::AtomicReplace,
            write_bytes: 512,
            was_read_before_write: true,
        })
        .collect();

    let registry_events = vec![
        NormalizedRegistryEvent {
            ts_ms: t0 + 20_000,
            pid: 300,
            template_key_path: r"<hkcu>\Software\Microsoft\Spelling\Dictionaries".into(),
            value_name: "_Global_".into(),
            value_type: 1,
            data_len: 16,
            op: RegistrySemanticOp::SetValue,
        },
        NormalizedRegistryEvent {
            ts_ms: t0 + 21_000,
            pid: 300,
            template_key_path: r"<hkcu>\Software\nwjs".into(),
            value_name: "metricsid".into(),
            value_type: 1,
            data_len: 32,
            op: RegistrySemanticOp::SetValue,
        },
        NormalizedRegistryEvent {
            ts_ms: t0 + 22_000,
            pid: 300,
            template_key_path: r"<hkcu>\Software\nwjs\BLBeacon".into(),
            value_name: "state".into(),
            value_type: 4,
            data_len: 4,
            op: RegistrySemanticOp::SetValue,
        },
        NormalizedRegistryEvent {
            ts_ms: t0 + 23_000,
            pid: 300,
            template_key_path: r"<hkcu>\Software\nwjs\StabilityMetrics".into(),
            value_name: "user_experience_metrics.stability.exited_cleanly".into(),
            value_type: 4,
            data_len: 4,
            op: RegistrySemanticOp::SetValue,
        },
    ];

    let session = LearningTraceSession {
        game_id: "rpgm-mz-clean".into(),
        install_root: game_root,
        started_at_ms: t0,
        ended_at_ms: t0 + 30_000,
        prior_hint_roots: vec![],
        file_events,
        registry_events,
    };

    let proposal = score_learning_session(&session, &resolver);
    assert!(
        proposal.suggested_rule.scopes.is_empty(),
        "NW.js/Chromium shell, Windows Spelling and WeType IME noise must produce 0 save scopes, got: {:?}",
        proposal.suggested_rule.scopes
    );
    assert!(
        proposal
            .file_evaluations
            .iter()
            .all(|e| e.verdict == CandidateVerdict::Noise),
        "all Chromium/IME files must be Noise: {:?}",
        proposal
            .file_evaluations
            .iter()
            .filter(|e| e.verdict != CandidateVerdict::Noise)
            .collect::<Vec<_>>()
    );
    assert!(proposal
        .registry_evaluations
        .iter()
        .all(|r| r.verdict == CandidateVerdict::Noise));
}

#[test]
fn dokidoki_massage_electron_session_learns_only_saves_dir_and_filters_chromium_noise() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_dir = tmp.path().join("Games/dokidoki-massage-12a1f640");
    let app_dir = tmp.path().join("AppData/Roaming/dokidoki-massage");
    fs::create_dir_all(&game_dir).unwrap();
    fs::create_dir_all(app_dir.join("saves")).unwrap();
    fs::create_dir_all(app_dir.join("Network")).unwrap();
    fs::create_dir_all(app_dir.join("Shared Dictionary")).unwrap();
    fs::create_dir_all(app_dir.join("Session Storage")).unwrap();
    fs::create_dir_all(app_dir.join("DawnCache")).unwrap();
    fs::create_dir_all(app_dir.join("GPUCache")).unwrap();

    let saves_json = app_dir.join("saves/saves.json");
    let settings_json = app_dir.join("saves/settings.json");
    fs::write(&saves_json, br#"{"slots":[{"week":3,"money":5200}]}"#).unwrap();
    fs::write(&settings_json, br#"{"volume":0.8,"lang":"zh-CN"}"#).unwrap();

    let noise_files = [
        (app_dir.join("Local State"), br#"{"os_crypt":{}}"#.as_slice()),
        (app_dir.join("Preferences"), br#"{"spellcheck":{}}"#.as_slice()),
        (app_dir.join("SharedStorage"), b"SQLite format 3\0data".as_slice()),
        (app_dir.join("SharedStorage-wal"), b"wal-bytes-1234567890".as_slice()),
        (app_dir.join("Network/Network Persistent State"), br#"{"net":{}}"#.as_slice()),
        (app_dir.join("Network/Trust Tokens"), b"SQLite format 3\0tt".as_slice()),
        (app_dir.join("Network/Trust Tokens-journal"), b"journal-payload-12345".as_slice()),
        (app_dir.join("Shared Dictionary/db"), b"SQLite format 3\0sd".as_slice()),
        (app_dir.join("Session Storage/MANIFEST-000001"), b"manifest-data-12345".as_slice()),
        (app_dir.join("DawnCache/data_1"), b"dawn-shader-cache-123".as_slice()),
        (app_dir.join("GPUCache/data_3"), b"gpu-shader-cache-1234".as_slice()),
    ];
    for (p, body) in &noise_files {
        fs::write(p, body).unwrap();
    }

    let t0 = 1_797_950_000_000i64;
    let mut events = vec![
        NormalizedFileEvent {
            ts_ms: t0 + 30_000,
            pid: 8001,
            dos_path: settings_json.to_string_lossy().into_owned(),
            op: FileSemanticOp::CreateAndWrite,
            write_bytes: 571,
            was_read_before_write: false,
        },
        NormalizedFileEvent {
            ts_ms: t0 + 180_000,
            pid: 8001,
            dos_path: saves_json.to_string_lossy().into_owned(),
            op: FileSemanticOp::CreateAndWrite,
            write_bytes: 753_832,
            was_read_before_write: false,
        },
    ];
    for (idx, (p, body)) in noise_files.iter().enumerate() {
        events.push(NormalizedFileEvent {
            ts_ms: t0 + 170_000 + idx as i64 * 100,
            pid: 8001,
            dos_path: p.to_string_lossy().into_owned(),
            op: FileSemanticOp::AtomicReplace,
            write_bytes: body.len() as u64,
            was_read_before_write: true,
        });
    }

    let proposal = score_learning_session(
        &LearningTraceSession {
            game_id: "dokidoki-massage-12a1f640".into(),
            install_root: game_dir,
            started_at_ms: t0,
            ended_at_ms: t0 + 185_000,
            prior_hint_roots: vec![],
            file_events: events,
            registry_events: vec![],
        },
        &resolver,
    );

    assert_eq!(
        proposal.suggested_rule.scopes.len(),
        1,
        "must propose only the real saves directory, got: {:?}",
        proposal.suggested_rule.scopes
    );
    match &proposal.suggested_rule.scopes[0] {
        ScopeRule::File(f) => {
            assert_eq!(f.root, "<winAppData>/dokidoki-massage/saves");
            assert_eq!(f.policy, FileScopePolicy::WholeSubtree);
        }
        other => panic!("expected File scope, got {other:?}"),
    }
    assert!(proposal.overall_confidence >= 65);
    assert!(proposal.filtered_noise_count >= noise_files.len());
    for (p, _) in &noise_files {
        let p_str = p.to_string_lossy();
        let eval = proposal
            .file_evaluations
            .iter()
            .find(|e| e.dos_path == p_str)
            .expect("noise file must be evaluated");
        assert_eq!(eval.verdict, CandidateVerdict::Noise, "noise file `{p_str}` leaked");
    }
}

#[test]
fn l3_blocks_user_data_whole_subtree_expansion_and_ignores_unity_connect_telemetry() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_dir = tmp.path().join("Games/NwAndUnity");
    let user_data = tmp.path().join("AppData/Local/rmmz-game/User Data");
    fs::create_dir_all(&game_dir).unwrap();
    fs::create_dir_all(&user_data).unwrap();

    // 即使 Chromium User Data 下意外出现强扩展名文件，也绝不允许把整个 User Data 扩张为 WholeSubtree
    let stray_sav = user_data.join("custom_slot1.sav");
    fs::write(&stray_sav, br#"{"slot":1}"#).unwrap();

    let t0 = 1_798_000_000_000i64;
    let proposal = score_learning_session(
        &LearningTraceSession {
            game_id: "guard-user-data".into(),
            install_root: game_dir,
            started_at_ms: t0,
            ended_at_ms: t0 + 90_000,
            prior_hint_roots: vec![],
            file_events: vec![NormalizedFileEvent {
                ts_ms: t0 + 85_000,
                pid: 400,
                dos_path: stray_sav.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 64,
                was_read_before_write: true,
            }],
            registry_events: vec![
                // 仅写入 Unity Connect 遥测会话键：必须判定 ConfigOnly，绝不触发存档建议
                NormalizedRegistryEvent {
                    ts_ms: t0 + 10_000,
                    pid: 400,
                    template_key_path: r"<hkcu>\Software\Boxed Lightning Games\TelemetryOnly".into(),
                    value_name: "unity_connect.mega_session_id_h1802243016".into(),
                    value_type: 1,
                    data_len: 32,
                    op: RegistrySemanticOp::SetValue,
                },
                NormalizedRegistryEvent {
                    ts_ms: t0 + 11_000,
                    pid: 400,
                    template_key_path: r"<hkcu>\Software\Boxed Lightning Games\TelemetryOnly".into(),
                    value_name: "unity_connect.session_id_h4145606137".into(),
                    value_type: 1,
                    data_len: 32,
                    op: RegistrySemanticOp::SetValue,
                },
                // 含真实进度键时：纳入保护并自动排除 unity_connect.*
                NormalizedRegistryEvent {
                    ts_ms: t0 + 70_000,
                    pid: 400,
                    template_key_path: r"<hkcu>\Software\Boxed Lightning Games\RealProgress".into(),
                    value_name: "StoryChapter".into(),
                    value_type: 4,
                    data_len: 4,
                    op: RegistrySemanticOp::SetValue,
                },
            ],
        },
        &resolver,
    );

    assert!(proposal
        .shared_root_downgrades
        .iter()
        .any(|p| p == "<winLocalAppData>/rmmz-game/User Data"));
    assert!(proposal.suggested_rule.scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f)
            if f.root == "<winLocalAppData>/rmmz-game/User Data"
            && f.policy == FileScopePolicy::ExplicitFiles
            && f.include == vec!["custom_slot1.sav"]
    )));

    let telemetry = proposal
        .registry_evaluations
        .iter()
        .find(|r| r.template_key_path.ends_with("TelemetryOnly"))
        .unwrap();
    assert_eq!(telemetry.verdict, CandidateVerdict::ConfigOnly);

    assert!(proposal.suggested_rule.scopes.iter().any(|s| matches!(
        s,
        ScopeRule::Registry(r)
            if r.root.ends_with("RealProgress")
            && r.exclude_values.iter().any(|v| v == "unity_connect.*")
    )));
}
