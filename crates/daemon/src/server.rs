use crate::security::{current_process_rss_bytes, DaemonError};
use crossbeam_channel::{bounded, never, select, tick};
use gamesaver_etw_sensor::{
    is_os_pid_alive, snapshot_os_descendant_processes, AggregatorConfig, EtwEventSource,
    NtPathMapper, RawKernelEvent, TelemetryAggregator,
};
use gamesaver_ipc_proto::{
    read_frame, write_frame, ActiveProviders, AgentToDaemon, DaemonToAgent, IpcError,
    IPC_PROTOCOL_VERSION, PIPE_NAME,
};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct DaemonServerConfig {
    pub pipe_name: String,
    pub aggregator: AggregatorConfig,
    pub tick_interval: Duration,
    pub hello_timeout: Duration,
}

impl Default for DaemonServerConfig {
    fn default() -> Self {
        Self {
            pipe_name: PIPE_NAME.to_string(),
            aggregator: AggregatorConfig::default(),
            tick_interval: Duration::from_millis(100),
            hello_timeout: Duration::from_secs(5),
        }
    }
}

/// 协议会话主循环：可运行于真实 Windows Named Pipe，也可直接跑在内存双工流/测试管道上。
pub fn run_client_session<R, W>(
    reader: R,
    writer: W,
    verified_user_sid: String,
    mapper: NtPathMapper,
    etw_source: &mut dyn EtwEventSource,
    config: &DaemonServerConfig,
    shutdown: Arc<AtomicBool>,
) -> Result<(), DaemonError>
where
    R: Read + Send + 'static,
    W: Write,
{
    run_client_session_internal(
        reader,
        writer,
        verified_user_sid,
        mapper,
        etw_source,
        config,
        shutdown,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_client_session_internal<R, W>(
    mut reader: R,
    mut writer: W,
    verified_user_sid: String,
    mapper: NtPathMapper,
    etw_source: &mut dyn EtwEventSource,
    config: &DaemonServerConfig,
    shutdown: Arc<AtomicBool>,
    cancel_io: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<(), DaemonError>
where
    R: Read + Send + 'static,
    W: Write,
{
    let (cmd_tx, cmd_rx) = bounded::<Result<AgentToDaemon, IpcError>>(256);
    let reader_shutdown = shutdown.clone();
    let reader_thread = thread::spawn(move || {
        while !reader_shutdown.load(Ordering::Relaxed) {
            let msg = read_frame::<_, AgentToDaemon>(&mut reader);
            let is_err = msg.is_err();
            if cmd_tx.send(msg).is_err() || is_err {
                break;
            }
        }
    });

    let finish_reader = |cancel: &Option<Arc<dyn Fn() + Send + Sync>>,
                         handle: thread::JoinHandle<()>| {
        if let Some(c) = cancel {
            c();
            // 仅在存在真实取消通道（如 Windows Overlapped Pipe）时同步 join，确保句柄先关闭再重建管道
            let _ = handle.join();
        }
    };

    // 1. 首帧握手（有界超时 + 响应 shutdown，防止僵尸客户端永久挂死单实例服务端）
    let hello_deadline = Instant::now() + config.hello_timeout;
    let hello = loop {
        if shutdown.load(Ordering::Relaxed) {
            finish_reader(&cancel_io, reader_thread);
            return Ok(());
        }
        let Some(remaining) = hello_deadline.checked_duration_since(Instant::now()) else {
            finish_reader(&cancel_io, reader_thread);
            return Err(DaemonError::ClientAuth(
                "等待客户端 Hello 握手超时".to_string(),
            ));
        };
        let poll = remaining.min(Duration::from_millis(100));
        match cmd_rx.recv_timeout(poll) {
            Ok(Ok(frame)) => break frame,
            Ok(Err(e)) => {
                finish_reader(&cancel_io, reader_thread);
                return Err(DaemonError::Ipc(e));
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                finish_reader(&cancel_io, reader_thread);
                return Err(DaemonError::Ipc(IpcError::Disconnected));
            }
        }
    };
    match hello {
        AgentToDaemon::Hello {
            protocol_version, ..
        } => {
            if protocol_version != IPC_PROTOCOL_VERSION {
                finish_reader(&cancel_io, reader_thread);
                return Err(DaemonError::Ipc(IpcError::UnsupportedProtocolVersion {
                    got: protocol_version,
                    expected: IPC_PROTOCOL_VERSION,
                }));
            }
        }
        _ => {
            finish_reader(&cancel_io, reader_thread);
            return Err(DaemonError::ClientAuth(
                "首帧必须为 AgentToDaemon::Hello".to_string(),
            ));
        }
    }

    let raw_cap = config.aggregator.max_buffered_events.max(65_536);
    let (raw_tx, mut raw_rx) = bounded::<RawKernelEvent>(raw_cap);
    if let Err(e) = etw_source.start(raw_tx) {
        finish_reader(&cancel_io, reader_thread);
        return Err(e.into());
    }

    if let Err(e) = write_frame(
        &mut writer,
        &DaemonToAgent::Welcome {
            daemon_version: DAEMON_VERSION.to_string(),
            etw_providers_active: ActiveProviders {
                process: true,
                file: false,
                registry: false,
            },
            verified_user_sid: verified_user_sid.clone(),
        },
    ) {
        let _ = etw_source.stop();
        finish_reader(&cancel_io, reader_thread);
        return Err(e.into());
    }

    let mut aggregator = TelemetryAggregator::new(verified_user_sid, mapper, config.aggregator.clone());
    let mut io_providers_on = false;
    let ticker = tick(config.tick_interval);
    let enable_os_liveness = etw_source.supports_os_pid_liveness_probe();
    let mut last_liveness_probe_ms = now_unix_ms();

    let loop_result: Result<(), DaemonError> = (|| {
        while !shutdown.load(Ordering::Relaxed) {
            select! {
                recv(cmd_rx) -> msg => {
                    match msg {
                        Ok(Ok(cmd)) => {
                            let outgoing = handle_agent_command(
                                &mut aggregator,
                                cmd,
                                now_unix_ms(),
                                enable_os_liveness,
                            );
                            for m in outgoing {
                                write_frame(&mut writer, &m)?;
                            }
                        }
                        Ok(Err(IpcError::Disconnected)) | Err(_) => break,
                        Ok(Err(e)) => return Err(DaemonError::Ipc(e)),
                    }
                }
                recv(raw_rx) -> ev => {
                    match ev {
                        Ok(raw) => {
                            let outgoing = aggregator.ingest(raw);
                            for m in outgoing {
                                write_frame(&mut writer, &m)?;
                            }
                        }
                        Err(_) => {
                            // 事件源关闭后切换为 never()，彻底避免 select! 空转
                            raw_rx = never();
                        }
                    }
                }
                recv(ticker) -> _ => {
                    let now_ms = now_unix_ms();
                    if enable_os_liveness
                        && aggregator.active_session_count() > 0
                        && now_ms - last_liveness_probe_ms >= 2_000
                    {
                        last_liveness_probe_ms = now_ms;
                        let dead_out = aggregator.reconcile_process_liveness(now_ms, is_os_pid_alive);
                        for m in dead_out {
                            write_frame(&mut writer, &m)?;
                        }
                    }
                    let outgoing = aggregator.tick(now_ms);
                    for m in outgoing {
                        write_frame(&mut writer, &m)?;
                    }
                }
            }

            let want_io = aggregator.should_io_providers_be_enabled();
            if want_io != io_providers_on {
                let _ = etw_source.set_io_providers_enabled(want_io);
                io_providers_on = want_io;
            }
        }
        Ok(())
    })();

    let _ = etw_source.stop();
    finish_reader(&cancel_io, reader_thread);
    loop_result
}

fn handle_agent_command(
    aggregator: &mut TelemetryAggregator,
    cmd: AgentToDaemon,
    now_ms: i64,
    enable_os_liveness: bool,
) -> Vec<DaemonToAgent> {
    match cmd {
        AgentToDaemon::Hello { .. } => Vec::new(),
        AgentToDaemon::UpdateWatchlist { entries, .. } => {
            aggregator.update_watchlist(entries);
            Vec::new()
        }
        AgentToDaemon::AttachGameSession {
            game_id,
            root_pid,
            mode,
        } => {
            let mut out = aggregator.attach_game_session(&game_id, root_pid, mode, now_ms);
            if enable_os_liveness {
                let descendants = snapshot_os_descendant_processes(root_pid);
                out.extend(aggregator.adopt_existing_descendants(root_pid, &descendants, now_ms));
            }
            out
        }
        AgentToDaemon::FlushAndStopLearning { session_id } => {
            aggregator.flush_and_stop_session(&session_id, now_ms)
        }
        AgentToDaemon::Heartbeat { seq } => vec![DaemonToAgent::HeartbeatAck {
            seq,
            rss_bytes: current_process_rss_bytes(),
            active_sessions: aggregator.active_session_count(),
        }],
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(windows)]
pub mod windows_pipe {
    use super::{run_client_session_internal, DaemonServerConfig};
    use crate::security::{
        verify_pipe_client_sid, DaemonError, OwnedSecurityDescriptor, PIPE_DACL_SDDL,
    };
    use gamesaver_etw_sensor::{EtwEventSource, NtPathMapper};
    use gamesaver_ipc_proto::OwnedOverlappedPipe;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    /// 创建单个受 SDDL 保护、防抢注 (`FILE_FLAG_FIRST_PIPE_INSTANCE`) 且开启 `FILE_FLAG_OVERLAPPED` 全双工异步 IO 的 Named Pipe 实例。
    pub fn serve_single_named_pipe(
        config: &DaemonServerConfig,
        etw_source: &mut dyn EtwEventSource,
        mapper: NtPathMapper,
        shutdown: Arc<AtomicBool>,
    ) -> Result<String, DaemonError> {
        let sd = OwnedSecurityDescriptor::from_sddl(PIPE_DACL_SDDL)?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.as_ptr(),
            bInheritHandle: 0,
        };
        let wide_name: Vec<u16> = config
            .pipe_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let handle = unsafe {
            CreateNamedPipeW(
                wide_name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                64 * 1024,
                0,
                &sa,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(DaemonError::Pipe(format!(
                "CreateNamedPipeW({}) 失败：{}",
                config.pipe_name,
                std::io::Error::last_os_error()
            )));
        }

        // 重叠模式等待客户端接入
        let connect_event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if connect_event.is_null() {
            unsafe { CloseHandle(handle) };
            return Err(DaemonError::Pipe("CreateEventW 失败".to_string()));
        }
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = connect_event;
        let connected = unsafe { ConnectNamedPipe(handle, &mut ov) };
        let mut aborted_for_shutdown = false;
        let connect_ok = if connected != 0 {
            true
        } else {
            let err = unsafe { GetLastError() };
            if err == ERROR_PIPE_CONNECTED {
                true
            } else if err == ERROR_IO_PENDING {
                loop {
                    if shutdown.load(Ordering::Relaxed) {
                        unsafe {
                            CancelIoEx(handle, &ov);
                            let _ = WaitForSingleObject(connect_event, 500);
                        }
                        aborted_for_shutdown = true;
                        break false;
                    }
                    let wait = unsafe { WaitForSingleObject(connect_event, 200) };
                    if wait == WAIT_OBJECT_0 {
                        let mut dummy: u32 = 0;
                        break unsafe { GetOverlappedResult(handle, &ov, &mut dummy, 0) != 0 };
                    }
                    if wait != WAIT_TIMEOUT {
                        break false;
                    }
                }
            } else {
                false
            }
        };
        unsafe { CloseHandle(connect_event) };

        if aborted_for_shutdown {
            unsafe { CloseHandle(handle) };
            return Ok(String::new());
        }

        if !connect_ok {
            let err = std::io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            return Err(DaemonError::Pipe(format!("ConnectNamedPipe 失败：{err}")));
        }

        if shutdown.load(Ordering::Relaxed) {
            unsafe {
                DisconnectNamedPipe(handle);
                CloseHandle(handle);
            }
            return Ok(String::new());
        }

        // 强制服务端实测客户端真实进程 SID
        let identity = match unsafe { verify_pipe_client_sid(handle) } {
            Ok(id) => id,
            Err(e) => {
                unsafe {
                    DisconnectNamedPipe(handle);
                    CloseHandle(handle);
                }
                return Err(e);
            }
        };

        let verified_sid = identity.user_sid.clone();
        let pipe = unsafe { OwnedOverlappedPipe::from_raw_handle(handle) };
        let (reader, writer) = pipe.split();
        let cancel_handle = writer.clone();
        let cancel_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            cancel_handle.cancel_pending_io();
        });

        let res = run_client_session_internal(
            reader,
            writer,
            verified_sid.clone(),
            mapper,
            etw_source,
            config,
            shutdown,
            Some(cancel_fn),
        );
        res.map(|_| verified_sid)
    }

    pub fn serve_named_pipe_loop(
        config: DaemonServerConfig,
        mut make_source: impl FnMut() -> Box<dyn EtwEventSource>,
        shutdown: Arc<AtomicBool>,
    ) -> Result<(), DaemonError> {
        while !shutdown.load(Ordering::Relaxed) {
            let mut source = make_source();
            let mapper = NtPathMapper::detect_host();
            if serve_single_named_pipe(&config, source.as_mut(), mapper, shutdown.clone()).is_err()
                && !shutdown.load(Ordering::Relaxed)
            {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        Ok(())
    }
}
