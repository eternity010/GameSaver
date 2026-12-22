use super::process_filter::{
    is_obvious_sensor_noise, is_unconditional_sensor_noise, normalize_dos_lower, path_is_under,
};
use super::{ActiveSessionState, OpenFileState, TelemetryAggregator, MAX_EVENTS_PER_IPC_BATCH};
use gamesaver_ipc_proto::{
    DaemonToAgent, FileSemanticOp, GapReason, NormalizedFileEvent, NormalizedRegistryEvent,
    SessionCaptureMode,
};

const MAX_RECENT_WRITTEN_PATHS: usize = 8_192;

impl TelemetryAggregator {
    pub(super) fn finalize_closed_file(
        &mut self,
        ts_ms: i64,
        pid: u32,
        st: OpenFileState,
        out: &mut Vec<DaemonToAgent>,
    ) {
        if let Some(target_dos) = st.renamed_to {
            let src_lower = normalize_dos_lower(&st.dos_path);
            let prev = self.recent_written_paths.remove(&(pid, src_lower));
            let write_bytes = if st.write_bytes > 0 {
                st.write_bytes
            } else {
                prev.map(|(_, b, _)| b).unwrap_or(0)
            };
            let was_rmw = st.was_read_before_write || prev.map(|(_, _, r)| r).unwrap_or(false);
            let ev = NormalizedFileEvent {
                ts_ms,
                pid,
                dos_path: target_dos,
                op: FileSemanticOp::AtomicReplace,
                write_bytes,
                was_read_before_write: was_rmw,
            };
            self.push_file_event(pid, ev, out);
            return;
        }

        if st.deleted {
            let ev = NormalizedFileEvent {
                ts_ms,
                pid,
                dos_path: st.dos_path,
                op: FileSemanticOp::Delete,
                write_bytes: 0,
                was_read_before_write: false,
            };
            self.push_file_event(pid, ev, out);
            return;
        }

        if st.write_bytes == 0 {
            return;
        }

        let dos_lower = normalize_dos_lower(&st.dos_path);
        if self.recent_written_paths.len() >= MAX_RECENT_WRITTEN_PATHS {
            self.recent_written_paths.clear();
        }
        self.recent_written_paths
            .insert((pid, dos_lower), (ts_ms, st.write_bytes, st.was_read_before_write));

        let op = if st.created {
            FileSemanticOp::CreateAndWrite
        } else {
            FileSemanticOp::ModifyInPlace
        };
        let ev = NormalizedFileEvent {
            ts_ms,
            pid,
            dos_path: st.dos_path,
            op,
            write_bytes: st.write_bytes,
            was_read_before_write: st.was_read_before_write,
        };
        self.push_file_event(pid, ev, out);
    }

    pub(super) fn push_file_event(
        &mut self,
        pid: u32,
        ev: NormalizedFileEvent,
        out: &mut Vec<DaemonToAgent>,
    ) {
        let Some(sid) = self.pid_to_session.get(&pid).cloned() else {
            return;
        };
        let Some(sess) = self.sessions.get_mut(&sid) else {
            return;
        };

        let lower = normalize_dos_lower(&ev.dos_path);
        match sess.mode {
            SessionCaptureMode::GuardAndAdapt => {
                let hits_protected = sess
                    .protected_file_prefixes
                    .iter()
                    .any(|p| path_is_under(&lower, p));
                if !hits_protected && is_obvious_sensor_noise(&lower) {
                    return;
                }
            }
            SessionCaptureMode::FullLearning => {
                if is_unconditional_sensor_noise(&lower) {
                    return;
                }
            }
        }

        if self.buffered_event_count >= self.config.max_buffered_events {
            if !sess.had_telemetry_gap {
                sess.had_telemetry_gap = true;
                out.push(DaemonToAgent::TelemetryGap {
                    session_id: Some(sid),
                    dropped_events: 1,
                    reason: GapReason::RingBufferOverflow,
                });
            }
            return;
        }

        sess.total_file_events += 1;
        sess.last_activity_ms = ev.ts_ms;
        sess.pending_files.push(ev);
        self.buffered_event_count += 1;
    }

    pub(super) fn push_registry_event(
        &mut self,
        pid: u32,
        ev: NormalizedRegistryEvent,
        out: &mut Vec<DaemonToAgent>,
    ) {
        let Some(sid) = self.pid_to_session.get(&pid).cloned() else {
            return;
        };
        let Some(sess) = self.sessions.get_mut(&sid) else {
            return;
        };

        if self.buffered_event_count >= self.config.max_buffered_events {
            if !sess.had_telemetry_gap {
                sess.had_telemetry_gap = true;
                out.push(DaemonToAgent::TelemetryGap {
                    session_id: Some(sid),
                    dropped_events: 1,
                    reason: GapReason::RingBufferOverflow,
                });
            }
            return;
        }

        sess.total_registry_events += 1;
        sess.last_activity_ms = ev.ts_ms;
        sess.pending_regs.push(ev);
        self.buffered_event_count += 1;
    }

    pub(super) fn drain_session_batches(
        &mut self,
        sess: &mut ActiveSessionState,
        out: &mut Vec<DaemonToAgent>,
    ) {
        if !sess.pending_files.is_empty() {
            self.buffered_event_count = self
                .buffered_event_count
                .saturating_sub(sess.pending_files.len());
            let all_files = std::mem::take(&mut sess.pending_files);
            for chunk in all_files.chunks(MAX_EVENTS_PER_IPC_BATCH) {
                out.push(DaemonToAgent::FileActivityBatch {
                    session_id: sess.session_id.clone(),
                    events: chunk.to_vec(),
                });
            }
        }
        if !sess.pending_regs.is_empty() {
            self.buffered_event_count = self
                .buffered_event_count
                .saturating_sub(sess.pending_regs.len());
            let all_regs = std::mem::take(&mut sess.pending_regs);
            for chunk in all_regs.chunks(MAX_EVENTS_PER_IPC_BATCH) {
                out.push(DaemonToAgent::RegistryActivityBatch {
                    session_id: sess.session_id.clone(),
                    events: chunk.to_vec(),
                });
            }
        }
    }
}
