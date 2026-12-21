#[cfg(windows)]
use crate::events::{
    EtwEventSource, RawKernelEvent, SensorError, ETW_SESSION_NAME, KERNEL_FILE_KEYWORDS,
    KERNEL_FILE_PROVIDER_GUID, KERNEL_PROCESS_KEYWORDS, KERNEL_PROCESS_PROVIDER_GUID,
    KERNEL_REGISTRY_KEYWORDS, KERNEL_REGISTRY_PROVIDER_GUID,
};
#[cfg(windows)]
use crossbeam_channel::Sender;
#[cfg(windows)]
use ferrisetw::parser::Parser;
#[cfg(windows)]
use ferrisetw::provider::Provider;
#[cfg(windows)]
use ferrisetw::schema_locator::SchemaLocator;
#[cfg(windows)]
use ferrisetw::trace::{TraceTrait, UserTrace};
#[cfg(windows)]
use ferrisetw::EventRecord;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::Arc;
#[cfg(windows)]
use std::thread::JoinHandle;
#[cfg(windows)]
use std::time::{SystemTime, UNIX_EPOCH};

/// 真实 Windows 纯内存三合一实时 ETW 传感器（零 `.etl` 落盘，零 `logman` 子进程）
#[cfg(windows)]
pub struct WindowsLiveEtwSource {
    session_name: String,
    io_enabled: Arc<AtomicBool>,
    trace: Option<UserTrace>,
    worker: Option<JoinHandle<()>>,
}

#[cfg(windows)]
impl WindowsLiveEtwSource {
    pub fn new() -> Self {
        Self::with_session_name(ETW_SESSION_NAME)
    }

    pub fn with_session_name(session_name: impl Into<String>) -> Self {
        Self {
            session_name: session_name.into(),
            io_enabled: Arc::new(AtomicBool::new(false)),
            trace: None,
            worker: None,
        }
    }
}

#[cfg(windows)]
impl Default for WindowsLiveEtwSource {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl EtwEventSource for WindowsLiveEtwSource {
    fn start(&mut self, sink: Sender<RawKernelEvent>) -> Result<(), SensorError> {
        // 先停止任何上次异常崩溃残留的同名 ETW 会话
        let _ = ferrisetw::trace::stop_trace_by_name(&self.session_name);

        let proc_sink = sink.clone();
        let proc_provider = Provider::by_guid(KERNEL_PROCESS_PROVIDER_GUID)
            .any(KERNEL_PROCESS_KEYWORDS)
            .add_callback(move |record: &EventRecord, schema_locator: &SchemaLocator| {
                handle_process_event(record, schema_locator, &proc_sink);
            })
            .build();

        let file_sink = sink.clone();
        let file_gate = self.io_enabled.clone();
        let file_provider = Provider::by_guid(KERNEL_FILE_PROVIDER_GUID)
            .any(KERNEL_FILE_KEYWORDS)
            .add_callback(move |record: &EventRecord, schema_locator: &SchemaLocator| {
                if !file_gate.load(Ordering::Relaxed) {
                    return;
                }
                handle_file_event(record, schema_locator, &file_sink);
            })
            .build();

        let reg_sink = sink;
        let reg_gate = self.io_enabled.clone();
        let reg_provider = Provider::by_guid(KERNEL_REGISTRY_PROVIDER_GUID)
            .any(KERNEL_REGISTRY_KEYWORDS)
            .add_callback(move |record: &EventRecord, schema_locator: &SchemaLocator| {
                if !reg_gate.load(Ordering::Relaxed) {
                    return;
                }
                handle_registry_event(record, schema_locator, &reg_sink);
            })
            .build();

        let (trace, trace_handle) = UserTrace::new()
            .named(self.session_name.clone())
            .enable(proc_provider)
            .enable(file_provider)
            .enable(reg_provider)
            .start()
            .map_err(|e| SensorError::EtwStartFailed(format!("{e:?}")))?;

        let worker = std::thread::Builder::new()
            .name("etw-live-process".into())
            .spawn(move || {
                let _ = UserTrace::process_from_handle(trace_handle);
            })
            .map_err(|e| SensorError::EtwStartFailed(format!("spawn etw thread: {e}")))?;

        self.trace = Some(trace);
        self.worker = Some(worker);
        Ok(())
    }

    fn set_io_providers_enabled(&mut self, enabled: bool) -> Result<(), SensorError> {
        self.io_enabled.store(enabled, Ordering::Relaxed);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SensorError> {
        self.io_enabled.store(false, Ordering::Relaxed);
        if let Some(trace) = self.trace.take() {
            let _ = trace.stop();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        Ok(())
    }

    fn supports_os_pid_liveness_probe(&self) -> bool {
        true
    }
}

#[cfg(windows)]
fn handle_process_event(
    record: &EventRecord,
    schema_locator: &SchemaLocator,
    sink: &Sender<RawKernelEvent>,
) {
    let event_id = record.event_id();
    if event_id != 1 && event_id != 2 {
        return;
    }
    let ts_ms = now_unix_ms();
    let Ok(schema) = schema_locator.event_schema(record) else {
        if event_id == 2 {
            let header_pid = record.process_id();
            if header_pid > 4 {
                let _ = sink.try_send(RawKernelEvent::ProcessStop {
                    ts_ms,
                    pid: header_pid,
                    exit_code: 0,
                });
            }
        }
        return;
    };
    let parser = Parser::create(record, &schema);

    if event_id == 1 {
        let pid: u32 = parser
            .try_parse::<u32>("ProcessID")
            .ok()
            .filter(|&v| v > 0)
            .unwrap_or_else(|| record.process_id());
        let ppid: u32 = parser.try_parse("ParentProcessID").unwrap_or(0);
        let session_id: u32 = parser.try_parse("SessionID").unwrap_or(0);
        let image_nt_path: String = parser.try_parse("ImageName").unwrap_or_default();
        if !image_nt_path.is_empty() {
            let _ = sink.try_send(RawKernelEvent::ProcessStart {
                ts_ms,
                pid,
                ppid,
                session_id,
                image_nt_path,
            });
        }
    } else if event_id == 2 {
        let pid: u32 = parser
            .try_parse::<u32>("ProcessID")
            .ok()
            .filter(|&v| v > 0)
            .unwrap_or_else(|| record.process_id());
        let exit_code: i32 = parser.try_parse("ExitCode").unwrap_or(0);
        if pid > 0 {
            let _ = sink.try_send(RawKernelEvent::ProcessStop {
                ts_ms,
                pid,
                exit_code,
            });
        }
    }
}

#[cfg(windows)]
fn handle_file_event(
    record: &EventRecord,
    schema_locator: &SchemaLocator,
    sink: &Sender<RawKernelEvent>,
) {
    let pid = record.process_id();
    if pid == 0 {
        return;
    }
    let Ok(schema) = schema_locator.event_schema(record) else {
        return;
    };
    let parser = Parser::create(record, &schema);
    let ts_ms = now_unix_ms();
    let file_obj: u64 = parser.try_parse("FileObject").unwrap_or(0);

    match record.event_id() {
        // Create (12) / NameCreate (10)
        10 | 12 => {
            let nt_path: String = parser
                .try_parse("FileName")
                .or_else(|_| parser.try_parse("OpenPath"))
                .unwrap_or_default();
            let create_disposition: u32 = parser.try_parse("CreateOptions").unwrap_or(0);
            if !nt_path.is_empty() && file_obj != 0 {
                let _ = sink.try_send(RawKernelEvent::FileCreate {
                    ts_ms,
                    pid,
                    file_obj,
                    nt_path,
                    create_disposition,
                });
            }
        }
        // Read (15)
        15 => {
            let bytes: u32 = parser.try_parse("IOSize").unwrap_or(0);
            if file_obj != 0 && bytes > 0 {
                let _ = sink.try_send(RawKernelEvent::FileRead {
                    ts_ms,
                    pid,
                    file_obj,
                    bytes,
                });
            }
        }
        // Write (16)
        16 => {
            let bytes: u32 = parser.try_parse("IOSize").unwrap_or(0);
            if file_obj != 0 && bytes > 0 {
                let _ = sink.try_send(RawKernelEvent::FileWrite {
                    ts_ms,
                    pid,
                    file_obj,
                    bytes,
                });
            }
        }
        // RenamePath (27) / Rename (19)
        19 | 27 => {
            let new_nt_path: String = parser
                .try_parse("FileName")
                .or_else(|_| parser.try_parse("FilePath"))
                .unwrap_or_default();
            if !new_nt_path.is_empty() && file_obj != 0 {
                let _ = sink.try_send(RawKernelEvent::FileRename {
                    ts_ms,
                    pid,
                    file_obj,
                    new_nt_path,
                });
            }
        }
        // DeletePath (26) / SetDelete (20)
        20 | 26 if file_obj != 0 => {
            let _ = sink.try_send(RawKernelEvent::FileDelete {
                ts_ms,
                pid,
                file_obj,
            });
        }
        // Cleanup (13) / Close (14)
        13 | 14 if file_obj != 0 => {
            let _ = sink.try_send(RawKernelEvent::FileClose {
                ts_ms,
                pid,
                file_obj,
            });
        }
        _ => {}
    }
}

#[cfg(windows)]
fn handle_registry_event(
    record: &EventRecord,
    schema_locator: &SchemaLocator,
    sink: &Sender<RawKernelEvent>,
) {
    let pid = record.process_id();
    if pid == 0 {
        return;
    }
    let Ok(schema) = schema_locator.event_schema(record) else {
        return;
    };
    let parser = Parser::create(record, &schema);
    let ts_ms = now_unix_ms();

    // SetValueKey (5) / DeleteValueKey (6)
    match record.event_id() {
        5 => {
            let key_nt_path: String = parser
                .try_parse("KeyName")
                .or_else(|_| parser.try_parse("RelativeName"))
                .unwrap_or_default();
            let value_name: String = parser.try_parse("ValueName").unwrap_or_default();
            let value_type: u32 = parser.try_parse("Type").unwrap_or(0);
            let data_len: u32 = parser.try_parse("DataSize").unwrap_or(0);
            if !key_nt_path.is_empty() {
                let _ = sink.try_send(RawKernelEvent::RegSetValue {
                    ts_ms,
                    pid,
                    key_nt_path,
                    value_name,
                    value_type,
                    data_len,
                });
            }
        }
        6 => {
            let key_nt_path: String = parser
                .try_parse("KeyName")
                .or_else(|_| parser.try_parse("RelativeName"))
                .unwrap_or_default();
            let value_name: String = parser.try_parse("ValueName").unwrap_or_default();
            if !key_nt_path.is_empty() {
                let _ = sink.try_send(RawKernelEvent::RegDeleteVal {
                    ts_ms,
                    pid,
                    key_nt_path,
                    value_name,
                });
            }
        }
        _ => {}
    }
}

#[cfg(windows)]
fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
