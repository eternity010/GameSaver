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

#[test]
fn steam_restart_child_does_not_hijack_blocking_pids_or_pollute_telemetry() {
    let mut agg = TelemetryAggregator::new(
        "S-1-5-21-1001",
        NtPathMapper::from_pairs([
            (r"\Device\HarddiskVolume3", "C:"),
            (r"\Device\HarddiskVolume5", "E:"),
        ]),
        AggregatorConfig {
            short_session_threshold_ms: 15_000,
            launcher_handoff_window_ms: 180_000,
            normal_exit_flush_ms: 2_000,
            batch_flush_interval_ms: 200,
            max_buffered_events: 128,
        },
    );

    agg.update_watchlist(vec![WatchlistEntry {
        game_id: "probably-stolen".into(),
        executable_paths: vec![r"E:\Steam\steamapps\common\Probably Stolen\Probably Stolen.exe".into()],
        install_root: r"E:\Steam\steamapps\common\Probably Stolen".into(),
        default_mode: SessionCaptureMode::GuardAndAdapt,
        protected_file_prefixes: vec![r"C:\Users\Player\AppData\LocalLow\Studio\Probably Stolen".into()],
        protected_registry_prefixes: vec![],
    }]);

    let t0 = 1_797_819_000_000i64;

    // 1. 平台内启动游戏 (PID 20928)，此时 Steam 尚未运行
    let started = agg.attach_game_session(
        "probably-stolen",
        20928,
        SessionCaptureMode::GuardAndAdapt,
        t0,
    );
    assert_eq!(started.len(), 1);

    // 2. 游戏调用 SteamAPI_RestartAppIfNecessary 拉起 E:\Steam\steam.exe (PID 17128) 及 7 个 steamwebhelper
    let steam_out = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 300,
        pid: 17128,
        ppid: 20928,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume5\Steam\steam.exe".into(),
    });
    assert!(
        steam_out.is_empty(),
        "steam.exe outside install_root must be completely ignored"
    );

    let webhelper_out = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 500,
        pid: 10096,
        ppid: 17128,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume5\Steam\bin\cef\cef.win64\steamwebhelper.exe".into(),
    });
    assert!(webhelper_out.is_empty());

    // Steam 客户端的磁盘写入绝不应污染游戏遥测
    let _ = agg.ingest(RawKernelEvent::FileCreate {
        ts_ms: t0 + 550,
        pid: 10096,
        file_obj: 0x99,
        nt_path: r"\Device\HarddiskVolume5\Steam\config\htmlcache.db".into(),
        create_disposition: 2,
    });
    let _ = agg.ingest(RawKernelEvent::FileWrite {
        ts_ms: t0 + 560,
        pid: 10096,
        file_obj: 0x99,
        bytes: 4096,
    });
    let _ = agg.ingest(RawKernelEvent::FileClose {
        ts_ms: t0 + 570,
        pid: 10096,
        file_obj: 0x99,
    });

    // 3. 首次拉起的 PID 20928 在 600ms 时退出 -> 因 steam.exe 未混入 blocking_pids，正常进入 180s Handoff 窗口
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 600,
        pid: 20928,
        exit_code: 0,
    });
    assert!(agg.tick(t0 + 10_000).is_empty());
    assert_eq!(agg.active_session_count(), 1);

    // 4. 15s 后 Steam 登录完成并拉起真正的游戏进程 PID 33000 -> 自动合流续接同一会话
    let adopted = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 15_000,
        pid: 33000,
        ppid: 17128,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume5\Steam\steamapps\common\Probably Stolen\Probably Stolen.exe".into(),
    });
    assert!(matches!(
        adopted.first(),
        Some(DaemonToAgent::ProcessTreeUpdated { added_pids, .. }) if added_pids[0].pid == 33000
    ));

    // 游戏本体写入受保护存档
    let _ = agg.ingest(RawKernelEvent::FileCreate {
        ts_ms: t0 + 30_000,
        pid: 33000,
        file_obj: 0x77,
        nt_path: r"\Device\HarddiskVolume3\Users\Player\AppData\LocalLow\Studio\Probably Stolen\slot1.sav".into(),
        create_disposition: 2,
    });
    let _ = agg.ingest(RawKernelEvent::FileWrite {
        ts_ms: t0 + 30_010,
        pid: 33000,
        file_obj: 0x77,
        bytes: 2048,
    });
    let _ = agg.ingest(RawKernelEvent::FileClose {
        ts_ms: t0 + 30_020,
        pid: 33000,
        file_obj: 0x77,
    });

    // 5. 玩家退出游戏（PID 33000 停止），此时 steam.exe (17128) 与 steamwebhelper (10096) 仍保持运行！
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 60_000,
        pid: 33000,
        exit_code: 0,
    });

    // 2 秒冲刷窗口结束后必须立即产出 GameSessionExited，且文件事件仅统计真实游戏写入（1 条）
    let exited = agg.tick(t0 + 62_100);
    assert!(
        exited.iter().any(|m| matches!(
            m,
            DaemonToAgent::GameSessionExited {
                game_id,
                total_file_events: 1,
                ..
            } if game_id == "probably-stolen"
        )),
        "session must exit cleanly even while steam.exe remains alive, got: {exited:?}"
    );
    assert_eq!(agg.active_session_count(), 0);
    assert!(!agg.should_io_providers_be_enabled());
}

#[test]
fn external_browser_ignored_while_external_runtime_and_liveness_reconciliation_work() {
    let mut agg = TelemetryAggregator::new(
        "S-1-5-21-1001",
        test_mapper(),
        AggregatorConfig {
            short_session_threshold_ms: 10_000,
            launcher_handoff_window_ms: 180_000,
            normal_exit_flush_ms: 1_000,
            batch_flush_interval_ms: 200,
            max_buffered_events: 128,
        },
    );
    agg.update_watchlist(vec![WatchlistEntry {
        game_id: "mc-modpack".into(),
        executable_paths: vec![r"D:\Games\MC\Launcher.exe".into()],
        install_root: r"D:\Games\MC".into(),
        default_mode: SessionCaptureMode::GuardAndAdapt,
        protected_file_prefixes: vec![],
        protected_registry_prefixes: vec![],
    }]);

    let t0 = 1_700_000_000_000i64;
    let _ = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0,
        pid: 5000,
        ppid: 400,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume4\Games\MC\Launcher.exe".into(),
    });

    // 启动器点击官网链接拉起外部浏览器 Chrome -> 忽略，不得阻塞退出
    let chrome = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 1_000,
        pid: 5001,
        ppid: 5000,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume3\Program Files\Google\Chrome\Application\chrome.exe"
            .into(),
    });
    assert!(chrome.is_empty());

    // 启动器拉起外部 Java 运行时 javaw.exe -> 合法外部运行时，应纳入追踪并阻塞退出
    let java = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 2_000,
        pid: 5002,
        ppid: 5000,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume3\Program Files\Java\bin\javaw.exe".into(),
    });
    assert!(matches!(
        java.first(),
        Some(DaemonToAgent::ProcessTreeUpdated { .. })
    ));

    // 启动器退出，但 javaw.exe 仍在运行 -> 不退出
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 15_000,
        pid: 5000,
        exit_code: 0,
    });
    assert!(agg.tick(t0 + 20_000).is_empty());
    assert_eq!(agg.active_session_count(), 1);

    // 模拟 ETW 丢掉了 javaw.exe (5002) 的 ProcessStop 事件：靠 OS 存活对账自动兜底收口！
    agg.reconcile_process_liveness(t0 + 25_000, |pid| pid != 5002);
    let exit_msgs = agg.tick(t0 + 26_100);
    assert!(exit_msgs.iter().any(|m| matches!(
        m,
        DaemonToAgent::GameSessionExited { game_id, .. } if game_id == "mc-modpack"
    )));
    assert_eq!(agg.active_session_count(), 0);
}
