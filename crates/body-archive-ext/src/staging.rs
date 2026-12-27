use crate::types::{now_unix, BodyArchiveError, BodyTransferRecord, BodyTransferStatus};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;
use walkdir::WalkDir;

/// 本地暂存区与传输状态持久化仓库：
/// - 元数据 `state.json` 统一落盘在 `index_root/<transfer_id>/state.json`（保证重启后始终可枚举）；
/// - 大体积 `.zip` / `.zip.part` / `.wire` 暂存归档优先落在游戏托管库所在磁盘，避免撑爆系统盘。
#[derive(Debug, Clone)]
pub struct StagingStore {
    index_root: PathBuf,
}

impl StagingStore {
    pub fn new(index_root: PathBuf) -> Self {
        Self { index_root }
    }

    pub fn index_root(&self) -> &Path {
        &self.index_root
    }

    fn record_dir(&self, transfer_id: &str) -> PathBuf {
        self.index_root.join(transfer_id)
    }

    fn state_path(&self, transfer_id: &str) -> PathBuf {
        self.record_dir(transfer_id).join("state.json")
    }

    pub fn payload_dir_for(
        &self,
        transfer_id: &str,
        preferred_staging_base: Option<&Path>,
    ) -> PathBuf {
        if let Some(base) = preferred_staging_base.filter(|p| !p.as_os_str().is_empty()) {
            base.join(".gamesaver-staging").join(transfer_id)
        } else {
            self.record_dir(transfer_id).join("payload")
        }
    }

    pub fn save_record(&self, rec: &BodyTransferRecord) -> Result<(), BodyArchiveError> {
        let dir = self.record_dir(&rec.transfer_id);
        fs::create_dir_all(&dir)?;
        let target = self.state_path(&rec.transfer_id);
        let tmp = dir.join(format!("state.{}.tmp", Uuid::new_v4()));
        let bytes = serde_json::to_vec_pretty(rec)?;
        fs::write(&tmp, bytes)?;
        if let Err(err) = replace_state_file_atomic(&tmp, &target) {
            let _ = fs::remove_file(&tmp);
            return Err(BodyArchiveError::Io(err));
        }
        Ok(())
    }

    pub fn load_record(&self, transfer_id: &str) -> Result<Option<BodyTransferRecord>, BodyArchiveError> {
        let path = self.state_path(transfer_id);
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read(&path)?;
        let mut rec: BodyTransferRecord = serde_json::from_slice(&raw)?;
        rec.staging_bytes = compute_record_staging_bytes(&rec);
        Ok(Some(rec))
    }

    pub fn load_all(&self) -> Vec<BodyTransferRecord> {
        let Ok(entries) = fs::read_dir(&self.index_root) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let state_file = entry.path().join("state.json");
            if let Ok(raw) = fs::read(&state_file) {
                if let Ok(mut rec) = serde_json::from_slice::<BodyTransferRecord>(&raw) {
                    rec.staging_bytes = compute_record_staging_bytes(&rec);
                    out.push(rec);
                }
            }
        }
        out.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
        out
    }

    /// 客户端启动恢复：
    /// - 自动回收已彻底完成且无暂存残留（`Completed` 且 `staging_bytes == 0`）的历史元数据目录，
    ///   避免旧会话已完成记录在每次重启后反复复活并堆积磁盘；
    /// - 把上次未正常结束的 `Queued/Running` 任务标记为 `Interrupted`，供用户续传或清理暂存。
    pub fn recover_interrupted_on_startup(&self) -> Vec<BodyTransferRecord> {
        let list = self.load_all();
        let mut kept = Vec::with_capacity(list.len());
        for mut rec in list {
            if rec.status == BodyTransferStatus::Completed && rec.staging_bytes == 0 {
                let _ = self.discard_record(&rec.transfer_id);
                continue;
            }
            if matches!(rec.status, BodyTransferStatus::Queued | BodyTransferStatus::Running) {
                rec.status = BodyTransferStatus::Interrupted;
                rec.stage = if rec.archive_ready {
                    "上次传输已中断（本地暂存归档完整，可跳过前置阶段直接续传）".to_string()
                } else {
                    "上次传输因应用退出或异常中断，可重试或清理暂存".to_string()
                };
                rec.updated_at = now_unix();
                rec.staging_bytes = compute_record_staging_bytes(&rec);
                let _ = self.save_record(&rec);
            }
            kept.push(rec);
        }
        kept
    }

    /// 清理任务对应的本地暂存归档文件，返回释放字节数
    pub fn cleanup_payload_files(&self, rec: &mut BodyTransferRecord) -> u64 {
        let mut reclaimed = 0u64;
        if let Some(dir) = rec.payload_dir.as_ref() {
            reclaimed = reclaimed.saturating_add(remove_dir_and_measure(dir));
        }
        if let Some(arch) = rec.archive_path.as_ref() {
            if arch.is_file() {
                reclaimed = reclaimed.saturating_add(arch.metadata().map(|m| m.len()).unwrap_or(0));
                let _ = fs::remove_file(arch);
            }
            let part = PathBuf::from(format!("{}.part", arch.display()));
            if part.is_file() {
                reclaimed = reclaimed.saturating_add(part.metadata().map(|m| m.len()).unwrap_or(0));
                let _ = fs::remove_file(part);
            }
        }
        rec.archive_ready = false;
        rec.staging_bytes = 0;
        rec.multipart_resume = None;
        rec.uploaded_volumes.clear();
        reclaimed
    }

    /// 彻底放弃任务并删除暂存目录及元数据，返回释放字节数
    pub fn discard_record(&self, transfer_id: &str) -> Result<u64, BodyArchiveError> {
        let mut reclaimed = 0u64;
        if let Some(mut rec) = self.load_record(transfer_id)? {
            reclaimed = reclaimed.saturating_add(self.cleanup_payload_files(&mut rec));
        }
        let dir = self.record_dir(transfer_id);
        if dir.exists() {
            reclaimed = reclaimed.saturating_add(remove_dir_and_measure(&dir));
        }
        Ok(reclaimed)
    }
}

pub fn compute_record_staging_bytes(rec: &BodyTransferRecord) -> u64 {
    if let Some(dir) = rec.payload_dir.as_ref().filter(|d| d.exists()) {
        return measure_dir_bytes(dir);
    }
    if let Some(arch) = rec.archive_path.as_ref().filter(|p| p.is_file()) {
        return arch.metadata().map(|m| m.len()).unwrap_or(0);
    }
    0
}

pub fn measure_dir_bytes(dir: &Path) -> u64 {
    if !dir.exists() {
        return 0;
    }
    WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
        .sum()
}

pub fn remove_dir_and_measure(dir: &Path) -> u64 {
    if !dir.exists() {
        return 0;
    }
    let bytes = measure_dir_bytes(dir);
    let _ = fs::remove_dir_all(dir);
    bytes
}

/// 剥离目录内只读位后安全删除目录（避免 Windows 上只读游戏文件导致 `remove_dir_all` 报权限拒绝）
pub fn remove_dir_all_readonly_safe(dir: &Path) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        if let Ok(meta) = entry.metadata() {
            let mut perms = meta.permissions();
            if perms.readonly() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    perms.set_mode(perms.mode() | 0o200);
                }
                #[cfg(not(unix))]
                {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                }
                let _ = fs::set_permissions(entry.path(), perms);
            }
        }
    }
    fs::remove_dir_all(dir)
}

/// 原子目录切换：先将原有目标目录移至同盘临时备份，再将解压好的临时目录切入目标路径；失败自动回滚。
pub fn atomic_swap_directory(extracted_dir: &Path, target_dir: &Path) -> Result<(), BodyArchiveError> {
    if let Some(parent) = target_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    let backup_dir = sibling_temp_path(target_dir, "gs_backup");
    let had_existing = target_dir.exists();
    if had_existing {
        fs::rename(target_dir, &backup_dir)?;
    }
    if let Err(err) = fs::rename(extracted_dir, target_dir) {
        if had_existing && backup_dir.exists() {
            let _ = fs::rename(&backup_dir, target_dir);
        }
        return Err(BodyArchiveError::Io(err));
    }
    if had_existing && backup_dir.exists() {
        let _ = remove_dir_all_readonly_safe(&backup_dir);
    }
    Ok(())
}

pub fn sibling_temp_path(target_dir: &Path, tag: &str) -> PathBuf {
    let parent = target_dir.parent().unwrap_or_else(|| Path::new("."));
    let name = target_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("game");
    let short = &Uuid::new_v4().simple().to_string()[..8];
    parent.join(format!(".{name}.{tag}_{short}"))
}

/// 磁盘空间预检：提前拦截空间不足，避免打包/解压跑到 90% 才报错
pub fn check_disk_space(path: &Path, required_bytes: u64) -> Result<(), BodyArchiveError> {
    if required_bytes == 0 {
        return Ok(());
    }
    let Some(avail) = query_available_disk_bytes(path) else {
        return Ok(());
    };
    if avail < required_bytes {
        let mb = 1024 * 1024;
        return Err(BodyArchiveError::InsufficientDiskSpace {
            path: path.display().to_string(),
            required_mb: required_bytes.div_ceil(mb),
            available_mb: avail / mb,
        });
    }
    Ok(())
}

#[cfg(windows)]
fn query_available_disk_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut probe = path.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            return None;
        }
    }
    let wide: Vec<u16> = probe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail as *mut u64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        Some(free_avail)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn query_available_disk_bytes(_path: &Path) -> Option<u64> {
    None
}

fn replace_state_file_atomic(tmp: &Path, target: &Path) -> std::io::Result<()> {
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            if target.exists() {
                fs::remove_file(target)?;
            }
            fs::rename(tmp, target)
        }
    }
}
