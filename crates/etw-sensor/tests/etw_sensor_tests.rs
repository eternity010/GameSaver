use gamesaver_etw_sensor::{
    AggregatorConfig, NtPathMapper, RawKernelEvent, TelemetryAggregator,
};
use gamesaver_ipc_proto::{
    DaemonToAgent, FileSemanticOp, GapReason, SessionCaptureMode, WatchlistEntry,
};

fn test_mapper() -> NtPathMapper {
    NtPathMapper::from_pairs([
        (r"\Device\HarddiskVolume3", "C:"),
        (r"\Device\HarddiskVolume4", "D:"),
    ])
}

#[test]
fn external_launch_180s_launcher_handoff_coalescing_and_registry_sid_isolation() {
    let mut agg = TelemetryAggregator::new(
        "S-1-5-21-1001",
        test_mapper(),
        AggregatorConfig {
            short_session_threshold_ms: 15_000,
            launcher_handoff_window_ms: 180_000,
            normal_exit_flush_ms: 2_000,
            batch_flush_interval_ms: 200,
            max_buffered_events: 128,
        },
    );

    agg.update_watchlist(vec![WatchlistEntry {
        game_id: "elden-ring".into(),
        executable_paths: vec![r"D:\Games\EldenRing\Launcher.exe".into()],
        install_root: r"D:\Games\EldenRing".into(),
        default_mode: SessionCaptureMode::FullLearning,
        protected_file_prefixes: vec![],
        protected_registry_prefixes: vec![],
    }]);

    // 空闲态下 IO Provider 必须保持关闭（零空闲开销）
    assert!(!agg.should_io_providers_be_enabled());

    let t0 = 1_700_000_000_000i64;

    // 1. 玩家从桌面双击启动 Launcher.exe（PID 1000）
    let started = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0,
        pid: 1000,
        ppid: 400, // Explorer
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume4\Games\EldenRing\Launcher.exe".into(),
    });
    assert!(agg.should_io_providers_be_enabled());
    let session_id = match &started[0] {
        DaemonToAgent::GameSessionStarted {
            session_id,
            game_id,
            ..
        } => {
            assert_eq!(game_id, "elden-ring");
            session_id.clone()
        }
        other => panic!("expected GameSessionStarted, got {other:?}"),
    };

    // 2. 启动器 3 秒后退出 -> 进入 180s Launcher Handoff 宽限期
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 3_000,
        pid: 1000,
        exit_code: 0,
    });
    assert!(agg.tick(t0 + 20_000).is_empty(), "must wait in 180s handoff window");
    assert_eq!(agg.active_session_count(), 1);

    // 3. 25 秒后（仍在 180s 内）同目录真实主程序 Game-Shipping.exe (PID 2000) 启动 -> 续接同一会话！
    let adopted = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 25_000,
        pid: 2000,
        ppid: 999, // 即使父进程已换为 Steam / svchost
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume4\Games\EldenRing\Binaries\Game-Shipping.exe".into(),
    });
    assert!(matches!(
        adopted.first(),
        Some(DaemonToAgent::ProcessTreeUpdated { session_id: sid, .. }) if sid == &session_id
    ));

    // 派生非阻塞助手进程 UnityCrashHandler64.exe (PID 2001) 不应阻塞主程序退出
    let _ = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 26_000,
        pid: 2001,
        ppid: 2000,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume4\Games\EldenRing\UnityCrashHandler64.exe".into(),
    });

    // 4. 模拟原子替换写入：Read(slot.sav) -> Create(slot.tmp) -> Write(4096) -> Rename(slot.sav) -> Close
    let _ = agg.ingest(RawKernelEvent::FileCreate {
        ts_ms: t0 + 50_000,
        pid: 2000,
        file_obj: 0xAA,
        nt_path: r"\Device\HarddiskVolume3\Users\Player\AppData\Roaming\EldenRing\slot.tmp".into(),
        create_disposition: 2,
    });
    let _ = agg.ingest(RawKernelEvent::FileRead {
        ts_ms: t0 + 50_010,
        pid: 2000,
        file_obj: 0xAA,
        bytes: 128,
    });
    let _ = agg.ingest(RawKernelEvent::FileWrite {
        ts_ms: t0 + 50_020,
        pid: 2000,
        file_obj: 0xAA,
        bytes: 4096,
    });
    let _ = agg.ingest(RawKernelEvent::FileRename {
        ts_ms: t0 + 50_030,
        pid: 2000,
        file_obj: 0xAA,
        new_nt_path: r"\Device\HarddiskVolume3\Users\Player\AppData\Roaming\EldenRing\slot.sav"
            .into(),
    });
    let _ = agg.ingest(RawKernelEvent::FileClose {
        ts_ms: t0 + 50_040,
        pid: 2000,
        file_obj: 0xAA,
    });

    // 5. 注册表隔离：本用户游戏键保留，跨用户 SID 与 Windows Explorer 噪声键前置丢弃
    let _ = agg.ingest(RawKernelEvent::RegSetValue {
        ts_ms: t0 + 50_050,
        pid: 2000,
        key_nt_path: r"\REGISTRY\USER\S-1-5-21-1001\Software\FromSoft\EldenRing".into(),
        value_name: "SaveSlot".into(),
        value_type: 4,
        data_len: 4,
    });
    let _ = agg.ingest(RawKernelEvent::RegSetValue {
        ts_ms: t0 + 50_055,
        pid: 2000,
        key_nt_path: r"\REGISTRY\USER\S-1-5-21-OTHER\Software\FromSoft\EldenRing".into(),
        value_name: "Secret".into(),
        value_type: 4,
        data_len: 4,
    });
    let _ = agg.ingest(RawKernelEvent::RegSetValue {
        ts_ms: t0 + 50_060,
        pid: 2000,
        key_nt_path: r"\REGISTRY\USER\S-1-5-21-1001\Software\Microsoft\Windows\CurrentVersion\Explorer\UserAssist".into(),
        value_name: "Noise".into(),
        value_type: 3,
        data_len: 16,
    });

    // 推进 200ms 冲刷批量事件
    let flushed = agg.tick(t0 + 50_300);
    let file_batch = flushed
        .iter()
        .find_map(|m| match m {
            DaemonToAgent::FileActivityBatch { events, .. } => Some(events),
            _ => None,
        })
        .expect("file batch emitted");
    assert_eq!(file_batch.len(), 1);
    assert_eq!(file_batch[0].op, FileSemanticOp::AtomicReplace);
    assert_eq!(file_batch[0].write_bytes, 4096);
    assert!(file_batch[0].was_read_before_write);
    assert_eq!(
        file_batch[0].dos_path,
        r"C:\Users\Player\AppData\Roaming\EldenRing\slot.sav"
    );

    let reg_batch = flushed
        .iter()
        .find_map(|m| match m {
            DaemonToAgent::RegistryActivityBatch { events, .. } => Some(events),
            _ => None,
        })
        .expect("registry batch emitted");
    assert_eq!(reg_batch.len(), 1);
    assert_eq!(
        reg_batch[0].template_key_path,
        r"<hkcu>\Software\FromSoft\EldenRing"
    );

    // 6. 主进程 PID 2000 退出（即使 CrashHandler 2001 还在），宽限 2 秒后正常收口且关闭 IO Provider
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 90_000,
        pid: 2000,
        exit_code: 0,
    });
    let exit_msgs = agg.tick(t0 + 92_100);
    assert!(exit_msgs.iter().any(|m| matches!(
        m,
        DaemonToAgent::GameSessionExited {
            game_id,
            total_file_events: 1,
            total_registry_events: 1,
            had_telemetry_gap: false,
            ..
        } if game_id == "elden-ring"
    )));
    assert!(!agg.should_io_providers_be_enabled());
}

#[test]
fn ring_buffer_overflow_emits_telemetry_gap_and_marks_session_exit() {
    let mut agg = TelemetryAggregator::new(
        "S-1-5-21-1001",
        test_mapper(),
        AggregatorConfig {
            max_buffered_events: 2,
            normal_exit_flush_ms: 100,
            ..AggregatorConfig::default()
        },
    );
    let t0 = 1_700_000_000_000i64;
    let started = agg.attach_game_session("overflow-game", 500, SessionCaptureMode::FullLearning, t0);
    let sid = match &started[0] {
        DaemonToAgent::GameSessionStarted { session_id, .. } => session_id.clone(),
        _ => panic!("expected started"),
    };

    let mut saw_gap = false;
    for i in 0..5u64 {
        let _ = agg.ingest(RawKernelEvent::FileCreate {
            ts_ms: t0 + 10 + i as i64,
            pid: 500,
            file_obj: 10 + i,
            nt_path: format!(r"\Device\HarddiskVolume3\Temp\f{i}.sav"),
            create_disposition: 2,
        });
        let _ = agg.ingest(RawKernelEvent::FileWrite {
            ts_ms: t0 + 11 + i as i64,
            pid: 500,
            file_obj: 10 + i,
            bytes: 64,
        });
        for m in agg.ingest(RawKernelEvent::FileClose {
            ts_ms: t0 + 12 + i as i64,
            pid: 500,
            file_obj: 10 + i,
        }) {
            if matches!(
                m,
                DaemonToAgent::TelemetryGap {
                    reason: GapReason::RingBufferOverflow,
                    ..
                }
            ) {
                saw_gap = true;
            }
        }
    }
    assert!(saw_gap, "must emit TelemetryGap on buffer overflow");

    let stop_msgs = agg.flush_and_stop_session(&sid, t0 + 5_000);
    assert!(stop_msgs.iter().any(|m| matches!(
        m,
        DaemonToAgent::GameSessionExited {
            had_telemetry_gap: true,
            ..
        }
    )));
}
