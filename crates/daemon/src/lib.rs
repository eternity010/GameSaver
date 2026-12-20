pub mod security;
pub mod server;
#[cfg(windows)]
pub mod service;

pub use security::{current_process_rss_bytes, DaemonError, VerifiedClientIdentity};
pub use server::{run_client_session, DaemonServerConfig, DAEMON_VERSION};
#[cfg(windows)]
pub use server::windows_pipe::{serve_named_pipe_loop, serve_single_named_pipe};
#[cfg(windows)]
pub use service::{
    install_windows_service, run_as_windows_service, uninstall_windows_service,
    WINDOWS_SERVICE_DISPLAY_NAME, WINDOWS_SERVICE_NAME,
};
