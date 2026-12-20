#[cfg(windows)]
use crate::error::SessionError;
#[cfg(windows)]
use gamesaver_ipc_proto::{
    read_frame, write_frame, ActiveProviders, AgentToDaemon, DaemonToAgent, OverlappedPipeHalf,
    OwnedOverlappedPipe, IPC_PROTOCOL_VERSION, PIPE_NAME,
};

/// 普通用户态 Agent 连接提权 Windows Service Named Pipe 的全双工重叠 IO 客户端封装
#[cfg(windows)]
pub struct DaemonPipeClient {
    reader: OverlappedPipeHalf,
    writer: OverlappedPipeHalf,
    pub daemon_version: String,
    pub verified_user_sid: String,
    pub providers: ActiveProviders,
}

#[cfg(windows)]
impl DaemonPipeClient {
    pub fn connect_default(client_version: &str) -> Result<Self, SessionError> {
        Self::connect(PIPE_NAME, client_version)
    }

    pub fn connect(pipe_name: &str, client_version: &str) -> Result<Self, SessionError> {
        let pipe = OwnedOverlappedPipe::open_client(pipe_name)
            .map_err(|e| SessionError::DaemonConnect(format!("{pipe_name}: {e}")))?;
        let (mut reader, mut writer) = pipe.split();

        write_frame(
            &mut writer,
            &AgentToDaemon::Hello {
                client_version: client_version.to_string(),
                protocol_version: IPC_PROTOCOL_VERSION,
            },
        )?;

        match read_frame::<_, DaemonToAgent>(&mut reader)? {
            DaemonToAgent::Welcome {
                daemon_version,
                etw_providers_active,
                verified_user_sid,
            } => Ok(Self {
                reader,
                writer,
                daemon_version,
                verified_user_sid,
                providers: etw_providers_active,
            }),
            other => Err(SessionError::DaemonConnect(format!(
                "期望 Welcome 响应，但收到：{other:?}"
            ))),
        }
    }

    pub fn send(&mut self, msg: &AgentToDaemon) -> Result<(), SessionError> {
        write_frame(&mut self.writer, msg)?;
        Ok(())
    }

    pub fn read_event(&mut self) -> Result<DaemonToAgent, SessionError> {
        Ok(read_frame(&mut self.reader)?)
    }

    pub fn into_split(self) -> (OverlappedPipeHalf, OverlappedPipeHalf) {
        (self.reader, self.writer)
    }
}
