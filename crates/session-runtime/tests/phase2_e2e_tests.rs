use gamesaver_etw_sensor::{AggregatorConfig, NtPathMapper, RawKernelEvent, ReplayEventSource};
use gamesaver_ipc_proto::{
    AgentToDaemon, DaemonToAgent, FileSemanticOp, NormalizedFileEvent, SessionCaptureMode,
};
use gamesaver_rule_engine::{
    DefaultPathResolver, FileScopePolicy, FileScopeRule, MachinePathContext, PathVar,
    PlatformSource, RuleSource, SaveRuleDocument, ScopeRule, RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{
    InMemoryRegistryBackend, RegisterGameRequest, RetentionPolicy, SnapshotKind, Vault,
};
use gamesaver_session_runtime::{
    ExitRetryConfig, HotSnapshotConfig, LaunchOptions, LaunchOutcome, SessionError,
    SessionNotification, SessionOrchestrator,
};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

fn test_resolver(tmp: &TempDir) -> Arc<DefaultPathResolver> {
    let ctx = MachinePathContext::default()
        .with_root(PathVar::WinAppData, tmp.path().join("AppData/Roaming"))
        .with_root(PathVar::WinLocalAppData, tmp.path().join("AppData/Local"))
        .with_root(
            PathVar::WinLocalAppDataLow,
            tmp.path().join("AppData/LocalLow"),
        );
    Arc::new(DefaultPathResolver::new(ctx))
}

fn simple_file_rule(game_id: &str) -> SaveRuleDocument {
    SaveRuleDocument {
        schema_version: RULE_SCHEMA_VERSION,
        game_id: game_id.to_string(),
        source: RuleSource::UserManual,
        confidence: 100,
        steam_id_format: None,
        scopes: vec![ScopeRule::File(FileScopeRule {
            id: "main".to_string(),
            root: "<gameRoot>/saves".to_string(),
            policy: FileScopePolicy::WholeSubtree,
            include: Vec::new(),
            exclude: vec!["**/*.log".to_string()],
            max_file_bytes: 64 * 1024 * 1024,
            max_file_count: 1000,
        })],
        notes: Vec::new(),
    }
}

#[test]
fn hot_snapshot_debounces_skips_locked_and_folds_autosaves_on_exit() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_dir = tmp.path().join("Games/HotSnapGame");
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();

    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver.clone(),
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    vault
        .register_game(RegisterGameRequest {
            game_id: "hot-game".into(),
            display_name: "Hot Game".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule("hot-game", simple_file_rule("hot-game"))
        .unwrap();

    let mut orch = SessionOrchestrator::new(
        vault.clone(),
        resolver,
        "pc-home",
        HotSnapshotConfig {
            enabled: true,
            debounce_ms: 5_000,
            max_debounce_ms: 60_000,
            cooldown_ms: 10_000,
        },
        ExitRetryConfig {
            retry_delays_ms: vec![20, 40],
            retention_policy: RetentionPolicy {
                keep_versions_per_branch: 10,
                keep_autosaves_per_game: 1,
            },
        },
    );

    let t0 = 1_700_000_000_000i64;
    orch.handle_daemon_event(
        DaemonToAgent::GameSessionStarted {
            session_id: "s-hot".into(),
            game_id: "hot-game".into(),
            root_pid: 4000,
            image_path: game_dir.join("Game.exe").to_string_lossy().into_owned(),
            started_at_ms: t0,
            mode: SessionCaptureMode::GuardAndAdapt,
        },
        t0,
    )
    .unwrap();

    // 1. 存档写入 -> 3s 时尚未过 5s 防抖窗口（不提交），6s 时自动落 autosave #1
    let save_file = game_dir.join("saves/slot1.sav");
    fs::write(&save_file, b"progress-auto-1").unwrap();
    orch.handle_daemon_event(
        DaemonToAgent::FileActivityBatch {
            session_id: "s-hot".into(),
            events: vec![NormalizedFileEvent {
                ts_ms: t0 + 1_000,
                pid: 4000,
                dos_path: save_file.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 15,
                was_read_before_write: true,
            }],
        },
        t0 + 1_000,
    )
    .unwrap();

    assert!(orch.poll_hot_snapshots(t0 + 4_000).unwrap().is_empty());
    let n1 = orch.poll_hot_snapshots(t0 + 6_500).unwrap();
    assert!(matches!(
        n1.first(),
        Some(SessionNotification::HotSnapshotCommitted { snapshot, .. })
            if snapshot.kind == SnapshotKind::Autosave
    ));

    // 2. 过冷却期后再写一次 -> 落 autosave #2
    fs::write(&save_file, b"progress-auto-2").unwrap();
    orch.handle_daemon_event(
        DaemonToAgent::FileActivityBatch {
            session_id: "s-hot".into(),
            events: vec![NormalizedFileEvent {
                ts_ms: t0 + 20_000,
                pid: 4000,
                dos_path: save_file.to_string_lossy().into_owned(),
                op: FileSemanticOp::ModifyInPlace,
                write_bytes: 15,
                was_read_before_write: false,
            }],
        },
        t0 + 20_000,
    )
    .unwrap();
    let n2 = orch.poll_hot_snapshots(t0 + 26_000).unwrap();
    assert!(matches!(
        n2.first(),
        Some(SessionNotification::HotSnapshotCommitted { .. })
    ));

    // 3. Windows 独占锁场景：游戏中被游戏独占锁死时静默跳过，绝不报错
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&save_file)
            .unwrap();
        orch.handle_daemon_event(
            DaemonToAgent::FileActivityBatch {
                session_id: "s-hot".into(),
                events: vec![NormalizedFileEvent {
                    ts_ms: t0 + 40_000,
                    pid: 4000,
                    dos_path: save_file.to_string_lossy().into_owned(),
                    op: FileSemanticOp::ModifyInPlace,
                    write_bytes: 15,
                    was_read_before_write: false,
                }],
            },
            t0 + 40_000,
        )
        .unwrap();
        let skipped = orch.poll_hot_snapshots(t0 + 46_000).unwrap();
        assert!(matches!(
            skipped.first(),
            Some(SessionNotification::HotSnapshotSkippedLocked { .. })
        ));
        drop(lock);
    }

    // 4. 退出提交：产生 exit 快照，并将多余 autosave 折叠至策略上限（1 条）
    fs::write(&save_file, b"progress-final-exit").unwrap();
    let exit_notes = orch
        .handle_daemon_event(
            DaemonToAgent::GameSessionExited {
                session_id: "s-hot".into(),
                game_id: "hot-game".into(),
                ended_at_ms: t0 + 60_000,
                total_file_events: 3,
                total_registry_events: 0,
                had_telemetry_gap: false,
            },
            t0 + 60_000,
        )
        .unwrap();
    assert!(matches!(
        exit_notes.first(),
        Some(SessionNotification::ExitSnapshotCommitted {
            snapshot: Some(s),
            pruned_autosaves,
            ..
        }) if s.kind == SnapshotKind::Exit && *pruned_autosaves >= 1
    ));
}

#[test]
fn full_learning_session_runs_l3_scoring_and_persists_acceptable_rule_suggestion() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_dir = tmp.path().join("Games/UnknownIndie");
    let save_dir = tmp.path().join("AppData/Roaming/UnknownStudio/UnknownIndie/Saves");
    fs::create_dir_all(&game_dir).unwrap();
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(game_dir.join("Unknown.exe"), b"MZ").unwrap();
    let save_file = save_dir.join("save01.sav");
    fs::write(&save_file, br#"{"stage":2,"coins":50}"#).unwrap();

    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver.clone(),
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    vault
        .register_game(RegisterGameRequest {
            game_id: "unknown-indie".into(),
            display_name: "Unknown Indie".into(),
            install_root: game_dir.clone(),
            executable_rel: "Unknown.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();

    let mut orch = SessionOrchestrator::new(
        vault.clone(),
        resolver,
        "pc-home",
        HotSnapshotConfig::default(),
        ExitRetryConfig::default(),
    );
    // 确认无规则游戏进入 Watchlist 时自动分配 FullLearning 模式
    let wl = orch.build_watchlist().unwrap();
    assert_eq!(wl[0].default_mode, SessionCaptureMode::FullLearning);

    let t0 = 1_700_000_000_000i64;
    orch.handle_daemon_event(
        DaemonToAgent::GameSessionStarted {
            session_id: "s-learn".into(),
            game_id: "unknown-indie".into(),
            root_pid: 5000,
            image_path: game_dir.join("Unknown.exe").to_string_lossy().into_owned(),
            started_at_ms: t0,
            mode: SessionCaptureMode::FullLearning,
        },
        t0,
    )
    .unwrap();
    orch.handle_daemon_event(
        DaemonToAgent::FileActivityBatch {
            session_id: "s-learn".into(),
            events: vec![NormalizedFileEvent {
                ts_ms: t0 + 70_000,
                pid: 5000,
                dos_path: save_file.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 256,
                was_read_before_write: true,
            }],
        },
        t0 + 70_000,
    )
    .unwrap();
    let notes = orch
        .handle_daemon_event(
            DaemonToAgent::GameSessionExited {
                session_id: "s-learn".into(),
                game_id: "unknown-indie".into(),
                ended_at_ms: t0 + 75_000,
                total_file_events: 1,
                total_registry_events: 0,
                had_telemetry_gap: false,
            },
            t0 + 75_000,
        )
        .unwrap();

    let suggestion_id = match notes.first() {
        Some(SessionNotification::RuleSuggestionReady {
            suggestion_id,
            confidence,
            scope_count,
            ..
        }) => {
            assert!(*confidence >= 80);
            assert_eq!(*scope_count, 1);
            suggestion_id.clone()
        }
        other => panic!("expected RuleSuggestionReady, got {other:?}"),
    };
    assert!(notes.iter().any(|n| matches!(
        n,
        SessionNotification::ExitSnapshotCommitted { diagnostics, .. }
            if diagnostics.mode == SessionCaptureMode::FullLearning
                && diagnostics.raw_file_events == 1
                && diagnostics.suggested_scopes == 1
    )));

    // 用户一键采纳建议 -> 立刻成为生效规则并可正常提交快照
    vault.accept_rule_suggestion(&suggestion_id).unwrap();
    let active = vault.get_active_rule("unknown-indie").unwrap();
    assert_eq!(active.scopes.len(), 1);
    assert!(vault
        .list_rule_suggestions(Some("unknown-indie"), true)
        .unwrap()
        .is_empty());
}

#[cfg(windows)]
#[test]
fn exit_commit_retries_transient_lock_and_reports_restart_manager_on_persistent_lock() {
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_dir = tmp.path().join("Games/LockRetry");
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();
    let save_file = game_dir.join("saves/slot.sav");
    fs::write(&save_file, b"v1-locked-briefly").unwrap();

    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver.clone(),
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    vault
        .register_game(RegisterGameRequest {
            game_id: "lock-retry".into(),
            display_name: "Lock Retry".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule("lock-retry", simple_file_rule("lock-retry"))
        .unwrap();

    let mut orch = SessionOrchestrator::new(
        vault.clone(),
        resolver,
        "pc-home",
        HotSnapshotConfig::default(),
        ExitRetryConfig {
            retry_delays_ms: vec![40, 80, 120, 160],
            retention_policy: RetentionPolicy::default(),
        },
    );

    // 1. 瞬态锁：后台线程持有独占锁 90ms 后释放 -> 退出提交应自动重试成功！
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&save_file)
        .unwrap();
    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(90));
        drop(lock);
    });

    let t0 = 1_700_000_000_000i64;
    orch.handle_daemon_event(
        DaemonToAgent::GameSessionStarted {
            session_id: "s-lock-1".into(),
            game_id: "lock-retry".into(),
            root_pid: 6000,
            image_path: game_dir.join("Game.exe").to_string_lossy().into_owned(),
            started_at_ms: t0,
            mode: SessionCaptureMode::GuardAndAdapt,
        },
        t0,
    )
    .unwrap();
    let res = orch
        .handle_daemon_event(
            DaemonToAgent::GameSessionExited {
                session_id: "s-lock-1".into(),
                game_id: "lock-retry".into(),
                ended_at_ms: t0 + 30_000,
                total_file_events: 1,
                total_registry_events: 0,
                had_telemetry_gap: false,
            },
            t0 + 30_000,
        )
        .unwrap();
    releaser.join().unwrap();
    assert!(matches!(
        res.first(),
        Some(SessionNotification::ExitSnapshotCommitted { snapshot: Some(_), .. })
    ));

    // 2. 持久锁：超出重试上限 -> 返回 FilesPersistentlyLocked 并携带 Restart Manager 诊断信息
    let _held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&save_file)
        .unwrap();
    orch.handle_daemon_event(
        DaemonToAgent::GameSessionStarted {
            session_id: "s-lock-2".into(),
            game_id: "lock-retry".into(),
            root_pid: 6001,
            image_path: game_dir.join("Game.exe").to_string_lossy().into_owned(),
            started_at_ms: t0 + 40_000,
            mode: SessionCaptureMode::GuardAndAdapt,
        },
        t0 + 40_000,
    )
    .unwrap();
    let err = orch.handle_daemon_event(
        DaemonToAgent::GameSessionExited {
            session_id: "s-lock-2".into(),
            game_id: "lock-retry".into(),
            ended_at_ms: t0 + 70_000,
            total_file_events: 1,
            total_registry_events: 0,
            had_telemetry_gap: false,
        },
        t0 + 70_000,
    );
    assert!(matches!(err, Err(SessionError::FilesPersistentlyLocked { .. })));

    // 3. 启动前云冲突拦截校验
    let blocked = orch
        .launch_game(
            "lock-retry",
            LaunchOptions {
                extra_args: vec![],
                pending_conflict_branches: vec!["conflict/rog-ally-20261220".into()],
                bypass_conflict_check: false,
            },
        )
        .unwrap();
    assert!(matches!(blocked, LaunchOutcome::BlockedByCloudConflict { .. }));
}

#[cfg(windows)]
#[test]
fn real_windows_named_pipe_sddl_sid_verification_and_etw_replay_loopback() {
    use gamesaver_daemon::{serve_single_named_pipe, DaemonServerConfig};
    use gamesaver_session_runtime::DaemonPipeClient;

    let pipe_name = format!(r"\\.\pipe\GameSaverNext.Test.{}", uuid::Uuid::new_v4());
    let shutdown = Arc::new(AtomicBool::new(false));
    let srv_shutdown = shutdown.clone();
    let srv_pipe = pipe_name.clone();

    let server_handle = thread::spawn(move || {
        let cfg = DaemonServerConfig {
            pipe_name: srv_pipe,
            aggregator: AggregatorConfig {
                batch_flush_interval_ms: 20,
                normal_exit_flush_ms: 50,
                ..AggregatorConfig::default()
            },
            tick_interval: Duration::from_millis(20),
            ..DaemonServerConfig::default()
        };
        let mut source = ReplayEventSource::new(vec![RawKernelEvent::ProcessStart {
            ts_ms: 1_700_000_000_000,
            pid: 8888,
            ppid: 100,
            session_id: 1,
            image_nt_path: r"\Device\HarddiskVolume4\Games\PipeTest\Game.exe".into(),
        }]);
        let mapper = NtPathMapper::from_pairs([(r"\Device\HarddiskVolume4", "D:")]);
        serve_single_named_pipe(&cfg, &mut source, mapper, srv_shutdown)
    });

    // 等待服务端建好 Named Pipe 实例
    let mut client = None;
    for _ in 0..40 {
        match DaemonPipeClient::connect(&pipe_name, "2.0.0-test") {
            Ok(c) => {
                client = Some(c);
                break;
            }
            Err(_) => thread::sleep(Duration::from_millis(25)),
        }
    }
    let mut client = client.expect("connect to real SDDL Windows Named Pipe");

    // 服务端必须通过 GetNamedPipeClientProcessId + TokenUser 实测出真实 Windows SID (S-1-5-...)
    assert!(
        client.verified_user_sid.starts_with("S-1-5-"),
        "unexpected verified SID: {}",
        client.verified_user_sid
    );

    // 验证心跳与 RSS 上报
    client.send(&AgentToDaemon::Heartbeat { seq: 42 }).unwrap();
    let ack = client.read_event().unwrap();
    assert!(matches!(
        ack,
        DaemonToAgent::HeartbeatAck { seq: 42, rss_bytes, .. } if rss_bytes > 0
    ));

    // 断开客户端 -> 服务端优雅收口
    shutdown.store(true, Ordering::SeqCst);
    drop(client);
    let verified_sid = server_handle
        .join()
        .expect("server thread joined")
        .expect("server exited cleanly");
    assert!(verified_sid.starts_with("S-1-5-"));
}

#[cfg(windows)]
#[test]
fn named_pipe_manual_reconnect_cancels_reader_and_reconnects_without_pipe_busy() {
    use gamesaver_daemon::{serve_named_pipe_loop, DaemonServerConfig};
    use gamesaver_ipc_proto::{read_frame, write_frame};
    use gamesaver_session_runtime::DaemonPipeClient;
    use std::time::Instant;

    let pipe_name = format!(r"\\.\pipe\GameSaverNext.ReconnectTest.{}", uuid::Uuid::new_v4());
    let shutdown = Arc::new(AtomicBool::new(false));
    let srv_shutdown = shutdown.clone();
    let srv_pipe = pipe_name.clone();

    let server_handle = thread::spawn(move || {
        let cfg = DaemonServerConfig {
            pipe_name: srv_pipe,
            tick_interval: Duration::from_millis(20),
            ..DaemonServerConfig::default()
        };
        serve_named_pipe_loop(
            cfg,
            || Box::new(ReplayEventSource::new(Vec::new())),
            srv_shutdown,
        )
    });

    // 1. 首次连接并模拟 daemon_bridge 的读写拆分离线程模型
    let mut c1 = None;
    for _ in 0..40 {
        if let Ok(c) = DaemonPipeClient::connect(&pipe_name, "2.0.0-test") {
            c1 = Some(c);
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let (mut reader1, mut writer1) = c1.expect("first connect").into_split();
    let reader_thread = thread::spawn(move || {
        // 持续阻塞等待读取，模拟真实桥接读线程
        while read_frame::<_, DaemonToAgent>(&mut reader1).is_ok() {}
    });

    // 确保读线程已进入阻塞 ReadFile
    write_frame(&mut writer1, &AgentToDaemon::Heartbeat { seq: 1 }).unwrap();
    thread::sleep(Duration::from_millis(80));

    // 2. 执行修复后的安全断连序列：cancel_pending_io + drop(writer) + join(reader)
    writer1.cancel_pending_io();
    drop(writer1);
    reader_thread.join().expect("reader thread must exit cleanly after cancel_pending_io");

    // 3. 立即发起第二次重连：绝不得陷入 ERROR_PIPE_BUSY 死锁
    let mut c2 = None;
    for _ in 0..40 {
        if let Ok(c) = DaemonPipeClient::connect(&pipe_name, "2.0.0-test") {
            c2 = Some(c);
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    let mut c2 = c2.expect("second reconnect must succeed without ERROR_PIPE_BUSY");
    c2.send(&AgentToDaemon::Heartbeat { seq: 2 }).unwrap();
    let ack = c2.read_event().unwrap();
    assert!(matches!(ack, DaemonToAgent::HeartbeatAck { seq: 2, .. }));

    // 4. 关闭第二客户端并置 shutdown，验证空闲 ConnectNamedPipe 能在 1.5s 内响应停服
    drop(c2);
    thread::sleep(Duration::from_millis(50));
    let stop_started = Instant::now();
    shutdown.store(true, Ordering::SeqCst);
    server_handle
        .join()
        .expect("server loop joined")
        .expect("server loop exited cleanly");
    assert!(
        stop_started.elapsed() < Duration::from_secs(2),
        "daemon service stop must wake up promptly from ConnectNamedPipe"
    );
}

#[test]
fn autosaved_session_promotes_exit_snapshot_and_discard_head_reverts_torn_snapshot() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_dir = tmp.path().join("Games/PromoteExit");
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();
    let save_file = game_dir.join("saves/slot1.sav");
    fs::write(&save_file, b"initial-state").unwrap();

    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver.clone(),
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    vault
        .register_game(RegisterGameRequest {
            game_id: "promote-exit".into(),
            display_name: "Promote Exit".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule("promote-exit", simple_file_rule("promote-exit"))
        .unwrap();

    // 1. 先落一条基准手动快照 + 一条模拟撕裂快照，验证 discard_head_snapshot 可精准撤销并恢复 head
    let base = vault
        .commit_snapshot(gamesaver_save_vault::CommitSnapshotRequest {
            game_id: "promote-exit".into(),
            kind: SnapshotKind::Manual,
            device_id: "pc-home".into(),
            note: Some("base".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap();
    fs::write(&save_file, b"torn-mid-write").unwrap();
    let torn = vault
        .commit_snapshot(gamesaver_save_vault::CommitSnapshotRequest {
            game_id: "promote-exit".into(),
            kind: SnapshotKind::Autosave,
            device_id: "pc-home".into(),
            note: Some("torn".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap();
    assert!(vault
        .discard_head_snapshot("promote-exit", &torn.snapshot_id)
        .unwrap());
    assert_eq!(
        vault.get_game("promote-exit").unwrap().head_snapshot_id.as_deref(),
        Some(base.snapshot_id.as_str())
    );
    assert_eq!(
        vault.list_snapshots("promote-exit", Some("main"), 20).unwrap().len(),
        1
    );

    // 2. 启动会话并在游戏中产生 3 次 autosave，退出时文件与最后一次 autosave 相同 ->
    //    仍必须晋升为正式 Exit 快照，并将局内多余 autosave 折叠至策略上限（1 条）
    let mut orch = SessionOrchestrator::new(
        vault.clone(),
        resolver,
        "pc-home",
        HotSnapshotConfig {
            enabled: true,
            debounce_ms: 5_000,
            max_debounce_ms: 60_000,
            cooldown_ms: 10_000,
        },
        ExitRetryConfig {
            retry_delays_ms: vec![10],
            retention_policy: RetentionPolicy {
                keep_versions_per_branch: 20,
                keep_autosaves_per_game: 1,
            },
        },
    );
    let t0 = 1_700_000_000_000i64;
    orch.handle_daemon_event(
        DaemonToAgent::GameSessionStarted {
            session_id: "s-promote".into(),
            game_id: "promote-exit".into(),
            root_pid: 9001,
            image_path: game_dir.join("Game.exe").to_string_lossy().into_owned(),
            started_at_ms: t0,
            mode: SessionCaptureMode::GuardAndAdapt,
        },
        t0,
    )
    .unwrap();

    for idx in 1..=3i64 {
        let ts = t0 + idx * 20_000;
        fs::write(&save_file, format!("save-step-{idx}")).unwrap();
        orch.handle_daemon_event(
            DaemonToAgent::FileActivityBatch {
                session_id: "s-promote".into(),
                events: vec![NormalizedFileEvent {
                    ts_ms: ts,
                    pid: 9001,
                    dos_path: save_file.to_string_lossy().into_owned(),
                    op: FileSemanticOp::ModifyInPlace,
                    write_bytes: 16,
                    was_read_before_write: false,
                }],
            },
            ts,
        )
        .unwrap();
        let auto_notes = orch.poll_hot_snapshots(ts + 6_000).unwrap();
        assert!(matches!(
            auto_notes.first(),
            Some(SessionNotification::HotSnapshotCommitted { .. })
        ));
    }

    // 退出前不再修改文件：靠 reconcile_dead_sessions 也能正确退出并晋升正式 Exit 快照
    let reconciled = orch.reconcile_dead_sessions(t0 + 90_000, |pid| pid != 9001);
    assert_eq!(reconciled.len(), 1);
    assert!(orch.list_active_sessions().is_empty());
    let exit_notes = reconciled.into_iter().next().unwrap().2.unwrap();
    assert!(matches!(
        exit_notes.first(),
        Some(SessionNotification::ExitSnapshotCommitted {
            snapshot: Some(s),
            pruned_autosaves,
            ..
        }) if s.kind == SnapshotKind::Exit && *pruned_autosaves == 2
    ));

    let snaps = vault.list_snapshots("promote-exit", Some("main"), 20).unwrap();
    assert_eq!(snaps[0].kind, SnapshotKind::Exit);
    let autosave_left = snaps.iter().filter(|s| s.kind == SnapshotKind::Autosave).count();
    assert_eq!(autosave_left, 1, "excess autosaves must be folded on exit");
}

#[test]
fn excluded_logs_never_trigger_hot_snapshot_or_lock_false_positives() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_dir = tmp.path().join("Games/LogFilterGame");
    let save_dir = game_dir.join("saves");
    fs::create_dir_all(save_dir.join("Unity/Analytics")).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();

    let save_file = save_dir.join("save_1.es3");
    let player_log = save_dir.join("Player.log");
    let game_log = save_dir.join("GameLog_2026-12-21_10-12-21.txt");
    let analytics_file = save_dir.join("Unity/Analytics/events.bin");
    fs::write(&save_file, b"initial-es3-save").unwrap();
    fs::write(&player_log, b"unity boot log").unwrap();
    fs::write(&game_log, b"game log line 1").unwrap();
    fs::write(&analytics_file, b"telemetry").unwrap();

    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver.clone(),
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    vault
        .register_game(RegisterGameRequest {
            game_id: "log-filter".into(),
            display_name: "Log Filter".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule(
            "log-filter",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "log-filter".into(),
                source: RuleSource::EnginePlugin,
                confidence: 88,
                steam_id_format: None,
                scopes: vec![ScopeRule::File(FileScopeRule {
                    id: "unity-locallow".into(),
                    root: "<gameRoot>/saves".into(),
                    policy: FileScopePolicy::WholeSubtree,
                    include: Vec::new(),
                    exclude: vec![
                        "**/Unity/**".into(),
                        "**/*.log".into(),
                        "**/gamelog*.txt".into(),
                    ],
                    max_file_bytes: 64 * 1024 * 1024,
                    max_file_count: 1000,
                })],
                notes: Vec::new(),
            },
        )
        .unwrap();

    let mut orch = SessionOrchestrator::new(
        vault.clone(),
        resolver,
        "pc-home",
        HotSnapshotConfig {
            enabled: true,
            debounce_ms: 5_000,
            max_debounce_ms: 60_000,
            cooldown_ms: 10_000,
        },
        ExitRetryConfig::default(),
    );

    let t0 = 1_700_000_000_000i64;
    orch.handle_daemon_event(
        DaemonToAgent::GameSessionStarted {
            session_id: "s-log".into(),
            game_id: "log-filter".into(),
            root_pid: 4123,
            image_path: game_dir.join("Game.exe").to_string_lossy().into_owned(),
            started_at_ms: t0,
            mode: SessionCaptureMode::GuardAndAdapt,
        },
        t0,
    )
    .unwrap();

    // 1. 仅写入被 exclude 的 Player.log / GameLog_*.txt / Unity/Analytics -> 绝不触发热备防抖
    fs::write(&player_log, b"unity frame log updated").unwrap();
    fs::write(&game_log, b"game log line 2").unwrap();
    fs::write(&analytics_file, b"telemetry-2").unwrap();
    orch.handle_daemon_event(
        DaemonToAgent::FileActivityBatch {
            session_id: "s-log".into(),
            events: vec![
                NormalizedFileEvent {
                    ts_ms: t0 + 1_000,
                    pid: 4123,
                    dos_path: player_log.to_string_lossy().into_owned(),
                    op: FileSemanticOp::ModifyInPlace,
                    write_bytes: 23,
                    was_read_before_write: false,
                },
                NormalizedFileEvent {
                    ts_ms: t0 + 1_100,
                    pid: 4123,
                    dos_path: game_log.to_string_lossy().into_owned(),
                    op: FileSemanticOp::ModifyInPlace,
                    write_bytes: 15,
                    was_read_before_write: false,
                },
                NormalizedFileEvent {
                    ts_ms: t0 + 1_200,
                    pid: 4123,
                    dos_path: analytics_file.to_string_lossy().into_owned(),
                    op: FileSemanticOp::CreateAndWrite,
                    write_bytes: 11,
                    was_read_before_write: false,
                },
            ],
        },
        t0 + 1_200,
    )
    .unwrap();
    assert!(
        orch.poll_hot_snapshots(t0 + 10_000).unwrap().is_empty(),
        "excluded log/analytics writes must never trigger hot snapshot"
    );
    assert!(vault
        .list_snapshots("log-filter", Some("main"), 10)
        .unwrap()
        .is_empty());

    // 2. 即便 Player.log 在 Windows 上被游戏独占锁死，只要真实存档 save_1.es3 未被锁，热备仍必须正常落盘！
    #[cfg(windows)]
    let _locked_log = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&player_log)
            .unwrap()
    };

    fs::write(&save_file, b"updated-es3-save-day-125").unwrap();
    orch.handle_daemon_event(
        DaemonToAgent::FileActivityBatch {
            session_id: "s-log".into(),
            events: vec![NormalizedFileEvent {
                ts_ms: t0 + 20_000,
                pid: 4123,
                dos_path: save_file.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 24,
                was_read_before_write: true,
            }],
        },
        t0 + 20_000,
    )
    .unwrap();
    let notes = orch.poll_hot_snapshots(t0 + 26_000).unwrap();
    assert!(
        matches!(
            notes.first(),
            Some(SessionNotification::HotSnapshotCommitted { snapshot, .. })
                if snapshot.file_count == 1
        ),
        "real save write must commit hot snapshot cleanly even when excluded Player.log is locked, got: {notes:?}"
    );
}

#[test]
fn daemon_hello_timeout_and_canonical_sddl_deny_before_allow() {
    use gamesaver_daemon::{run_client_session, DaemonError, DaemonServerConfig};

    #[cfg(windows)]
    {
        let sddl = gamesaver_daemon::security::PIPE_DACL_SDDL;
        let first_deny = sddl.find("(D;").expect("SDDL must have explicit Deny ACEs");
        let first_allow = sddl.find("(A;").expect("SDDL must have Allow ACEs");
        assert!(
            first_deny < first_allow,
            "Windows canonical DACL order requires Deny ACEs before Allow ACEs: {sddl}"
        );
    }

    // 构造一个永远阻塞不发任何字节的僵尸客户端 Reader：服务端必须在 hello_timeout 内主动断开，绝不永久挂死
    struct SilentBlockingReader(Arc<AtomicBool>);
    impl std::io::Read for SilentBlockingReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            while !self.0.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(20));
            }
            Ok(0)
        }
    }

    let stop_reader = Arc::new(AtomicBool::new(false));
    let reader = SilentBlockingReader(stop_reader.clone());
    let writer = Vec::<u8>::new();
    let mut source = ReplayEventSource::new(vec![]);
    let cfg = DaemonServerConfig {
        hello_timeout: Duration::from_millis(180),
        ..DaemonServerConfig::default()
    };
    let start = std::time::Instant::now();
    let res = run_client_session(
        reader,
        writer,
        "S-1-5-21-1001".into(),
        NtPathMapper::from_pairs([(r"\Device\HarddiskVolume3", "C:")]),
        &mut source,
        &cfg,
        Arc::new(AtomicBool::new(false)),
    );
    stop_reader.store(true, Ordering::Relaxed);
    assert!(
        matches!(res, Err(DaemonError::ClientAuth(ref msg)) if msg.contains("超时")),
        "expected Hello timeout error, got {res:?}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "Hello timeout should return promptly, elapsed={:?}",
        start.elapsed()
    );
}
