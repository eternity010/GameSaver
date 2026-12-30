use crate::daemon_bridge::DaemonBridgeCommand;
use crate::error::AppErrorPayload;
use gamesaver_body_archive_ext::StagingStore;
use gamesaver_ipc_proto::AgentToDaemon;
use gamesaver_rule_engine::{DefaultPathResolver, PathResolver, RecognitionEngine};
use gamesaver_save_vault::{RetentionPolicy, SyncRemoteRecord, Vault};
use gamesaver_session_runtime::{ExitRetryConfig, HotSnapshotConfig, SessionOrchestrator};
use gamesaver_sync_engine::{
    init_or_open_remote_repo, BaiduAdapterConfig, BaiduNetdiskStorage, CancelFlag, DeviceIdentity,
    KdfParams, OpenDalDriverConfig, OpenDalStorage, PayloadCodec, PlainCodec, RemoteStorage,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
    #[serde(default = "default_true")]
    pub auto_sync_on_exit: bool,
    #[serde(default = "default_true")]
    pub auto_sync_before_launch: bool,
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
            auto_sync_on_exit: true,
            auto_sync_before_launch: true,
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
    pub repo_verified: bool,
}

/// 本体传输运行时控制中心：维护持久化暂存状态库、单游戏防重入互斥锁与协作取消令牌。
pub struct BodyTransferRuntime {
    pub staging: StagingStore,
    active_cancels: Mutex<HashMap<String, CancelFlag>>,
    active_by_game: Mutex<HashMap<String, String>>,
}

impl BodyTransferRuntime {
    pub fn initialize(data_root: &Path) -> Self {
        let staging = StagingStore::new(data_root.join("staging").join("body-transfers"));
        let _ = staging.recover_interrupted_on_startup();
        Self {
            staging,
            active_cancels: Mutex::new(HashMap::new()),
            active_by_game: Mutex::new(HashMap::new()),
        }
    }

    pub fn has_active_for_game(&self, game_id: &str) -> bool {
        self.active_by_game.lock().unwrap().contains_key(game_id)
    }

    pub fn acquire(&self, game_id: &str, transfer_id: &str) -> Result<CancelFlag, AppErrorPayload> {
        let mut by_game = self.active_by_game.lock().unwrap();
        if let Some(existing_tx) = by_game.get(game_id) {
            return Err(AppErrorPayload::new(
                "TRANSFER_ALREADY_RUNNING",
                format!("该游戏已有正在执行的本体传输任务（{existing_tx}），请等待完成或先取消"),
                true,
                None,
            ));
        }
        let flag = Arc::new(AtomicBool::new(false));
        by_game.insert(game_id.to_string(), transfer_id.to_string());
        self.active_cancels
            .lock()
            .unwrap()
            .insert(transfer_id.to_string(), flag.clone());
        Ok(flag)
    }

    pub fn release(&self, game_id: &str, transfer_id: &str) {
        self.active_cancels.lock().unwrap().remove(transfer_id);
        let mut by_game = self.active_by_game.lock().unwrap();
        if by_game.get(game_id).map(|v| v == transfer_id).unwrap_or(false) {
            by_game.remove(game_id);
        }
    }

    pub fn request_cancel(&self, transfer_id: &str) -> bool {
        if let Some(flag) = self.active_cancels.lock().unwrap().get(transfer_id) {
            flag.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    pub fn is_running(&self, transfer_id: &str) -> bool {
        self.active_cancels
            .lock()
            .unwrap()
            .contains_key(transfer_id)
    }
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
    pub published_catalog_hashes: Mutex<HashMap<String, String>>,
    pub body_transfers: BodyTransferRuntime,
    game_op_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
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
        vault.record_device_name(&settings.device_id, &settings.device_name);
        let _ = vault.recover_incomplete_operations();
        let _ = vault.repair_pruned_dag_and_self_conflicts(&settings.device_id);
        migrate_legacy_unity_session_rules(&vault);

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

        let body_transfers = BodyTransferRuntime::initialize(&data_root);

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
            published_catalog_hashes: Mutex::new(HashMap::new()),
            body_transfers,
            game_op_locks: Mutex::new(HashMap::new()),
        })
    }

    /// 优先将大体积本体暂存归档落在统一单机库所在磁盘，避免占用系统盘空间
    pub fn preferred_body_staging_base(&self) -> Option<PathBuf> {
        self.settings
            .lock()
            .unwrap()
            .managed_library_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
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
        {
            let mut guard = self.settings.lock().unwrap();
            *guard = updated.clone();
        }
        self.vault
            .record_device_name(&updated.device_id, &updated.device_name);
        if let Ok(mut orch) = self.orchestrator.lock() {
            orch.update_runtime_config(
                HotSnapshotConfig {
                    enabled: updated.hot_snapshot_enabled,
                    cooldown_ms: (updated.hot_snapshot_cooldown_sec * 1000) as i64,
                    ..HotSnapshotConfig::default()
                },
                updated.retention_policy.clone(),
                updated.device_id.clone(),
            );
        }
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
        seal_remote_config_bytes(cfg)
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
            StoredRemoteConfig::Baidu(bd) => {
                let vault = self.vault.clone();
                let meta = rec.clone();
                let base_bd = Mutex::new(bd.clone());
                let storage = BaiduNetdiskStorage::new(bd)?.with_token_refresh_callback(Arc::new(
                    move |tok| {
                        let updated_cfg = {
                            let mut guard = base_bd.lock().unwrap();
                            guard.access_token = tok.access_token;
                            if tok.refresh_token.is_some() {
                                guard.refresh_token = tok.refresh_token;
                            }
                            guard.expires_at_unix = tok.expires_at_unix;
                            guard.clone()
                        };
                        if let Ok(sealed) =
                            seal_remote_config_bytes(&StoredRemoteConfig::Baidu(updated_cfg))
                        {
                            let _ = vault.upsert_sync_remote(&SyncRemoteRecord {
                                remote_id: meta.remote_id.clone(),
                                name: meta.name.clone(),
                                driver: meta.driver.clone(),
                                config_encrypted: sealed,
                                e2e_enabled: meta.e2e_enabled,
                                enabled: meta.enabled,
                            });
                        }
                    },
                ));
                Ok(Arc::new(storage))
            }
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
                repo_verified: false,
            },
        );
        Ok((storage, codec))
    }

    /// 校验或初始化明文远端的 `repo.json` 标记，杜绝将明文数据混写进已启用端到端加密的云端仓库。
    pub async fn ensure_plain_remote_verified(
        &self,
        remote_id: &str,
    ) -> Result<RemoteClientPair, AppErrorPayload> {
        let (storage, codec) = self.get_or_open_plain_remote(remote_id)?;
        let already_verified = self
            .active_remotes
            .lock()
            .unwrap()
            .get(remote_id)
            .map(|c| c.repo_verified)
            .unwrap_or(false);
        if !already_verified && !codec.is_encrypted() {
            init_or_open_remote_repo(storage.as_ref(), None, KdfParams::production_default())
                .await?;
            if let Some(c) = self.active_remotes.lock().unwrap().get_mut(remote_id) {
                c.repo_verified = true;
            }
        }
        Ok((storage, codec))
    }

    /// 获取按 `game_id` 维度的全局操作互斥锁（串行化同步、恢复、切分支、本体重装与卸载）。
    pub fn game_op_mutex(&self, game_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.game_op_locks
            .lock()
            .unwrap()
            .entry(game_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub async fn lock_game_op_async(&self, game_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.game_op_mutex(game_id).lock_owned().await
    }

    pub fn try_lock_game_op(
        &self,
        game_id: &str,
        op_label: &str,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, AppErrorPayload> {
        self.game_op_mutex(game_id)
            .try_lock_owned()
            .map_err(|_| {
                AppErrorPayload::new(
                    "GAME_BUSY",
                    format!("游戏 `{game_id}` 正在执行同步、恢复或本体安装，暂无法执行{op_label}，请稍候"),
                    true,
                    None,
                )
            })
    }
}

fn seal_remote_config_bytes(cfg: &StoredRemoteConfig) -> Result<Vec<u8>, AppErrorPayload> {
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

/// 存量 Unity 规则自迁移：旧规则 `unity.player_session_*` 漏掉了无下划线的 `unity.player_sessionid_*`，
/// 启动时自动收口为 `unity.player_session*`（幂等，仅触发一次）。
fn migrate_legacy_unity_session_rules(vault: &Vault) {
    let Ok(games) = vault.list_games() else {
        return;
    };
    for game in games {
        let Ok(mut rule) = vault.get_active_rule(&game.game_id) else {
            continue;
        };
        let mut changed = false;
        for scope in &mut rule.scopes {
            if let gamesaver_rule_engine::ScopeRule::Registry(reg) = scope {
                let mut has_broad = reg
                    .exclude_values
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case("unity.player_session*"));
                for val in &mut reg.exclude_values {
                    if val.eq_ignore_ascii_case("unity.player_session_*") {
                        *val = "unity.player_session*".to_string();
                        changed = true;
                        has_broad = true;
                    }
                }
                if changed && has_broad {
                    let mut dedup = Vec::with_capacity(reg.exclude_values.len());
                    for v in reg.exclude_values.drain(..) {
                        if !dedup.iter().any(|x: &String| x.eq_ignore_ascii_case(&v)) {
                            dedup.push(v);
                        }
                    }
                    reg.exclude_values = dedup;
                }
            }
        }
        if changed {
            let _ = vault.set_active_rule(&game.game_id, rule);
        }
    }
}
