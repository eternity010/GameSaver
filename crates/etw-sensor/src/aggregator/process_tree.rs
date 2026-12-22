use super::process_filter::{
    classify_child_process, extract_temp_unpack_root, is_launcher_like_executable,
    is_non_blocking_helper_exe, is_platform_launcher_exe, is_platform_library_path, path_is_under,
    ChildProcessRole,
};
use super::{ActiveSessionState, TelemetryAggregator};
use gamesaver_ipc_proto::{DaemonToAgent, ProcessNodeInfo};
use std::collections::HashSet;
use uuid::Uuid;

impl TelemetryAggregator {
    pub(super) fn handle_process_start(
        &mut self,
        ts_ms: i64,
        pid: u32,
        ppid: u32,
        dos_path: String,
        dos_lower: String,
        out: &mut Vec<DaemonToAgent>,
    ) {
        // 情况 A：父进程已在追踪进程树内（严格做边界隔离，防止 Steam/浏览器等外部常驻进程劫持会话寿命）
        if let Some(sid) = self.pid_to_session.get(&ppid).cloned() {
            if let Some(sess) = self.sessions.get_mut(&sid) {
                match classify_child_process(
                    &dos_lower,
                    &sess.install_root_lower,
                    &sess.extra_runtime_roots,
                    &sess.executable_paths_lower,
                ) {
                    ChildProcessRole::Ignore => {
                        if is_platform_launcher_exe(&dos_lower) {
                            sess.saw_platform_launcher_child = true;
                        }
                        return;
                    }
                    ChildProcessRole::NonBlockingTracked => {
                        if let Some(temp_root) = extract_temp_unpack_root(&dos_lower) {
                            if sess.extra_runtime_roots.len() < 16
                                && !sess.extra_runtime_roots.contains(&temp_root)
                            {
                                sess.extra_runtime_roots.push(temp_root);
                            }
                        }
                        sess.all_pids.insert(pid);
                        sess.last_activity_ms = ts_ms;
                        self.pid_to_session.insert(pid, sid.clone());
                        out.push(DaemonToAgent::ProcessTreeUpdated {
                            session_id: sid,
                            added_pids: vec![ProcessNodeInfo {
                                pid,
                                ppid,
                                image_path: dos_path,
                                started_at_ms: ts_ms,
                            }],
                        });
                    }
                    ChildProcessRole::Blocking => {
                        if let Some(temp_root) = extract_temp_unpack_root(&dos_lower) {
                            if sess.extra_runtime_roots.len() < 16
                                && !sess.extra_runtime_roots.contains(&temp_root)
                            {
                                sess.extra_runtime_roots.push(temp_root);
                            }
                        }
                        sess.all_pids.insert(pid);
                        sess.blocking_pids.insert(pid);
                        sess.handoff_deadline_ms = None;
                        sess.last_activity_ms = ts_ms;
                        self.pid_to_session.insert(pid, sid.clone());
                        out.push(DaemonToAgent::ProcessTreeUpdated {
                            session_id: sid,
                            added_pids: vec![ProcessNodeInfo {
                                pid,
                                ppid,
                                image_path: dos_path,
                                started_at_ms: ts_ms,
                            }],
                        });
                    }
                }
            }
            return;
        }

        let is_non_blocking_helper = is_non_blocking_helper_exe(&dos_lower);

        // 情况 B：存在正处于 Launcher Handoff 宽限态的同目录（含自解压临时目录）游戏会话
        let handoff_sid = self
            .sessions
            .values()
            .find(|s| {
                s.handoff_deadline_ms.is_some()
                    && ((!s.install_root_lower.is_empty()
                        && path_is_under(&dos_lower, &s.install_root_lower))
                        || s.extra_runtime_roots
                            .iter()
                            .any(|r| path_is_under(&dos_lower, r)))
            })
            .map(|s| s.session_id.clone());

        if let Some(sid) = handoff_sid {
            if let Some(sess) = self.sessions.get_mut(&sid) {
                sess.all_pids.insert(pid);
                if !is_non_blocking_helper {
                    sess.blocking_pids.insert(pid);
                    sess.handoff_deadline_ms = None;
                }
                sess.last_activity_ms = ts_ms;
                self.pid_to_session.insert(pid, sid.clone());
                out.push(DaemonToAgent::ProcessTreeUpdated {
                    session_id: sid,
                    added_pids: vec![ProcessNodeInfo {
                        pid,
                        ppid,
                        image_path: dos_path,
                        started_at_ms: ts_ms,
                    }],
                });
            }
            return;
        }

        // 情况 C：匹配 Watchlist 中已知游戏主程序（包括脱离平台从桌面/Steam 直接启动）
        if let Some(wl) = self
            .watchlist
            .iter()
            .find(|w| w.executable_paths.contains(&dos_lower))
            .cloned()
        {
            if let Some(existing_sid) = self
                .sessions
                .values()
                .find(|s| s.game_id == wl.game_id)
                .map(|s| s.session_id.clone())
            {
                if let Some(sess) = self.sessions.get_mut(&existing_sid) {
                    sess.all_pids.insert(pid);
                    if !is_non_blocking_helper {
                        sess.blocking_pids.insert(pid);
                        sess.handoff_deadline_ms = None;
                    }
                    self.pid_to_session.insert(pid, existing_sid.clone());
                    out.push(DaemonToAgent::ProcessTreeUpdated {
                        session_id: existing_sid,
                        added_pids: vec![ProcessNodeInfo {
                            pid,
                            ppid,
                            image_path: dos_path,
                            started_at_ms: ts_ms,
                        }],
                    });
                }
                return;
            }

            let session_id = Uuid::new_v4().to_string();
            let state = ActiveSessionState {
                session_id: session_id.clone(),
                game_id: wl.game_id.clone(),
                install_root_lower: wl.install_root.clone(),
                extra_runtime_roots: Vec::new(),
                executable_paths_lower: wl.executable_paths.clone(),
                mode: wl.default_mode,
                started_at_ms: ts_ms,
                blocking_pids: HashSet::from([pid]),
                all_pids: HashSet::from([pid]),
                saw_platform_launcher_child: false,
                handoff_deadline_ms: None,
                last_activity_ms: ts_ms,
                pending_files: Vec::new(),
                pending_regs: Vec::new(),
                last_flush_ms: ts_ms,
                total_file_events: 0,
                total_registry_events: 0,
                had_telemetry_gap: false,
                protected_file_prefixes: wl.protected_file_prefixes.clone(),
            };
            self.sessions.insert(session_id.clone(), state);
            self.pid_to_session.insert(pid, session_id.clone());
            out.push(DaemonToAgent::GameSessionStarted {
                session_id,
                game_id: wl.game_id,
                root_pid: pid,
                image_path: dos_path,
                started_at_ms: ts_ms,
                mode: wl.default_mode,
            });
        }
    }

    pub(super) fn handle_process_stop(
        &mut self,
        ts_ms: i64,
        pid: u32,
        out: &mut Vec<DaemonToAgent>,
    ) {
        // 进程退出前先冲刷该 PID 尚未收到 FileClose 的脏句柄，确保退出瞬间落盘的最后写入不丢失
        let open_keys: Vec<(u32, u64)> = self
            .open_files
            .keys()
            .filter(|(p, _)| *p == pid)
            .copied()
            .collect();
        for key in open_keys {
            if let Some(st) = self.open_files.remove(&key) {
                self.finalize_closed_file(ts_ms, pid, st, out);
            }
        }
        self.recent_written_paths.retain(|(p, _), _| *p != pid);

        // 立即摘除已退出 PID 的会话归属，彻底防止 Windows PID 复用劫持后续无关进程树
        let Some(sid) = self.pid_to_session.remove(&pid) else {
            return;
        };
        if let Some(sess) = self.sessions.get_mut(&sid) {
            sess.blocking_pids.remove(&pid);
            if sess.blocking_pids.is_empty() && sess.handoff_deadline_ms.is_none() {
                let runtime_ms = ts_ms - sess.started_at_ms;
                let needs_long_handoff = runtime_ms < self.config.short_session_threshold_ms
                    && (sess.saw_platform_launcher_child
                        || sess
                            .executable_paths_lower
                            .iter()
                            .any(|p| is_launcher_like_executable(p))
                        || is_platform_library_path(&sess.install_root_lower));
                let grace = if needs_long_handoff {
                    // 平台客户端重启转交（Steam/Epic 等）或启动器短命退出 -> 180s 宽限等待真游戏进程接管
                    self.config.launcher_handoff_window_ms
                } else if runtime_ms < 2_500 && sess.all_pids.len() <= 1 {
                    // 非平台本地单机程序极短命退出时仅做 5s 短宽限，既覆盖瞬时壳转交又杜绝 3 分钟假运行卡死
                    self.config
                        .normal_exit_flush_ms
                        .max(5_000)
                        .min(self.config.launcher_handoff_window_ms)
                } else {
                    self.config.normal_exit_flush_ms
                };
                sess.handoff_deadline_ms = Some(ts_ms + grace);
            }
        }
    }
}
