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

#[test]
fn process_stop_flushes_dirty_open_handles_and_blocks_pid_reuse_hijack() {
    let mut agg = TelemetryAggregator::new(
        "S-1-5-21-1001",
        test_mapper(),
        AggregatorConfig {
            short_session_threshold_ms: 5_000,
            launcher_handoff_window_ms: 180_000,
            normal_exit_flush_ms: 1_000,
            batch_flush_interval_ms: 200,
            max_buffered_events: 128,
        },
    );
    agg.update_watchlist(vec![WatchlistEntry {
        game_id: "pid-reuse-game".into(),
        executable_paths: vec![r"D:\Games\Reuse\Game.exe".into()],
        install_root: r"D:\Games\Reuse".into(),
        default_mode: SessionCaptureMode::GuardAndAdapt,
        protected_file_prefixes: vec![],
        protected_registry_prefixes: vec![],
    }]);

    let t0 = 1_700_000_000_000i64;
    let _ = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0,
        pid: 7000,
        ppid: 100,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume4\Games\Reuse\Game.exe".into(),
    });
    let _ = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 100,
        pid: 7001,
        ppid: 7000,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume4\Games\Reuse\SubWorker.exe".into(),
    });

    // 子进程 7001 写入退出存档后未收到 FileClose 即触发 ProcessStop
    let _ = agg.ingest(RawKernelEvent::FileCreate {
        ts_ms: t0 + 6_000,
        pid: 7001,
        file_obj: 0xAA,
        nt_path: r"\Device\HarddiskVolume4\Games\Reuse\saves\exit_auto.sav".into(),
        create_disposition: 1, // FILE_OPEN -> ModifyInPlace
    });
    let _ = agg.ingest(RawKernelEvent::FileWrite {
        ts_ms: t0 + 6_050,
        pid: 7001,
        file_obj: 0xAA,
        bytes: 4096,
    });
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 6_100,
        pid: 7001,
        exit_code: 0,
    });

    // 200ms 冲刷后必须收到刚才未显式 FileClose 的脏句柄事件（绝不可被静默丢弃）
    let flushed = agg.tick(t0 + 6_400);
    assert!(
        flushed.iter().any(|m| matches!(
            m,
            DaemonToAgent::FileActivityBatch { events, .. }
                if events.iter().any(|e| e.dos_path.ends_with("exit_auto.sav")
                    && e.op == gamesaver_ipc_proto::FileSemanticOp::ModifyInPlace)
        )),
        "ProcessStop must finalize unclosed dirty handles instead of dropping them: {flushed:?}"
    );

    // Windows 复用已退出 PID 7001 给无关进程，其拉起子进程不得劫持游戏会话或阻塞退出
    let reused_child = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 7_000,
        pid: 9999,
        ppid: 7001,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume4\Games\Reuse\FakeReuse.exe".into(),
    });
    assert!(
        reused_child.is_empty(),
        "exited PID 7001 must be removed from pid_to_session immediately to stop PID reuse hijacking"
    );

    // 主进程 7000 退出后会话应干净结束
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 8_000,
        pid: 7000,
        exit_code: 0,
    });
    let exited = agg.tick(t0 + 9_100);
    assert!(exited.iter().any(|m| matches!(
        m,
        DaemonToAgent::GameSessionExited { game_id, total_file_events: 1, .. }
            if game_id == "pid-reuse-game"
    )));
    assert_eq!(agg.active_session_count(), 0);
}

#[cfg(windows)]
#[test]
fn windows_etw_event_id_disposition_and_registry_handle_cache_regressions() {
    use gamesaver_etw_sensor::{
        extract_create_disposition, is_file_delete_event_id, RegistryKeyHandleCache,
        KERNEL_REGISTRY_KEYWORDS,
    };

    // 1. CreateOptions 高 8 位提取 CreateDisposition：FILE_OPEN(1) 不得误判为 CreateNew
    assert_eq!(extract_create_disposition(0x0100_0020), 1);
    assert_eq!(extract_create_disposition(0x0200_0020), 2);
    assert_eq!(extract_create_disposition(0x0500_0000), 5);

    // 2. SetDelete(18) / DeletePath(26) 才是删除；DirEnum(20) 绝非删除
    assert!(is_file_delete_event_id(18));
    assert!(is_file_delete_event_id(26));
    assert!(!is_file_delete_event_id(20));

    // 3. Registry Keywords 启用 Close/Set/DeleteValue/Create/Open 且关闭高频 QueryValueKey/EnumerateKey
    assert_eq!(KERNEL_REGISTRY_KEYWORDS, 0x3301);
    assert_eq!(KERNEL_REGISTRY_KEYWORDS & 0x0400, 0);
    assert_eq!(KERNEL_REGISTRY_KEYWORDS & 0x0800, 0);

    // 4. KeyObject 句柄缓存正确解析 SetValueKey(5) 的空 KeyName 并在 CloseKey(13) 时清理
    let mut cache = RegistryKeyHandleCache::default();
    cache.on_open_or_create(
        0x100,
        0,
        "",
        r"\REGISTRY\USER\S-1-5-21-1001\Software\Studio",
    );
    cache.on_open_or_create(0x200, 0x100, "", "MyUnityGame");
    assert_eq!(
        cache.resolve_for_value_op(0x200, ""),
        r"\REGISTRY\USER\S-1-5-21-1001\Software\Studio\MyUnityGame"
    );
    cache.on_close(0x200);
    assert_eq!(cache.resolve_for_value_op(0x200, ""), "");
}

#[test]
fn large_file_burst_is_chunked_under_256_events_per_ipc_batch() {
    let mut agg = TelemetryAggregator::new(
        "S-1-5-21-1001",
        test_mapper(),
        AggregatorConfig {
            batch_flush_interval_ms: 5_000,
            max_buffered_events: 4_096,
            ..AggregatorConfig::default()
        },
    );
    let t0 = 1_700_000_000_000i64;
    let _ = agg.attach_game_session("chunk-game", 5555, SessionCaptureMode::FullLearning, t0);

    for i in 0..600u64 {
        let ts = t0 + 10 + i as i64;
        let _ = agg.ingest(RawKernelEvent::FileCreate {
            ts_ms: ts,
            pid: 5555,
            file_obj: 1_000 + i,
            nt_path: format!(r"\Device\HarddiskVolume3\Temp\burst_{i}.sav"),
            create_disposition: 2,
        });
        let _ = agg.ingest(RawKernelEvent::FileWrite {
            ts_ms: ts,
            pid: 5555,
            file_obj: 1_000 + i,
            bytes: 128,
        });
        let _ = agg.ingest(RawKernelEvent::FileClose {
            ts_ms: ts,
            pid: 5555,
            file_obj: 1_000 + i,
        });
    }

    let msgs = agg.tick(t0 + 6_000);
    let mut batches = 0usize;
    let mut total = 0usize;
    for msg in msgs {
        if let DaemonToAgent::FileActivityBatch { events, .. } = msg {
            assert!(
                events.len() <= 256,
                "IPC batch chunk must stay <= 256 events, got {}",
                events.len()
            );
            batches += 1;
            total += events.len();
        }
    }
    assert_eq!(total, 600);
    assert_eq!(batches, 3);
}

#[test]
fn sensor_drops_nwjs_spelling_and_ime_registry_noise_before_ipc() {
    let mapper = test_mapper();
    let sid = "S-1-5-21-1001";
    for noisy in [
        r"\REGISTRY\USER\S-1-5-21-1001\Software\Microsoft\Spelling\Dictionaries",
        r"\REGISTRY\USER\S-1-5-21-1001\Software\nwjs\BLBeacon",
        r"\REGISTRY\USER\S-1-5-21-1001\Software\nwjs\StabilityMetrics",
        r"\REGISTRY\USER\S-1-5-21-1001\Software\Tencent\WeType",
    ] {
        assert!(
            mapper.normalize_user_registry_path(noisy, sid).is_none(),
            "runtime noise registry key `{noisy}` must be dropped at ETW sensor"
        );
    }
    assert_eq!(
        mapper
            .normalize_user_registry_path(
                r"\REGISTRY\USER\S-1-5-21-1001\Software\HT3Studio\DreamOfLadyZombie",
                sid
            )
            .as_deref(),
        Some(r"<hkcu>\Software\HT3Studio\DreamOfLadyZombie")
    );
}

#[test]
fn portable_sfx_temp_child_and_electron_grandchildren_are_tracked_while_temp_unpack_noise_is_filtered() {
    let mut agg = TelemetryAggregator::new(
        "S-1-5-21-1001",
        NtPathMapper::from_pairs([
            (r"\Device\HarddiskVolume3", "C:"),
            (r"\Device\HarddiskVolume5", "E:"),
        ]),
        AggregatorConfig {
            short_session_threshold_ms: 15_000,
            launcher_handoff_window_ms: 180_000,
            normal_exit_flush_ms: 1_000,
            batch_flush_interval_ms: 200,
            max_buffered_events: 128,
        },
    );

    agg.update_watchlist(vec![WatchlistEntry {
        game_id: "dokidoki-massage-12a1f640".into(),
        executable_paths: vec![
            r"E:\GAMEsaver2games\dokidoki-massage-12a1f640\DokiDoki-Massage-Portable.exe".into(),
        ],
        install_root: r"E:\GAMEsaver2games\dokidoki-massage-12a1f640".into(),
        default_mode: SessionCaptureMode::FullLearning,
        protected_file_prefixes: vec![],
        protected_registry_prefixes: vec![],
    }]);

    let t0 = 1_797_950_000_000i64;

    // 1. 平台内启动 NSIS 便携版封装入口（PID 8000）
    let started = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0,
        pid: 8000,
        ppid: 400,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume5\GAMEsaver2games\dokidoki-massage-12a1f640\DokiDoki-Massage-Portable.exe".into(),
    });
    assert!(matches!(
        started.first(),
        Some(DaemonToAgent::GameSessionStarted { game_id, .. }) if game_id == "dokidoki-massage-12a1f640"
    ));

    // 2. 便携壳向 AppData\Local\Temp\2z8kx 解压大量 .dll/.pak/.asar：必须前置丢弃，绝不冲爆 128 上限缓冲
    for i in 0..300u64 {
        let ts = t0 + 10 + i as i64;
        let _ = agg.ingest(RawKernelEvent::FileCreate {
            ts_ms: ts,
            pid: 8000,
            file_obj: 100 + i,
            nt_path: format!(
                r"\Device\HarddiskVolume3\Users\Player\AppData\Local\Temp\2z8kx\resources\chunk_{i}.pak"
            ),
            create_disposition: 2,
        });
        let _ = agg.ingest(RawKernelEvent::FileWrite {
            ts_ms: ts,
            pid: 8000,
            file_obj: 100 + i,
            bytes: 65536,
        });
        let _ = agg.ingest(RawKernelEvent::FileClose {
            ts_ms: ts,
            pid: 8000,
            file_obj: 100 + i,
        });
    }

    // 3. 便携壳拉起位于 %TEMP%\2z8kx 的真正 Electron 主进程（PID 8001）及其渲染孙进程（PID 8002）
    let child_out = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 2_000,
        pid: 8001,
        ppid: 8000,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume3\Users\Player\AppData\Local\Temp\2z8kx\DokiDoki Massage.exe".into(),
    });
    assert!(
        matches!(
            child_out.first(),
            Some(DaemonToAgent::ProcessTreeUpdated { added_pids, .. }) if added_pids[0].pid == 8001
        ),
        "portable SFX child in AppData\\Local\\Temp must be tracked, got: {child_out:?}"
    );

    let grandchild_out = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 2_500,
        pid: 8002,
        ppid: 8001,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume3\Users\Player\AppData\Local\Temp\2z8kx\DokiDoki Massage.exe".into(),
    });
    assert!(matches!(
        grandchild_out.first(),
        Some(DaemonToAgent::ProcessTreeUpdated { added_pids, .. }) if added_pids[0].pid == 8002
    ));

    // 黑名单外部程序（即便在 Temp 或其他目录）依然必须严格忽略
    let ignored_cmd = agg.ingest(RawKernelEvent::ProcessStart {
        ts_ms: t0 + 2_600,
        pid: 8003,
        ppid: 8001,
        session_id: 1,
        image_nt_path: r"\Device\HarddiskVolume3\Users\Player\AppData\Local\Temp\2z8kx\msedge.exe".into(),
    });
    assert!(ignored_cmd.is_empty());

    // 4. Electron 写入 GPUCache / DawnCache（前置丢弃）与真实存档 saves.json（精准捕获！）
    for (idx, noisy_nt) in [
        r"\Device\HarddiskVolume3\Users\Player\AppData\Roaming\dokidoki-massage\GPUCache\data_3",
        r"\Device\HarddiskVolume3\Users\Player\AppData\Roaming\dokidoki-massage\DawnCache\data_1",
        r"\Device\HarddiskVolume3\Users\Player\AppData\Roaming\dokidoki-massage\Code Cache\js\index",
    ]
    .iter()
    .enumerate()
    {
        let fobj = 900 + idx as u64;
        let _ = agg.ingest(RawKernelEvent::FileCreate {
            ts_ms: t0 + 10_000,
            pid: 8002,
            file_obj: fobj,
            nt_path: (*noisy_nt).into(),
            create_disposition: 2,
        });
        let _ = agg.ingest(RawKernelEvent::FileWrite {
            ts_ms: t0 + 10_010,
            pid: 8002,
            file_obj: fobj,
            bytes: 8192,
        });
        let _ = agg.ingest(RawKernelEvent::FileClose {
            ts_ms: t0 + 10_020,
            pid: 8002,
            file_obj: fobj,
        });
    }

    let _ = agg.ingest(RawKernelEvent::FileCreate {
        ts_ms: t0 + 60_000,
        pid: 8001,
        file_obj: 0x5A7E,
        nt_path: r"\Device\HarddiskVolume3\Users\Player\AppData\Roaming\dokidoki-massage\saves\saves.json".into(),
        create_disposition: 5,
    });
    let _ = agg.ingest(RawKernelEvent::FileWrite {
        ts_ms: t0 + 60_010,
        pid: 8001,
        file_obj: 0x5A7E,
        bytes: 753_832,
    });
    let _ = agg.ingest(RawKernelEvent::FileClose {
        ts_ms: t0 + 60_020,
        pid: 8001,
        file_obj: 0x5A7E,
    });

    let flushed = agg.tick(t0 + 60_400);
    let file_batch = flushed
        .iter()
        .find_map(|m| match m {
            DaemonToAgent::FileActivityBatch { events, .. } => Some(events),
            _ => None,
        })
        .expect("saves.json batch must be captured without overflow");
    assert_eq!(file_batch.len(), 1);
    assert!(file_batch[0].dos_path.ends_with(r"dokidoki-massage\saves\saves.json"));

    // 5. 若便携外壳 8000 先退，只要 8001/8002 仍在运行，会话绝不可提前结束
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 61_000,
        pid: 8000,
        exit_code: 0,
    });
    assert!(agg.tick(t0 + 65_000).is_empty());
    assert_eq!(agg.active_session_count(), 1);

    // 真实 Electron 进程全部退出后正常收口，且无 TelemetryGap
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 70_000,
        pid: 8002,
        exit_code: 0,
    });
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 70_100,
        pid: 8001,
        exit_code: 0,
    });
    let exited = agg.tick(t0 + 71_500);
    assert!(exited.iter().any(|m| matches!(
        m,
        DaemonToAgent::GameSessionExited {
            game_id,
            total_file_events: 1,
            had_telemetry_gap: false,
            ..
        } if game_id == "dokidoki-massage-12a1f640"
    )));
}

#[test]
fn local_non_launcher_short_session_exits_promptly_and_adopts_warm_start_descendants() {
    use gamesaver_etw_sensor::OsProcessSnapshot;

    let mut agg = TelemetryAggregator::new(
        "S-1-5-21-1001",
        NtPathMapper::from_pairs([
            (r"\Device\HarddiskVolume3", "C:"),
            (r"\Device\HarddiskVolume7", "E:"),
        ]),
        AggregatorConfig::default(),
    );

    agg.update_watchlist(vec![WatchlistEntry {
        game_id: "lovelymoment-414d2c10".into(),
        executable_paths: vec![
            r"E:\GAMEsaver2games\lovelymoment-414d2c10\人妻LovelyMoment.exe".into(),
        ],
        install_root: r"E:\GAMEsaver2games\lovelymoment-414d2c10".into(),
        default_mode: SessionCaptureMode::GuardAndAdapt,
        protected_file_prefixes: vec![],
        protected_registry_prefixes: vec![],
    }]);

    let t0 = 1_797_954_125_000i64;

    // 1. 平台内 Attach 后立即补采已先于 IPC 派生的 Electron 暖启动子进程（同时忽略外部浏览器）
    let started = agg.attach_game_session(
        "lovelymoment-414d2c10",
        9100,
        SessionCaptureMode::GuardAndAdapt,
        t0,
    );
    assert_eq!(started.len(), 1);
    let adopted = agg.adopt_existing_descendants(
        9100,
        &[
            OsProcessSnapshot {
                pid: 9101,
                ppid: 9100,
                image_dos_path: r"E:\GAMEsaver2games\lovelymoment-414d2c10\人妻LovelyMoment.exe"
                    .into(),
            },
            OsProcessSnapshot {
                pid: 9102,
                ppid: 9100,
                image_dos_path: r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
                    .into(),
            },
        ],
        t0 + 20,
    );
    assert_eq!(adopted.len(), 1, "only game child 9101 should be adopted, not msedge.exe");
    assert!(matches!(
        &adopted[0],
        DaemonToAgent::ProcessTreeUpdated { added_pids, .. } if added_pids[0].pid == 9101
    ));

    // 2. 玩家仅打开 8 秒就退出（< 15s）：本地非启动器单机游戏绝不可卡在 180s 宽限期，2 秒后立即收口！
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 8_000,
        pid: 9101,
        exit_code: 0,
    });
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t0 + 8_100,
        pid: 9100,
        exit_code: 0,
    });
    let exited = agg.tick(t0 + 10_200);
    assert!(
        exited.iter().any(|m| matches!(
            m,
            DaemonToAgent::GameSessionExited { game_id, .. } if game_id == "lovelymoment-414d2c10"
        )),
        "8s local single-player session must exit in 2s instead of 180s handoff, got: {exited:?}"
    );
    assert_eq!(agg.active_session_count(), 0);

    // 3. 即使本地单机游戏在 1 秒内异常闪退，最多也只宽限 5 秒（绝不卡死 3 分钟）
    let t1 = t0 + 20_000;
    let _ = agg.attach_game_session(
        "lovelymoment-414d2c10",
        9200,
        SessionCaptureMode::GuardAndAdapt,
        t1,
    );
    let _ = agg.ingest(RawKernelEvent::ProcessStop {
        ts_ms: t1 + 1_000,
        pid: 9200,
        exit_code: 1,
    });
    assert!(agg.tick(t1 + 4_000).is_empty(), "should still wait short 5s grace at +3s");
    let crash_exited = agg.tick(t1 + 6_200);
    assert!(
        crash_exited.iter().any(|m| matches!(
            m,
            DaemonToAgent::GameSessionExited { game_id, .. } if game_id == "lovelymoment-414d2c10"
        )),
        "1s local crash must exit after 5s bounded grace, not 180s"
    );
    assert_eq!(agg.active_session_count(), 0);
}
