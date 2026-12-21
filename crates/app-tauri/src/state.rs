use crate::daemon_bridge::DaemonBridgeCommand;
use crate::error::AppErrorPayload;
use gamesaver_ipc_proto::AgentToDaemon;
use gamesaver_rule_engine::{DefaultPathResolver, PathResolver, RecognitionEngine};
use gamesaver_save_vault::{RetentionPolicy, SyncRemoteRecord, Vault};
use gamesaver_session_runtime::{ExitRetryConfig, HotSnapshotConfig, SessionOrchestrator};
use gamesaver_sync_engine::{
    BaiduAdapterConfig, BaiduNetdiskStorage, DeviceIdentity, OpenDalDriverConfig, OpenDalStorage,
    PayloadCodec, PlainCodec, RemoteStorage,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_true")]
    pub hot_snapshot_enabled: bool,
    pub hot_snapshot_cooldown_sec: u64,
    pub retention_policy: RetentionPolicy,
    #[serde(default = "default_true")]
    pub body_archive_extension_enabled: bool,
    #[serde(default)]
    pub managed_library_root: Option<String>,
    pub custom_engine_plugins_dir: Option<String>,
    pub device_id: String,
    pub device_name: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        let host = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "Local-PC".to_string());
        Self {
            hot_snapshot_enabled: true,
            hot_snapshot_cooldown_sec: 60,
            retention_policy: RetentionPolicy::default(),
            body_archive_extension_enabled: true,
            managed_library_root: None,
            custom_engine_plugins_dir: None,
            device_id: uuid::Uuid::new_v4().to_string(),
            device_name: host,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatusView {
    pub status: String, // connected | disconnected | reconnecting | service_missing
    pub version: Option<String>,
    pub rss_bytes: u64,
    pub io_providers_active: bool,
    pub verified_user_sid: Option<String>,
}

impl Default for DaemonStatusView {
    fn default() -> Self {
        Self {
            status: "disconnected".to_string(),
            version: None,
            rss_bytes: 0,
            io_providers_active: false,
            verified_user_sid: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "params", rename_all = "snake_case")]
pub enum StoredRemoteConfig {
    #[serde(rename = "opendal")]
    OpenDal(OpenDalDriverConfig),
    Baidu(BaiduAdapterConfig),
}

pub type RemoteClientPair = (Arc<dyn RemoteStorage>, Arc<dyn PayloadCodec>);

pub struct ActiveRemoteClient {
    pub storage: Arc<dyn RemoteStorage>,
    pub codec: Arc<dyn PayloadCodec>,
    pub e2e_unlocked: bool,
}

pub struct DesktopAppState {
    pub data_root: PathBuf,
    pub resolver: Arc<dyn PathResolver>,
    pub engine: Arc<RecognitionEngine>,
    pub vault: Arc<Vault>,
    pub orchestrator: Mutex<SessionOrchestrator>,
    pub settings: Mutex<AppSettings>,
    pub daemon_status: Mutex<DaemonStatusView>,
    pub daemon_tx: Mutex<Option<Sender<DaemonBridgeCommand>>>,
    pub active_remotes: Mutex<HashMap<String, ActiveRemoteClient>>,
}

impl DesktopAppState {
    pub fn initialize(data_root: PathBuf) -> Result<Self, AppErrorPayload> {
        fs::create_dir_all(&data_root).map_err(|e| AppErrorPayload::internal(e.to_string()))?;
        let settings_path = data_root.join("settings.json");
        let settings: AppSettings = if settings_path.is_file() {
            let raw = fs::read_to_string(&settings_path).ok();
            let is_legacy_schema = raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                .and_then(|v| v.as_object().map(|o| !o.contains_key("managedLibraryRoot")))
                .unwrap_or(false);
            let mut loaded: AppSettings = raw
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            // 从旧版本升级时（尚未写入双轨托管库配置），自动默认开启「本体云库」
            if is_legacy_schema && !loaded.body_archive_extension_enabled {
                loaded.body_archive_extension_enabled = true;
                if let Ok(json) = serde_json::to_string_pretty(&loaded) {
                    let _ = fs::write(&settings_path, json);
                }
            }
            loaded
        } else {
            let s = AppSettings::default();
            if let Ok(json) = serde_json::to_string_pretty(&s) {
                let _ = fs::write(&settings_path, json);
            }
            s
        };

        let resolver: Arc<dyn PathResolver> = Arc::new(DefaultPathResolver::host());
        let engine = Arc::new(RecognitionEngine::with_defaults(resolver.clone())?);
        let vault = Arc::new(Vault::open(data_root.join("vault"), resolver.clone())?);
        let _ = vault.recover_incomplete_operations();

        let orchestrator = SessionOrchestrator::new(
            vault.clone(),
            resolver.clone(),
            settings.device_id.clone(),
            HotSnapshotConfig {
                enabled: settings.hot_snapshot_enabled,
                cooldown_ms: (settings.hot_snapshot_cooldown_sec * 1000) as i64,
                ..HotSnapshotConfig::default()
            },
            ExitRetryConfig {
                retention_policy: settings.retention_policy.clone(),
                ..ExitRetryConfig::default()
            },
        );

        Ok(Self {
            data_root,
            resolver,
            engine,
            vault,
            orchestrator: Mutex::new(orchestrator),
            settings: Mutex::new(settings),
            daemon_status: Mutex::new(DaemonStatusView::default()),
            daemon_tx: Mutex::new(None),
            active_remotes: Mutex::new(HashMap::new()),
        })
    }

    pub fn set_daemon_sender(&self, tx: Sender<DaemonBridgeCommand>) {
        *self.daemon_tx.lock().unwrap() = Some(tx);
    }

    pub fn send_daemon_command(&self, cmd: DaemonBridgeCommand) {
        if let Some(tx) = self.daemon_tx.lock().unwrap().as_ref() {
            let _ = tx.send(cmd);
        }
    }

    pub fn send_daemon_message(&self, msg: AgentToDaemon) {
        self.send_daemon_command(DaemonBridgeCommand::SendMessage(msg));
    }

    pub fn sync_daemon_watchlist(&self) {
        self.send_daemon_command(DaemonBridgeCommand::SyncWatchlist);
    }

    pub fn save_settings(&self, updated: AppSettings) -> Result<AppSettings, AppErrorPayload> {
        let json = serde_json::to_string_pretty(&updated)
            .map_err(|e| AppErrorPayload::internal(e.to_string()))?;
        fs::write(self.data_root.join("settings.json"), json)
            .map_err(|e| AppErrorPayload::internal(e.to_string()))?;
        let mut guard = self.settings.lock().unwrap();
        *guard = updated.clone();
        Ok(updated)
    }

    pub fn device_identity(&self) -> DeviceIdentity {
        let s = self.settings.lock().unwrap();
        DeviceIdentity {
            device_id: s.device_id.clone(),
            device_name: s.device_name.clone(),
        }
    }

    pub fn seal_remote_config(&self, cfg: &StoredRemoteConfig) -> Result<Vec<u8>, AppErrorPayload> {
        let raw = serde_json::to_vec(cfg).map_err(|e| AppErrorPayload::internal(e.to_string()))?;
        #[cfg(windows)]
        {
            Ok(gamesaver_sync_engine::dpapi_seal(&raw)?)
        }
        #[cfg(not(windows))]
        {
            Ok(raw)
        }
    }

    pub fn unseal_remote_config(&self, bytes: &[u8]) -> Result<StoredRemoteConfig, AppErrorPayload> {
        #[cfg(windows)]
        let plain = gamesaver_sync_engine::dpapi_unseal(bytes)?;
        #[cfg(not(windows))]
        let plain = bytes.to_vec();
        serde_json::from_slice(&plain).map_err(|e| AppErrorPayload::internal(e.to_string()))
    }

    pub fn build_storage_from_record(
        &self,
        rec: &SyncRemoteRecord,
    ) -> Result<Arc<dyn RemoteStorage>, AppErrorPayload> {
        let cfg = self.unseal_remote_config(&rec.config_encrypted)?;
        match cfg {
            StoredRemoteConfig::OpenDal(od) => Ok(Arc::new(OpenDalStorage::from_config(&od)?)),
            StoredRemoteConfig::Baidu(bd) => Ok(Arc::new(BaiduNetdiskStorage::new(bd)?)),
        }
    }

    pub fn get_or_open_plain_remote(
        &self,
        remote_id: &str,
    ) -> Result<RemoteClientPair, AppErrorPayload> {
        if let Some(active) = self.active_remotes.lock().unwrap().get(remote_id) {
            return Ok((active.storage.clone(), active.codec.clone()));
        }
        let rec = self
            .vault
            .list_sync_remotes()?
            .into_iter()
            .find(|r| r.remote_id == remote_id)
            .ok_or_else(|| AppErrorPayload::validation(format!("远端配置 `{remote_id}` 不存在")))?;

        if rec.e2e_enabled {
            return Err(AppErrorPayload::new(
                "E2E_LOCKED",
                "该加密远端尚未解锁，请先输入同步口令",
                true,
                None,
            ));
        }

        let storage = self.build_storage_from_record(&rec)?;
        let codec: Arc<dyn PayloadCodec> = Arc::new(PlainCodec);
        self.active_remotes.lock().unwrap().insert(
            remote_id.to_string(),
            ActiveRemoteClient {
                storage: storage.clone(),
                codec: codec.clone(),
                e2e_unlocked: true,
            },
        );
        Ok((storage, codec))
    }
}
