use crate::events::{
    emit_event, EVENT_DAEMON_STATUS_CHANGED, EVENT_RULE_SUGGESTION_READY, EVENT_SESSION_EXITED,
    EVENT_SESSION_HOT_SNAPSHOT, EVENT_SESSION_STARTED, EVENT_VAULT_WORKSPACE_CHANGED,
};
use crate::session_diagnostics::append_session_diagnostic;
use crate::state::{DaemonStatusView, DesktopAppState};
use gamesaver_ipc_proto::{AgentToDaemon, SessionCaptureMode};
use gamesaver_session_runtime::SessionNotification;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};

pub enum DaemonBridgeCommand {
    SendMessage(AgentToDaemon),
    SyncWatchlist,
    ReconnectNow,
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn emit_notifications(app: &AppHandle, notifications: Vec<SessionNotification>) {
    for n in notifications {
        match n {
            SessionNotification::SessionStarted {
                session_id,
                game_id,
                pid,
                mode,
            } => {
                emit_event(
                    app,
                    EVENT_SESSION_STARTED,
                    serde_json::json!({
                        "sessionId": session_id,
                        "gameId": game_id,
                        "pid": pid,
                        "mode": mode,
                    }),
                );
            }
            SessionNotification::HotSnapshotCommitted { game_id, snapshot } => {
                emit_event(
                    app,
                    EVENT_SESSION_HOT_SNAPSHOT,
                    serde_json::json!({
                        "gameId": game_id,
                        "snapshotId": snapshot.snapshot_id,
                        "createdAt": snapshot.created_at,
                        "storedBytes": snapshot.stored_bytes,
                    }),
                );
            }
            SessionNotification::ExitSnapshotCommitted {
                session_id,
                game_id,
                snapshot,
                diagnostics,
                ..
            } => {
                let state = app.state::<DesktopAppState>();
                let snap_id = snapshot.as_ref().map(|s| s.snapshot_id.clone());
                let committed = snapshot.is_some();
                let sync_branch = snapshot.as_ref().map(|s| s.branch_name.clone());
                append_session_diagnostic(
                    &state.data_root,
                    &session_id,
                    &game_id,
                    snap_id.as_deref(),
                    &diagnostics,
                );
                let learning_empty = diagnostics.mode == SessionCaptureMode::FullLearning
                    && diagnostics.suggested_scopes == 0;
                emit_event(
                    app,
                    EVENT_SESSION_EXITED,
                    serde_json::json!({
                        "sessionId": session_id,
                        "gameId": game_id,
                        "exitSnapshotId": snap_id,
                        "learningEmpty": learning_empty,
                        "trackedPidCount": diagnostics.tracked_pid_count,
                        "filteredNoiseCount": diagnostics.filtered_noise_count,
                    }),
                );
                if let Some(s) = snapshot {
                    emit_event(
                        app,
                        EVENT_VAULT_WORKSPACE_CHANGED,
                        serde_json::json!({
                            "gameId": game_id,
                            "headSnapshotId": s.snapshot_id,
                            "activeBranch": s.branch_name,
                        }),
                    );
                }
                if crate::commands::game_needs_exit_cloud_sync(&state, &game_id, committed) {
                    let branch = sync_branch
                        .or_else(|| state.vault.get_game(&game_id).ok().map(|g| g.active_branch))
                        .unwrap_or_else(|| "main".to_string());
                    let app_handle = app.clone();
                    let gid = game_id.clone();
                    tauri::async_runtime::spawn(async move {
                        let st = app_handle.state::<DesktopAppState>();
                        let _ = crate::commands::auto_sync_game_on_exit_inner(
                            Some(&app_handle),
                            &st,
                            &gid,
                            &branch,
                        )
                        .await;
                    });
                }
            }
            SessionNotification::RuleSuggestionReady {
                game_id,
                suggestion_id,
                confidence,
                scope_count,
                ..
            } => {
                emit_event(
                    app,
                    EVENT_RULE_SUGGESTION_READY,
                    serde_json::json!({
                        "gameId": game_id,
                        "suggestionId": suggestion_id,
                        "confidence": confidence,
                        "scopeCount": scope_count,
                    }),
                );
            }
            SessionNotification::HotSnapshotSkippedLocked { .. }
            | SessionNotification::HotSnapshotSkippedTorn { .. } => {}
        }
    }
}

pub(crate) fn emit_session_exit_error(
    app: &AppHandle,
    session_id: String,
    game_id: String,
    reason: String,
) {
    emit_event(
        app,
        EVENT_SESSION_EXITED,
        serde_json::json!({
            "sessionId": session_id,
            "gameId": game_id,
            "exitSnapshotId": null,
            "exitError": reason,
        }),
    );
}

fn update_status(app: &AppHandle, status: DaemonStatusView) {
    let state = app.state::<DesktopAppState>();
    *state.daemon_status.lock().unwrap() = status.clone();
    emit_event(app, EVENT_DAEMON_STATUS_CHANGED, status);
}

#[cfg(windows)]
pub fn spawn_daemon_bridge(app: AppHandle, cmd_rx: Receiver<DaemonBridgeCommand>) {
    use gamesaver_ipc_proto::{read_frame, write_frame, DaemonToAgent};
    use gamesaver_session_runtime::{is_process_alive, DaemonPipeClient};

    std::thread::Builder::new()
        .name("gamesaver-daemon-bridge".to_string())
        .spawn(move || {
            let mut watchlist_rev: u64 = 1;
            let mut heartbeat_seq: u64 = 1;

            loop {
                let mut connected_client = None;
                for attempt in 0..4 {
                    match DaemonPipeClient::connect_default(env!("CARGO_PKG_VERSION")) {
                        Ok(c) => {
                            connected_client = Some(c);
                            break;
                        }
                        Err(_) if attempt < 3 => {
                            std::thread::sleep(Duration::from_millis(300));
                        }
                        Err(_) => break,
                    }
                }
                let client = match connected_client {
                    Some(c) => c,
                    None => {
                        update_status(
                            &app,
                            DaemonStatusView {
                                status: "service_missing".to_string(),
                                ..DaemonStatusView::default()
                            },
                        );
                        // 等待 5 秒或收到手动 ReconnectNow 立即重试
                        let deadline = Instant::now() + Duration::from_secs(5);
                        while Instant::now() < deadline {
                            let rem = deadline.saturating_duration_since(Instant::now());
                            match cmd_rx.recv_timeout(rem.min(Duration::from_millis(500))) {
                                Ok(DaemonBridgeCommand::ReconnectNow) => break,
                                Ok(_) => {}
                                Err(mpsc::RecvTimeoutError::Timeout) => {}
                                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                            }
                        }
                        continue;
                    }
                };

                let mut current_status = DaemonStatusView {
                    status: "connected".to_string(),
                    version: Some(client.daemon_version.clone()),
                    rss_bytes: 0,
                    io_providers_active: client.providers.file || client.providers.registry,
                    verified_user_sid: Some(client.verified_user_sid.clone()),
                };
                update_status(&app, current_status.clone());

                let (mut reader, mut writer) = client.into_split();

                // 连接成功后立即下发当前全量 Watchlist、无锁对账断线期间已退出会话、并为仍存活会话补发 AttachGameSession
                {
                    let state = app.state::<DesktopAppState>();
                    let (entries, dead_tasks, reattach_cmds) = {
                        let mut orch = state.orchestrator.lock().unwrap();
                        let entries = orch.build_watchlist().unwrap_or_default();
                        let dead_tasks = orch.take_dead_sessions(is_process_alive);
                        let reattach_cmds = orch.build_reattach_commands(is_process_alive);
                        (entries, dead_tasks, reattach_cmds)
                    };
                    watchlist_rev += 1;
                    let _ = write_frame(
                        &mut writer,
                        &AgentToDaemon::UpdateWatchlist {
                            revision: watchlist_rev,
                            entries,
                        },
                    );
                    for attach in reattach_cmds {
                        let _ = write_frame(&mut writer, &attach);
                    }
                    for task in dead_tasks {
                        let sid = task.session_id().to_string();
                        let gid = task.game_id().to_string();
                        match gamesaver_session_runtime::SessionOrchestrator::finalize_exited_session_detached(
                            task,
                            now_unix_ms(),
                        ) {
                            Ok(notifs) => emit_notifications(&app, notifs),
                            Err(err) => emit_session_exit_error(&app, sid, gid, err.to_string()),
                        }
                    }
                }

                // 专用读线程，防止重叠管道读阻塞心跳、热快照滴答与控制指令发送
                let (ev_tx, ev_rx) = mpsc::channel::<DaemonToAgent>();
                let reader_thread = std::thread::Builder::new()
                    .name("gamesaver-daemon-reader".to_string())
                    .spawn(move || {
                        while let Ok(msg) = read_frame::<_, DaemonToAgent>(&mut reader) {
                            if ev_tx.send(msg).is_err() {
                                break;
                            }
                        }
                    });

                let mut last_tick = Instant::now();
                let mut last_heartbeat = Instant::now();
                let mut disconnected = false;
                let mut manual_reconnect = false;

                while !disconnected {
                    // 1. 处理 Daemon 推来的实时事件
                    loop {
                        match ev_rx.try_recv() {
                            Ok(DaemonToAgent::HeartbeatAck { rss_bytes, .. }) => {
                                current_status.rss_bytes = rss_bytes;
                                update_status(&app, current_status.clone());
                            }
                            Ok(DaemonToAgent::GameSessionExited {
                                session_id,
                                game_id,
                                ended_at_ms,
                                ..
                            }) => {
                                // 先在极短锁窗口摘出退出任务，释放 orchestrator 锁后再执行最多 15s 的退避重试与 GC
                                let state = app.state::<DesktopAppState>();
                                let detached = state
                                    .orchestrator
                                    .lock()
                                    .unwrap()
                                    .take_exited_session(&session_id);
                                if let Some(task) = detached {
                                    let app_bg = app.clone();
                                    std::thread::Builder::new()
                                        .name(format!("exit-finalize-{}", &session_id[..session_id.len().min(8)]))
                                        .spawn(move || {
                                            match gamesaver_session_runtime::SessionOrchestrator::finalize_exited_session_detached(
                                                task,
                                                ended_at_ms,
                                            ) {
                                                Ok(notifs) => emit_notifications(&app_bg, notifs),
                                                Err(err) => emit_session_exit_error(
                                                    &app_bg,
                                                    session_id,
                                                    game_id,
                                                    err.to_string(),
                                                ),
                                            }
                                        })
                                        .ok();
                                }
                            }
                            Ok(ev) => {
                                let state = app.state::<DesktopAppState>();
                                let res = state
                                    .orchestrator
                                    .lock()
                                    .unwrap()
                                    .handle_daemon_event(ev, now_unix_ms());
                                if let Ok(notifs) = res {
                                    emit_notifications(&app, notifs);
                                }
                            }
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                disconnected = true;
                                break;
                            }
                        }
                    }
                    if disconnected {
                        break;
                    }

                    // 2. 处理主线程发来的控制命令（超时 250ms 以推进热备防抖时钟）
                    match cmd_rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(DaemonBridgeCommand::SendMessage(msg)) => {
                            if write_frame(&mut writer, &msg).is_err() {
                                disconnected = true;
                            }
                        }
                        Ok(DaemonBridgeCommand::SyncWatchlist) => {
                            let state = app.state::<DesktopAppState>();
                            let entries = state
                                .orchestrator
                                .lock()
                                .unwrap()
                                .build_watchlist()
                                .unwrap_or_default();
                            watchlist_rev += 1;
                            if write_frame(
                                &mut writer,
                                &AgentToDaemon::UpdateWatchlist {
                                    revision: watchlist_rev,
                                    entries,
                                },
                            )
                            .is_err()
                            {
                                disconnected = true;
                            }
                        }
                        Ok(DaemonBridgeCommand::ReconnectNow) => {
                            manual_reconnect = true;
                            disconnected = true;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }

                    // 3. 每秒推进局内 5s 防抖自动热备
                    if last_tick.elapsed() >= Duration::from_secs(1) {
                        last_tick = Instant::now();
                        let state = app.state::<DesktopAppState>();
                        let notifs = state
                            .orchestrator
                            .lock()
                            .unwrap()
                            .poll_hot_snapshots(now_unix_ms())
                            .unwrap_or_default();
                        emit_notifications(&app, notifs);
                    }

                    // 4. 每 15 秒发送一次心跳，实时更新 Daemon RSS 并在断开时迅速重连
                    if last_heartbeat.elapsed() >= Duration::from_secs(15) {
                        last_heartbeat = Instant::now();
                        heartbeat_seq += 1;
                        if write_frame(
                            &mut writer,
                            &AgentToDaemon::Heartbeat { seq: heartbeat_seq },
                        )
                        .is_err()
                        {
                            disconnected = true;
                        }
                    }
                }

                // 主动取消读线程阻塞中的重叠 ReadFile 并等待回收旧管道句柄，
                // 避免 Arc<OwnedOverlappedPipe> 滞留导致单实例管道永久占用 (ERROR_PIPE_BUSY)
                writer.cancel_pending_io();
                drop(writer);
                if let Ok(handle) = reader_thread {
                    let _ = handle.join();
                }

                update_status(
                    &app,
                    DaemonStatusView {
                        status: "reconnecting".to_string(),
                        ..DaemonStatusView::default()
                    },
                );
                std::thread::sleep(if manual_reconnect {
                    Duration::from_millis(300)
                } else {
                    Duration::from_secs(2)
                });
            }
        })
        .ok();
}

#[cfg(not(windows))]
pub fn spawn_daemon_bridge(_app: AppHandle, _cmd_rx: Receiver<DaemonBridgeCommand>) {}
