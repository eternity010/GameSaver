use crate::{
    app_state::AppState,
    domain::{
        compare_created_at,
        known_folders::{documents_root, is_cloud_placeholder, public_documents_root},
        path_utils::strip_verbatim_prefix,
        save_candidate::{is_automatic_save_file, is_save_candidate},
        AppStore, Game, SaveFileEntry, SaveProfile, SaveRootType, SaveScope, SaveVersion,
        UnknownFilePolicy,
    },
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager};
use uuid::Uuid;
use walkdir::WalkDir;

mod restore_journal;
use restore_journal::{Journal, work_path};

static REPOSITORY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static PENDING_OBJECTS: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

pub struct SaveRepository;

struct CollectedFile {
    path: PathBuf,
    root_type: SaveRootType,
    root_path: Option<String>,
    relative_path: String,
    size: u64,
    mtime_ms: Option<u64>,
}

struct SaveScan {
    files: Vec<CollectedFile>,
    readable_roots: HashSet<PathBuf>,
}

type KnownSavePaths = HashMap<(SaveRootType, String), HashSet<String>>;

impl SaveScan {
    fn verify_roots(&self) -> Result<(), String> {
        for root in &self.readable_roots {
            fs::read_dir(root).map_err(|error| unavailable_save_root(root, error))?;
        }
        Ok(())
    }
}

impl SaveRepository {
    pub fn commit(
        app: &AppHandle,
        game: &Game,
        profile: &SaveProfile,
        latest: Option<&SaveVersion>,
        on_progress: impl FnMut(u8, &str),
    ) -> Result<Option<SaveVersion>, String> {
        Self::commit_in(app.state::<AppState>().inner(), game, profile, latest, on_progress)
    }

    pub fn commit_in(
        state: &AppState,
        game: &Game,
        profile: &SaveProfile,
        latest: Option<&SaveVersion>,
        mut on_progress: impl FnMut(u8, &str),
    ) -> Result<Option<SaveVersion>, String> {
        let known_paths = game_known_save_paths_in(state, &game.game_uid)?;
        let lock = REPOSITORY_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().map_err(|_| "存档仓库锁定失败".to_string())?;
        let scan = scan_profile_files(profile, latest, &known_paths)?;
        let files = &scan.files;

        // 上一版条目按 (root_type, 相对路径) 建一次索引。下面三处「这个文件在上一版里是
        // 什么样」的查询原本都是「每个文件扫全部条目」：2000 个文件的存档目录就是约
        // 2000×2000 次比较，其中一次还带 `fs::metadata`。索引只把候选缩到同名的那几条，
        // 判定本身仍交给 `collected_is_unmodified` / `collected_matches_entry`，语义不变。
        let old_entries_by_location: HashMap<(SaveRootType, String), Vec<&SaveFileEntry>> = latest
            .map(|version| {
                let mut index: HashMap<(SaveRootType, String), Vec<&SaveFileEntry>> =
                    HashMap::new();
                for entry in version.files.iter() {
                    index
                        .entry((
                            effective_entry_root_type(entry),
                            normalize_relative(&entry.relative_path),
                        ))
                        .or_default()
                        .push(entry);
                }
                index
            })
            .unwrap_or_default();

        // 1. Fast path: check if absolutely nothing changed compared to latest
        if let Some(latest) = latest {
            let old_active_count = latest.files.iter().filter(|file| !file.deleted).count();
            if old_active_count == files.len() {
                let all_unmodified = files.iter().all(|file| {
                    entries_at_location(
                        &old_entries_by_location,
                        file.root_type,
                        &file.relative_path,
                    )
                    .iter()
                    .any(|old_entry| collected_is_unmodified_in(file, old_entry, state))
                });
                if all_unmodified {
                    scan.verify_roots()?;
                    return Ok(None);
                }
            }
        }

        let mut entries = Vec::with_capacity(files.len());
        for (index, file) in files.iter().enumerate() {
            let cached_hash = entries_at_location(
                &old_entries_by_location,
                file.root_type,
                &file.relative_path,
            )
            .iter()
            .find(|entry| collected_is_unmodified_in(file, entry, state))
            .and_then(|entry| entry.object_hash.clone());

            let (hash, size) = if let Some(hash) = cached_hash {
                (hash, file.size)
            } else {
                let (bytes, size) = read_stable_file(&file.path)
                    .map_err(|error| unavailable_save_root(&file.path, error))?;
                let hash = sha256_bytes(&bytes);
                Self::write_object_locked_in(state, &hash, &bytes)?;
                (hash, size)
            };

            entries.push(SaveFileEntry {
                root_type: file.root_type,
                root_path: file.root_path.clone(),
                relative_path: file.relative_path.clone(),
                object_hash: Some(hash),
                size,
                deleted: false,
                mtime_ms: file.mtime_ms,
            });
            on_progress(
                (((index + 1) * 90) / files.len().max(1)) as u8,
                &format!("正在整理存档文件 {}/{}", index + 1, files.len()),
            );
        }
        if let Some(latest) = latest {
            // 反向查询（「这一版里的文件现在还在不在」）同样按位置索引，避免又一遍
            // O(n·m)；被删掉的条目这一次遍历就能认出来。
            let mut collected_by_location: HashMap<(SaveRootType, String), Vec<&CollectedFile>> =
                HashMap::new();
            for file in files {
                collected_by_location
                    .entry((file.root_type, normalize_relative(&file.relative_path)))
                    .or_default()
                    .push(file);
            }
            for old_file in latest.files.iter().filter(|file| !file.deleted) {
                let still_present = collected_by_location
                    .get(&(
                        effective_entry_root_type(old_file),
                        normalize_relative(&old_file.relative_path),
                    ))
                    .is_some_and(|bucket| {
                        bucket
                            .iter()
                            .any(|file| collected_matches_entry(file, old_file))
                    });
                if !still_present {
                    if let Some(deleted) = confirmed_missing_entry(old_file, profile)? {
                        entries.push(deleted);
                    }
                }
            }
        }
        scan.verify_roots()?;
        if entries.is_empty() {
            return Ok(None);
        }
        entries.sort_by(|left, right| entry_key(left).cmp(&entry_key(right)));
        if latest.is_some_and(|version| same_entries(&version.files, &entries)) {
            return Ok(None);
        }
        let version = SaveVersion::new(game.game_uid.clone(), now_iso(), entries)
            .with_parent(latest.map(|item| item.version_id.clone()));
        protect_pending_objects(&version)?;
        on_progress(100, "存档版本已准备完成");
        Ok(Some(version))
    }

    /// 只读检测本地磁盘受保护存档是否相对 `latest` 存在尚未提交的改动（绝不写入对象库）。
    pub fn has_uncommitted_changes_in(
        state: &AppState,
        game: &Game,
        profile: &SaveProfile,
        latest: Option<&SaveVersion>,
    ) -> Result<bool, String> {
        let known_paths = game_known_save_paths_in(state, &game.game_uid)?;
        let lock = REPOSITORY_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().map_err(|_| "存档仓库锁定失败".to_string())?;
        let scan = scan_profile_files(profile, latest, &known_paths)?;
        let files = &scan.files;

        let Some(latest) = latest else {
            return Ok(!files.is_empty());
        };

        let mut old_entries_by_location: HashMap<(SaveRootType, String), Vec<&SaveFileEntry>> =
            HashMap::new();
        for entry in latest.files.iter() {
            old_entries_by_location
                .entry((
                    effective_entry_root_type(entry),
                    normalize_relative(&entry.relative_path),
                ))
                .or_default()
                .push(entry);
        }

        let old_active_count = latest.files.iter().filter(|file| !file.deleted).count();
        if old_active_count == files.len() {
            let all_unmodified_fast = files.iter().all(|file| {
                entries_at_location(
                    &old_entries_by_location,
                    file.root_type,
                    &file.relative_path,
                )
                .iter()
                .any(|old_entry| collected_is_unmodified_in(file, old_entry, state))
            });
            if all_unmodified_fast {
                scan.verify_roots()?;
                return Ok(false);
            }
        }

        // 慢路径：对 mtime/size 变化或文件数不同的条目做内容哈希精确比对（不写对象库）
        let mut collected_by_location: HashMap<(SaveRootType, String), Vec<&CollectedFile>> =
            HashMap::new();
        for file in files {
            collected_by_location
                .entry((file.root_type, normalize_relative(&file.relative_path)))
                .or_default()
                .push(file);
            let matching_old = entries_at_location(
                &old_entries_by_location,
                file.root_type,
                &file.relative_path,
            )
            .into_iter()
            .find(|old_entry| !old_entry.deleted && collected_matches_entry(file, old_entry));
            let Some(old_entry) = matching_old else {
                return Ok(true);
            };
            if collected_is_unmodified_in(file, old_entry, state) {
                continue;
            }
            let (bytes, size) = read_stable_file(&file.path)
                .map_err(|error| unavailable_save_root(&file.path, error))?;
            if size != old_entry.size {
                return Ok(true);
            }
            let hash = sha256_bytes(&bytes);
            if old_entry
                .object_hash
                .as_deref()
                .is_none_or(|expected| !expected.eq_ignore_ascii_case(&hash))
            {
                return Ok(true);
            }
        }

        for old_file in latest.files.iter().filter(|file| !file.deleted) {
            let still_present = collected_by_location
                .get(&(
                    effective_entry_root_type(old_file),
                    normalize_relative(&old_file.relative_path),
                ))
                .is_some_and(|bucket| {
                    bucket
                        .iter()
                        .any(|file| collected_matches_entry(file, old_file))
                });
            if !still_present && confirmed_missing_entry(old_file, profile)?.is_some() {
                return Ok(true);
            }
        }

        scan.verify_roots()?;
        Ok(false)
    }

    pub fn list_objects_root(app: &AppHandle) -> Result<PathBuf, String> {
        Self::list_objects_root_in(app.state::<AppState>().inner())
    }

    pub fn list_objects_root_in(state: &AppState) -> Result<PathBuf, String> {
        Ok(repository_root_in(state)?.join("objects").join("sha256"))
    }

    pub fn restore_after_body_swap_in(
        app_data_dir: &Path,
        state: &AppState,
        game: &Game,
        profile: &SaveProfile,
        version: &SaveVersion,
        on_progress: impl Fn(u8, &str),
    ) -> Result<RestoreReceipt, String> {
        let plan = Self::plan_restore_in(state, game, profile, version)?;
        let mut protection = RestoreProtection::from_version(game, profile, Some(version));
        protection.replaced_body = Some(normalize_path(&game.managed_path));
        Self::apply_restore_in(app_data_dir, state, plan, &protection, on_progress)
    }

    pub fn ensure_no_pending_restore_in(
        app_data_dir: &Path,
        game_uid: &str,
    ) -> Result<(), String> {
        if Self::has_pending_restore_in(app_data_dir, game_uid)? {
            return Err(
                "存在未收尾的存档恢复，请在传输中心重试恢复，或重启 GameSaver 后再试".into(),
            );
        }
        Ok(())
    }

    pub fn has_pending_restore_in(app_data_dir: &Path, game_uid: &str) -> Result<bool, String> {
        restore_journal::has_pending(app_data_dir, game_uid)
    }

    pub fn recover_restore_journals(data_dir: &Path, store: &mut AppStore) -> Result<(), String> {
        restore_journal::recover(data_dir, store)
    }

    pub fn recover_game_restore_journals_in(
        app_data_dir: &Path,
        store: &mut AppStore,
        game_uid: &str,
    ) -> Result<(), String> {
        restore_journal::recover_game(app_data_dir, store, game_uid)
    }

    #[cfg(test)]
    fn restore_from_objects_root(
        objects_root: &Path,
        journal_directory: &Path,
        game: &Game,
        profile: &SaveProfile,
        version: &SaveVersion,
        on_progress: impl Fn(u8, &str),
    ) -> Result<RestoreReceipt, String> {
        let plan = Self::plan_restore_with_history(game, profile, version, &KnownSavePaths::new())?;
        let protection = RestoreProtection { allow_unprotected_fixture: true, ..Default::default() };
        Self::restore_plan(objects_root, journal_directory, plan, &protection, on_progress)
    }

    pub fn restore_confirmed_in(
        app_data_dir: &Path,
        state: &AppState,
        game: &Game,
        profile: &SaveProfile,
        plan: RestorePlan,
        current_backup: Option<&SaveVersion>,
        on_progress: impl Fn(u8, &str),
    ) -> Result<RestoreReceipt, String> {
        let protection = RestoreProtection::from_version(game, profile, current_backup);
        Self::apply_restore_in(app_data_dir, state, plan, &protection, on_progress)
    }

    #[cfg(test)]
    pub(crate) fn restore_new_machine_fixture(
        objects_root: &Path,
        journal_directory: &Path,
        game: &Game,
        profile: &SaveProfile,
        version: &SaveVersion,
        current_backup: Option<&SaveVersion>,
    ) -> Result<RestoreReceipt, String> {
        let plan = Self::plan_restore_with_history(game, profile, version, &KnownSavePaths::new())?;
        let protection = RestoreProtection::from_version(game, profile, current_backup);
        Self::restore_plan(objects_root, journal_directory, plan, &protection, |_, _| {})
    }

    fn apply_restore_in(
        app_data_dir: &Path,
        state: &AppState,
        plan: RestorePlan,
        protection: &RestoreProtection,
        on_progress: impl Fn(u8, &str),
    ) -> Result<RestoreReceipt, String> {
        Self::ensure_no_pending_restore_in(app_data_dir, &plan.game_uid)?;
        let objects_root = Self::list_objects_root_in(state)?;
        Self::restore_plan(
            &objects_root,
            &restore_journal::directory(app_data_dir),
            plan,
            protection,
            on_progress,
        )
    }

    fn restore_plan(
        objects_root: &Path,
        journal_directory: &Path,
        plan: RestorePlan,
        protection: &RestoreProtection,
        on_progress: impl Fn(u8, &str),
    ) -> Result<RestoreReceipt, String> {
        let lock = REPOSITORY_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().map_err(|_| "存档仓库锁定失败".to_string())?;
        validate_restore_groups(&plan.groups)?;
        let groups = plan.groups.into_iter().filter(|group| {
            !group.entries.is_empty() || !group.protected_paths.is_empty()
        }).collect::<Vec<_>>();
        let verified_backups = protection.verify_backup_objects(objects_root, &groups)?;
        let journal = Journal::begin(journal_directory, &plan.game_uid, &groups)?;
        let total_files = groups.iter().map(|group| group.entries.len()).sum::<usize>();
        let mut completed = 0usize;
        let mut undo_groups = Vec::new();
        for group in groups {
            match restore_group(objects_root, &group, &journal, protection, &verified_backups, |count, message| {
                completed += count;
                on_progress(((completed * 100) / total_files.max(1)) as u8, message);
            }) {
                Ok(undo) => undo_groups.push(undo),
                Err(error) => {
                    let rollback_error = journal.settle(journal_directory, false).err();
                    return Err(append_rollback_errors(error, rollback_error.into_iter().collect()));
                }
            }
        }
        on_progress(100, "存档版本恢复完成");
        let removed_paths = removed_relative_paths(&undo_groups);
        Ok(RestoreReceipt {
            journal,
            journal_directory: journal_directory.to_path_buf(),
            removed_paths,
        })
    }

    pub fn plan_restore_in(
        state: &AppState,
        game: &Game,
        profile: &SaveProfile,
        version: &SaveVersion,
    ) -> Result<RestorePlan, String> {
        let known_paths = game_known_save_paths_in(state, &game.game_uid)?;
        Self::plan_restore_with_history(game, profile, version, &known_paths)
    }

    fn plan_restore_with_history(
        game: &Game,
        profile: &SaveProfile,
        version: &SaveVersion,
        known_paths: &KnownSavePaths,
    ) -> Result<RestorePlan, String> {
        if version.game_uid != game.game_uid {
            return Err("保存版本不属于当前游戏".to_string());
        }
        let (groups, skips) = build_restore_groups_with_history(game, profile, version, known_paths)?;
        if groups.is_empty() && skips.excluded > 0 {
            return Err("这个版本的存档条目均不在当前保护范围内，没有可恢复的内容".into());
        }
        validate_restore_groups(&groups)?;
        Ok(RestorePlan {
            game_uid: game.game_uid.clone(),
            groups,
            unmatched_deletions: skips.unmatched_deletions,
            excluded_entries: skips.excluded,
        })
    }

    pub fn finalize_restore(receipt: RestoreReceipt, store: &mut AppStore) {
        if let Err(error) = Self::try_finalize_restore(receipt, store) {
            crate::logging::warn(format!("存档已恢复，但事务清理未完成：{error}"));
        }
    }

    pub(crate) fn try_finalize_restore(
        receipt: RestoreReceipt,
        store: &mut AppStore,
    ) -> Result<(), String> {
        receipt.journal.settle(&receipt.journal_directory, true)?;
        store.committed_save_restores.remove(receipt.journal.id());
        Ok(())
    }

    pub fn rollback_restore(receipt: RestoreReceipt) -> Result<(), String> {
        receipt.journal.settle(&receipt.journal_directory, false)
    }

    /// 启动清扫：收掉上一次存档恢复被强制中断（进程被杀 / 断电）留下的产物目录。
    ///
    /// `restore_group` 把两个工作目录建在**用户的存档根目录内**：`.gamesaver-restore-<id>`
    /// 是目标版本的完整副本，`.gamesaver-rollback-<id>` 是恢复前的原存档。正常路径由
    /// `finalize_restore` / `rollback_restore` 清理；恢复中途被杀则两者都留在用户的存档目录
    /// 里 —— 而 `collect_profile_files` 会把它们当成正常存档收进下一个版本、随后上传云端，
    /// 并且每崩一次多一份（存档管理审查 V7）。
    ///
    /// **处置顺序必须是「先归位、再清理」，不能直接删。** 崩溃若落在「把现有存档搬进
    /// rollback」这一步之后，用户存档目录里那些位置是空的，真身躺在 rollback 里，直接删掉
    /// 等于把用户的存档删了。归位不完整时保留 rollback 目录不删，下次启动继续重试 —— 宁可
    /// 留着垃圾，也不能弄丢用户自己写的文件。
    ///
    /// 逐范围根处理，单个范围出错只记录、不中断其余范围（与
    /// `GameBodyUpdateService::recover_pending_updates` 一致）。
    pub fn recover_interrupted_restores(profiles: &[SaveProfile]) -> Result<(), String> {
        let mut roots = Vec::new();
        let mut seen = HashSet::new();
        for profile in profiles {
            for scope in &profile.scopes {
                let root = strip_verbatim_prefix(Path::new(&scope.root_path));
                // 同一物理目录可能被多个范围指向，去重避免重复清扫。
                if seen.insert(normalize_path(root.to_string_lossy().as_ref())) && root.is_dir() {
                    roots.push(root);
                }
            }
        }
        let mut errors = Vec::new();
        for root in roots {
            if let Err(error) = sweep_restore_artifacts(&root) {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("；"))
        }
    }

    pub fn collect_garbage(app: &AppHandle, versions: &[SaveVersion]) -> Result<usize, String> {
        Self::collect_garbage_in(app.state::<AppState>().inner(), versions)
    }

    pub fn collect_garbage_in(
        state: &AppState,
        versions: &[SaveVersion],
    ) -> Result<usize, String> {
        Self::collect_garbage_in_library(&state.library_root_path()?, versions)
    }

    pub(crate) fn collect_garbage_in_library(
        library_root: &Path,
        versions: &[SaveVersion],
    ) -> Result<usize, String> {
        let lock = REPOSITORY_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().map_err(|_| "存档仓库锁定失败".to_string())?;
        let mut root = library_root.to_path_buf();
        for name in ["saves", ".gamesaver-repository", "objects", "sha256"] {
            root.push(name);
            match fs::symlink_metadata(&root) {
                Ok(metadata) if metadata.is_dir() && !is_reparse_point(&metadata) => {}
                Ok(_) => {
                    return Err(format!(
                        "存档对象回收路径不是普通目录，已停止：{}",
                        root.display()
                    ))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
                Err(error) => return Err(format!("检查存档对象回收路径失败：{error}")),
            }
        }
        let mut referenced = versions
            .iter()
            .flat_map(|version| version.files.iter())
            .filter_map(|file| file.object_hash.as_deref())
            .map(str::to_ascii_lowercase)
            .collect::<HashSet<_>>();
        let pending = PENDING_OBJECTS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .map_err(|_| "存档仓库待提交对象状态损坏".to_string())?;
        referenced.extend(pending.keys().cloned());
        let mut removed = 0usize;
        for prefix in fs::read_dir(&root).map_err(|err| format!("读取存档对象目录失败：{err}"))?
        {
            let prefix = prefix
                .map_err(|err| format!("读取存档对象目录失败：{err}"))?
                .path();
            let metadata = fs::symlink_metadata(&prefix).map_err(|error| error.to_string())?;
            if is_reparse_point(&metadata) {
                return Err(format!(
                    "存档对象分片目录包含链接，已停止回收：{}",
                    prefix.display()
                ));
            }
            if !metadata.is_dir() {
                continue;
            }
            for item in
                fs::read_dir(&prefix).map_err(|err| format!("读取存档对象目录失败：{err}"))?
            {
                let path = item
                    .map_err(|err| format!("读取存档对象失败：{err}"))?
                    .path();
                let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
                if is_reparse_point(&metadata) {
                    return Err(format!("存档对象包含链接，已停止回收：{}", path.display()));
                }
                if !is_regular_object_file(&metadata) {
                    continue;
                }
                let name = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if name.starts_with('.') || !referenced.contains(&name) {
                    fs::remove_file(&path).map_err(|err| format!("回收孤立存档对象失败：{err}"))?;
                    removed += 1;
                }
            }
            let _ = fs::remove_dir(&prefix);
        }
        Ok(removed)
    }

    /// 按 `keep_versions` 剪掉某游戏最旧的存档版本，只改内存中的 `store`，**不碰磁盘**。
    ///
    /// 顺带把 `latest_save_version_id` 指针修好（`AppStore::repair_latest_save_version_id`）：
    /// 剪枝可能删掉指针指向的那一版，留下悬垂指针，而悬垂指针会让 `commit` 丢掉比对基线，
    /// 此后每次游戏退出都无条件新建版本（存档管理审查 V5）。
    ///
    /// 修复**必须紧跟在保留动作之后**，且**无论是否真的剪掉了版本都要做**：指针悬垂的典型
    /// 来源恰恰是「保留了旧版本、指针有意指向它」+「这一轮把它剪掉」（见
    /// `repair_latest_save_version_id` 的说明），只在开头修等于没修；反过来，不剪任何版本时
    /// 也修一次，是为了让旧版本数据里已经存在的悬垂指针能借下一次剪枝自愈。把这件事绑在唯一
    /// 的剪枝入口上，调用方就不必记得各自修一次。
    ///
    /// 返回 `Some(剪枝后的完整版本清单)` 表示确实删掉了版本 —— 调用方应当把它交给
    /// [`Self::collect_garbage`] 回收不再被引用的对象文件；返回 `None` 表示无版本被删除、
    /// 无需回收（也避免了每次调用都做一次全盘扫描）。
    ///
    /// **顺序契约（不可调换）**：回收必须发生在 `GameRepository::persist` **成功之后**。
    /// `collect_garbage` 会真删磁盘上的对象文件，而 `persist` 失败时磁盘上的版本清单仍是
    /// 旧的。若先回收再持久化，一旦 `persist` 失败，磁盘清单会继续列出那些对象已被删除的
    /// 版本 —— 它们从此「在列表里看得见、点恢复却永远失败」。所以这里刻意只做内存剪枝，
    /// 把「回收」这一步留给调用方，且只能在落盘成功之后执行（见存档管理审查 V1）。
    pub(crate) fn prune_game_save_versions(
        store: &mut AppStore,
        game_uid: &str,
        keep_versions: usize,
    ) -> Option<Vec<SaveVersion>> {
        Self::prune_game_save_versions_preserving(store, game_uid, keep_versions, &[])
    }

    /// 剪枝时额外保留指定版本。
    ///
    /// `latest_save_version_id` 表示「当前磁盘内容对应的基线」，不一定是创建时间最新的
    /// 版本（用户恢复旧版本后就是这种情况）。因此它和调用方传入的恢复目标都必须被视为
    /// 活跃引用；否则清理后指针虽然还能被修到某个版本，但那个版本并不代表磁盘上的内容，
    /// 下一次退出游戏就会产生错误差异。
    pub(crate) fn prune_game_save_versions_preserving(
        store: &mut AppStore,
        game_uid: &str,
        keep_versions: usize,
        extra_preserved_ids: &[&str],
    ) -> Option<Vec<SaveVersion>> {
        let current_id = store
            .games
            .iter()
            .find(|game| game.game_uid == game_uid)
            .and_then(|game| game.latest_save_version_id.as_deref());
        let preserved_ids: HashSet<&str> = extra_preserved_ids
            .iter()
            .copied()
            .chain(current_id)
            .collect();
        let to_remove: HashSet<String> = if keep_versions == 0 {
            HashSet::new()
        } else {
            let mut game_versions: Vec<_> = store
                .save_versions
                .iter()
                .filter(|version| version.game_uid == game_uid)
                .cloned()
                .collect();
            game_versions.sort_by(|left, right| {
                compare_created_at(&right.created_at, &left.created_at)
                    .then(right.version_id.cmp(&left.version_id))
            });
            let mut retained_count = 0usize;
            game_versions
                .into_iter()
                .filter_map(|version| {
                    if preserved_ids.contains(version.version_id.as_str()) {
                        return None;
                    }
                    if retained_count < keep_versions {
                        retained_count += 1;
                        None
                    } else {
                        Some(version.version_id)
                    }
                })
                .collect()
        };
        if !to_remove.is_empty() {
            store.save_versions.retain(|version| {
                !(version.game_uid == game_uid && to_remove.contains(&version.version_id))
            });
        }
        // 修复必须紧跟在 retain 之后（理由见函数文档），且在未剪枝时也要执行。
        store.repair_latest_save_version_id(game_uid);
        if to_remove.is_empty() {
            None
        } else {
            Some(store.save_versions.clone())
        }
    }

    pub fn write_object(app: &AppHandle, hash: &str, bytes: &[u8]) -> Result<(), String> {
        Self::write_object_in(app.state::<AppState>().inner(), hash, bytes)
    }

    pub fn write_object_in(state: &AppState, hash: &str, bytes: &[u8]) -> Result<(), String> {
        let lock = REPOSITORY_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().map_err(|_| "存档仓库锁定失败".to_string())?;
        Self::write_object_locked_in(state, hash, bytes)
    }

    /// 暂时保护一份尚未写入版本清单的对象集合，避免并发 GC 把导入/提交中的对象删掉。
    pub(crate) fn hold_pending_objects(
        version: &SaveVersion,
    ) -> Result<PendingObjectsGuard, String> {
        protect_pending_objects(version)?;
        Ok(PendingObjectsGuard {
            version: version.clone(),
        })
    }

    pub fn read_object(app: &AppHandle, hash: &str) -> Result<Vec<u8>, String> {
        Self::read_object_in(app.state::<AppState>().inner(), hash)
    }

    pub fn read_object_in(state: &AppState, hash: &str) -> Result<Vec<u8>, String> {
        let objects_root = Self::list_objects_root_in(state)?;
        let path = object_path(&objects_root, hash)?;
        let metadata =
            fs::symlink_metadata(&path).map_err(|_| format!("存档对象不存在：{hash}"))?;
        if !is_regular_object_file(&metadata) {
            return Err(format!("存档对象不存在：{hash}"));
        }
        let bytes = fs::read(&path).map_err(|err| format!("读取存档对象失败：{err}"))?;
        if sha256_bytes(&bytes) != hash.to_ascii_lowercase() {
            return Err(format!("存档对象完整性校验失败：{hash}"));
        }
        Ok(bytes)
    }

    pub fn object_path(app: &AppHandle, hash: &str) -> Result<PathBuf, String> {
        Self::object_path_in(app.state::<AppState>().inner(), hash)
    }

    pub fn object_path_in(state: &AppState, hash: &str) -> Result<PathBuf, String> {
        let objects_root = Self::list_objects_root_in(state)?;
        object_path(&objects_root, hash)
    }

    pub fn object_exists(app: &AppHandle, hash: &str) -> bool {
        Self::object_exists_in(app.state::<AppState>().inner(), hash)
    }

    pub fn object_exists_in(state: &AppState, hash: &str) -> bool {
        match Self::object_path_in(state, hash) {
            Ok(path) => fs::symlink_metadata(&path)
                .ok()
                .filter(|metadata| is_regular_object_file(metadata))
                .and_then(|_| sha256_file(&path).ok())
                .is_some_and(|actual| actual == hash.to_ascii_lowercase()),
            Err(_) => false,
        }
    }

    fn write_object_locked_in(state: &AppState, hash: &str, bytes: &[u8]) -> Result<(), String> {
        let hash = hash.trim().to_ascii_lowercase();
        let root = Self::list_objects_root_in(state)?;
        let target_hash = object_path(&root, &hash)?;
        if sha256_bytes(bytes) != hash {
            return Err(format!("存档对象内容与哈希不一致：{hash}"));
        }
        let directory = root.join(&hash[..2]);
        let target = target_hash;
        if let Ok(metadata) = fs::symlink_metadata(&target) {
            if is_regular_object_file(&metadata) && sha256_file(&target)? == hash {
                return Ok(());
            }
            if !is_regular_object_file(&metadata) {
                return Err(format!("存档对象路径不是普通文件：{}", target.display()));
            }
        }
        fs::create_dir_all(&directory).map_err(|err| format!("创建存档对象目录失败：{err}"))?;
        let temporary = directory.join(format!(".{hash}.tmp-{}", Uuid::new_v4().simple()));
        let displaced = directory.join(format!(".{hash}.corrupt-{}", Uuid::new_v4().simple()));
        let result = (|| -> Result<(), String> {
            let mut file = fs::File::create(&temporary)
                .map_err(|err| format!("创建存档对象临时文件失败：{err}"))?;
            file.write_all(bytes)
                .map_err(|err| format!("写入存档对象失败：{err}"))?;
            file.sync_all()
                .map_err(|err| format!("刷新存档对象失败：{err}"))?;
            let had_existing = fs::symlink_metadata(&target).is_ok();
            if had_existing {
                fs::rename(&target, &displaced)
                    .map_err(|err| format!("暂存损坏存档对象失败：{err}"))?;
            }
            if let Err(error) = fs::rename(&temporary, &target) {
                if had_existing {
                    let _ = fs::rename(&displaced, &target);
                }
                return Err(format!("提交存档对象失败：{error}"));
            }
            if had_existing {
                let _ = fs::remove_file(&displaced);
            }
            Ok(())
        })();
        let _ = fs::remove_file(&temporary);
        let _ = fs::remove_file(&displaced);
        result
    }
}

pub(crate) struct PendingObjectsGuard {
    version: SaveVersion,
}

impl Drop for PendingObjectsGuard {
    fn drop(&mut self) {
        release_pending_objects(&self.version);
    }
}

pub fn release_pending_objects(version: &SaveVersion) {
    let Some(pending) = PENDING_OBJECTS.get() else {
        return;
    };
    if let Ok(mut pending) = pending.lock() {
        for hash in version
            .files
            .iter()
            .filter_map(|file| file.object_hash.as_ref())
        {
            let hash = hash.to_ascii_lowercase();
            if let Some(count) = pending.get_mut(&hash) {
                if *count > 1 {
                    *count -= 1;
                } else {
                    pending.remove(&hash);
                }
            }
        }
    }
}

fn protect_pending_objects(version: &SaveVersion) -> Result<(), String> {
    let pending = PENDING_OBJECTS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut pending = pending
        .lock()
        .map_err(|_| "存档仓库待提交对象状态损坏".to_string())?;
    for hash in version
        .files
        .iter()
        .filter_map(|file| file.object_hash.as_ref())
    {
        *pending.entry(hash.to_ascii_lowercase()).or_insert(0) += 1;
    }
    Ok(())
}

pub struct RestorePlan {
    game_uid: String,
    groups: Vec<RestoreGroup>,
    pub unmatched_deletions: usize,
    pub excluded_entries: usize,
}

impl RestorePlan {
    pub fn targets(&self) -> impl Iterator<Item = &Path> {
        self.groups.iter().map(|group| group.root.as_path())
    }

    pub fn file_counts(&self) -> (usize, usize) {
        let mut written = 0;
        let mut removed = 0;
        for group in &self.groups {
            let targets: HashSet<&str> = group.entries.iter().map(|(path, _)| path.as_str()).collect();
            written += targets.len();
            removed += group.protected_paths.iter().filter(|path| !targets.contains(path.as_str())).count();
        }
        (written, removed)
    }
}

struct RestoreGroup {
    root: PathBuf,
    entries: Vec<(String, String)>,
    protected_paths: HashSet<String>,
}

#[derive(Default)]
struct RestoreProtection {
    backed_up: HashMap<String, (String, u64)>,
    replaced_body: Option<String>,
    #[cfg(test)]
    allow_unprotected_fixture: bool,
}

impl RestoreProtection {
    fn from_version(game: &Game, profile: &SaveProfile, version: Option<&SaveVersion>) -> Self {
        let mut protection = Self::default();
        let Some(version) = version.filter(|version| version.game_uid == game.game_uid) else {
            return protection;
        };
        let mut ambiguous = HashSet::new();
        let mut roots = HashMap::new();
        for entry in version.files.iter().filter(|entry| !entry.deleted) {
            let Some(hash) = entry.object_hash.as_ref() else { continue };
            let Ok(relative) = validate_relative(&entry.relative_path) else { continue };
            let Ok(scope) = find_scope_for_entry(profile, entry, &relative) else { continue };
            let Some(root) = roots.entry(std::ptr::from_ref(scope))
                .or_insert_with(|| restore_scope_root(game, scope).ok()).as_ref()
            else {
                continue;
            };
            let destination = root.join(relative);
            let key = normalize_path(&destination.to_string_lossy());
            let identity = (hash.to_ascii_lowercase(), entry.size);
            if protection.backed_up.get(&key).is_some_and(|existing| existing != &identity) {
                ambiguous.insert(key);
            } else {
                protection.backed_up.insert(key, identity);
            }
        }
        protection.backed_up.retain(|path, _| !ambiguous.contains(path));
        protection
    }

    fn expected_backup(&self, path: &Path) -> Result<Option<&(String, u64)>, String> {
        #[cfg(test)]
        if self.allow_unprotected_fixture {
            return Ok(None);
        }
        let key = normalize_path(&path.to_string_lossy());
        if self.replaced_body.as_ref().is_some_and(|root| {
            key.strip_prefix(root).is_some_and(|suffix| suffix.starts_with('\\'))
        }) {
            return Ok(None);
        }
        self.backed_up.get(&key).map(Some).ok_or_else(|| unprotected_restore_error(path))
    }

    fn verify_backup_objects(&self, objects_root: &Path, groups: &[RestoreGroup]) -> Result<HashSet<&str>, String> {
        let mut verified = HashSet::new();
        for group in groups {
            for relative in group.protected_paths.iter().chain(group.entries.iter().map(|(path, _)| path)) {
                let path = safe_join(&group.root, relative)?;
                if !validate_restore_file(&path)? {
                    continue;
                }
                let Some((hash, size)) = self.expected_backup(&path)? else { continue };
                let current = fs::metadata(&path).map_err(|_| unprotected_restore_error(&path))?;
                if current.len() != *size {
                    return Err(unprotected_restore_error(&path));
                }
                if verified.insert(hash.as_str()) {
                    let object = object_path(objects_root, hash).map_err(|_| unprotected_restore_error(&path))?;
                    let metadata = fs::symlink_metadata(&object).map_err(|_| unprotected_restore_error(&path))?;
                    if !is_regular_object_file(&metadata) || sha256_file(&object).as_ref() != Ok(hash) {
                        return Err(unprotected_restore_error(&path));
                    }
                }
            }
        }
        Ok(verified)
    }

    fn verify_moved_file(&self, source: &Path, moved: &Path, verified: &HashSet<&str>) -> Result<(), String> {
        if let Some((hash, _)) = self.expected_backup(source)? {
            if !verified.contains(hash.as_str()) || sha256_file(moved).as_ref() != Ok(hash) {
                return Err(unprotected_restore_error(source));
            }
        }
        Ok(())
    }
}

fn unprotected_restore_error(path: &Path) -> String {
    format!("已停止恢复：当前文件没有可校验的备份，请先手动保留此文件再重试：{}", path.display())
}

#[derive(Default)]
struct RestoreSkips {
    unmatched_deletions: usize,
    excluded: usize,
}

struct RestoreUndo {
    backed_up_paths: HashSet<String>,
    installed_paths: HashSet<String>,
}

pub struct RestoreReceipt {
    journal: Journal,
    journal_directory: PathBuf,
    removed_paths: Vec<String>,
}

impl RestoreReceipt {
    pub fn record_commit(&self, store: &mut AppStore) {
        store.committed_save_restores.insert(self.journal.id().to_string());
    }

    /// 本次恢复中「当前存在、但不属于目标版本」而被移除的受保护文件（相对路径，已排序）。
    ///
    /// 只有在 `finalize_restore` 之后才成立：走 `rollback_restore` 时这些文件会被放回原处。
    pub fn removed_paths(&self) -> &[String] {
        &self.removed_paths
    }
}

/// 从各范围的回滚记录里算出「被移除的文件」：**被搬进回滚目录、但没有被装回去**的那些。
///
/// 恢复是让受保护范围精确回到该版本的状态，而不是与当前内容合并，所以当前存在、目标版本
/// 里却没有的受保护文件会被备份后丢弃。语义是对的，但用户必须能知道 —— `restore` 本身
/// 依赖 `AppHandle`、单测进不去，所以把这段判定抽出来单独测（存档管理审查 V10）。
fn removed_relative_paths(undo_groups: &[RestoreUndo]) -> Vec<String> {
    let mut removed: Vec<String> = undo_groups
        .iter()
        .flat_map(|undo| {
            undo.backed_up_paths
                .difference(&undo.installed_paths)
                .cloned()
        })
        .collect();
    removed.sort();
    removed
}

fn validate_restore_groups(groups: &[RestoreGroup]) -> Result<(), String> {
    if groups.is_empty() {
        return Err("保存版本没有可恢复的存档范围".to_string());
    }
    let mut touched_paths = HashSet::new();
    for group in groups {
        validate_restore_destinations(group)?;
        let paths = group.protected_paths.iter().chain(group.entries.iter().map(|(path, _)| path))
            .map(|relative| normalize_path(group.root.join(relative).to_string_lossy().as_ref()))
            .collect::<HashSet<_>>();
        for path in paths {
            if !touched_paths.insert(path.clone()) {
                return Err(format!("多个存档范围会修改同一文件，已停止恢复：{path}"));
            }
        }
    }
    for path in &touched_paths {
        let mut ancestor = Path::new(path).parent();
        while let Some(parent) = ancestor {
            if touched_paths.contains(parent.to_string_lossy().as_ref()) {
                return Err(format!("文件和存档子目录的目标路径冲突：{path}"));
            }
            ancestor = parent.parent();
        }
    }
    Ok(())
}

#[cfg(test)]
fn build_restore_groups(
    game: &Game,
    profile: &SaveProfile,
    version: &SaveVersion,
) -> Result<(Vec<RestoreGroup>, RestoreSkips), String> {
    build_restore_groups_with_history(game, profile, version, &KnownSavePaths::new())
}

fn build_restore_groups_with_history(
    game: &Game,
    profile: &SaveProfile,
    version: &SaveVersion,
    known_paths: &KnownSavePaths,
) -> Result<(Vec<RestoreGroup>, RestoreSkips), String> {
    let mut groups = HashMap::<String, RestoreGroup>::new();
    let empty_version = version.files.iter().all(|file| file.deleted);
    let mut skips = RestoreSkips::default();
    let mut registered_scopes = HashSet::new();
    for entry in &version.files {
        // 修复前的版本可能已经把恢复产物收了进去（那时没有任何地方拦得住它）。这类条目在
        // 这里直接跳过：既不回写垃圾、也不因为「条目落在哪个范围」而去报错。跳过而不是报错
        // 是刻意的 —— 一个内部工作目录不该让整个版本变成不可恢复（存档管理审查 V7）。
        // 历史数据不做迁移：无法判断当初那些文件是不是真残留，让它随剪枝自然淘汰。
        if path_is_restore_artifact(&entry.relative_path) {
            continue;
        }
        let relative = validate_relative(&entry.relative_path)?;
        if entry.deleted {
            if let Some(scope) = deleted_entry_scope(game, profile, entry, &relative)? {
                if is_excluded(&relative, scope) {
                    skips.excluded += 1;
                } else {
                    register_restore_group(game, profile, &mut groups, &mut registered_scopes, scope, known_paths)?;
                }
            } else if empty_version {
                return Err(format!(
                    "无法确认空存档条目 {} 对应的目录，请先检查存档保护范围",
                    entry.relative_path
                ));
            } else {
                skips.unmatched_deletions += 1;
            }
            continue;
        }
        let scope = find_scope_for_entry(profile, entry, &relative)?;
        if is_excluded(&relative, scope) {
            skips.excluded += 1;
            continue;
        }
        let root = restore_scope_root(game, scope)?;
        if root.exists() && !root.is_dir() {
            return Err(format!("存档范围不可访问：{}", root.display()));
        }
        if !root.exists() && !can_create_missing_restore_root(scope.root_type) {
            return Err(format!(
                "存档范围不存在，请先创建或重新选择：{}",
                root.display()
            ));
        }
        let key = register_restore_group(game, profile, &mut groups, &mut registered_scopes, scope, known_paths)?;
        let hash = entry
            .object_hash
            .clone()
            .ok_or_else(|| format!("保存版本缺少对象：{}", entry.relative_path))?;
        let group = groups.get_mut(&key).expect("restore group was inserted");
        if group
            .entries
            .iter()
            .any(|(existing, existing_hash)| existing == &relative && existing_hash != &hash)
        {
            return Err(format!(
                "保存版本包含冲突的存档文件：{}",
                entry.relative_path
            ));
        }
        group.entries.push((relative, hash));
    }
    for group in groups.values_mut() {
        group.entries.sort();
        group.entries.dedup();
    }
    let mut groups = groups.into_values().collect::<Vec<_>>();
    groups.sort_by(|left, right| {
        normalize_path(left.root.to_string_lossy().as_ref())
            .cmp(&normalize_path(right.root.to_string_lossy().as_ref()))
    });
    Ok((groups, skips))
}

fn register_restore_group(
    game: &Game,
    profile: &SaveProfile,
    groups: &mut HashMap<String, RestoreGroup>,
    registered_scopes: &mut HashSet<*const SaveScope>,
    scope: &SaveScope,
    known_paths: &KnownSavePaths,
) -> Result<String, String> {
    let root = restore_scope_root(game, scope)?;
    let key = normalize_path(root.to_string_lossy().as_ref());
    if registered_scopes.insert(std::ptr::from_ref(scope)) {
        validate_restore_root(&root)?;
        let protected = collect_protected_paths_with_history(
            &root, scope, &known_files_for_scope(profile, scope, known_paths),
        )?;
        groups.entry(key.clone()).or_insert_with(|| RestoreGroup {
            root,
            entries: Vec::new(),
            protected_paths: HashSet::new(),
        }).protected_paths.extend(protected);
    }
    Ok(key)
}

fn restore_scope_root(game: &Game, scope: &SaveScope) -> Result<PathBuf, String> {
    let root = scope_root(game, scope);
    if scope.root_type == SaveRootType::ManagedGame {
        let installed = strip_verbatim_prefix(Path::new(&game.managed_path));
        let installed_key = normalize_path(installed.to_string_lossy().as_ref());
        let root_key = normalize_path(root.to_string_lossy().as_ref());
        if !installed.is_dir()
            || (root_key != installed_key && !root_key.starts_with(&(installed_key + "\\")))
        {
            return Err("无法定位游戏目录内的存档范围，请先安装游戏或重新绑定存档目录".to_string());
        }
        if root_key == normalize_path(installed.to_string_lossy().as_ref())
            && normalize_path(&scope.root_path) != root_key
        {
            return Err("游戏目录内的存档范围已失效，请重新绑定存档目录".to_string());
        }
    }
    Ok(root)
}

fn deleted_entry_scope<'a>(
    game: &Game,
    profile: &'a SaveProfile,
    entry: &SaveFileEntry,
    relative: &str,
) -> Result<Option<&'a SaveScope>, String> {
    let exact = recorded_restore_scopes(profile, entry);
    if !exact.is_empty() {
        return unique_deleted_scope(&scopes_admitting_recorded_entry(exact, relative), relative);
    }
    let candidates = profile
        .scopes
        .iter()
        .filter(|scope| scope_matches_entry_location(scope, entry, relative))
        .collect::<Vec<_>>();
    let Some(recorded) = entry.root_path.as_deref() else {
        return unique_deleted_scope(&candidates, relative);
    };
    let Some(identity) = portable_save_root(effective_entry_root_type(entry), recorded, None) else {
        return Ok(None);
    };
    let portable = candidates.iter().copied()
        .filter(|scope| {
            std::iter::once(scope.root_path.as_str()).chain(scope_previous_paths(profile, scope))
                .any(|path| portable_save_root(scope.root_type, path, Some(game)).as_ref() == Some(&identity))
        })
        .collect::<Vec<_>>();
    unique_deleted_scope(&portable, relative)
}

fn unique_deleted_scope<'a>(
    candidates: &[&'a SaveScope],
    relative: &str,
) -> Result<Option<&'a SaveScope>, String> {
    match candidates {
        [] => Ok(None),
        [scope] => Ok(Some(*scope)),
        _ => Err(format!("删除记录 {relative} 对应多个存档目录，已停止恢复；请先检查存档保护范围")),
    }
}

fn portable_save_root(
    root_type: SaveRootType,
    path: &str,
    game: Option<&Game>,
) -> Option<(bool, String)> {
    let path = normalize_path(path);
    let under = |root: &Path| {
        let root = normalize_path(root.to_string_lossy().as_ref());
        if path == root {
            Some(String::new())
        } else {
            path.strip_prefix(&(root + "\\")).map(str::to_owned)
        }
    };
    if root_type == SaveRootType::ManagedGame {
        if let Some(sub) = game.and_then(|game| under(Path::new(&game.managed_path))) {
            return Some((false, sub));
        }
    }
    if root_type == SaveRootType::Documents {
        if let Some(sub) = public_documents_root().as_deref().and_then(under) {
            return Some((true, sub));
        }
        if let Some(sub) = documents_root().as_deref().and_then(under) {
            return Some((false, sub));
        }
    }
    let parts: Vec<_> = path.split('\\').collect();
    if !parts.first().is_some_and(|drive| drive.len() == 2 && drive.ends_with(':')) {
        return None;
    }
    let home = match parts.as_slice() {
        [_, "users", user, tail @ ..] if !user.is_empty() => Some((*user, tail)),
        _ => None,
    };
    let (public, sub) = match root_type {
        SaveRootType::Custom => return None,
        SaveRootType::ManagedGame => {
            let index = parts.windows(2).rposition(|parts| {
                parts[0] == "games" && Uuid::parse_str(parts[1]).is_ok()
            })?;
            (false, &parts[index + 2..])
        }
        SaveRootType::AppData => (false, home?.1.strip_prefix(&["appdata", "roaming"])?),
        SaveRootType::LocalAppData => (false, home?.1.strip_prefix(&["appdata", "local"])?),
        SaveRootType::LocalLow => (false, home?.1.strip_prefix(&["appdata", "locallow"])?),
        SaveRootType::Documents => {
            let (user, tail) = home?;
            let sub = match tail {
                ["documents", sub @ ..] => sub,
                [one_drive, "documents", sub @ ..]
                    if *one_drive == "onedrive" || one_drive.starts_with("onedrive - ") => sub,
                _ => return None,
            };
            (user == "public", sub)
        }
        SaveRootType::SavedGames => (false, home?.1.strip_prefix(&["saved games"])?),
        SaveRootType::UserProfile => (false, home?.1),
        SaveRootType::ProgramData => (false, parts[1..].strip_prefix(&["programdata"])?),
    };
    Some((public, sub.join("\\")))
}

fn validate_restore_destinations(group: &RestoreGroup) -> Result<(), String> {
    validate_restore_root(&group.root)?;
    for relative in group.protected_paths.iter().chain(group.entries.iter().map(|(path, _)| path)) {
        let destination = safe_join(&group.root, relative)?;
        let parent = destination.parent().ok_or("存档目标路径缺少父目录")?;
        ensure_parent_is_directory(parent)?;
        validate_restore_file(&destination)?;
    }
    Ok(())
}

fn validate_restore_root(root: &Path) -> Result<(), String> {
    if !root.is_absolute() || root.components().any(|component| matches!(
        component, std::path::Component::ParentDir
    )) {
        return Err(format!("存档根路径无效：{}", root.display()));
    }
    for path in root.ancestors() {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() && !is_redirecting_path(path, &metadata) => {}
            Ok(_) => return Err(format!("存档根路径包含非普通目录：{}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) if path.parent().is_none() && !path.has_root() => {}
            Err(error) => return Err(format!("检查存档根路径失败：{}：{error}", path.display())),
        }
    }
    Ok(())
}

fn validate_restore_file(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !is_redirecting_path(path, &metadata) => Ok(true),
        Ok(_) => Err(format!("存档目标不是普通文件，已停止恢复：{}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("检查存档目标失败：{}：{error}", path.display())),
    }
}

fn restore_group(
    objects_root: &Path,
    group: &RestoreGroup,
    journal: &Journal,
    protection: &RestoreProtection,
    verified_backups: &HashSet<&str>,
    mut on_progress: impl FnMut(usize, &str),
) -> Result<RestoreUndo, String> {
    let restore_id = journal.id();
    let staging = work_path(&group.root, RESTORE_STAGING_PREFIX, restore_id);
    let rollback = work_path(&group.root, RESTORE_ROLLBACK_PREFIX, restore_id);
    let target_paths = group
        .entries
        .iter()
        .map(|(relative, _)| relative.clone())
        .collect::<HashSet<_>>();
    let touched = group
        .protected_paths
        .union(&target_paths)
        .cloned()
        .collect::<HashSet<_>>();
    let mut backed_up_paths = HashSet::new();
    let mut installed_paths = HashSet::new();
    {
        fs::create_dir_all(&group.root).map_err(|err| format!("创建存档目录失败：{err}"))?;
        fs::create_dir(&staging).map_err(|err| format!("创建存档恢复暂存目录失败：{err}"))?;
        for (index, (relative, hash)) in group.entries.iter().enumerate() {
            let object = object_path(objects_root, hash)?;
            if !object.is_file() || sha256_file(&object)? != hash.to_ascii_lowercase() {
                return Err(format!("存档对象校验失败：{hash}"));
            }
            let staged = safe_join(&staging, relative)?;
            if let Some(parent) = staged.parent() {
                fs::create_dir_all(parent).map_err(|err| format!("创建存档恢复目录失败：{err}"))?;
            }
            fs::copy(&object, &staged).map_err(|err| format!("物化存档对象失败：{err}"))?;
            fs::OpenOptions::new().write(true).open(&staged).and_then(|file| file.sync_all())
                .map_err(|err| format!("刷新暂存存档失败：{err}"))?;
            on_progress(
                0,
                &format!("正在校验存档对象 {}/{}", index + 1, group.entries.len()),
            );
        }
        validate_restore_destinations(group)?;
        fs::create_dir(&rollback).map_err(|err| format!("创建存档回滚目录失败：{err}"))?;
        restore_journal::mark_ready(&staging, restore_id)?;
        for relative in &touched {
            let destination = safe_join(&group.root, relative)?;
            let exists = validate_restore_file(&destination)?;
            if target_paths.contains(relative) && exists == journal.was_new(&group.root, relative) {
                return Err(format!("准备恢复期间存档目标已变化：{}", destination.display()));
            }
            if exists {
                let backup = safe_join(&rollback, relative)?;
                if let Some(parent) = backup.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|err| format!("创建存档回滚目录失败：{err}"))?;
                }
                fs::rename(&destination, &backup)
                    .map_err(|err| format!("保护当前存档失败：{err}"))?;
                protection.verify_moved_file(&destination, &backup, verified_backups)?;
                backed_up_paths.insert(relative.clone());
            }
        }
        for (index, (relative, _)) in group.entries.iter().enumerate() {
            let staged = safe_join(&staging, relative)?;
            let destination = safe_join(&group.root, relative)?;
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent).map_err(|err| format!("创建存档目录失败：{err}"))?;
            }
            if validate_restore_file(&destination)? {
                return Err(format!("恢复过程中出现新的存档目标：{}", destination.display()));
            }
            fs::rename(&staged, &destination).map_err(|err| format!("提交存档文件失败：{err}"))?;
            installed_paths.insert(relative.clone());
            on_progress(
                1,
                &format!("正在恢复存档文件 {}/{}", index + 1, group.entries.len()),
            );
        }
    }
    Ok(RestoreUndo {
        backed_up_paths,
        installed_paths,
    })
}

fn append_rollback_errors(error: String, rollback_errors: Vec<String>) -> String {
    if rollback_errors.is_empty() {
        error
    } else {
        format!(
            "{error}；自动回滚失败，回滚副本已保留：{}",
            rollback_errors.join("；")
        )
    }
}

/// 清扫单个存档根目录下的恢复产物：先把 rollback 里的原存档归位，再删产物目录。
///
/// 只扫**顶层**（不递归）—— 产物就建在范围根下，递归进去反而容易碰到用户自己的同名目录。
/// 逐项验证后才动手：名字必须严格匹配 `.gamesaver-{restore,rollback}-<32位十六进制>`，
/// 且必须是**真目录**（符号链接 / 目录联接一律跳过，见 `is_reparse_point`）。
fn sweep_restore_artifacts(root: &Path) -> Result<(), String> {
    // 用 `BTreeMap` 而不是 `HashMap`：万一同一个范围里躺着两轮崩溃留下的产物，处理顺序
    // 至少是可复现的，不会每次启动换个结果。
    let mut staging = BTreeMap::new();
    let mut rollback = BTreeMap::new();
    for entry in fs::read_dir(root).map_err(|err| format!("读取存档目录失败：{err}"))? {
        let path = entry
            .map_err(|err| format!("读取存档目录失败：{err}"))?
            .path();
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let (bucket, suffix) = if let Some(suffix) = name.strip_prefix(RESTORE_STAGING_PREFIX) {
            (&mut staging, suffix)
        } else if let Some(suffix) = name.strip_prefix(RESTORE_ROLLBACK_PREFIX) {
            (&mut rollback, suffix)
        } else {
            continue;
        };
        if !is_restore_artifact_id(suffix) {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            continue;
        }
        bucket.insert(suffix.to_string(), path);
    }

    let mut errors = Vec::new();
    for (id, rollback_dir) in &rollback {
        // 同 id 的 staging 只是目标版本副本，不含用户数据，无论归位成功与否都可以清掉。
        let staged = staging.remove(id);
        match restore_rollback_contents(root, rollback_dir) {
            Ok(()) => {
                remove_artifact_dir(rollback_dir, "存档回滚副本", &mut errors);
                if let Some(staged) = staged {
                    remove_artifact_dir(&staged, "存档恢复暂存目录", &mut errors);
                }
            }
            Err(error) => {
                errors.push(error);
                if let Some(staged) = staged {
                    remove_artifact_dir(&staged, "存档恢复暂存目录", &mut errors);
                }
            }
        }
    }
    // 剩下的 staging 都没有配对的 rollback，说明崩溃发生在「还没动用户文件」之前 ——
    // 这类残留可以直接删。
    for staged in staging.values() {
        remove_artifact_dir(staged, "存档恢复暂存目录", &mut errors);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

fn remove_artifact_dir(path: &Path, label: &str, errors: &mut Vec<String>) {
    match fs::remove_dir_all(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => errors.push(format!("清理{label}失败：{}：{error}", path.display())),
    }
}

/// 把回滚目录里的原存档按相对路径搬回存档根目录。
///
/// **全部成功才返回 `Ok`** —— 只要有一个文件没归位，调用方就不该删回滚目录，否则那个文件
/// 就永远找不回来了。
fn restore_rollback_contents(root: &Path, rollback: &Path) -> Result<(), String> {
    let mut errors = Vec::new();
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    for entry in WalkDir::new(rollback).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                errors.push(format!("扫描存档回滚副本失败：{error}"));
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(rollback) else {
            errors.push(format!("存档回滚副本路径异常：{}", entry.path().display()));
            continue;
        };
        let relative = match validate_relative(relative.to_string_lossy().as_ref()) {
            Ok(relative) => relative,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let destination = match safe_join(root, &relative) {
            Ok(destination) => destination,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        // 本次恢复可能已经把同名文件写到这个位置了，文件直接覆盖即可（std 的 rename 在
        // Windows 上带 MOVEFILE_REPLACE_EXISTING）。若是目录则不擅自删除：报错并把回滚副本
        // 留着，用户还能自己把文件捞回去。
        if let Err(error) = validate_restore_file(&destination) {
            errors.push(error);
            continue;
        }
        moves.push((entry.path().to_path_buf(), destination));
    }
    // 全部列完才开始搬：`WalkDir` 在 Windows 上走的是 `FindNextFile` 语义，边遍历边把条目
    // rename 走，可能让枚举漏掉后面的文件 —— 而漏掉的文件会连同回滚副本一起被删掉。
    for (source, destination) in moves {
        if let Some(parent) = destination.parent() {
            if let Err(error) = ensure_parent_is_directory(parent) {
                errors.push(error);
                continue;
            }
            if let Err(error) = fs::create_dir_all(parent) {
                errors.push(format!("创建存档目录失败：{error}"));
                continue;
            }
        }
        if let Err(error) = fs::rename(&source, &destination) {
            errors.push(format!(
                "恢复原存档 {} 失败：{error}",
                destination.display()
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

pub(crate) fn collect_protected_paths(
    root: &Path,
    scope: &SaveScope,
) -> Result<HashSet<String>, String> {
    collect_protected_paths_with_history(root, scope, &[])
}

fn collect_protected_paths_with_history(
    root: &Path,
    scope: &SaveScope,
    known_files: &[&HashSet<String>],
) -> Result<HashSet<String>, String> {
    let mut paths = HashSet::new();
    for relative in &scope.confirmed_files {
        let relative = validate_relative(relative)?;
        let path = safe_join(root, &relative)?;
        if is_protected_file(&path, &relative, scope) {
            paths.insert(relative);
        }
    }
    if scope.unknown_file_policy == UnknownFilePolicy::Ignore {
        return Ok(paths);
    }
    for relative in &scope.include_directories {
        let directory = validate_relative(relative)?;
        if matching_directory_exclusion(&directory, scope).is_some() {
            continue;
        }
        let path = safe_join(root, &directory)?;
        if !path.is_dir() {
            continue;
        }
        for entry in walk_scope_directory(root, &path, scope) {
            let entry = entry.map_err(|err| format!("扫描当前存档失败：{err}"))?;
            if !entry.file_type().is_file() {
                continue;
            }
            let relative = normalize_relative(
                entry
                    .path()
                    .strip_prefix(root)
                    .map_err(|_| "存档文件超出保护范围".to_string())?
                    .to_string_lossy()
                    .as_ref(),
            );
            if !scope_admits_directory_file(scope, &relative, entry.path(), known_files) {
                continue;
            }
            if is_protected_file(entry.path(), &relative, scope) {
                paths.insert(relative);
            }
        }
    }
    Ok(paths)
}

fn is_protected_file(path: &Path, relative: &str, scope: &SaveScope) -> bool {
    path.is_file()
        && !is_excluded(relative, scope)
        // 恢复产物不算受保护文件。它的职责是「恢复前把这些文件搬进 rollback 目录」，
        // 而把上一次的残留搬走只会让垃圾换个位置呆着，清不出存档目录（存档管理审查 V7）。
        && !path_is_restore_artifact(relative)
        && scope
            .max_file_bytes
            .map(|limit| {
                fs::metadata(path)
                    .map(|metadata| metadata.len() <= limit)
                    .unwrap_or(false)
            })
            .unwrap_or(true)
}

fn scope_previous_paths<'a>(
    profile: &'a SaveProfile,
    scope: &'a SaveScope,
) -> impl Iterator<Item = &'a str> {
    let current = normalize_path(&scope.root_path);
    profile.root_bindings.iter().filter_map(move |binding| {
        (binding.root_type == scope.root_type && normalize_path(&binding.current_path) == current)
            .then_some(binding.previous_path.as_str())
    })
}

fn scope_matches_recorded_root(profile: &SaveProfile, scope: &SaveScope, entry: &SaveFileEntry) -> bool {
    entry.root_path.as_deref().is_some_and(|path| {
        let recorded = normalize_path(path);
        normalize_path(&scope.root_path) == recorded
            || scope_previous_paths(profile, scope).any(|previous| normalize_path(previous) == recorded)
    })
}

fn effective_entry_root_type(entry: &SaveFileEntry) -> SaveRootType {
    match entry.root_path.as_deref() {
        Some(path) => crate::domain::repair_legacy_root_type(entry.root_type, path, None),
        None => entry.root_type,
    }
}

fn scope_matches_entry_location(scope: &SaveScope, entry: &SaveFileEntry, relative: &str) -> bool {
    scope.root_type == effective_entry_root_type(entry) && scope_includes_relative(relative, scope)
}

fn scope_matches_entry_loose(scope: &SaveScope, entry: &SaveFileEntry, relative: &str) -> bool {
    scope_matches_entry_location(scope, entry, relative) && !is_excluded(relative, scope)
}

fn recorded_restore_scopes<'a>(
    profile: &'a SaveProfile,
    entry: &SaveFileEntry,
) -> Vec<&'a SaveScope> {
    let entry_type = effective_entry_root_type(entry);
    profile
        .scopes
        .iter()
        .filter(|scope| {
            scope.root_type == entry_type && scope_matches_recorded_root(profile, scope, entry)
        })
        .collect()
}

fn scopes_admitting_recorded_entry<'a>(
    mut scopes: Vec<&'a SaveScope>,
    relative: &str,
) -> Vec<&'a SaveScope> {
    scopes.retain(|scope| scope_includes_relative(relative, scope) || is_excluded(relative, scope));
    scopes
}

/// 从末尾往前数，两个路径一共有多少段完全相同。
///
/// 名字就是它做的事。这里原本叫 `trailing_path_components_match`，却只比**最后一段**文件名
/// —— 名不符实，且会漏掉「末段同名、但其中一个明显更近」的情形（评审 R6）。
///
/// 只比**尾段**而不是整条路径，是因为这个判定的存在意义就是跨设备恢复：换台机器用户名必然
/// 不同（`C:\Users\Alice\...` vs `C:\Users\Bob\...`），而 `normalize_path` 并不剥用户目录
/// 前缀。从末尾往回数，用户名那一层的差异落在计数之外，正好被忽略。这也正是评审文档建议的
/// 「比较完整尾段序列」**不能照做**的原因 —— 那样会把跨设备恢复直接打断。
fn trailing_path_component_match_len(a: &str, b: &str) -> usize {
    let norm_a = normalize_path(a);
    let norm_b = normalize_path(b);
    let parts_a: Vec<&str> = norm_a.split('\\').filter(|p| !p.is_empty()).collect();
    let parts_b: Vec<&str> = norm_b.split('\\').filter(|p| !p.is_empty()).collect();
    parts_a
        .iter()
        .rev()
        .zip(parts_b.iter().rev())
        .take_while(|(left, right)| left == right)
        .count()
}

/// 在一组同类型候选范围中，按条目记录的 `root_path` 选出唯一匹配者。
///
/// 先按物理路径精确匹配（同机、路径未改动），再按**共同尾段最长**匹配（跨设备或存档目录被
/// 改动过）。候选只有一个时直接返回；无法唯一确定时返回 `None` —— 调用方据此报错，绝不
/// 「随便挑一个」。
///
/// 为什么是「共同尾段最长」而不是「末段是否同名」：后者只能给出一个是/否，遇到两个候选末段
/// 同名就只好放弃。改成比长度之后，其中路径更接近的那个能被唯一选出来。这个改动是**严格
/// 超集**，不会把原来选对的变成选错：
///   - 旧实现能选出结果，等价于「恰好一个候选末段同名」，也就是「恰好一个候选共同尾段 ≥ 1」，
///     而它必然同时是最长者 —— 新实现选中的仍是同一个；
///   - 旧实现放弃（返回 `None`）的场景里，新实现只在**最长者唯一**时才给出结果，仍然同分就
///     照旧放弃。
fn pick_scope_by_root_path<'a>(
    profile: &SaveProfile,
    candidates: &[&'a SaveScope],
    entry: &SaveFileEntry,
) -> Option<&'a SaveScope> {
    if candidates.is_empty() {
        return None;
    }
    if candidates.len() == 1 {
        return Some(candidates[0]);
    }

    let entry_root = entry.root_path.as_deref()?;
    let exact: Vec<&'a SaveScope> = candidates
        .iter()
        .copied()
        .filter(|scope| scope_matches_recorded_root(profile, scope, entry))
        .collect();
    if exact.len() == 1 {
        return Some(exact[0]);
    }

    let mut best: Option<(usize, &'a SaveScope)> = None;
    let mut tied = false;
    for scope in candidates.iter().copied() {
        let score = std::iter::once(scope.root_path.as_str())
            .chain(scope_previous_paths(profile, scope))
            .map(|path| trailing_path_component_match_len(entry_root, path))
            .max()
            .unwrap_or_default();
        if score == 0 {
            continue;
        }
        match best {
            Some((best_score, _)) if score < best_score => {}
            Some((best_score, _)) if score == best_score => tied = true,
            _ => {
                best = Some((score, scope));
                tied = false;
            }
        }
    }
    match best {
        Some((_, scope)) if !tied => Some(scope),
        _ => None,
    }
}

fn find_scope_for_entry<'a>(
    profile: &'a SaveProfile,
    entry: &SaveFileEntry,
    relative: &str,
) -> Result<&'a SaveScope, String> {
    // 1. Tier 1: Exact physical path match (local machine, unmodified path)
    let exact = recorded_restore_scopes(profile, entry);
    let candidates = if exact.is_empty() {
        profile
            .scopes
            .iter()
            .filter(|scope| scope_matches_entry_location(scope, entry, relative))
            .collect()
    } else {
        scopes_admitting_recorded_entry(exact, relative)
    };
    match candidates.as_slice() {
        [scope] => Ok(scope),
        [] => Err(format!(
            "保存版本中的文件不属于当前存档范围：{}",
            entry.relative_path
        )),
        _ => pick_scope_by_root_path(profile, &candidates, entry).ok_or_else(|| {
            format!(
                "保存版本缺少存档范围路径，无法安全恢复：{}",
                entry.relative_path
            )
        }),
    }
}

/// 为「读取条目对应的磁盘文件」挑选存档范围 —— 打包上传路径使用。
///
/// 与恢复侧的 [`find_scope_for_entry`] 有意不同：这里**不**要求条目仍落在当前启用、
/// 未被排除的范围内。用户收窄存档范围或改动存档目录之后，旧版本里那些落在范围外的文件
/// 仍应能被读取并上传（它们本来就来自这台机器）。因此只按 `root_type` 取候选，再用
/// `root_path` 消歧；候选唯一时直接返回，存在多个同类型范围且无法唯一确定时**报错而不是
/// 猜一个** —— 猜错会把不相干的文件静默打进备份。
pub(crate) fn find_scope_for_read<'a>(
    profile: &'a SaveProfile,
    entry: &SaveFileEntry,
) -> Result<&'a SaveScope, String> {
    let entry_type = effective_entry_root_type(entry);
    let candidates: Vec<&SaveScope> = profile
        .scopes
        .iter()
        .filter(|scope| scope.root_type == entry_type)
        .collect();
    if candidates.is_empty() {
        return Err(format!("未找到匹配的作用域：{entry_type:?}"));
    }
    pick_scope_by_root_path(profile, &candidates, entry).ok_or_else(|| {
        format!(
            "存在多个同类型存档范围，无法确定该文件的位置：{}",
            entry.relative_path
        )
    })
}

pub(crate) fn scope_root(game: &Game, scope: &SaveScope) -> PathBuf {
    if matches!(scope.root_type, SaveRootType::ManagedGame) {
        let managed = strip_verbatim_prefix(Path::new(&game.managed_path));
        let scope_path = strip_verbatim_prefix(Path::new(&scope.root_path));
        if scope.root_path.trim().is_empty() || scope_path == managed {
            managed
        } else if scope_path.starts_with(&managed) {
            scope_path
        } else {
            let game_folder = managed
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let scope_str = scope_path.to_string_lossy().replace('/', "\\");
            let marker = format!("\\{}\\", game_folder);
            if let Some(pos) = scope_str.rfind(&marker) {
                let sub = &scope_str[pos + marker.len()..];
                if !sub.is_empty() {
                    return managed.join(sub);
                }
            }
            if scope_path.is_dir() {
                scope_path
            } else {
                managed
            }
        }
    } else {
        strip_verbatim_prefix(Path::new(&scope.root_path))
    }
}

fn can_create_missing_restore_root(root_type: SaveRootType) -> bool {
    matches!(
        root_type,
        SaveRootType::ManagedGame
            | SaveRootType::AppData
            | SaveRootType::LocalAppData
            | SaveRootType::LocalLow
            | SaveRootType::Documents
            | SaveRootType::SavedGames
            | SaveRootType::UserProfile
            | SaveRootType::ProgramData
    )
}

/// 对象在仓库里的落盘路径。
///
/// 只依赖**对象根目录**、不依赖 `&AppHandle`：`AppHandle` 会把整条 Tauri 运行时拖进单元
/// 测试的链接依赖，于是「恢复」这条最该被测的路径反而起不了测试。而按哈希定位对象这件事
/// 本身与 Tauri 毫无关系，所以这里改成按目录寻址，由调用方（`restore` / `read_object` /
/// `SaveRepository::object_path`）负责先把 `AppHandle` 解析成目录。
fn object_path(objects_root: &Path, hash: &str) -> Result<PathBuf, String> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("存档对象哈希无效：{hash}"));
    }
    Ok(objects_root.join(&hash[..2]).join(hash))
}

fn validate_relative(path: &str) -> Result<String, String> {
    let path = Path::new(path);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(format!("存档相对路径无效：{}", path.display()));
    }
    Ok(normalize_relative(path.to_string_lossy().as_ref()))
}

fn safe_join(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative = Path::new(relative);
    if relative.components().any(|component| !matches!(
        component, std::path::Component::Normal(_) | std::path::Component::CurDir
    ))
    {
        return Err(format!("存档路径包含无效的上级目录：{relative:?}"));
    }
    let mut current = root.to_path_buf();
    for component in relative.components() {
        if let std::path::Component::Normal(part) = component {
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(metadata) if is_redirecting_path(&current, &metadata) => return Err(format!(
                    "存档路径包含符号链接或重解析点：{}", current.display()
                )),
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(format!("检查存档路径失败：{}：{err}", current.display())),
            }
        }
    }
    Ok(root.join(relative))
}

fn ensure_parent_is_directory(path: &Path) -> Result<(), String> {
    let mut current = path;
    while !current.exists() {
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent;
    }
    if current.is_file() {
        return Err(format!("存档目标目录被文件占用：{}", current.display()));
    }
    Ok(())
}

#[cfg(test)]
fn collect_profile_files(profile: &SaveProfile) -> Result<Vec<CollectedFile>, String> {
    Ok(scan_profile_files(profile, None, &KnownSavePaths::new())?.files)
}

fn known_save_paths<'a>(versions: impl Iterator<Item = &'a SaveVersion>) -> KnownSavePaths {
    let mut paths = KnownSavePaths::new();
    for entry in versions.flat_map(|version| &version.files) {
        if let Some(root) = &entry.root_path {
            paths
                .entry((effective_entry_root_type(entry), normalize_path(root)))
                .or_default()
                .insert(normalize_relative(&entry.relative_path));
        }
    }
    paths
}

fn game_known_save_paths_in(state: &AppState, game_uid: &str) -> Result<KnownSavePaths, String> {
    let store = state.store.lock().map_err(|_| "读取存档历史失败".to_string())?;
    Ok(known_save_paths(store.save_versions.iter().filter(|version| version.game_uid == game_uid)))
}

fn known_files_for_scope<'a>(
    profile: &SaveProfile,
    scope: &SaveScope,
    known_paths: &'a KnownSavePaths,
) -> Vec<&'a HashSet<String>> {
    std::iter::once(scope.root_path.as_str())
        .chain(scope_previous_paths(profile, scope))
        .filter_map(|path| known_paths.get(&(scope.root_type, normalize_path(path))))
        .collect()
}

fn scan_profile_files(
    profile: &SaveProfile,
    latest: Option<&SaveVersion>,
    known_paths: &KnownSavePaths,
) -> Result<SaveScan, String> {
    let mut files = BTreeMap::new();
    let mut readable_roots = HashSet::new();
    for scope in &profile.scopes {
        let path = strip_verbatim_prefix(Path::new(&scope.root_path));
        if !scan_path_is_kind(&path, fs::Metadata::is_dir)? {
            if scope_has_live_history(profile, scope, latest) {
                return Err(unavailable_save_root(&path, "目录不存在"));
            }
            continue;
        }
        let root = strip_verbatim_prefix(
            &path
                .canonicalize()
                .map_err(|error| unavailable_save_root(&path, error))?,
        );
        if readable_roots.insert(path.clone()) {
            fs::read_dir(&path).map_err(|error| unavailable_save_root(&path, error))?;
        }
        for relative in &scope.confirmed_files {
            if is_excluded(relative, scope) {
                continue;
            }
            let candidate = root.join(relative);
            if scan_path_is_kind(&candidate, fs::Metadata::is_file)? {
                add_candidate(
                    &mut files,
                    &candidate,
                    &root,
                    scope,
                    CandidateSource::Confirmed,
                )?;
            }
        }
        if scope.unknown_file_policy == UnknownFilePolicy::Ignore {
            continue;
        }
        let known_files = known_files_for_scope(profile, scope, known_paths);
        for relative in &scope.include_directories {
            if matching_directory_exclusion(relative, scope).is_some() {
                continue;
            }
            let directory = root.join(relative);
            if !scan_path_is_kind(&directory, fs::Metadata::is_dir)? {
                continue;
            }
            for entry in walk_scope_directory(&root, &directory, scope) {
                let entry = entry.map_err(|error| unavailable_save_root(&directory, error))?;
                if entry.file_type().is_file() {
                    add_candidate(
                        &mut files,
                        entry.path(),
                        &root,
                        scope,
                        CandidateSource::Directory(&known_files),
                    )?;
                }
            }
            readable_roots.insert(directory);
        }
    }
    Ok(SaveScan {
        files: files.into_values().collect(),
        readable_roots,
    })
}

fn scope_has_live_history(
    profile: &SaveProfile,
    scope: &SaveScope,
    latest: Option<&SaveVersion>,
) -> bool {
    latest.is_some_and(|version| {
        version.files.iter().filter(|entry| !entry.deleted).any(|entry| {
            scope_matches_entry_loose(scope, entry, &entry.relative_path)
                && find_scope_for_entry(profile, entry, &entry.relative_path)
                    .map_or(true, |matched| std::ptr::eq(matched, scope))
        })
    })
}

fn scan_path_is_kind(path: &Path, expected: fn(&fs::Metadata) -> bool) -> Result<bool, String> {
    match fs::metadata(path) {
        Ok(metadata) if expected(&metadata) => Ok(true),
        Ok(_) => Err(unavailable_save_root(path, "路径类型与存档配置不符")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(unavailable_save_root(path, error)),
                Ok(_) => Err(unavailable_save_root(path, "存档路径无法访问或扫描时发生变化")),
            }
        }
        Err(error) => Err(unavailable_save_root(path, error)),
    }
}

fn unavailable_save_root(path: &Path, cause: impl std::fmt::Display) -> String {
    format!(
        "无法确认存档路径「{}」：{cause}。已停止本次存档备份并保留已有版本，请检查磁盘连接和存档目录。",
        path.display()
    )
}

/// 某个文件是怎么进入收集视野的 —— 决定它要不要过 `unknown_file_policy` 那道门。
enum CandidateSource<'a> {
    /// `confirmed_files` 里被显式确认过：无论如何都算这个范围的一员。
    Confirmed,
    /// `include_directories` 目录级遍历出来的：可能是「未知文件」。
    Directory(&'a [&'a HashSet<String>]),
}

/// `include_directories` 目录级收集时，目录里那些**没有**显式列进 `confirmed_files` 的文件
/// （未知文件）是否算作这个范围的一员。
///
/// 判定分三层，顺序有意为之：
///
/// 1. 显式确认过的文件永远算数 —— 不受策略与启发式影响。
/// 2. `unknown_file_policy != Protect` 直接拒绝 —— 这是用户开关「仅保护已确认文件」。
/// 3. 历史可识别同一个档位；其余文件需有存档线索。两者都受噪音和资源类型过滤。
///
/// 收集侧（`collect_profile_files`）与恢复侧（`collect_protected_paths`）共用本函数：
/// 只在一侧生效就会出现「恢复时把一个从没备份过的文件当受保护删掉」，或者反过来
/// 「备份了却在恢复时当作不存在」。
///
/// 入参 `normalized_relative` 需已归一化；`absolute` 需是该文件的实际路径（候选启发式要看
/// 扩展名、文件名与祖先目录名）。
fn scope_admits_directory_file(
    scope: &SaveScope,
    normalized_relative: &str,
    absolute: &Path,
    known_files: &[&HashSet<String>],
) -> bool {
    if scope_confirms_file(scope, normalized_relative) {
        return true;
    }
    if scope.unknown_file_policy != UnknownFilePolicy::Protect {
        return false;
    }
    if known_files.iter().any(|paths| paths.contains(normalized_relative)) {
        return is_automatic_save_file(absolute);
    }
    is_save_candidate(&absolute.to_string_lossy())
}

fn scope_admits_new_numbered_slot(
    scope: &SaveScope,
    normalized_relative: &str,
    absolute: &Path,
) -> bool {
    if scope.unknown_file_policy != UnknownFilePolicy::Protect || !is_automatic_save_file(absolute) {
        return false;
    }
    let candidate = Path::new(normalized_relative);
    let Some(prefix) = numbered_slot_prefix(candidate) else {
        return false;
    };
    scope.confirmed_files.iter().any(|confirmed| {
        let normalized = normalize_relative(confirmed);
        let confirmed = Path::new(&normalized);
        candidate.parent() == confirmed.parent()
            && candidate.extension() == confirmed.extension()
            && numbered_slot_prefix(confirmed) == Some(prefix)
            && !is_save_candidate(&Path::new(&scope.root_path).join(confirmed).to_string_lossy())
    })
}

fn numbered_slot_prefix(path: &Path) -> Option<&str> {
    let stem = path.file_stem()?.to_str()?;
    let prefix = stem.trim_end_matches(|character: char| character.is_ascii_digit());
    (!prefix.is_empty() && prefix.len() < stem.len()).then_some(prefix)
}

fn add_candidate(
    files: &mut BTreeMap<String, CollectedFile>,
    path: &Path,
    root: &Path,
    scope: &SaveScope,
    source: CandidateSource<'_>,
) -> Result<(), String> {
    // 先算相对路径、再跑便宜的门、**最后**才 canonicalize —— 顺序是性能的关键。
    //
    // 目录级来源可能一次送来上万个文件（范围根就是游戏安装目录时），而其中绝大多数会在
    // 下面几道门被挡掉。若照旧先 canonicalize，被挡掉的那些也各付一次开句柄的代价
    // （Windows 上是 `GetFinalPathNameByHandle`，实测约 258µs/次，见评审文档 P5）。
    // 所以目录级来源先用**词法**相对路径过门，只有幸存者才 canonicalize。
    //
    // 等价性：`root` 在 `collect_profile_files` 开头已 canonical，遍历用 `follow_links(false)`，
    // 所以 `root.join(..)` 出来的路径没有符号链接或 8.3 短名需要解析，词法相对路径与
    // canonical 相对路径经 `normalize_relative` 后是同一个字符串 —— 门看到的东西不变。
    // 幸存者照旧 canonicalize，因此**存储路径与改动前逐字节相同**。
    //
    // 显式确认的来源（数量少）保持原样先 canonicalize：`confirmed_files` 可能指向符号链接，
    // 那种情况下词法路径与解析后路径真的不同，语义必须原样保留。
    let resolved = match source {
        CandidateSource::Confirmed => Some(strip_verbatim_prefix(
            &path
                .canonicalize()
                .map_err(|error| unavailable_save_root(path, error))?,
        )),
        CandidateSource::Directory(_) => None,
    };
    let relative_path = relative_path_of(resolved.as_deref().unwrap_or(path), root)?;
    if is_excluded(&relative_path, scope) {
        return Ok(());
    }
    // 目录级收集出来的文件可能是「这个范围从没确认过的未知文件」，是否纳入由
    // `unknown_file_policy` 决定；`confirmed_files` 那条路进来的不走这道门。
    if let CandidateSource::Directory(known_files) = source {
        if !scope_admits_directory_file(scope, &relative_path, path, known_files)
            && !scope_admits_new_numbered_slot(scope, &relative_path, path)
        {
            return Ok(());
        }
    }
    // 恢复产物绝不进版本。它是 `restore_group` 的工作目录，正常情况下早已被清掉；能走到
    // 这里说明上一次恢复被强杀、残留还留在存档目录里。收进版本之后它还会一路被上传云端，
    // 将来恢复那一版时再把垃圾铺回存档目录，且每崩一次多一份（存档管理审查 V7）。
    //
    // 这道判定刻意不塞进 `is_excluded`：`is_excluded` 还被
    // `scope_matches_entry_loose` 用来判「条目属于哪个
    // 范围」，挂上去会让**历史上已被污染**的版本在恢复时找不到范围而整场失败 —— 那是
    // V2 那个失败模式，只是换了个诱因。
    if path_is_restore_artifact(&relative_path) {
        return Ok(());
    }

    // 幸存者才 canonicalize：存储路径保持 canonical 形态，与改动前逐字节相同。
    let path = match resolved {
        Some(resolved) => resolved,
        None => strip_verbatim_prefix(
            &path
                .canonicalize()
                .map_err(|error| unavailable_save_root(path, error))?,
        ),
    };
    let relative_path = relative_path_of(&path, root)?;
    let metadata = fs::metadata(&path).map_err(|error| unavailable_save_root(&path, error))?;
    if !metadata.is_file() {
        return Err(unavailable_save_root(&path, "扫描期间存档文件类型发生变化"));
    }
    if scope
        .max_file_bytes
        .is_some_and(|limit| metadata.len() > limit)
    {
        return Ok(());
    }
    let size = metadata.len();
    let mtime_ms = mtime_millis(&metadata);
    files.insert(
        normalize_path(path.to_string_lossy().as_ref()),
        CollectedFile {
            path,
            root_type: scope.root_type,
            root_path: Some(scope.root_path.clone()),
            relative_path,
            size,
            mtime_ms,
        },
    );
    Ok(())
}

/// 把 `path` 相对 `root` 归一化成存档相对路径（`normalize_relative` 负责大小写与分隔符）。
///
/// 只做词法运算、不碰文件系统 —— 调用方据此可以在付 `canonicalize` 的代价之前先跑便宜的门
/// （见 `add_candidate` 与评审文档 P5）。
fn relative_path_of(path: &Path, root: &Path) -> Result<String, String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| format!("存档文件超出保护范围：{}", path.display()))?;
    Ok(normalize_relative(relative.to_string_lossy().as_ref()))
}

fn mtime_millis(metadata: &fs::Metadata) -> Option<u64> {
    metadata.modified().ok().and_then(|time| {
        time.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_millis() as u64)
    })
}

fn is_excluded(relative_path: &str, scope: &SaveScope) -> bool {
    matching_exclusion(relative_path, scope).is_some()
}

pub(crate) fn matching_exclusion<'a>(relative_path: &str, scope: &'a SaveScope) -> Option<&'a str> {
    let normalized = normalize_relative(relative_path);
    let (directory, file_name) = normalized.rsplit_once('/').unwrap_or((".", &normalized));
    scope
        .exclude_exact
        .iter()
        .find(|value| normalized == normalize_relative(value))
        .map(String::as_str)
        .or_else(|| matching_directory_exclusion(directory, scope))
        .or_else(|| {
            scope
                .exclude_patterns
                .iter()
                .find(|pattern| wildcard_matches(file_name, pattern))
                .map(String::as_str)
        })
}

pub(crate) fn matching_directory_exclusion<'a>(
    directory: &str,
    scope: &'a SaveScope,
) -> Option<&'a str> {
    let directory = normalize_relative(directory);
    scope.exclude_directories.iter().find_map(|value| {
        let rule = normalize_relative(value);
        let matches = if rule == "." {
            false
        } else if rule.contains('/') {
            directory == rule
                || directory
                    .strip_prefix(&rule)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        } else {
            directory.split('/').any(|part| part == rule)
        };
        matches.then_some(value.as_str())
    })
}

fn walk_scope_directory<'a>(
    root: &'a Path,
    start: &Path,
    scope: &'a SaveScope,
) -> impl Iterator<Item = walkdir::Result<walkdir::DirEntry>> + 'a {
    WalkDir::new(start)
        .follow_links(false)
        .into_iter()
        .filter_entry(move |entry| {
            !entry.file_type().is_dir()
                || entry.path().strip_prefix(root).ok().is_none_or(|relative| {
                    matching_directory_exclusion(&relative.to_string_lossy(), scope).is_none()
                })
        })
}

/// `restore_group` 在用户存档根目录里建的两个工作目录（存档管理审查 V7）。
const RESTORE_STAGING_PREFIX: &str = ".gamesaver-restore-";
const RESTORE_ROLLBACK_PREFIX: &str = ".gamesaver-rollback-";

/// 名字后缀是不是 `restore_group` 拼出来的那个 id（`Uuid::simple()`，32 位十六进制）。
///
/// 要求「非空且全为十六进制」而不是「非空即可」：用户完全可能真有一个叫
/// `.gamesaver-restore-notes.txt` 的文件，只认前缀会把它一起当产物排除 —— 等于替用户丢掉
/// 一个存档。严格一点的代价只是极少数畸形残留要靠启动清扫之外的路径处理。
fn is_restore_artifact_id(suffix: &str) -> bool {
    !suffix.is_empty() && suffix.chars().all(|value| value.is_ascii_hexdigit())
}

/// 单个路径分量是否为恢复产物目录名。
fn is_restore_artifact_name(name: &str) -> bool {
    [RESTORE_STAGING_PREFIX, RESTORE_ROLLBACK_PREFIX]
        .iter()
        .filter_map(|prefix| name.strip_prefix(prefix))
        .any(is_restore_artifact_id)
}

/// 相对路径里**任一分量**是恢复产物即为真。
///
/// 取分量而不是只看首段：范围根可以嵌套（外层范围根里就含内层范围根），内层范围留下的
/// 产物在外层看来就是二级目录。
fn path_is_restore_artifact(relative_path: &str) -> bool {
    normalize_relative(relative_path)
        .split('/')
        .any(is_restore_artifact_name)
}

/// 目录项是不是重解析点（符号链接 / 目录联接）。
///
/// 单独抽出来是因为要动 `remove_dir_all`：目录联接能指向别的目录，顺着删就会删到范围
/// 之外去。`FileType::is_symlink` 在 Windows 上是否覆盖目录联接依赖于 std 的实现细节，
/// 所以这里额外查一次 `FILE_ATTRIBUTE_REPARSE_POINT`，两道都过才认为是真目录。
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn is_redirecting_path(path: &Path, metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
        || (is_reparse_point(metadata) && !is_cloud_placeholder(path))
}

fn is_regular_object_file(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_file()
        && !metadata.file_type().is_symlink()
        && !is_reparse_point(metadata)
}

fn scope_includes_relative(relative_path: &str, scope: &SaveScope) -> bool {
    let relative_path = normalize_relative(relative_path);
    scope_confirms_file(scope, &relative_path)
        || scope.include_directories.iter().any(|value| {
            let directory = normalize_relative(value);
            directory == "."
                || relative_path == directory
                || relative_path.starts_with(&(directory + "/"))
        })
}

fn scope_confirms_file(scope: &SaveScope, relative_path: &str) -> bool {
    scope
        .confirmed_files
        .iter()
        .any(|value| relative_path == normalize_relative(value))
}

fn entry_profile_scope<'a>(entry: &SaveFileEntry, profile: &'a SaveProfile) -> Option<&'a SaveScope> {
    let relative = normalize_relative(&entry.relative_path);
    let mut scopes = profile.scopes.iter().filter(|scope| {
        scope_matches_entry_loose(scope, entry, &relative)
            && (entry.root_path.is_none() || scope_matches_recorded_root(profile, scope, entry))
            && (scope.unknown_file_policy == UnknownFilePolicy::Protect
                || scope_confirms_file(scope, &relative))
    });
    let scope = scopes.next()?;
    scopes.next().is_none().then_some(scope)
}

fn confirmed_missing_entry(
    entry: &SaveFileEntry,
    profile: &SaveProfile,
) -> Result<Option<SaveFileEntry>, String> {
    let Some(scope) = entry_profile_scope(entry, profile) else {
        return Ok(None);
    };
    if path_is_restore_artifact(&entry.relative_path) {
        return Ok(None);
    }
    let root = strip_verbatim_prefix(Path::new(&scope.root_path));
    let path = safe_join(&root, &entry.relative_path)
        .map_err(|error| unavailable_save_root(&root, error))?;
    if scan_path_is_kind(&path, fs::Metadata::is_file)? {
        return Ok(None);
    }
    Ok(Some(SaveFileEntry {
        root_type: scope.root_type,
        root_path: Some(scope.root_path.clone()),
        relative_path: entry.relative_path.clone(),
        object_hash: None,
        size: 0,
        deleted: true,
        mtime_ms: None,
    }))
}

fn entry_key(file: &SaveFileEntry) -> String {
    normalize_path(&format!(
        "{:?}:{}:{}",
        file.root_type,
        file.root_path.as_deref().unwrap_or_default(),
        file.relative_path
    ))
}

fn normalize_relative(path: &str) -> String {
    let normalized = path
        .replace('\\', "/")
        .trim_matches('/')
        .to_ascii_lowercase();
    if normalized == "." || normalized.is_empty() {
        ".".to_string()
    } else {
        normalized.trim_start_matches("./").to_string()
    }
}

/// 通配匹配：`*` 匹配任意长度（含空串），`?` 匹配任意单个字符，大小写不敏感。
///
/// 早先只认「全匹配 / `*后缀` / `前缀*`」三种形态，`slot*.sav` 这类**中间通配**会掉进
/// 字面量比较分支 —— 拿路径去跟字符串 `"slot*.sav"` 比，**永远不匹配**。而存档规则编辑器
/// 允许用户自己加 pattern，写下 `slot*.sav` 只会以为排除了、实际一个都没排除，且排除失效
/// 的方向是「多备份」而非「少备份」，不会报错也不会丢数据，所以一直没暴露（存档管理审查 V9）。
///
/// 双指针 + 单个 `*` 回退点：不递归、不产生指数级回溯，多个 `*` 也只需记住最近一个。
///
/// 逐字节比较而不是逐 `char`：两者等价（UTF-8 是单射，且大小写折叠只作用于 ASCII，
/// 非 ASCII 字节原样保留，所以「折叠后逐字节相等」⇔「折叠后逐字符相等」），但省掉了
/// 每次调用把两侧都 `to_ascii_lowercase()` 再 `collect::<Vec<char>>()` 的四次堆分配 ——
/// 而它跑在每个文件 × 每条模式上。`?` 与 `*` 的「一个字符」按 UTF-8 首字节推进，多字节
/// 字符只前进一次，不会被从中间劈开。
fn wildcard_matches(value: &str, pattern: &str) -> bool {
    let value = value.as_bytes();
    let pattern = pattern.as_bytes();

    let (mut v, mut p) = (0usize, 0usize);
    // 最近一个 `*` 在模式里的位置，以及它当时把值匹配到了哪 —— 失配时回到这里让它多吞一个字符。
    let mut star: Option<usize> = None;
    let mut star_value = 0usize;

    while v < value.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            star_value = v;
            p += 1;
        } else if p < pattern.len() && wildcard_unit_matches(pattern[p], value[v]) {
            v = if pattern[p] == b'?' {
                skip_utf8_char(value, v)
            } else {
                v + 1
            };
            p += 1;
        } else if let Some(star_position) = star {
            star_value = skip_utf8_char(value, star_value);
            v = star_value;
            p = star_position + 1;
        } else {
            return false;
        }
    }
    // 值已耗尽：模式尾部剩余的 `*` 可以匹配空串，其余字符则说明没匹配上。
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// 模式下标与值下标的单个「单元」是否相等。`?` 匹配任意一个字符。
fn wildcard_unit_matches(pattern: u8, value: u8) -> bool {
    pattern == b'?' || pattern.eq_ignore_ascii_case(&value)
}

/// 从 `index`（必须是字符边界）跳到下一个字符边界。
///
/// ASCII 前进一字节；多字节字符越过它的续字节（`0b10xxxxxx`）。
fn skip_utf8_char(bytes: &[u8], index: usize) -> usize {
    let mut next = index + 1;
    while next < bytes.len() && (bytes[next] & 0xC0) == 0x80 {
        next += 1;
    }
    next
}

const STABLE_READ_MAX_ATTEMPTS: usize = 3;
const STABLE_READ_RETRY_BASE_MS: u64 = 150;

fn is_transient_read_error(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(error.raw_os_error(), Some(32 | 33))
}

fn read_stable_file(path: &Path) -> Result<(Vec<u8>, u64), String> {
    read_stable_file_with_retry(
        path,
        STABLE_READ_MAX_ATTEMPTS,
        |attempt| std::thread::sleep(std::time::Duration::from_millis(STABLE_READ_RETRY_BASE_MS * (attempt as u64 + 1))),
        |_| {},
    )
}

fn read_stable_file_with_retry(
    path: &Path,
    max_attempts: usize,
    mut wait_retry: impl FnMut(usize),
    mut on_after_read: impl FnMut(usize),
) -> Result<(Vec<u8>, u64), String> {
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        let last_attempt = attempt + 1 >= attempts;
        let before = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(err) if !last_attempt && is_transient_read_error(&err) => {
                wait_retry(attempt);
                continue;
            }
            Err(err) => return Err(format!("读取存档文件失败：{err}")),
        };
        let mut file = match fs::File::open(path) {
            Ok(file) => file,
            Err(err) if !last_attempt && is_transient_read_error(&err) => {
                wait_retry(attempt);
                continue;
            }
            Err(err) => return Err(format!("打开存档文件失败：{err}")),
        };
        let mut bytes = Vec::with_capacity(before.len().min(8 * 1024 * 1024) as usize);
        if let Err(err) = file.read_to_end(&mut bytes) {
            if !last_attempt && is_transient_read_error(&err) {
                wait_retry(attempt);
                continue;
            }
            return Err(format!("读取存档文件失败：{err}"));
        }
        on_after_read(attempt);
        let after = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(err) if !last_attempt && is_transient_read_error(&err) => {
                wait_retry(attempt);
                continue;
            }
            Err(err) => return Err(format!("确认存档文件状态失败：{err}")),
        };
        if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
            if !last_attempt {
                wait_retry(attempt);
                continue;
            }
            return Err(format!("存档文件在读取期间发生变化：{}", path.display()));
        }
        return Ok((bytes, before.len()));
    }
    Err(format!("读取存档文件失败：{}", path.display()))
}

fn repository_root_in(state: &AppState) -> Result<PathBuf, String> {
    Ok(state.saves_root()?.join(".gamesaver-repository"))
}

fn effective_entry_key(file: &SaveFileEntry) -> String {
    normalize_path(&format!(
        "{:?}:{}:{}",
        effective_entry_root_type(file),
        file.root_path.as_deref().unwrap_or(""),
        normalize_relative(&file.relative_path)
    ))
}

fn same_entries(left: &[SaveFileEntry], right: &[SaveFileEntry]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut left_sorted: Vec<&SaveFileEntry> = left.iter().collect();
    let mut right_sorted: Vec<&SaveFileEntry> = right.iter().collect();
    left_sorted.sort_by_key(|entry| effective_entry_key(entry));
    right_sorted.sort_by_key(|entry| effective_entry_key(entry));
    left_sorted.into_iter().zip(right_sorted).all(|(left, right)| {
        same_entry_location(left, right)
            && left.object_hash == right.object_hash
            && left.size == right.size
            && left.deleted == right.deleted
    })
}

fn same_entry_location(left: &SaveFileEntry, right: &SaveFileEntry) -> bool {
    effective_entry_root_type(left) == effective_entry_root_type(right)
        && normalize_relative(&left.relative_path) == normalize_relative(&right.relative_path)
        && (left.root_path.is_none()
            || right.root_path.is_none()
            || left.root_path.as_deref().is_some_and(|path| {
                right
                    .root_path
                    .as_deref()
                    .is_some_and(|other| normalize_path(path) == normalize_path(other))
            }))
}

fn collected_matches_entry(file: &CollectedFile, entry: &SaveFileEntry) -> bool {
    file.root_type == effective_entry_root_type(entry)
        && normalize_relative(&file.relative_path) == normalize_relative(&entry.relative_path)
        && (entry.root_path.is_none()
            || entry.root_path.as_deref().is_some_and(|path| {
                file.root_path
                    .as_deref()
                    .is_some_and(|other| normalize_path(path) == normalize_path(other))
            }))
}

/// 在「上一版按位置建好的索引」里取出与某个采集文件同位置的条目。
///
/// 索引键是 `(root_type, 归一化相对路径)`；同一位置仍可能有多条（不同 `root_path` 的
/// 两个范围可以各有一个同名文件），所以返回的是切片，由调用方再跑完整判定。
fn entries_at_location<'a>(
    index: &'a HashMap<(SaveRootType, String), Vec<&'a SaveFileEntry>>,
    root_type: SaveRootType,
    relative_path: &str,
) -> &'a [&'a SaveFileEntry] {
    index
        .get(&(root_type, normalize_relative(relative_path)))
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn collected_is_unmodified_in(
    file: &CollectedFile,
    old_entry: &SaveFileEntry,
    state: &AppState,
) -> bool {
    if !collected_matches_entry(file, old_entry) {
        return false;
    }
    if old_entry.deleted || old_entry.object_hash.is_none() {
        return false;
    }
    if old_entry.size != file.size {
        return false;
    }
    match (old_entry.mtime_ms, file.mtime_ms) {
        (Some(old_mtime), Some(cur_mtime)) if old_mtime == cur_mtime => {
            let hash = old_entry.object_hash.as_ref().unwrap();
            SaveRepository::object_exists_in(state, hash)
        }
        _ => false,
    }
}

fn normalize_path(path: &str) -> String {
    let trimmed = path
        .trim()
        .trim_start_matches(r"\\?\UNC\")
        .trim_start_matches(r"\\?\");
    trimmed
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    hex::encode(digest.finalize())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|err| format!("读取存档对象失败：{err}"))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|err| format!("读取存档对象失败：{err}"))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex::encode(digest.finalize()))
}

fn now_iso() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, fs, path::Path};

    use super::{
        build_restore_groups, confirmed_missing_entry, entry_profile_scope, find_scope_for_entry,
        find_scope_for_read, known_save_paths, scan_profile_files, KnownSavePaths,
        is_excluded, is_restore_artifact_name, path_is_restore_artifact, removed_relative_paths,
        same_entries, strip_verbatim_prefix, sweep_restore_artifacts, wildcard_matches,
        RestoreReceipt, RestoreUndo, SaveRepository,
    };
    use crate::domain::{
        AppStore, Game, SaveFileEntry, SaveProfile, SaveRootType, SaveScope, SaveVersion,
        UnknownFilePolicy,
    };
    use crate::test_support::TempWorkspace;

    fn version(game_uid: &str, version_id: &str, created_at: &str) -> SaveVersion {
        SaveVersion {
            version_id: version_id.to_string(),
            game_uid: game_uid.to_string(),
            created_at: created_at.to_string(),
            files: Vec::new(),
            total_bytes: 0,
            parent_version_id: None,
        }
    }

    /// V1 回归：剪枝只返回「存活集」，必须剔除该游戏最旧的版本、且绝不动其他游戏。
    ///
    /// 返回值是调用方在**持久化成功之后**执行 GC 的依据，所以它必须精确等于剪枝后的
    /// store 内容 —— 任何多留/少留都会让 GC 删错对象或漏删。
    #[test]
    fn prune_keeps_newest_versions_and_leaves_other_games_alone() {
        let mut store = AppStore {
            save_versions: vec![
                version("game-a", "a1", "1700000001"),
                version("game-a", "a2", "1700000002"),
                version("game-a", "a3", "1700000003"),
                version("game-b", "b1", "1700000001"),
            ],
            ..AppStore::default()
        };

        let alive = SaveRepository::prune_game_save_versions(&mut store, "game-a", 2)
            .expect("超出保留数应发生剪枝");

        let ids: Vec<&str> = alive.iter().map(|v| v.version_id.as_str()).collect();
        assert!(ids.contains(&"a3") && ids.contains(&"a2"), "应保留最新两条");
        assert!(!ids.contains(&"a1"), "最旧的 a1 必须被剔除");
        assert!(ids.contains(&"b1"), "其他游戏的版本不得被剪掉");
        assert_eq!(alive.len(), 3);
        assert_eq!(store.save_versions.len(), 3, "store 应与返回的存活集一致");
    }

    /// 没有超出保留数时不得返回存活集 —— 否则每次游戏退出都会触发一次 CAS 全盘扫描。
    #[test]
    fn prune_is_a_noop_within_the_keep_limit_or_with_zero_keep() {
        let mut store = AppStore {
            save_versions: vec![
                version("game-a", "a1", "1700000001"),
                version("game-a", "a2", "1700000002"),
            ],
            ..AppStore::default()
        };

        assert!(
            SaveRepository::prune_game_save_versions(&mut store, "game-a", 2).is_none(),
            "未超出保留数不应触发回收"
        );
        assert!(
            SaveRepository::prune_game_save_versions(&mut store, "game-a", 0).is_none(),
            "keep=0 表示不剪枝，与旧行为一致"
        );
        assert_eq!(store.save_versions.len(), 2);
    }

    /// 当前本地内容对应的版本必须跨过剪枝保留，即使它不是创建时间最新的一版。
    ///
    /// 悬垂指针不会立刻报错，而是让 `commit` 丢掉比对基线 —— 此后每次游戏退出都无条件
    /// 新建版本，版本库持续无意义膨胀，且违反设计文档「没有变化时不创建新版本」。
    #[test]
    fn prune_preserves_the_version_representing_current_disk_contents() {
        let mut game = Game::new_pending("A", "C:/games/a", "a.exe");
        game.game_uid = "game-a".to_string();
        game.latest_save_version_id = Some("a1".to_string());
        let mut store = AppStore {
            games: vec![game],
            save_versions: vec![
                version("game-a", "a1", "1700000001"),
                version("game-a", "a2", "1700000002"),
                version("game-a", "a3", "1700000003"),
            ],
            ..AppStore::default()
        };

        let alive = SaveRepository::prune_game_save_versions(&mut store, "game-a", 1)
            .expect("超出保留数应发生剪枝");

        assert_eq!(
            store.games[0].latest_save_version_id.as_deref(),
            Some("a1"),
            "当前本地内容对应的版本被保留后，指针不得漂移"
        );
        assert!(
            alive.iter().any(|version| version.version_id == "a1"),
            "当前本地内容对应的版本必须仍在版本库"
        );
    }

    #[test]
    fn prune_preserves_an_explicit_restore_target() {
        let mut store = AppStore {
            save_versions: vec![
                version("game-a", "a1", "1700000001"),
                version("game-a", "a2", "1700000002"),
                version("game-a", "a3", "1700000003"),
            ],
            ..AppStore::default()
        };

        let alive =
            SaveRepository::prune_game_save_versions_preserving(&mut store, "game-a", 1, &["a1"])
                .expect("超出保留数应发生剪枝");

        assert!(alive.iter().any(|version| version.version_id == "a1"));
        assert!(alive.iter().any(|version| version.version_id == "a3"));
        assert!(!alive.iter().any(|version| version.version_id == "a2"));
    }

    /// V8 回归：保留策略必须按 `created_at` 的**时间**语义挑最新，而不是按字符串比。
    ///
    /// `"9" > "10"` 在字符串比较下成立、在时间语义下不成立。比较一旦退化成 `String::cmp`
    /// （或哪天 `created_at` 换成别的格式），这条会留下最旧的 a9、丢掉最新的 a10 ——
    /// 正是 V8 担心的「删掉最新的、留下最旧的」。
    ///
    /// 注意这条测的是**调用点**：`compare_created_at` 自己的单测守着它实现正确，
    /// 但把 `prune_game_save_versions` 里的调用换回 `String::cmp`，那些单测照样全绿。
    #[test]
    fn prune_picks_the_newest_by_time_not_by_text() {
        let mut store = AppStore {
            save_versions: vec![version("game-a", "a9", "9"), version("game-a", "a10", "10")],
            ..AppStore::default()
        };

        let alive = SaveRepository::prune_game_save_versions(&mut store, "game-a", 1)
            .expect("超出保留数应发生剪枝");

        let ids: Vec<&str> = alive.iter().map(|v| v.version_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["a10"],
            "created_at=\"10\" 比 \"9\" 新，必须保留 a10"
        );
    }

    #[test]
    fn wildcard_patterns_match_common_exclusions() {
        assert!(wildcard_matches("notes.tmp", "*.tmp"));
        assert!(wildcard_matches("cache.bin", "cache*"));
        assert!(!wildcard_matches("save.dat", "*.tmp"));
    }

    /// V9 回归：中间通配必须真的生效，不能再静默退化成字面量比较。
    #[test]
    fn wildcard_patterns_support_middle_wildcards_and_single_character() {
        // 中间通配 —— 旧实现会拿 "slot1.sav" 去跟字面量 "slot*.sav" 比，永远不匹配。
        assert!(wildcard_matches("slot1.sav", "slot*.sav"));
        assert!(wildcard_matches("slot.sav", "slot*.sav"), "`*` 可匹配空串");
        assert!(!wildcard_matches("slot1.dat", "slot*.sav"));

        // 多个 `*` 需要回溯到最近的那个继续试。
        assert!(wildcard_matches("_autosave_1.sav", "*save*.sav"));
        assert!(!wildcard_matches("_autosave_1.dat", "*save*.sav"));
        assert!(wildcard_matches("a-b-c.dat", "a*c.dat"));
        assert!(wildcard_matches("abc", "ab**"), "尾部多个 `*` 匹配空串");

        // `?` 匹配任意单个字符。
        assert!(wildcard_matches("slot1.sav", "slot?.sav"));
        assert!(!wildcard_matches("slot12.sav", "slot?.sav"));

        // 沿既有行为：大小写不敏感、裸 `*` 全匹配、无通配符按字面量。
        assert!(wildcard_matches("SLOT1.SAV", "slot*.sav"));
        assert!(wildcard_matches("anything", "*"));
        assert!(wildcard_matches("save.dat", "save.dat"));
        assert!(!wildcard_matches("save.dat", "save.dats"));
    }

    /// `?` 与 `*` 以「字符」为单位推进，绝不把一个多字节字符劈成两半。
    ///
    /// 把 `?` 的推进改回按字节 `+1`，第一条就会失败 —— `?` 只吃掉「档」的首字节，
    /// 后面的 `.sav` 再也对不上（改成逐字节比较时最容易踩的坑）。
    #[test]
    fn wildcard_patterns_step_over_multibyte_characters() {
        assert!(wildcard_matches("档.sav", "?.sav"));
        assert!(wildcard_matches("存档1.sav", "存档?.sav"));
        assert!(!wildcard_matches("存档12.sav", "存档?.sav"));
        assert!(wildcard_matches("存档.sav", "*档.sav"));
        assert!(
            !wildcard_matches("存档.sav", "*存.sav"),
            "`*` 之后必须逐字符对齐"
        );
    }

    /// 位置索引只按 `(root_type, 归一化相对路径)` 分桶，语义与
    /// `collected_matches_entry` 的前两个条件一致；同名的不同 `root_path` 必须都留着，
    /// 由调用方再跑完整判定（否则会把两个范围里的同名文件认成同一个）。
    #[test]
    fn location_index_groups_entries_and_keeps_same_name_siblings() {
        let entry = |root_type: SaveRootType, root_path: &str, relative: &str| SaveFileEntry {
            root_type,
            root_path: Some(root_path.to_string()),
            relative_path: relative.to_string(),
            object_hash: Some("hash".to_string()),
            size: 4,
            deleted: false,
            mtime_ms: Some(1),
        };
        let first = entry(
            SaveRootType::AppData,
            r"C:\Users\A\AppData\Roaming\GameA",
            "Saves/slot1.sav",
        );
        let sibling = entry(
            SaveRootType::AppData,
            r"C:\Users\A\AppData\Roaming\GameB",
            r"saves\SLOT1.sav",
        );
        let other = entry(
            SaveRootType::Documents,
            r"C:\Users\A\Documents\GameA",
            "Saves/slot1.sav",
        );

        let mut index: std::collections::HashMap<(SaveRootType, String), Vec<&SaveFileEntry>> =
            std::collections::HashMap::new();
        for item in [&first, &sibling, &other] {
            index
                .entry((
                    item.root_type,
                    super::normalize_relative(&item.relative_path),
                ))
                .or_default()
                .push(item);
        }

        let bucket = super::entries_at_location(&index, SaveRootType::AppData, "saves/SLOT1.SAV");
        assert_eq!(bucket.len(), 2, "大小写与分隔符归一化后应落进同一个桶");
        assert_eq!(
            super::entries_at_location(&index, SaveRootType::Documents, "saves/slot1.sav").len(),
            1
        );
        assert!(
            super::entries_at_location(&index, SaveRootType::Custom, "saves/slot1.sav").is_empty(),
            "root_type 不同不得串桶"
        );
    }

    #[test]
    fn exclusions_match_files_and_directories() {
        let scope = crate::domain::SaveScope {
            root_type: SaveRootType::Custom,
            root_path: "C:/Game".to_string(),
            confirmed_files: Vec::new(),
            include_directories: vec![".".to_string()],
            exclude_exact: vec!["settings.ini".to_string()],
            exclude_patterns: vec!["*.tmp".to_string()],
            exclude_directories: vec!["cache".to_string()],
            unknown_file_policy: UnknownFilePolicy::Protect,
            max_file_bytes: None,
        };
        assert!(is_excluded("settings.ini", &scope));
        assert!(is_excluded("cache/save.dat", &scope));
        assert!(is_excluded("save.tmp", &scope));
        assert!(!is_excluded("cache_root/save.dat", &scope));
    }

    #[test]
    fn entries_compare_by_path_hash_and_size() {
        let entry = SaveFileEntry {
            root_type: SaveRootType::Custom,
            root_path: Some("C:/Game".to_string()),
            relative_path: "save.dat".to_string(),
            object_hash: Some("a".to_string()),
            size: 1,
            deleted: false,
            mtime_ms: None,
        };
        assert!(same_entries(
            std::slice::from_ref(&entry),
            &[SaveFileEntry {
                root_type: SaveRootType::Custom,
                root_path: Some("c:\\game".to_string()),
                relative_path: "SAVE.DAT".to_string(),
                object_hash: Some("a".to_string()),
                size: 1,
                deleted: false,
                mtime_ms: None
            }]
        ));
        assert!(!same_entries(
            std::slice::from_ref(&entry),
            &[SaveFileEntry {
                root_type: SaveRootType::Custom,
                root_path: Some("c:\\game".to_string()),
                relative_path: "SAVE.DAT".to_string(),
                object_hash: Some("b".to_string()),
                size: 1,
                deleted: false,
                mtime_ms: None
            }]
        ));
        assert!(!same_entries(
            std::slice::from_ref(&entry),
            &[SaveFileEntry {
                root_type: SaveRootType::Custom,
                root_path: Some("c:\\game".to_string()),
                relative_path: "SAVE.DAT".to_string(),
                object_hash: None,
                size: 0,
                deleted: true,
                mtime_ms: None
            }]
        ));
    }

    #[test]
    fn deleted_entry_is_kept_when_it_still_belongs_to_profile() {
        let profile = SaveProfile {
            profile_id: "profile".to_string(),
            game_uid: "game".to_string(),
            executable_hash: "hash".to_string(),
            root_bindings: Vec::new(),
            scopes: vec![SaveScope {
                root_type: SaveRootType::Custom,
                root_path: "C:/Game".to_string(),
                confirmed_files: vec!["save.dat".to_string()],
                include_directories: Vec::new(),
                exclude_exact: Vec::new(),
                exclude_patterns: Vec::new(),
                exclude_directories: Vec::new(),
                unknown_file_policy: UnknownFilePolicy::Protect,
                max_file_bytes: None,
            }],
            detection_evidence: Vec::new(),
            confidence: 100,
            enabled: true,
            keep_versions: 5,
            created_at: "0".to_string(),
            updated_at: "0".to_string(),
        };
        let entry = SaveFileEntry {
            root_type: SaveRootType::Custom,
            root_path: Some("c:\\game".to_string()),
            relative_path: "SAVE.DAT".to_string(),
            object_hash: Some("a".to_string()),
            size: 1,
            deleted: false,
            mtime_ms: None,
        };
        assert!(entry_profile_scope(&entry, &profile).is_some());
    }

    #[test]
    fn restore_paths_reject_absolute_and_parent_segments() {
        assert!(super::validate_relative("C:/outside.dat").is_err());
        assert!(super::validate_relative("../outside.dat").is_err());
        assert_eq!(
            super::validate_relative("slot\\save.dat").unwrap(),
            "slot/save.dat"
        );
    }

    #[test]
    fn restore_uses_recorded_root_and_rejects_ambiguous_legacy_entries() {
        let scope = |root: &str| SaveScope {
            root_type: SaveRootType::Custom,
            root_path: root.to_string(),
            confirmed_files: vec!["save.dat".to_string()],
            include_directories: Vec::new(),
            exclude_exact: Vec::new(),
            exclude_patterns: Vec::new(),
            exclude_directories: Vec::new(),
            unknown_file_policy: UnknownFilePolicy::Protect,
            max_file_bytes: None,
        };
        let profile = SaveProfile {
            profile_id: "profile".to_string(),
            game_uid: "game".to_string(),
            executable_hash: "hash".to_string(),
            root_bindings: Vec::new(),
            scopes: vec![scope("C:/one"), scope("C:/two")],
            detection_evidence: Vec::new(),
            confidence: 100,
            enabled: true,
            keep_versions: 5,
            created_at: "0".to_string(),
            updated_at: "0".to_string(),
        };
        let entry = SaveFileEntry {
            root_type: SaveRootType::Custom,
            root_path: Some("C:/two".to_string()),
            relative_path: "save.dat".to_string(),
            object_hash: Some("a".to_string()),
            size: 1,
            deleted: false,
            mtime_ms: None,
        };
        assert_eq!(
            find_scope_for_entry(&profile, &entry, "save.dat")
                .unwrap()
                .root_path,
            "C:/two"
        );
        let legacy_entry = SaveFileEntry {
            root_path: None,
            ..entry
        };
        assert!(find_scope_for_entry(&profile, &legacy_entry, "save.dat").is_err());
    }

    #[test]
    fn restore_allows_missing_standard_root_on_new_machine() {
        let destination = std::env::temp_dir().join(format!(
            "gamesaver-new-machine-save-{}",
            uuid::Uuid::new_v4()
        ));
        let game = Game::new_pending("Test Game", r"E:\GameSaverGames\games\test", "game.exe");
        let profile = SaveProfile::new(
            game.game_uid.clone(),
            "hash".to_string(),
            vec![SaveScope {
                root_type: SaveRootType::LocalLow,
                root_path: destination.to_string_lossy().to_string(),
                confirmed_files: vec!["slot1.sav".to_string()],
                include_directories: Vec::new(),
                exclude_exact: Vec::new(),
                exclude_patterns: Vec::new(),
                exclude_directories: Vec::new(),
                unknown_file_policy: UnknownFilePolicy::Protect,
                max_file_bytes: None,
            }],
            100,
            "0".to_string(),
        );
        let version = SaveVersion {
            version_id: "remote-version".to_string(),
            game_uid: game.game_uid.clone(),
            created_at: "0".to_string(),
            files: vec![SaveFileEntry {
                root_type: SaveRootType::LocalLow,
                root_path: Some(r"C:\Users\OldUser\AppData\LocalLow\Studio\Game".to_string()),
                relative_path: "slot1.sav".to_string(),
                object_hash: Some("a".repeat(64)),
                size: 1,
                deleted: false,
                mtime_ms: None,
            }],
            total_bytes: 1,
            parent_version_id: None,
        };

        assert!(!destination.exists());
        let (groups, _) = build_restore_groups(&game, &profile, &version)
            .expect("new machine root is restorable");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].root, destination);
    }

    /// V2 回归：墓碑条目（`deleted: true`）不得因「它引用的目录已不存在」而拦住整场恢复。
    ///
    /// 墓碑只表示「这个文件在该版本里不存在」，没有任何字节需要写回磁盘，却曾被当作活条目
    /// 去做 root/scope 前置校验 —— 一个早已被删除、与本次要恢复的内容毫无关系的自定义目录，
    /// 就足以让整场恢复失败。
    #[test]
    fn restore_ignores_a_tombstone_whose_root_no_longer_exists() {
        let destination = std::env::temp_dir().join(format!(
            "gamesaver-restore-tombstone-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&destination).expect("create live root");
        let game = Game::new_pending("Test Game", r"E:\GameSaverGames\games\test", "game.exe");
        let mut live_scope = SaveScope::new_manual(destination.to_string_lossy().to_string());
        live_scope.root_type = SaveRootType::Custom;
        live_scope.confirmed_files = vec!["slot1.sav".to_string()];
        // 收窄到只保护 slot1.sav：否则 new_manual 默认的 `include_directories = ["."]`
        // 会让范围匹配一切，墓碑的 scope 解析就不会失败，这条回归就失去意义了。
        live_scope.include_directories = Vec::new();
        let profile = SaveProfile::new(
            game.game_uid.clone(),
            "hash".to_string(),
            vec![live_scope],
            100,
            "0".to_string(),
        );

        let version = SaveVersion {
            version_id: "v1".to_string(),
            game_uid: game.game_uid.clone(),
            created_at: "0".to_string(),
            files: vec![
                SaveFileEntry {
                    root_type: SaveRootType::Custom,
                    root_path: Some(destination.to_string_lossy().to_string()),
                    relative_path: "slot1.sav".to_string(),
                    object_hash: Some("a".repeat(64)),
                    size: 1,
                    deleted: false,
                    mtime_ms: None,
                },
                SaveFileEntry {
                    root_type: SaveRootType::Custom,
                    // 曾存在于一个后来被删掉的自定义目录。
                    root_path: Some(r"E:\Gone\OldSaveDir".to_string()),
                    relative_path: "gone.dat".to_string(),
                    object_hash: None,
                    size: 0,
                    deleted: true,
                    mtime_ms: None,
                },
            ],
            total_bytes: 1,
            parent_version_id: None,
        };

        let (groups, _) = build_restore_groups(&game, &profile, &version)
            .expect("墓碑引用的失效目录不得阻断恢复");
        assert_eq!(groups.len(), 1, "只应登记实际存在的那个根目录");
        assert_eq!(groups[0].root, destination);
        assert_eq!(groups[0].entries.len(), 1);
        let _ = std::fs::remove_dir_all(&destination);
    }

    /// V2 回归：墓碑所属的范围已被用户从 profile 里移走时，同样不得阻断恢复。
    #[test]
    fn restore_ignores_a_tombstone_whose_scope_was_removed() {
        let destination = std::env::temp_dir().join(format!(
            "gamesaver-restore-scope-gone-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&destination).expect("create live root");
        let game = Game::new_pending("Test Game", r"E:\GameSaverGames\games\test", "game.exe");
        let mut live_scope = SaveScope::new_manual(destination.to_string_lossy().to_string());
        live_scope.root_type = SaveRootType::Custom;
        live_scope.confirmed_files = vec!["slot1.sav".to_string()];
        live_scope.include_directories = Vec::new();
        let profile = SaveProfile::new(
            game.game_uid.clone(),
            "hash".to_string(),
            vec![live_scope],
            100,
            "0".to_string(),
        );

        let version = SaveVersion {
            version_id: "v1".to_string(),
            game_uid: game.game_uid.clone(),
            created_at: "0".to_string(),
            files: vec![
                SaveFileEntry {
                    root_type: SaveRootType::Custom,
                    root_path: Some(destination.to_string_lossy().to_string()),
                    relative_path: "slot1.sav".to_string(),
                    object_hash: Some("a".repeat(64)),
                    size: 1,
                    deleted: false,
                    mtime_ms: None,
                },
                SaveFileEntry {
                    // 墓碑所属的范围类型（Documents）已不在 profile 里。
                    root_type: SaveRootType::Documents,
                    root_path: Some(r"C:\Users\Bob\Documents\Gone".to_string()),
                    relative_path: "gone.dat".to_string(),
                    object_hash: None,
                    size: 0,
                    deleted: true,
                    mtime_ms: None,
                },
            ],
            total_bytes: 1,
            parent_version_id: None,
        };

        let (groups, _) = build_restore_groups(&game, &profile, &version)
            .expect("墓碑所属范围被移除后不得阻断恢复");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].root, destination);
        let _ = std::fs::remove_dir_all(&destination);
    }

    /// V2 行为保留：只剩墓碑、但目标目录仍在（典型场景是游戏把存档目录整个清空）时，该范围
    /// **仍须**参与恢复 —— 否则「恢复到空」这个合法操作会被「保存版本没有可恢复的存档文件」
    /// 挡掉。这条专门钉住「墓碑不能一刀切跳过」这个边界，防止用一个更粗暴的写法把能力改没。
    #[test]
    fn restore_registers_a_root_that_only_tombstones_reference() {
        let destination = std::env::temp_dir().join(format!(
            "gamesaver-restore-all-deleted-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&destination).expect("create root");
        let game = Game::new_pending("Test Game", r"E:\GameSaverGames\games\test", "game.exe");
        let mut scope = SaveScope::new_manual(destination.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        scope.confirmed_files = vec!["slot1.sav".to_string()];
        let profile = SaveProfile::new(
            game.game_uid.clone(),
            "hash".to_string(),
            vec![scope],
            100,
            "0".to_string(),
        );

        let version = SaveVersion {
            version_id: "v1".to_string(),
            game_uid: game.game_uid.clone(),
            created_at: "0".to_string(),
            files: vec![SaveFileEntry {
                root_type: SaveRootType::Custom,
                root_path: Some(destination.to_string_lossy().to_string()),
                relative_path: "slot1.sav".to_string(),
                object_hash: None,
                size: 0,
                deleted: true,
                mtime_ms: None,
            }],
            total_bytes: 0,
            parent_version_id: None,
        };

        let (groups, _) =
            build_restore_groups(&game, &profile, &version).expect("只剩墓碑的版本仍应指向其范围");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].root, destination);
        assert!(
            groups[0].entries.is_empty(),
            "墓碑本身不提供任何要写入的文件"
        );
        let _ = std::fs::remove_dir_all(&destination);
    }

    #[test]
    fn stat_cache_detects_unmodified_metadata() {
        let file = super::CollectedFile {
            path: std::path::PathBuf::from("C:/Game/save.dat"),
            root_type: SaveRootType::Custom,
            root_path: Some("C:/Game".to_string()),
            relative_path: "save.dat".to_string(),
            size: 1024,
            mtime_ms: Some(1700000000000),
        };
        let matching_entry = SaveFileEntry {
            root_type: SaveRootType::Custom,
            root_path: Some("c:/game".to_string()),
            relative_path: "save.dat".to_string(),
            object_hash: Some("mock_hash".to_string()),
            size: 1024,
            deleted: false,
            mtime_ms: Some(1700000000000),
        };
        let different_size = SaveFileEntry {
            size: 2048,
            ..matching_entry.clone()
        };
        let _different_mtime = SaveFileEntry {
            mtime_ms: Some(1700000000500),
            ..matching_entry.clone()
        };
        let deleted_entry = SaveFileEntry {
            deleted: true,
            ..matching_entry.clone()
        };

        assert!(super::collected_matches_entry(&file, &matching_entry));
        assert_eq!(file.size, matching_entry.size);
        assert_eq!(file.mtime_ms, matching_entry.mtime_ms);
        assert_ne!(file.size, different_size.size);
        assert!(deleted_entry.deleted);
    }

    #[test]
    fn scope_root_preserves_managed_game_subdirectories() {
        use std::path::Path;
        let game = crate::domain::Game {
            game_uid: "g1".to_string(),
            game_key: "g1".to_string(),
            display_name: "Game 1".to_string(),
            managed_path: r"D:\Games\Game1".to_string(),
            lifecycle: crate::domain::GameLifecycle::Active,
            health: crate::domain::GameHealth::Ready,
            cloud_status: crate::domain::game::CloudStatus::LocalOnly,
            launch: crate::domain::game::LaunchConfig {
                executable_relative_path: "game.exe".to_string(),
                arguments: Vec::new(),
                working_directory_relative_path: None,
            },
            cover: None,
            save_profile_id: None,
            save_protection_skipped: false,
            last_played_at: None,
            latest_save_version_id: None,
            added_at: None,
            pending_body_upload: None,
        };

        // 1. scope.root_path is exactly managed_path
        let mut scope_exact = SaveScope::new_manual(r"D:\Games\Game1".to_string());
        scope_exact.root_type = SaveRootType::ManagedGame;
        assert_eq!(
            super::scope_root(&game, &scope_exact),
            Path::new(r"D:\Games\Game1")
        );

        // 2. scope.root_path is a subdirectory inside managed_path
        let mut scope_sub = SaveScope::new_manual(r"D:\Games\Game1\SaveData".to_string());
        scope_sub.root_type = SaveRootType::ManagedGame;
        assert_eq!(
            super::scope_root(&game, &scope_sub),
            Path::new(r"D:\Games\Game1\SaveData")
        );

        // 3. scope.root_path is from an old path before library relocation
        let mut scope_relocated = SaveScope::new_manual(r"C:\OldGames\Game1\SaveData".to_string());
        scope_relocated.root_type = SaveRootType::ManagedGame;
        assert_eq!(
            super::scope_root(&game, &scope_relocated),
            Path::new(r"D:\Games\Game1\SaveData")
        );
    }

    #[test]
    fn normalize_path_strips_windows_verbatim_prefix() {
        assert_eq!(
            super::normalize_path(r"\\?\C:\Games\Save"),
            r"c:\games\save"
        );
        assert_eq!(
            super::normalize_path(r"\\?\UNC\server\share\save"),
            r"server\share\save"
        );
        assert_eq!(super::normalize_path(r"C:/Games/Save/"), r"c:\games\save");
    }

    #[test]
    fn save_scan_blocks_a_missing_historical_root_even_with_other_readable_saves() {
        let workspace = temp_root("save-scan-offline");
        let online = workspace.join("online");
        let offline = workspace.join("offline");
        std::fs::create_dir(&online).unwrap();
        std::fs::write(online.join("slot.sav"), b"online progress").unwrap();
        let online_scope = SaveScope::new_manual(online.to_string_lossy().into_owned());
        let offline_scope = SaveScope::new_manual(offline.to_string_lossy().into_owned());
        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![online_scope.clone(), offline_scope.clone()],
            100,
            "0".to_string(),
        );

        let online_version = restore_version("g1", &online_scope, "slot.sav", &"a".repeat(64));
        let scan = scan_profile_files(&profile, Some(&online_version), &KnownSavePaths::new())
            .unwrap();
        assert_eq!(scan.files.len(), 1);

        let offline_version = restore_version("g1", &offline_scope, "slot.sav", &"b".repeat(64));
        let error = scan_profile_files(&profile, Some(&offline_version), &KnownSavePaths::new())
            .err()
            .expect("必须拒绝提交残缺版本");
        assert!(error.contains(&offline.to_string_lossy().to_string()));
        assert!(error.contains("保留已有版本"));
        assert_eq!(std::fs::read(online.join("slot.sav")).unwrap(), b"online progress");
    }

    #[test]
    fn save_scan_accepts_deleted_files_but_rechecks_directories_before_commit() {
        let workspace = temp_root("save-scan-recheck");
        let root = workspace.join("saves");
        let nested = root.join("slots");
        std::fs::create_dir_all(&nested).unwrap();
        let mut scope = SaveScope::new_manual(root.to_string_lossy().into_owned());
        scope.include_directories = vec!["slots".to_string()];
        scope.confirmed_files = vec!["slots/slot.sav".to_string()];
        let latest = restore_version("g1", &scope, "slots/slot.sav", &"a".repeat(64));
        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "0".to_string(),
        );
        let scan = scan_profile_files(&profile, Some(&latest), &KnownSavePaths::new()).unwrap();
        assert!(scan.files.is_empty());
        let deletion = confirmed_missing_entry(&latest.files[0], &profile)
            .unwrap()
            .expect("an absent file should produce a deletion");
        assert!(deletion.deleted);
        scan.verify_roots().unwrap();

        std::fs::remove_dir(&nested).unwrap();
        assert!(scan.verify_roots().is_err());
        let empty = scan_profile_files(&profile, Some(&latest), &KnownSavePaths::new()).unwrap();
        assert!(empty.files.is_empty());
        empty.verify_roots().unwrap();
        std::fs::remove_dir(&root).unwrap();
        assert!(empty.verify_roots().is_err());
    }

    #[test]
    fn save_scan_recaptures_recreated_historical_json_after_deletion_version() {
        let workspace = temp_root("historical-json");
        let root = workspace.join("PUBPETS");
        let unrelated_root = workspace.join("Other");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&unrelated_root).unwrap();
        std::fs::write(root.join("CurrentPlayer1.json"), b"new progress").unwrap();
        std::fs::write(root.join("Settings.json"), b"not a save").unwrap();
        std::fs::write(unrelated_root.join("CurrentPlayer1.json"), b"unrelated").unwrap();
        let scope = SaveScope::new_manual(root.to_string_lossy().into_owned());
        let unrelated_scope = SaveScope::new_manual(unrelated_root.to_string_lossy().into_owned());
        let mut profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope.clone(), unrelated_scope],
            100,
            "0".to_string(),
        );
        let previous = restore_version("g1", &scope, "currentplayer1.json", &"a".repeat(64));
        let mut latest = previous.clone();
        latest.files[0].deleted = true;
        latest.files[0].object_hash = None;

        assert!(super::collect_profile_files(&profile).unwrap().is_empty());
        let known = known_save_paths([&previous, &latest].into_iter());
        let scan = scan_profile_files(&profile, Some(&latest), &known).unwrap();
        assert_eq!(scan.files.len(), 1);
        assert_eq!(scan.files[0].relative_path, "currentplayer1.json");
        assert_eq!(
            scan.files[0].root_path.as_deref(),
            Some(scope.root_path.as_str())
        );
        assert_eq!(std::fs::read(&scan.files[0].path).unwrap(), b"new progress");

        profile.scopes[0].unknown_file_policy = UnknownFilePolicy::Ignore;
        assert!(scan_profile_files(&profile, Some(&latest), &known)
            .unwrap()
            .files
            .is_empty());
        profile.scopes[0].unknown_file_policy = UnknownFilePolicy::Protect;
        profile.scopes[0].exclude_exact.push("currentplayer1.json".into());
        assert!(scan_profile_files(&profile, Some(&latest), &known)
            .unwrap()
            .files
            .is_empty());
    }

    #[test]
    fn save_scan_does_not_record_a_present_but_skipped_save_as_deleted() {
        let workspace = temp_root("historical-save-size-limit");
        let root = workspace.join("Game");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("CurrentPlayer1.json");
        std::fs::write(&path, b"larger progress").unwrap();
        let mut scope = SaveScope::new_manual(root.to_string_lossy().into_owned());
        scope.max_file_bytes = Some(1);
        let latest = restore_version("g1", &scope, "currentplayer1.json", &"a".repeat(64));
        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "0".to_string(),
        );
        let known = known_save_paths(std::iter::once(&latest));
        let scan = scan_profile_files(&profile, Some(&latest), &known).unwrap();
        assert!(scan.files.is_empty());
        assert!(confirmed_missing_entry(&latest.files[0], &profile).unwrap().is_none());

        std::fs::remove_file(&path).unwrap();
        let deletion = confirmed_missing_entry(&latest.files[0], &profile)
            .unwrap()
            .expect("the missing file should be recorded");
        assert!(deletion.deleted);
        assert_eq!(deletion.relative_path, "currentplayer1.json");
    }

    #[test]
    fn collect_profile_files_ignores_non_existent_directory() {
        let mut profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![SaveScope::new_manual(
                r"C:\NonExistent_GS_Test_Dir_XYZ".to_string(),
            )],
            100,
            "2026-01-01".to_string(),
        );
        profile.scopes[0].root_type = SaveRootType::Custom;
        let result = super::collect_profile_files(&profile);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 0);
    }

    /// P3/P4 的测量夹具（默认 `#[ignore]`，不进常规门禁）。
    ///
    /// 手动跑：`cargo test --lib measure_p3_p4 -- --ignored --nocapture`
    ///
    /// 为什么把它固化成测试而不是一次性脚本：P3/P4 的结论就是「值不值得优化」，而这个判断
    /// 完全依赖本机实测数字。夹具留下来，换机器或换目录结构时可以原地复测，不必重新推导。
    #[test]
    #[ignore = "测量用，需手动触发"]
    fn measure_p3_p4_traversal_and_hashing() {
        use std::time::Instant;

        let root = temp_root("measure");

        // 造一棵「像游戏安装目录」的树：4 个桶 × 40 组 × 60 个文件 = 9600 个，
        // 外加一条 depth > 4 的深链 —— 用来暴露 `collect_profile_files` **无深度上限**，
        // 而学习侧 `collect_snapshot` 对 ManagedGame 有 `max_depth(4)` + 资产目录剪枝。
        let mut paths = Vec::new();
        for bucket in ["bin", "data", "assets", "save"] {
            for group in 0..40 {
                let dir = root.join(bucket).join(format!("g{group:02}"));
                std::fs::create_dir_all(&dir).expect("create dir");
                for file in 0..60 {
                    let path = dir.join(format!("f{file:03}.dat"));
                    std::fs::write(&path, b"x").expect("write file");
                    paths.push(path);
                }
            }
        }
        let deep = root
            .join("data")
            .join("g00")
            .join("a")
            .join("b")
            .join("c")
            .join("d");
        std::fs::create_dir_all(&deep).expect("create deep dir");
        for file in 0..60 {
            let path = deep.join(format!("deep{file:03}.dat"));
            std::fs::write(&path, b"x").expect("write file");
            paths.push(path);
        }
        println!("\n[P3/P4] 夹具：{} 个文件", paths.len());

        // ① 仓储侧：`collect_profile_files`（ManagedGame 范围 + `include_directories=["."]`）
        let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::ManagedGame;
        let profile = SaveProfile::new(
            "g1".to_string(),
            "h".to_string(),
            vec![scope],
            100,
            "2026-01-01".to_string(),
        );
        let started = Instant::now();
        let collected = super::collect_profile_files(&profile).expect("collect_profile_files");
        let collect_elapsed = started.elapsed();
        println!(
            "[P3] collect_profile_files：收 {} 个 / {collect_elapsed:?}（{:.0} 文件/秒）",
            collected.len(),
            collected.len() as f64 / collect_elapsed.as_secs_f64()
        );

        // ② 裸遍历（≈ 恢复侧 `collect_protected_paths` 的形态：无深度上限、无剪枝）
        let started = Instant::now();
        let walked = walkdir::WalkDir::new(&root)
            .follow_links(false)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_file())
            .count();
        let walk_elapsed = started.elapsed();
        println!("[P3] 裸 WalkDir（无上限）：{walked} 个文件 / {walk_elapsed:?}");

        // ③ P4：读 + 哈希（`commit` 里那条串行长尾）
        let started = Instant::now();
        let mut hashed = 0usize;
        for path in &paths {
            let (bytes, _) = super::read_stable_file(path).expect("read_stable_file");
            let _ = super::sha256_bytes(&bytes);
            hashed += 1;
        }
        let hash_elapsed = started.elapsed();
        println!(
            "[P4] read + sha256：{hashed} 个 / {hash_elapsed:?}（{:.0} 文件/秒）",
            hashed as f64 / hash_elapsed.as_secs_f64()
        );
    }

    #[test]
    fn find_scope_for_entry_resolves_cross_user_path() {
        let mut scope =
            SaveScope::new_manual(r"C:\Users\Bob\AppData\LocalLow\GameA\Saves".to_string());
        scope.root_type = SaveRootType::LocalLow;
        scope.confirmed_files = vec!["save.dat".to_string()];

        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "2026-01-01".to_string(),
        );

        let entry = SaveFileEntry {
            root_type: SaveRootType::LocalLow,
            root_path: Some(r"C:\Users\Alice\AppData\LocalLow\GameA\Saves".to_string()),
            relative_path: "save.dat".to_string(),
            object_hash: Some("mock_hash".to_string()),
            size: 100,
            deleted: false,
            mtime_ms: None,
        };

        let resolved = super::find_scope_for_entry(&profile, &entry, "save.dat");
        assert!(resolved.is_ok());
        assert_eq!(
            resolved.unwrap().root_path,
            r"C:\Users\Bob\AppData\LocalLow\GameA\Saves"
        );
    }

    #[test]
    fn find_scope_for_entry_disambiguates_multiple_scopes_by_subpath() {
        let mut scope1 = SaveScope::new_manual(r"C:\Users\Bob\Documents\StudioA\GameX".to_string());
        scope1.root_type = SaveRootType::Documents;
        scope1.confirmed_files = vec!["save.dat".to_string()];

        let mut scope2 = SaveScope::new_manual(r"C:\Users\Bob\Documents\StudioB\GameY".to_string());
        scope2.root_type = SaveRootType::Documents;
        scope2.confirmed_files = vec!["save.dat".to_string()];

        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope1, scope2],
            100,
            "2026-01-01".to_string(),
        );

        let entry = SaveFileEntry {
            root_type: SaveRootType::Documents,
            root_path: Some(r"C:\Users\Alice\Documents\StudioA\GameX".to_string()),
            relative_path: "save.dat".to_string(),
            object_hash: Some("mock_hash".to_string()),
            size: 100,
            deleted: false,
            mtime_ms: None,
        };

        let resolved = super::find_scope_for_entry(&profile, &entry, "save.dat");
        assert!(resolved.is_ok());
        assert_eq!(
            resolved.unwrap().root_path,
            r"C:\Users\Bob\Documents\StudioA\GameX"
        );
    }

    #[test]
    fn trailing_path_component_match_len_counts_only_the_shared_suffix() {
        // 用户名不同（跨设备）不参与计数 —— 差异在末尾往回数的那几段之外。
        assert_eq!(
            super::trailing_path_component_match_len(
                r"C:\Users\Alice\AppData\Roaming\GameA\remote",
                r"C:\Users\Bob\AppData\Roaming\GameA\remote"
            ),
            4
        );
        // 只有末段同名时是 1。
        assert_eq!(
            super::trailing_path_component_match_len(
                r"C:\Users\Alice\AppData\Roaming\GameA\remote",
                r"C:\Users\Bob\AppData\Roaming\GameB\remote"
            ),
            1
        );
        // 末段都不同就是 0。
        assert_eq!(
            super::trailing_path_component_match_len(r"C:\A\saves", r"C:\B\remote"),
            0
        );
    }

    /// 两个候选范围**末段同名**（典型是都用 `remote`），但其中一个与条目路径明显更近。
    ///
    /// 旧实现只问「末段是否同名」，两个都命中就只好放弃 → 报错拒绝恢复。新实现按共同尾段
    /// 长度取唯一最长者，能把更近的那个选出来 —— 这是 R6 真正新增的能力。
    #[test]
    fn find_scope_for_entry_picks_the_closest_root_when_leaf_names_collide() {
        let mut scope_a =
            SaveScope::new_manual(r"C:\Users\Bob\AppData\Roaming\GameA\remote".to_string());
        scope_a.root_type = SaveRootType::AppData;
        let mut scope_b =
            SaveScope::new_manual(r"C:\Users\Bob\AppData\Roaming\GameB\remote".to_string());
        scope_b.root_type = SaveRootType::AppData;

        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope_a, scope_b],
            100,
            "2026-01-01".to_string(),
        );

        let entry = SaveFileEntry {
            root_type: SaveRootType::AppData,
            root_path: Some(r"C:\Users\Alice\AppData\Roaming\GameA\remote".to_string()),
            relative_path: "save.dat".to_string(),
            object_hash: Some("mock_hash".to_string()),
            size: 100,
            deleted: false,
            mtime_ms: None,
        };

        let resolved =
            super::find_scope_for_entry(&profile, &entry, "save.dat").expect("应能按共同尾段消歧");
        assert_eq!(
            resolved.root_path,
            r"C:\Users\Bob\AppData\Roaming\GameA\remote"
        );
    }

    /// 末段同名 + 共同尾段**等长** = 真的分不清。此时必须继续拒绝，绝不「随便挑一个」——
    /// 挑错的方向是把 A 的版本恢复到 B 的范围，比报错严重得多（评审 R6 点名的场景）。
    #[test]
    fn find_scope_for_entry_still_refuses_when_shared_suffixes_tie() {
        let mut scope_a =
            SaveScope::new_manual(r"C:\Users\Bob\AppData\Roaming\GameA\remote".to_string());
        scope_a.root_type = SaveRootType::AppData;
        let mut scope_b =
            SaveScope::new_manual(r"C:\Users\Bob\AppData\Roaming\GameB\remote".to_string());
        scope_b.root_type = SaveRootType::AppData;

        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope_a, scope_b],
            100,
            "2026-01-01".to_string(),
        );

        // 与两个候选都只共有 `remote` 一段 —— 两边一样近，没有胜者。
        let entry = SaveFileEntry {
            root_type: SaveRootType::AppData,
            root_path: Some(r"C:\Users\Alice\AppData\Roaming\GameC\remote".to_string()),
            relative_path: "save.dat".to_string(),
            object_hash: Some("mock_hash".to_string()),
            size: 100,
            deleted: false,
            mtime_ms: None,
        };

        assert!(
            super::find_scope_for_entry(&profile, &entry, "save.dat").is_err(),
            "同分时必须拒绝，不得随便挑一个"
        );
    }

    #[test]
    fn find_scope_for_read_picks_the_scope_matching_the_entry_root_path() {
        let mut scope_a =
            SaveScope::new_manual(r"C:\Users\Bob\Documents\StudioA\GameX".to_string());
        scope_a.root_type = SaveRootType::Documents;
        scope_a.confirmed_files = vec!["save.dat".to_string()];

        let mut scope_b =
            SaveScope::new_manual(r"C:\Users\Bob\Documents\StudioB\GameY".to_string());
        scope_b.root_type = SaveRootType::Documents;
        scope_b.confirmed_files = vec!["save.dat".to_string()];

        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope_a, scope_b],
            100,
            "2026-01-01".to_string(),
        );

        // 条目实际属于 B，但 A 排在前面 —— 旧实现按 root_type 取第一个会读到 A。
        let entry = SaveFileEntry {
            root_type: SaveRootType::Documents,
            root_path: Some(r"C:\Users\Bob\Documents\StudioB\GameY".to_string()),
            relative_path: "save.dat".to_string(),
            object_hash: Some("mock_hash".to_string()),
            size: 100,
            deleted: false,
            mtime_ms: None,
        };

        let resolved = find_scope_for_read(&profile, &entry).expect("应当解析出 B");
        assert_eq!(resolved.root_path, r"C:\Users\Bob\Documents\StudioB\GameY");
    }

    #[test]
    fn find_scope_for_read_refuses_to_guess_between_same_type_scopes() {
        let mut scope_a =
            SaveScope::new_manual(r"C:\Users\Bob\Documents\StudioA\GameX".to_string());
        scope_a.root_type = SaveRootType::Documents;
        let mut scope_b =
            SaveScope::new_manual(r"C:\Users\Bob\Documents\StudioB\GameY".to_string());
        scope_b.root_type = SaveRootType::Documents;

        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope_a, scope_b],
            100,
            "2026-01-01".to_string(),
        );

        // 条目没有记录 root_path（老版本条目），两个同类型范围无法区分 —— 必须报错而不是取第一个。
        let entry = SaveFileEntry {
            root_type: SaveRootType::Documents,
            root_path: None,
            relative_path: "save.dat".to_string(),
            object_hash: Some("mock_hash".to_string()),
            size: 100,
            deleted: false,
            mtime_ms: None,
        };

        assert!(find_scope_for_read(&profile, &entry).is_err());
    }

    #[test]
    fn find_scope_for_read_still_reads_files_outside_a_narrowed_scope() {
        let mut scope = SaveScope::new_manual(r"C:\Users\Bob\Documents\Game".to_string());
        scope.root_type = SaveRootType::Documents;
        scope.confirmed_files = vec!["SaveData/slot1.sav".to_string()];
        // 用户把范围收窄到只保留 SaveData，之后旧版本里落在范围外的文件仍应可读可传。
        scope.include_directories = vec!["SaveData".to_string()];

        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "2026-01-01".to_string(),
        );

        let entry = SaveFileEntry {
            root_type: SaveRootType::Documents,
            root_path: Some(r"C:\Users\Bob\Documents\Game".to_string()),
            relative_path: "Config/settings.ini".to_string(),
            object_hash: Some("mock_hash".to_string()),
            size: 100,
            deleted: false,
            mtime_ms: None,
        };

        // 打包侧（read）不因范围收窄而失败……
        assert!(find_scope_for_read(&profile, &entry).is_ok());
        // ……恢复侧（restore）仍严格拒绝落在范围外的条目。
        assert!(find_scope_for_entry(&profile, &entry, "Config/settings.ini").is_err());
    }

    /// 建一棵带 `Drop` 清理的测试目录树。
    ///
    /// 清理**不再**由测试末尾那行 `remove_dir_all` 负责：`assert!` 失败会 panic，那一行根本
    /// 执行不到，一次失败的测试就在仓库里永久留下一棵目录树（实测攒过 18 个）。清理改挂在
    /// `TempWorkspace` 的 `Drop` 上，成功与失败路径共用同一条逻辑 —— 见 `test_support`。
    ///
    /// 目录刻意**不建在** `std::env::temp_dir()`：它在 Windows 上位于 `\AppData\Local\Temp\`，
    /// 而那正是 `is_noise_path` 明确挡掉的噪音目录（`should_ignore_event_path` 的片段表里有
    /// `\appdata\local\temp\`）。拿它当范围根，非容器范围的候选过滤会把测试文件全判成噪音，
    /// 测的就不是策略而是噪音规则了。所以建在 crate 工作目录下 —— 服务层夹具同样如此。
    fn temp_root(label: &str) -> TempWorkspace {
        TempWorkspace::new(label)
    }

    #[test]
    fn excluded_directories_are_pruned_for_both_save_scans() {
        let workspace = temp_root("save-scan-excluded-subtrees");
        let root = workspace.join("saves");
        for relative in [
            "slots/cache/hidden.dat",
            "slots/private/hidden.dat",
            "extras/private/visible.dat",
            "cache_root/visible.dat",
            "cache",
        ] {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"save").unwrap();
        }
        let mut scope = SaveScope::new_manual(root.to_string_lossy().into_owned());
        scope.exclude_directories.push(r"slots\private".into());
        scope.include_directories.push("slots/cache".into());
        let walked = super::walk_scope_directory(&root, &root, &scope)
            .map(|entry| {
                let entry = entry.unwrap();
                super::normalize_relative(
                    &entry.path().strip_prefix(&root).unwrap().to_string_lossy(),
                )
            })
            .collect::<Vec<_>>();
        assert!(!walked.iter().any(|path| path.starts_with("slots/cache")));
        assert!(!walked.iter().any(|path| path.starts_with("slots/private")));

        let expected = std::collections::HashSet::from([
            "extras/private/visible.dat".to_string(),
            "cache_root/visible.dat".to_string(),
            "cache".to_string(),
        ]);
        assert_eq!(
            super::collect_protected_paths(&root, &scope).unwrap(),
            expected,
        );
        let profile = SaveProfile::new("g1".into(), "hash".into(), vec![scope], 100, "0".into());
        let scanned = super::collect_profile_files(&profile)
            .unwrap()
            .into_iter()
            .map(|file| file.relative_path)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(scanned, expected);
    }

    /// V7 回归：产物目录名必须带 `restore_group` 拼出来的那个 id（32 位十六进制）。
    ///
    /// 只认前缀是不够的 —— 用户真有一个叫 `.gamesaver-restore-notes.txt` 的存档时会被一起
    /// 当垃圾排除，等于替用户丢掉一个文件。
    #[test]
    fn restore_artifact_names_require_a_hex_id() {
        let id = "0f8b2c1d4e5a6b7c8d9e0f1a2b3c4d5e";
        assert!(is_restore_artifact_name(&format!(
            ".gamesaver-restore-{id}"
        )));
        assert!(is_restore_artifact_name(&format!(
            ".gamesaver-rollback-{id}"
        )));
        // 嵌套在子目录里同样算产物（范围根可以嵌套，内层范围的产物在外层看来是二级目录）。
        assert!(path_is_restore_artifact(&format!(
            "slot\\.gamesaver-rollback-{id}\\save.dat"
        )));

        assert!(!is_restore_artifact_name(".gamesaver-restore-notes.txt"));
        assert!(!is_restore_artifact_name(".gamesaver-restore-"));
        assert!(!is_restore_artifact_name("gamesaver-restore-0f8b"));
        assert!(!path_is_restore_artifact("saves/slot1.sav"));
    }

    /// R4 回归：`unknown_file_policy` 必须真的管事 —— 目录级收集时，没在 `confirmed_files`
    /// 里确认过的未知文件按它决定收不收。
    ///
    /// 此前这个字段只写不读：保护范围完全由 `include_directories` 决定，改它不改变任何
    /// 行为，而前端徽章却写着「自动保护新存档 / 仅保护已确认文件」—— 一块假仪表。
    #[test]
    fn unknown_file_policy_decides_whether_directory_files_are_collected() {
        let root = temp_root("r4-collect");
        std::fs::write(root.join("slot1.sav"), b"confirmed").expect("write confirmed save");
        std::fs::write(root.join("slot2.sav"), b"unknown save").expect("write unknown save");

        let collected_for = |policy: UnknownFilePolicy| {
            let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
            scope.root_type = SaveRootType::Custom;
            scope.confirmed_files = vec!["slot1.sav".to_string()];
            scope.unknown_file_policy = policy;
            let profile = SaveProfile::new(
                "g".to_string(),
                "hash".to_string(),
                vec![scope],
                100,
                "0".to_string(),
            );
            let mut relatives: Vec<String> = super::collect_profile_files(&profile)
                .expect("collect")
                .iter()
                .map(|file| file.relative_path.clone())
                .collect();
            relatives.sort();
            relatives
        };

        // Protect：目录里的未知文件一起收 —— 这就是徽章上「自动保护新存档」的实义。
        assert_eq!(
            collected_for(UnknownFilePolicy::Protect),
            vec!["slot1.sav".to_string(), "slot2.sav".to_string()]
        );
        // Ignore：只认显式确认过的那批。
        assert_eq!(
            collected_for(UnknownFilePolicy::Ignore),
            vec!["slot1.sav".to_string()]
        );
    }

    #[test]
    fn confirmed_unknown_formats_protect_future_siblings_consistently() {
        for (confirmed, sibling) in [
            ("ntr1.dontdeletethisdata", "ntr2.dontdeletethisdata"),
            ("chapter1.never_seen_format", "chapter2.never_seen_format"),
            ("record001", "record002"),
        ] {
            let root = temp_root("observed-format");
            let unrelated = match Path::new(sibling).extension().and_then(|value| value.to_str()) {
                Some(extension) => format!("cache42.{extension}"),
                None => "readme42".to_string(),
            };
            for relative in [confirmed, sibling, &unrelated, "blob.bin", "screenshot.png"] {
                fs::write(root.join(relative), b"content").unwrap();
            }
            fs::create_dir_all(root.join("other")).unwrap();
            fs::write(root.join("other").join(sibling), b"unrelated").unwrap();
            let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
            scope.confirmed_files = vec![confirmed.to_ascii_uppercase()];
            for policy in [UnknownFilePolicy::Protect, UnknownFilePolicy::Ignore] {
                scope.unknown_file_policy = policy;
                let profile = SaveProfile::new(
                    "game".into(), "hash".into(), vec![scope.clone()], 100, "0".into(),
                );
                let collected = super::collect_profile_files(&profile).unwrap().into_iter()
                    .map(|file| super::normalize_relative(&file.relative_path)).collect::<HashSet<_>>();
                let recorded = HashSet::from([sibling.to_string()]);
                let protected = |history: &[&HashSet<String>]| {
                    super::collect_protected_paths_with_history(&root, &scope, history)
                        .unwrap()
                        .into_iter()
                        .map(|path| super::normalize_relative(&path))
                        .collect::<HashSet<_>>()
                };
                let expected = if policy == UnknownFilePolicy::Protect {
                    HashSet::from([confirmed.to_string(), sibling.to_string()])
                } else {
                    HashSet::from([confirmed.to_string()])
                };
                assert_eq!(collected, expected, "collection: {confirmed}");
                assert_eq!(protected(&[&recorded]), expected, "restore with history: {confirmed}");
                assert_eq!(protected(&[]), HashSet::from([confirmed.to_string()]), "restore before first backup: {confirmed}");
            }
        }
    }

    #[test]
    fn observed_formats_keep_exclusions_and_require_a_numbered_seed() {
        let root = temp_root("observed-format-boundaries");
        for relative in ["record1.xyz", "record2.xyz", "profile.json", "metadata.json", "data.abc", "data2.abc"] {
            fs::write(root.join(relative), b"content").unwrap();
        }
        let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
        scope.confirmed_files = vec!["record1.xyz".into(), "profile.json".into(), "data.abc".into()];
        scope.exclude_exact = vec!["record2.xyz".into()];
        let profile = SaveProfile::new("game".into(), "hash".into(), vec![scope.clone()], 100, "0".into());
        let collected = super::collect_profile_files(&profile).unwrap().into_iter()
            .map(|file| file.relative_path).collect::<HashSet<_>>();
        assert_eq!(collected, HashSet::from(["record1.xyz".into(), "profile.json".into(), "data.abc".into()]));
        let protected = super::collect_protected_paths(&root, &scope).unwrap();
        assert_eq!(protected, collected);
    }

    /// P5 回归：目录级来源改成「先用词法相对路径过门、只有幸存者才 canonicalize」之后，
    /// **门一道都不能少**，而且幸存者的存储路径必须仍是 canonical 形态（不含 `.` 组件）。
    ///
    /// 钉两件事：①被排除的（`logs/` 目录 + `*.tmp`）与被判非候选的（`game.exe` 命中
    /// `RESOURCE_EXTENSIONS`）照旧被挡在门外；②收集到的 `path` 仍是 canonical 的。
    #[test]
    fn directory_collection_keeps_canonical_paths_and_still_filters() {
        let root = temp_root("p5-filter");
        let scope_root = root.join("Game");
        for dir in ["save", "bin", "logs"] {
            std::fs::create_dir_all(scope_root.join(dir)).expect("create dir");
        }
        std::fs::write(scope_root.join("save").join("slot1.sav"), b"a").expect("write");
        std::fs::write(scope_root.join("save").join("slot2.sav"), b"b").expect("write");
        // `slot9.sav` 在 `save/` 下、`.sav` 扩展名 —— 按所有启发式它都是**完全合格**的
        // 存档，唯一能挡住它的是 `is_excluded` 的 `exclude_exact`。这样单独拿掉
        // `is_excluded` 那道门就一定会被这条测试抓住。
        // （用 `*.bak` / `*.tmp` 都不行：那些扩展名还被另外的门同时挡着，两道门互相掩护，
        //  拿掉一道看不出来 —— 这是第一次写这条测试时踩到的坑，换 `exclude_exact` 才成立。）
        std::fs::write(scope_root.join("save").join("slot9.sav"), b"c").expect("write");
        std::fs::write(scope_root.join("bin").join("game.exe"), b"d").expect("write");
        std::fs::write(scope_root.join("logs").join("trace.tmp"), b"e").expect("write");

        let mut scope = SaveScope::new_manual(scope_root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        scope.unknown_file_policy = UnknownFilePolicy::Protect;
        scope.exclude_exact = vec!["save/slot9.sav".to_string()];
        let profile = SaveProfile::new(
            "g".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "0".to_string(),
        );

        let mut files = super::collect_profile_files(&profile).expect("collect");
        files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
        let relatives: Vec<&str> = files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        assert_eq!(
            relatives,
            vec!["save/slot1.sav", "save/slot2.sav"],
            "非候选（game.exe）与被排除的（logs/*.tmp）都不能进来"
        );

        // 存储路径仍是 canonical 形态：没有 `.`（CurDir）组件，且与 canonical 根拼出来的一致。
        let canonical_root =
            strip_verbatim_prefix(&scope_root.canonicalize().expect("canonicalize scope root"));
        for file in &files {
            assert!(
                !file
                    .path
                    .components()
                    .any(|component| matches!(component, std::path::Component::CurDir)),
                "存储路径不该带 `.` 组件：{}",
                file.path.display()
            );
            assert_eq!(
                file.path,
                canonical_root.join(file.relative_path.replace('/', "\\")),
                "存储路径必须是 canonical 形态"
            );
        }
    }

    /// P5 回归：同一个文件从「显式确认」和「目录遍历」两条路进来，必须落到**同一个键**上。
    ///
    /// 这是「目录级跳过 canonicalize 不改变存储路径」的直接证据 —— 两条来源若算出的路径
    /// 不同，`BTreeMap` 里就会多出一条重复条目，长度会变成 3 而不是 2。
    #[test]
    fn directory_and_confirmed_sources_agree_on_the_same_file() {
        let root = temp_root("p5-agree");
        let scope_root = root.join("Game");
        std::fs::create_dir_all(scope_root.join("save")).expect("create dir");
        std::fs::write(scope_root.join("save").join("slot1.sav"), b"a").expect("write");
        std::fs::write(scope_root.join("save").join("slot2.sav"), b"b").expect("write");

        let mut scope = SaveScope::new_manual(scope_root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        // slot1 同时被显式确认、又会被目录遍历扫到；slot2 只来自遍历。
        scope.confirmed_files = vec!["save/slot1.sav".to_string()];
        scope.unknown_file_policy = UnknownFilePolicy::Protect;
        let profile = SaveProfile::new(
            "g".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "0".to_string(),
        );

        let files = super::collect_profile_files(&profile).expect("collect");
        assert_eq!(
            files.len(),
            2,
            "slot1 同时来自确认与遍历，也只能算一条（两条来源必须算出同一个键）"
        );
        assert!(files
            .iter()
            .any(|file| file.relative_path == "save/slot1.sav"));
    }

    /// P5 回归：显式确认的来源**仍然** canonicalize —— 那里可能指向符号链接，语义不能动。
    ///
    /// 用带 `.` 组件的确认路径就能观察到这一步：canonicalize 会把它清掉，而词法路径会留着。
    #[test]
    fn confirmed_source_still_canonicalizes_dot_components() {
        let root = temp_root("p5-confirmed");
        let scope_root = root.join("Game");
        std::fs::create_dir_all(scope_root.join("save")).expect("create dir");
        std::fs::write(scope_root.join("save").join("slot1.sav"), b"a").expect("write");

        let mut scope = SaveScope::new_manual(scope_root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        scope.confirmed_files = vec!["./save/slot1.sav".to_string()];
        // 只留「确认」这一条来源，避免目录遍历把同一个文件又收一遍掩盖问题。
        scope.include_directories = Vec::new();
        let profile = SaveProfile::new(
            "g".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "0".to_string(),
        );

        let files = super::collect_profile_files(&profile).expect("collect");
        assert_eq!(files.len(), 1);
        assert!(
            !files[0]
                .path
                .components()
                .any(|component| matches!(component, std::path::Component::CurDir)),
            "确认来源必须 canonicalize 掉 `.` 组件：{}",
            files[0].path.display()
        );
        assert_eq!(files[0].relative_path, "save/slot1.sav");
    }

    /// 恢复侧必须与收集侧共用同一道门：一侧收、一侧不认，恢复时就会把**从没被备份过**的
    /// 文件当成「多出来的受保护文件」删掉（恢复是精确回到该版本）。
    #[test]
    fn protected_paths_share_the_unknown_file_policy_with_collection() {
        let root = temp_root("r4-protect");
        std::fs::write(root.join("slot1.sav"), b"confirmed").expect("write confirmed save");
        std::fs::write(root.join("slot2.sav"), b"unknown save").expect("write unknown save");

        let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        scope.confirmed_files = vec!["slot1.sav".to_string()];

        scope.unknown_file_policy = UnknownFilePolicy::Protect;
        let protected = super::collect_protected_paths(&root, &scope).expect("collect protected");
        assert_eq!(protected.len(), 2, "Protect 时目录里的未知文件也算受保护");

        scope.unknown_file_policy = UnknownFilePolicy::Ignore;
        let protected = super::collect_protected_paths(&root, &scope).expect("collect protected");
        let mut relatives: Vec<String> = protected.into_iter().collect();
        relatives.sort();
        assert_eq!(relatives, vec!["slot1.sav".to_string()]);
    }

    /// R2b 回归：非容器范围（典型 `%APPDATA%\<游戏名>`）里，**学习之后**才出现的候选存档
    /// 必须能自动进收集 —— 这正是 R2b 补上的那一半。
    ///
    /// 修之前，这类范围的 `include_directories` 是空的，规则只认「学习那一刻看到的文件」，
    /// 于是用户新建的档位、游戏写出的带时间戳自动存档永远进不了版本库，也不会有任何提示。
    #[test]
    fn non_container_scope_collects_new_save_like_files() {
        let root = temp_root("r2b-new");
        std::fs::write(root.join("slot1.sav"), b"confirmed").expect("write confirmed save");
        // 学习之后才出现的：新档位 + 带时间戳的自动存档
        std::fs::write(root.join("slot2.sav"), b"new slot").expect("write new slot");
        std::fs::write(root.join("autosave_20260912.sav"), b"autosave").expect("write autosave");
        // 目录里混着的非存档：不该被收
        std::fs::write(root.join("settings.ini"), b"[cfg]").expect("write config");
        std::fs::write(root.join("screenshot.png"), b"png").expect("write screenshot");
        std::fs::write(root.join("player.log"), b"log").expect("write log");

        let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        scope.confirmed_files = vec!["slot1.sav".to_string()];
        let profile = SaveProfile::new(
            "g".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "0".to_string(),
        );

        let mut relatives: Vec<String> = super::collect_profile_files(&profile)
            .expect("collect")
            .iter()
            .map(|file| file.relative_path.clone())
            .collect();
        relatives.sort();

        assert_eq!(
            relatives,
            vec![
                "autosave_20260912.sav".to_string(),
                "slot1.sav".to_string(),
                "slot2.sav".to_string(),
            ]
        );
    }

    #[test]
    fn named_container_keeps_opaque_saves_but_filters_resources_and_analytics() {
        let parent = temp_root("r2b-container");
        let root = parent.join("SaveData");
        std::fs::create_dir_all(&root).expect("create container");
        std::fs::write(root.join("slot1.sav"), b"confirmed").expect("write confirmed save");
        std::fs::write(root.join("settings.ini"), b"[cfg]").expect("write config");
        std::fs::write(root.join("screenshot.png"), b"png").expect("write screenshot");
        std::fs::write(root.join("001.bin"), b"opaque save").unwrap();
        std::fs::write(root.join("plugin.dll"), b"resource").unwrap();
        std::fs::create_dir(root.join("analytics")).unwrap();
        std::fs::write(root.join("analytics/events.json"), b"telemetry").unwrap();

        let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        scope.confirmed_files = vec!["slot1.sav".to_string()];
        let profile = SaveProfile::new(
            "g".to_string(),
            "hash".to_string(),
            vec![scope.clone()],
            100,
            "0".to_string(),
        );

        let mut relatives: Vec<String> = super::collect_profile_files(&profile)
            .expect("collect")
            .iter()
            .map(|file| file.relative_path.clone())
            .collect();
        relatives.sort();

        assert_eq!(
            relatives,
            vec![
                "001.bin".to_string(),
                "settings.ini".to_string(),
                "slot1.sav".to_string(),
            ]
        );
        let protected = super::collect_protected_paths(&root, &scope).unwrap();
        assert_eq!(protected, relatives.into_iter().collect());
    }

    #[test]
    fn confirmed_only_does_not_validate_unrelated_include_directories() {
        let root = temp_root("confirmed-only-skips-directory-scan");
        std::fs::write(root.join("slot.sav"), b"confirmed").unwrap();
        std::fs::write(root.join("former-directory"), b"no longer a directory").unwrap();
        let mut scope = SaveScope::new_manual(root.to_string_lossy().into_owned());
        scope.confirmed_files = vec!["slot.sav".into()];
        scope.include_directories = vec!["former-directory".into()];
        scope.unknown_file_policy = UnknownFilePolicy::Ignore;
        let profile = SaveProfile::new("g".into(), "hash".into(), vec![scope.clone()], 100, "0".into());
        let scan = scan_profile_files(&profile, None, &KnownSavePaths::new()).unwrap();
        assert_eq!(scan.files.len(), 1);
        assert_eq!(scan.files[0].relative_path, "slot.sav");
        assert_eq!(super::collect_protected_paths(&root, &scope).unwrap(), ["slot.sav".into()].into());
    }

    /// R2b 两侧同门：非容器范围下，收集侧收哪些文件，恢复侧就得认哪些 —— 一个不差。
    ///
    /// 两侧判定一旦分叉，恢复（精确回到该版本）就会把「收集侧没收、恢复侧却当成受保护」的
    /// 文件当作多出来的东西删掉。这里直接断言两个集合相等，比逐条断言更难被绕过。
    #[test]
    fn non_container_scope_keeps_collection_and_restore_in_step() {
        let root = temp_root("r2b-pair");
        std::fs::write(root.join("slot1.sav"), b"confirmed").expect("write confirmed save");
        std::fs::write(root.join("slot2.sav"), b"new slot").expect("write new slot");
        std::fs::write(root.join("settings.ini"), b"[cfg]").expect("write config");
        std::fs::write(root.join("screenshot.png"), b"png").expect("write screenshot");

        let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        scope.confirmed_files = vec!["slot1.sav".to_string()];
        let profile = SaveProfile::new(
            "g".to_string(),
            "hash".to_string(),
            vec![scope.clone()],
            100,
            "0".to_string(),
        );

        let mut collected: Vec<String> = super::collect_profile_files(&profile)
            .expect("collect")
            .iter()
            .map(|file| file.relative_path.clone())
            .collect();
        collected.sort();

        let mut protected: Vec<String> = super::collect_protected_paths(&root, &scope)
            .expect("collect protected")
            .into_iter()
            .collect();
        protected.sort();

        assert_eq!(collected, protected, "收集侧与恢复侧必须得出同一批文件");
        assert!(!collected.contains(&"settings.ini".to_string()));
        assert!(!collected.contains(&"screenshot.png".to_string()));
    }

    /// V7 回归（防线 1）：恢复产物绝不进版本。
    ///
    /// 收进版本之后它会一路被上传云端，将来恢复那一版时再把垃圾铺回用户的存档目录，而且每
    /// 崩一次多一份。
    #[test]
    fn collect_profile_files_skips_restore_artifacts() {
        let root = temp_root("v7-collect");
        std::fs::write(root.join("slot1.sav"), b"real save").expect("write save");
        let id = "0f8b2c1d4e5a6b7c8d9e0f1a2b3c4d5e";
        let staging = root.join(format!(".gamesaver-restore-{id}"));
        std::fs::create_dir_all(&staging).expect("create staging");
        std::fs::write(staging.join("slot1.sav"), b"target copy").expect("write staged");

        // `new_manual` 默认 `include_directories = ["."]`，会递归扫整个根目录 —— 没有这道
        // 剔除，staging 里的副本就会被当成存档收进来。
        let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "2026-01-01".to_string(),
        );

        let collected = super::collect_profile_files(&profile).expect("collect");
        let relatives: Vec<&str> = collected
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        assert_eq!(relatives, vec!["slot1.sav"], "只应收集真实存档");
    }

    /// V7 回归（防线 2）：只有 staging 残留，说明崩溃发生在「还没动用户文件」之前 ——
    /// 直接删掉残留即可，用户存档一个字节都不该动。
    #[test]
    fn sweep_deletes_a_staging_only_leftover() {
        let root = temp_root("v7-sweep-staging");
        std::fs::write(root.join("slot1.sav"), b"real save").expect("write save");
        let id = "0f8b2c1d4e5a6b7c8d9e0f1a2b3c4d5e";
        let staging = root.join(format!(".gamesaver-restore-{id}"));
        std::fs::create_dir_all(&staging).expect("create staging");
        std::fs::write(staging.join("slot1.sav"), b"target copy").expect("write staged");

        sweep_restore_artifacts(&root).expect("sweep");

        assert!(!staging.exists(), "staging 残留应被清掉");
        assert_eq!(
            std::fs::read(root.join("slot1.sav")).expect("read save"),
            b"real save",
            "用户存档不得被动过"
        );
    }

    /// V7 回归（防线 2 的核心不变量）：崩溃落在「把现有存档搬进 rollback」之后时，用户存档
    /// 目录里那些位置是空的、真身躺在 rollback 里 —— 清扫必须**先归位、再清理**。
    ///
    /// 直接删残留就会把用户的存档删掉，所以这条钉的是顺序。
    #[test]
    fn sweep_restores_the_rollback_copy_before_cleaning() {
        let root = temp_root("v7-sweep-rollback");
        let id = "0f8b2c1d4e5a6b7c8d9e0f1a2b3c4d5e";
        let rollback = root.join(format!(".gamesaver-rollback-{id}"));
        std::fs::create_dir_all(rollback.join("nested")).expect("create rollback");
        std::fs::write(rollback.join("slot1.sav"), b"original").expect("write rollback");
        std::fs::write(rollback.join("nested").join("deep.dat"), b"deep").expect("write deep");
        // 本次恢复已经装进去的文件（半成品）：归位时应当被原档覆盖。
        std::fs::write(root.join("slot1.sav"), b"half restored").expect("write half");

        sweep_restore_artifacts(&root).expect("sweep");

        assert!(!rollback.exists(), "归位完成后回滚副本应被清掉");
        assert_eq!(
            std::fs::read(root.join("slot1.sav")).expect("read save"),
            b"original",
            "原存档应覆盖半成品"
        );
        assert_eq!(
            std::fs::read(root.join("nested").join("deep.dat")).expect("read deep"),
            b"deep",
            "嵌套路径也要按原样建目录并归位"
        );
    }

    /// V7 回归（防线 2 的反面）：只要有**一个**文件没能归位，回滚副本就必须留着。
    ///
    /// 删掉它等于把用户的存档删了。这里把归位目标做成同名目录来制造失败 —— 不敢覆盖目录，
    /// 只能报错并保留副本。
    #[test]
    fn sweep_keeps_the_rollback_when_a_file_cannot_be_restored() {
        let root = temp_root("v7-sweep-keep");
        let id = "0f8b2c1d4e5a6b7c8d9e0f1a2b3c4d5e";
        let rollback = root.join(format!(".gamesaver-rollback-{id}"));
        std::fs::create_dir_all(&rollback).expect("create rollback");
        std::fs::write(rollback.join("slot1.sav"), b"original").expect("write rollback");
        std::fs::create_dir_all(root.join("slot1.sav")).expect("occupy destination");

        let error = sweep_restore_artifacts(&root).expect_err("应报错而不是默默丢档");

        assert!(rollback.is_dir(), "归位失败时回滚副本必须保留");
        assert_eq!(
            std::fs::read(rollback.join("slot1.sav")).expect("read rollback"),
            b"original"
        );
        assert!(
            error.contains("slot1.sav"),
            "错误信息应指出是哪个文件：{error}"
        );
    }

    /// V7 回归：只是「长得像」产物的用户文件与目录不能被误删 —— 严格匹配 id 的意义就在这里。
    #[test]
    fn sweep_leaves_lookalike_entries_alone() {
        let root = temp_root("v7-sweep-lookalike");
        std::fs::write(root.join(".gamesaver-restore-notes.txt"), b"mine").expect("write notes");
        let fake = root.join(".gamesaver-restore-nothex");
        std::fs::create_dir_all(&fake).expect("create fake");

        sweep_restore_artifacts(&root).expect("sweep");

        assert!(
            root.join(".gamesaver-restore-notes.txt").is_file(),
            "同名用户文件不得被删"
        );
        assert!(fake.is_dir(), "后缀不是十六进制的目录不得被删");
    }

    fn undo_with(backed_up: &[&str], installed: &[&str]) -> RestoreUndo {
        RestoreUndo {
            backed_up_paths: backed_up.iter().map(|value| value.to_string()).collect(),
            installed_paths: installed.iter().map(|value| value.to_string()).collect(),
        }
    }

    /// V10 回归：恢复会删掉「当前存在、但目标版本里没有」的受保护文件，这个清单必须算对。
    ///
    /// 取的是「被搬进回滚目录、却没有被装回去」的差集。方向搞反（用 installed 减 backed_up）
    /// 就会把目标版本里的文件误报成被移除，反而比不说更糟。
    #[test]
    fn removed_paths_are_the_backed_up_ones_that_never_came_back() {
        let removed = removed_relative_paths(&[
            // slot1 是目标版本里的（备份后又装回），slot3 只在当前存在 → slot3 被移除。
            undo_with(
                &["SaveData/slot1.sav", "SaveData/slot3.sav"],
                &["SaveData/slot1.sav"],
            ),
            // 目标版本里有、但当前不存在的文件（没被备份）不算移除。
            undo_with(&[], &["Config/settings.ini"]),
            // 跨范围的结果应当排好序，方便展示与断言。
            undo_with(&["SaveData/b.sav"], &[]),
            undo_with(&["SaveData/a.sav"], &[]),
        ]);

        assert_eq!(
            removed,
            vec![
                "SaveData/a.sav".to_string(),
                "SaveData/b.sav".to_string(),
                "SaveData/slot3.sav".to_string(),
            ]
        );
    }

    #[test]
    fn removed_paths_is_empty_when_nothing_disappears() {
        assert!(removed_relative_paths(&[]).is_empty());
        assert!(removed_relative_paths(&[undo_with(
            &["SaveData/slot1.sav"],
            &["SaveData/slot1.sav"]
        )])
        .is_empty());
    }

    /// V7 回归：修复前已经收进了产物的历史版本，恢复时跳过那些条目 —— 既不回写垃圾，也不
    /// 因为「条目落在哪个范围」而让整个版本变成不可恢复。
    #[test]
    fn restore_skips_polluted_entries_from_an_older_version() {
        let root = temp_root("v7-polluted");
        let game = Game::new_pending("Test Game", r"E:\GameSaverGames\games\test", "game.exe");
        let mut scope = SaveScope::new_manual(root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::Custom;
        // 收窄到只认 slot1.sav：否则默认的 `include_directories = ["."]` 会匹配一切，
        // 产物条目也能解析到范围，这条回归就失去意义了。
        scope.confirmed_files = vec!["slot1.sav".to_string()];
        scope.include_directories = Vec::new();
        let profile = SaveProfile::new(
            game.game_uid.clone(),
            "hash".to_string(),
            vec![scope],
            100,
            "0".to_string(),
        );

        let id = "0f8b2c1d4e5a6b7c8d9e0f1a2b3c4d5e";
        let root_path = root.to_string_lossy().to_string();
        let version = SaveVersion {
            version_id: "v1".to_string(),
            game_uid: game.game_uid.clone(),
            created_at: "0".to_string(),
            files: vec![
                SaveFileEntry {
                    root_type: SaveRootType::Custom,
                    root_path: Some(root_path.clone()),
                    relative_path: "slot1.sav".to_string(),
                    object_hash: Some("a".repeat(64)),
                    size: 1,
                    deleted: false,
                    mtime_ms: None,
                },
                SaveFileEntry {
                    root_type: SaveRootType::Custom,
                    root_path: Some(root_path),
                    relative_path: format!(".gamesaver-restore-{id}/slot1.sav"),
                    object_hash: Some("b".repeat(64)),
                    size: 1,
                    deleted: false,
                    mtime_ms: None,
                },
            ],
            total_bytes: 2,
            parent_version_id: None,
        };

        let (groups, _) = build_restore_groups(&game, &profile, &version)
            .expect("历史污染不得让版本变成不可恢复");
        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].entries.len(),
            1,
            "产物条目应被跳过，只恢复真实存档"
        );
    }

    // ---------------------------------------------------------------------
    // 恢复**执行半段**的测试。
    //
    // 在此之前，测试只覆盖了规划半段（`build_restore_groups` 有 5 条），而真正会搬走并覆盖
    // 用户存档、还带一整套回滚语义的 `restore` / `restore_group` / `rollback_restore` /
    // `finalize_restore` **从未被任何测试调用过**。
    //
    // 之所以能测，是因为把 `&AppHandle` 换成了它真正需要的对象仓库目录：带 `AppHandle` 时
    // 这些函数会把整条 Tauri 运行时拖进测试二进制的链接依赖，测试根本起不来。
    // ---------------------------------------------------------------------

    /// 恢复测试用的最小 `Game`。范围一律用 `Custom`，因此 `managed_path` 不参与。
    fn restore_game(uid: &str) -> Game {
        Game {
            game_uid: uid.to_string(),
            game_key: uid.to_string(),
            display_name: "Restore Fixture".to_string(),
            managed_path: String::new(),
            lifecycle: crate::domain::GameLifecycle::Active,
            health: crate::domain::GameHealth::Ready,
            cloud_status: crate::domain::game::CloudStatus::LocalOnly,
            launch: crate::domain::game::LaunchConfig {
                executable_relative_path: "game.exe".to_string(),
                arguments: Vec::new(),
                working_directory_relative_path: None,
            },
            cover: None,
            save_profile_id: None,
            save_protection_skipped: false,
            last_played_at: None,
            latest_save_version_id: None,
            added_at: None,
            pending_body_upload: None,
        }
    }

    /// 一个「某游戏、某个 Custom 范围下、单个正常（非墓碑）文件」的版本。
    fn restore_version(
        game_uid: &str,
        scope: &SaveScope,
        relative_path: &str,
        object_hash: &str,
    ) -> SaveVersion {
        SaveVersion {
            version_id: "v1".to_string(),
            game_uid: game_uid.to_string(),
            created_at: "0".to_string(),
            files: vec![SaveFileEntry {
                root_type: scope.root_type,
                root_path: Some(scope.root_path.clone()),
                relative_path: relative_path.to_string(),
                object_hash: Some(object_hash.to_string()),
                size: 0,
                deleted: false,
                mtime_ms: None,
            }],
            total_bytes: 0,
            parent_version_id: None,
        }
    }

    /// 按 `object_path` 的布局落一个对象，返回它的 sha256。
    fn write_test_object(objects_root: &std::path::Path, bytes: &[u8]) -> String {
        let hash = super::sha256_bytes(bytes);
        let directory = objects_root.join(&hash[..2]);
        std::fs::create_dir_all(&directory).expect("create object directory");
        std::fs::write(directory.join(&hash), bytes).expect("write object");
        hash
    }

    #[test]
    fn restore_does_not_overwrite_an_oversized_file_skipped_by_backup() {
        let workspace = temp_root("restore-oversized-current");
        let saves = workspace.join("game-data");
        let objects = workspace.join("objects");
        let journals = workspace.join("journal");
        std::fs::create_dir(&saves).unwrap();
        let destination = saves.join("slot.sav");
        std::fs::write(&destination, b"oversized progress").unwrap();
        let game = restore_game("g1");
        let mut scope = SaveScope::new_manual(saves.to_string_lossy().into_owned());
        scope.confirmed_files = vec!["slot.sav".into()];
        scope.max_file_bytes = Some(4);
        let profile = SaveProfile::new(game.game_uid.clone(), "hash".into(), vec![scope.clone()], 100, "0".into());
        let old_hash = write_test_object(&objects, b"old");
        let mut old = restore_version(&game.game_uid, &scope, "slot.sav", &old_hash);
        old.files[0].size = 3;
        let known = known_save_paths(std::iter::once(&old));
        assert!(scan_profile_files(&profile, Some(&old), &known).unwrap().files.is_empty());
        let plan = SaveRepository::plan_restore_with_history(&game, &profile, &old, &known).unwrap();
        let protection = super::RestoreProtection::from_version(&game, &profile, Some(&old));
        let error = SaveRepository::restore_plan(&objects, &journals, plan, &protection, |_, _| {})
            .err().expect("overwriting an unbacked save must fail");
        assert!(error.contains("slot.sav") && error.contains("没有可校验的备份"));
        assert_eq!(std::fs::read(destination).unwrap(), b"oversized progress");
        assert!(!journals.exists());
    }

    #[test]
    fn restore_rolls_back_when_current_bytes_do_not_match_the_backup() {
        let workspace = temp_root("restore-check-current-bytes");
        let saves = workspace.join("game-data");
        let objects = workspace.join("objects");
        let journals = workspace.join("journal");
        std::fs::create_dir(&saves).unwrap();
        let destination = saves.join("slot.sav");
        std::fs::write(&destination, b"new").unwrap();
        let game = restore_game("g1");
        let scope = SaveScope::new_manual(saves.to_string_lossy().into_owned());
        let profile = SaveProfile::new(game.game_uid.clone(), "hash".into(), vec![scope.clone()], 100, "0".into());
        let old_hash = write_test_object(&objects, b"old");
        let mut target = restore_version(&game.game_uid, &scope, "slot.sav", &old_hash);
        target.files[0].size = 3;
        let known = known_save_paths(std::iter::once(&target));
        let plan = || SaveRepository::plan_restore_with_history(&game, &profile, &target, &known).unwrap();
        let protection = super::RestoreProtection::from_version(&game, &profile, Some(&target));
        assert!(SaveRepository::restore_plan(&objects, &journals, plan(), &protection, |_, _| {}).is_err());
        assert_eq!(std::fs::read(&destination).unwrap(), b"new");
        let current_hash = write_test_object(&objects, b"new");
        let mut current = target.clone();
        current.files[0].object_hash = Some(current_hash.clone());
        let protection = super::RestoreProtection::from_version(&game, &profile, Some(&current));
        assert!(protection
            .verify_moved_file(&destination, &destination, &std::collections::HashSet::new())
            .is_err());
        let current_object = super::object_path(&objects, &current_hash).unwrap();
        std::fs::remove_file(&current_object).unwrap();
        assert!(SaveRepository::restore_plan(&objects, &journals, plan(), &protection, |_, _| {}).is_err());
        assert_eq!(std::fs::read(&destination).unwrap(), b"new");
        write_test_object(&objects, b"new");
        let receipt = SaveRepository::restore_plan(&objects, &journals, plan(), &protection, |_, _| {}).unwrap();
        receipt.journal.settle(&journals, true).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"old");
    }

    #[test]
    fn rebound_scope_uses_the_same_history_for_backup_and_restore() {
        use crate::domain::save_profile::SaveRootBinding;
        let workspace = temp_root("restore-rebound-opaque-file");
        let root = workspace.join("game-data");
        std::fs::create_dir(&root).unwrap();
        for file in ["slot.sav", "001.bin", "screenshot.png"] {
            std::fs::write(root.join(file), b"current").unwrap();
        }
        let game = restore_game("g1");
        let before = SaveScope::new_manual(workspace.join("SaveData").to_string_lossy().into_owned());
        let scope = SaveScope::new_manual(root.to_string_lossy().into_owned());
        let mut profile = SaveProfile::new(game.game_uid.clone(), "hash".into(), vec![scope], 100, "0".into());
        profile.root_bindings.push(SaveRootBinding {
            root_type: before.root_type,
            previous_path: before.root_path.clone(),
            current_path: profile.scopes[0].root_path.clone(),
        });
        let hash = "a".repeat(64);
        let target = restore_version(&game.game_uid, &before, "slot.sav", &hash);
        let history = [
            restore_version(&game.game_uid, &before, "001.bin", &hash),
            restore_version(&game.game_uid, &before, "screenshot.png", &hash),
        ];
        let known = known_save_paths(history.iter());
        let scan = scan_profile_files(&profile, None, &known).unwrap();
        let scanned = scan.files.iter().map(|file| file.relative_path.as_str()).collect::<Vec<_>>();
        assert_eq!(scanned, ["001.bin", "slot.sav"]);
        let plan = SaveRepository::plan_restore_with_history(&game, &profile, &target, &known).unwrap();
        assert_eq!(plan.file_counts(), (1, 1));
        assert!(plan.groups[0].protected_paths.contains("001.bin"));
        assert!(!plan.groups[0].protected_paths.contains("screenshot.png"));
    }

    #[test]
    fn restoring_old_versions_skips_excluded_entries_without_redirecting_them() {
        let workspace = temp_root("restore-historical-exclusions");
        let saves = workspace.join("saves");
        let other = workspace.join("other/saves");
        let objects = workspace.join("objects");
        let journals = workspace.join("journal");
        std::fs::create_dir_all(&saves).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        for root in [&saves, &other] {
            std::fs::write(root.join("scores.csv"), b"keep scores").unwrap();
            std::fs::write(root.join("status.csv"), b"keep status").unwrap();
        }
        let original = SaveScope::new_manual(saves.to_string_lossy().into_owned());
        let mut unrelated = SaveScope::new_manual(other.to_string_lossy().into_owned());
        unrelated.exclude_patterns.retain(|rule| rule != "*.csv");
        let game = restore_game("g1");
        let profile = SaveProfile::new(
            game.game_uid.clone(),
            "hash".into(),
            vec![unrelated, original.clone()],
            100,
            "0".into(),
        );
        let hash = write_test_object(&objects, b"historical slot");
        let mut version = restore_version("g1", &original, "slot.sav", &hash);
        let excluded_version = restore_version("g1", &original, "scores.csv", &hash);
        let mut excluded_deletion = excluded_version.files[0].clone();
        excluded_deletion.relative_path = "status.csv".into();
        excluded_deletion.deleted = true;
        excluded_deletion.object_hash = None;
        version.files.extend(excluded_version.files.iter().cloned());
        version.files.push(excluded_deletion);
        let plan = SaveRepository::plan_restore_with_history(&game, &profile, &version, &KnownSavePaths::new()).unwrap();
        assert_eq!(plan.excluded_entries, 2);
        assert_eq!(plan.file_counts(), (1, 0));
        assert_eq!(plan.targets().collect::<Vec<_>>(), vec![saves.as_path()]);
        let receipt = SaveRepository::restore_from_objects_root(
            &objects, &journals, &game, &profile, &version, |_, _| {},
        )
        .unwrap_or_else(|error| panic!("{error}"));
        SaveRepository::try_finalize_restore(receipt, &mut AppStore::default()).unwrap();
        assert_eq!(std::fs::read(saves.join("slot.sav")).unwrap(), b"historical slot");
        for root in [&saves, &other] {
            assert_eq!(std::fs::read(root.join("scores.csv")).unwrap(), b"keep scores");
            assert_eq!(std::fs::read(root.join("status.csv")).unwrap(), b"keep status");
        }
        assert!(!other.join("slot.sav").exists());
        assert!(SaveRepository::plan_restore_with_history(&game, &profile, &excluded_version, &KnownSavePaths::new()).is_err());
    }

    /// `object_path` 推算出的落盘位置 —— 用来伪造/删除对象。
    fn test_object_file(objects_root: &std::path::Path, hash: &str) -> std::path::PathBuf {
        objects_root.join(&hash[..2]).join(hash)
    }

    /// 数一数存档根目录下有多少个以 `prefix` 开头的条目（恢复产物 `.gamesaver-restore-*`
    /// / `.gamesaver-rollback-*`）。
    fn work_dir_count(root: &std::path::Path, prefix: &str) -> usize {
        std::fs::read_dir(root)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
                    .count()
            })
            .unwrap_or(0)
    }

    /// 调一次恢复并断言成功。
    ///
    /// 用 `match` 而不是 `Result::expect`：`RestoreReceipt` 刻意没有实现 `Debug`（它带着
    /// 用户的路径与撤销记录，不该被顺手打出来），为测试给它加 `Debug` 是本末倒置。
    fn restore_expecting_success(
        objects_root: &std::path::Path,
        game: &Game,
        profile: &SaveProfile,
        version: &SaveVersion,
    ) -> RestoreReceipt {
        match SaveRepository::restore_from_objects_root(
            objects_root,
            &objects_root.join("journals"),
            game,
            profile,
            version,
            |_, _| {},
        ) {
            Ok(receipt) => receipt,
            Err(error) => panic!("恢复应当成功，实际失败：{error}"),
        }
    }

    /// 调一次恢复并断言失败，返回错误文本。
    fn restore_expecting_error(
        objects_root: &std::path::Path,
        game: &Game,
        profile: &SaveProfile,
        version: &SaveVersion,
    ) -> String {
        match SaveRepository::restore_from_objects_root(
            objects_root,
            &objects_root.join("journals"),
            game,
            profile,
            version,
            |_, _| {},
        ) {
            Ok(_) => panic!("这次恢复本应失败，却成功了"),
            Err(error) => error,
        }
    }

    /// 正常路径：对象被物化到存档目录，原文件先被备份，`finalize_restore` 再把两个工作目录
    /// 收干净，且不得动已经就位的存档。
    #[test]
    fn restore_installs_objects_and_finalize_cleans_up_its_work_dirs() {
        let workspace = temp_root("restore-exec-happy");
        let objects_root = workspace.join("objects").join("sha256");
        let save_root = workspace.join("saves");
        std::fs::create_dir_all(&save_root).expect("create save root");
        std::fs::write(save_root.join("save.dat"), b"OLD SAVE").expect("write old save");

        let hash = write_test_object(&objects_root, b"NEW SAVE");
        let game = restore_game("g1");
        let scope = SaveScope::new_manual(save_root.to_string_lossy().to_string());
        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope.clone()],
            100,
            "0".to_string(),
        );
        let version = restore_version("g1", &scope, "save.dat", &hash);

        let receipt = restore_expecting_success(&objects_root, &game, &profile, &version);

        assert_eq!(
            std::fs::read(save_root.join("save.dat")).expect("read restored"),
            b"NEW SAVE",
            "对象内容应当被写进存档目录"
        );
        let rollback = super::work_path(&save_root, super::RESTORE_ROLLBACK_PREFIX, receipt.journal.id());
        assert_eq!(std::fs::read(rollback.join("save.dat")).unwrap(), b"OLD SAVE");
        // finalize 之前两个工作目录都必须在 —— 进程若在此刻被杀，靠它们才能恢复现场。
        assert_eq!(
            work_dir_count(&save_root, ".gamesaver-restore-"),
            1,
            "暂存目录应当保留到 finalize"
        );
        assert_eq!(
            work_dir_count(&save_root, ".gamesaver-rollback-"),
            1,
            "回滚目录应当保留到 finalize"
        );

        SaveRepository::finalize_restore(receipt, &mut AppStore::default());

        assert_eq!(
            work_dir_count(&save_root, ".gamesaver-restore-"),
            0,
            "finalize 应当收掉暂存目录"
        );
        assert_eq!(
            work_dir_count(&save_root, ".gamesaver-rollback-"),
            0,
            "finalize 应当收掉回滚目录"
        );
        assert_eq!(
            std::fs::read(save_root.join("save.dat")).expect("read after finalize"),
            b"NEW SAVE",
            "finalize 不得动已经就位的存档"
        );
    }

    /// 回滚：恢复之后调 `rollback_restore`，用户原来的存档必须**原样回来**。
    ///
    /// 这是本项目唯一一条「先把用户文件搬走、失败再搬回来」的路径，回滚方向写反（把备份删了
    /// 而不是归位）就等于直接删掉用户存档，而它此前没有任何测试。
    #[test]
    fn restore_empty_version_across_users_only_clears_the_matching_scope() {
        let workspace = temp_root("restore-empty-cross-device");
        let target = workspace.join("Studio").join("Game");
        let unrelated = workspace.join("Other").join("Game");
        let objects = workspace.join("objects");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&unrelated).unwrap();
        std::fs::write(target.join("slot.sav"), b"new machine save").unwrap();
        std::fs::write(unrelated.join("slot.sav"), b"unrelated save").unwrap();
        let mut scope = SaveScope::new_manual(target.to_string_lossy().into_owned());
        scope.root_type = SaveRootType::LocalLow;
        let mut other = scope.clone();
        other.root_path = unrelated.to_string_lossy().into_owned();
        let game = restore_game("g1");
        let mut profile = SaveProfile::new(
            game.game_uid.clone(), "hash".to_string(), vec![scope.clone(), other], 100, "0".to_string(),
        );
        let binding = |previous_path: &str, current_path: &str| crate::domain::save_profile::SaveRootBinding {
            root_type: SaveRootType::LocalLow,
            previous_path: previous_path.to_string(),
            current_path: current_path.to_string(),
        };
        profile.root_bindings = vec![
            binding(r"F:\Users\New\AppData\LocalLow\Studio\Game", &profile.scopes[0].root_path),
            binding(r"F:\Users\New\AppData\LocalLow\Other\Game", &profile.scopes[1].root_path),
        ];
        let mut version = restore_version("g1", &scope, "slot.sav", &"a".repeat(64));
        let entry = &mut version.files[0];
        entry.root_path = Some(r"C:\Users\Old\AppData\LocalLow\Studio\Game".to_string());
        entry.object_hash = None;
        entry.size = 0;
        entry.deleted = true;
        version.total_bytes = 0;

        let plan = SaveRepository::plan_restore_with_history(&game, &profile, &version, &KnownSavePaths::new()).unwrap();
        assert_eq!(plan.targets().collect::<Vec<_>>(), [target.as_path()]);
        assert_eq!(plan.file_counts(), (0, 1));

        let mut ambiguous = profile.clone();
        ambiguous.root_bindings[1].previous_path =
            r"G:\Users\Another\AppData\LocalLow\Studio\Game".to_string();
        let error = restore_expecting_error(&objects, &game, &ambiguous, &version);
        assert!(error.contains("多个存档目录"));
        assert!(target.join("slot.sav").exists());

        let receipt = restore_expecting_success(&objects, &game, &profile, &version);
        SaveRepository::finalize_restore(receipt, &mut AppStore::default());
        assert!(!target.join("slot.sav").exists());
        assert_eq!(std::fs::read(unrelated.join("slot.sav")).unwrap(), b"unrelated save");

        let missing = workspace.join("missing");
        let mut clean_profile = profile.clone();
        clean_profile.scopes[0].root_path = missing.to_string_lossy().into_owned();
        clean_profile.root_bindings[0].current_path = clean_profile.scopes[0].root_path.clone();
        let receipt = restore_expecting_success(&objects, &game, &clean_profile, &version);
        SaveRepository::finalize_restore(receipt, &mut AppStore::default());
        assert!(!missing.exists());
    }

    #[test]
    fn restore_does_not_guess_a_deletion_target_from_only_the_leaf_name() {
        let workspace = temp_root("restore-empty-no-guess");
        let root = workspace.join("Game");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("slot.sav"), b"keep").unwrap();
        let game = restore_game("g1");
        let mut scope = SaveScope::new_manual(root.to_string_lossy().into_owned());
        scope.root_type = SaveRootType::LocalLow;
        let profile = SaveProfile::new(
            game.game_uid.clone(), "hash".to_string(), vec![scope.clone()], 100, "0".to_string(),
        );
        let mut version = restore_version("g1", &scope, "slot.sav", &"a".repeat(64));
        version.files[0].root_path = Some(r"C:\Users\Old\AppData\LocalLow\Wrong\Game".to_string());
        version.files[0].deleted = true;
        let error = restore_expecting_error(&workspace.join("objects"), &game, &profile, &version);
        assert!(error.contains("无法确认空存档条目"));
        assert_eq!(std::fs::read(root.join("slot.sav")).unwrap(), b"keep");
    }

    #[test]
    fn restore_rebind_uses_the_previous_root_to_disambiguate_old_versions() {
        use crate::domain::save_profile::SaveRootBinding;
        let mut preferred = SaveScope::new_manual("E:/NewLocation".to_string());
        preferred.root_type = SaveRootType::LocalLow;
        let mut misleading = SaveScope::new_manual("D:/Other/SaveData".to_string());
        misleading.root_type = SaveRootType::LocalLow;
        let game = restore_game("g1");
        let mut profile = SaveProfile::new(
            "g1".to_string(), "hash".to_string(), vec![preferred.clone(), misleading], 100, "0".to_string(),
        );
        let old = r"C:\Users\NewUser\AppData\LocalLow\Game\SaveData";
        let source = r"C:\Users\OldUser\AppData\LocalLow\Game\SaveData";
        profile.root_bindings.push(SaveRootBinding {
            root_type: SaveRootType::LocalLow,
            previous_path: old.to_string(),
            current_path: preferred.root_path.clone(),
        });
        let mut version = restore_version(&game.game_uid, &preferred, "save.dat", &"a".repeat(64));
        for root in [old, source] {
            version.files[0].root_path = Some(root.to_string());
            let scope = find_scope_for_entry(&profile, &version.files[0], "save.dat").unwrap();
            assert_eq!(scope.root_path, preferred.root_path);
        }
    }

    #[test]
    fn restore_rejects_directory_at_target_without_modifying_other_saves() {
        let workspace = temp_root("restore-file-directory-conflict");
        let objects_root = workspace.join("objects");
        let save_root = workspace.join("saves");
        std::fs::create_dir_all(save_root.join("save.dat")).unwrap();
        std::fs::write(save_root.join("save.dat").join("keep.txt"), b"directory content").unwrap();
        std::fs::write(save_root.join("existing.sav"), b"existing save").unwrap();
        let hash = write_test_object(&objects_root, b"replacement");
        let game = restore_game("g1");
        let scope = SaveScope::new_manual(save_root.to_string_lossy().into_owned());
        let profile = SaveProfile::new(
            "g1".to_string(), "hash".to_string(), vec![scope.clone()], 100, "0".to_string(),
        );
        let version = restore_version("g1", &scope, "save.dat", &hash);
        let error = restore_expecting_error(&objects_root, &game, &profile, &version);
        assert!(error.contains("不是普通文件"), "{error}");
        assert_eq!(std::fs::read(save_root.join("save.dat").join("keep.txt")).unwrap(), b"directory content");
        assert_eq!(std::fs::read(save_root.join("existing.sav")).unwrap(), b"existing save");
        assert_eq!(work_dir_count(&save_root, ".gamesaver-"), 0);
    }

    #[test]
    fn startup_restore_recovery_respects_the_persisted_commit() {
        for committed in [false, true] {
            let workspace = temp_root("restore-restart");
            let objects_root = workspace.join("objects");
            let save_root = workspace.join("saves");
            let data_dir = workspace.join("app-data");
            let journal_root = super::restore_journal::directory(&data_dir);
            std::fs::create_dir_all(&save_root).unwrap();
            std::fs::write(save_root.join("save.dat"), b"original").unwrap();
            std::fs::write(save_root.join("local.sav"), b"local only").unwrap();

            let hash = write_test_object(&objects_root, b"remote");
            let game = restore_game("g1");
            let scope = SaveScope::new_manual(save_root.to_string_lossy().into_owned());
            let profile = SaveProfile::new(
                "g1".to_string(), "hash".to_string(), vec![scope.clone()], 100, "0".to_string(),
            );
            let mut version = restore_version("g1", &scope, "save.dat", &hash);
            let mut entry = version.files[0].clone();
            entry.relative_path = "new.sav".to_string();
            version.files.push(entry);
            let receipt = match SaveRepository::restore_from_objects_root(
                &objects_root, &journal_root, &game, &profile, &version, |_, _| {},
            ) {
                Ok(receipt) => receipt,
                Err(error) => panic!("{error}"),
            };
            assert!(save_root.join("new.sav").is_file());
            assert!(!save_root.join("local.sav").exists());
            let mut store = AppStore::default();
            if committed {
                receipt.record_commit(&mut store);
            }
            let saved_index = serde_json::to_vec(&store).unwrap();
            drop(receipt);
            let mut reopened = serde_json::from_slice(&saved_index).unwrap();
            SaveRepository::recover_restore_journals(&data_dir, &mut reopened).unwrap();
            SaveRepository::recover_restore_journals(&data_dir, &mut reopened).unwrap();

            if committed {
                assert_eq!(std::fs::read(save_root.join("save.dat")).unwrap(), b"remote");
                assert_eq!(std::fs::read(save_root.join("new.sav")).unwrap(), b"remote");
                assert!(!save_root.join("local.sav").exists());
            } else {
                assert_eq!(std::fs::read(save_root.join("save.dat")).unwrap(), b"original");
                assert_eq!(std::fs::read(save_root.join("local.sav")).unwrap(), b"local only");
                assert!(!save_root.join("new.sav").exists());
            }
            assert!(reopened.committed_save_restores.is_empty());
            assert_eq!(work_dir_count(&save_root, ".gamesaver-"), 0);
            assert_eq!(std::fs::read_dir(journal_root).unwrap().count(), 0);
        }
    }

    #[test]
    fn committed_restore_cleanup_failure_retains_journal_and_can_retry_for_one_game() {
        let workspace = temp_root("restore-cleanup-retry-one");
        let objects_root = workspace.join("objects");
        let save_root = workspace.join("saves");
        let detached_root = workspace.join("detached");
        let data_dir = workspace.join("app-data");
        let journal_root = super::restore_journal::directory(&data_dir);
        std::fs::create_dir_all(&save_root).unwrap();
        std::fs::write(save_root.join("save.dat"), b"old save").unwrap();
        let game = restore_game("g1");
        let scope = SaveScope::new_manual(save_root.to_string_lossy().into_owned());
        let profile = SaveProfile::new(
            "g1".into(), "hash".into(), vec![scope.clone()], 100, "0".into(),
        );
        let hash = write_test_object(&objects_root, b"new save");
        let version = restore_version("g1", &scope, "save.dat", &hash);
        let receipt = SaveRepository::restore_from_objects_root(
            &objects_root, &journal_root, &game, &profile, &version, |_, _| {},
        ).unwrap_or_else(|error| panic!("{error}"));
        let mut store = AppStore::default();
        receipt.record_commit(&mut store);
        std::fs::rename(&save_root, &detached_root).unwrap();
        assert!(SaveRepository::try_finalize_restore(receipt, &mut store).is_err());
        assert_eq!(store.committed_save_restores.len(), 1);
        assert!(super::restore_journal::has_pending(&data_dir, "g1").unwrap());
        super::restore_journal::recover_game(&data_dir, &mut store, "g2").unwrap();
        assert_eq!(store.committed_save_restores.len(), 1);
        std::fs::rename(&detached_root, &save_root).unwrap();
        super::restore_journal::recover_game(&data_dir, &mut store, "g1").unwrap();
        assert_eq!(std::fs::read(save_root.join("save.dat")).unwrap(), b"new save");
        assert!(!super::restore_journal::has_pending(&data_dir, "g1").unwrap());
        assert!(store.committed_save_restores.is_empty());
    }

    #[test]
    fn startup_restore_recovery_undoes_a_partially_installed_group() {
        let workspace = temp_root("restore-partial-group");
        let root = workspace.join("saves");
        let data_dir = workspace.join("app-data");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("old.sav"), b"original").unwrap();
        let hash = super::sha256_bytes(b"new");
        let group = super::RestoreGroup {
            root: root.clone(),
            entries: ["old.sav", "added.sav", "not-installed.sav"]
                .iter().map(|path| (path.to_string(), hash.clone())).collect(),
            protected_paths: Default::default(),
        };
        let journal = super::Journal::begin(&super::restore_journal::directory(&data_dir), "g1", &[group]).unwrap();
        let staging = super::work_path(&root, super::RESTORE_STAGING_PREFIX, journal.id());
        let rollback = super::work_path(&root, super::RESTORE_ROLLBACK_PREFIX, journal.id());
        std::fs::create_dir(&staging).unwrap();
        std::fs::create_dir(&rollback).unwrap();
        std::fs::write(staging.join("not-installed.sav"), b"new").unwrap();
        super::restore_journal::mark_ready(&staging, journal.id()).unwrap();
        std::fs::rename(root.join("old.sav"), rollback.join("old.sav")).unwrap();
        std::fs::write(root.join("old.sav"), b"new").unwrap();
        std::fs::write(root.join("added.sav"), b"new").unwrap();
        std::fs::write(root.join("not-installed.sav"), b"written by game").unwrap();

        SaveRepository::recover_restore_journals(&data_dir, &mut AppStore::default()).unwrap();
        assert_eq!(std::fs::read(root.join("old.sav")).unwrap(), b"original");
        assert!(!root.join("added.sav").exists());
        assert_eq!(std::fs::read(root.join("not-installed.sav")).unwrap(), b"written by game");
    }

    #[test]
    fn rollback_restore_puts_the_original_save_back() {
        let workspace = temp_root("restore-exec-rollback");
        let objects_root = workspace.join("objects").join("sha256");
        let save_root = workspace.join("saves");
        std::fs::create_dir_all(&save_root).expect("create save root");
        std::fs::write(save_root.join("save.dat"), b"OLD SAVE").expect("write old save");
        // 一个「不在目标版本里」的受保护文件：恢复会把它移走，回滚必须把它**放回来**。
        std::fs::write(save_root.join("stray.dat"), b"NOT IN VERSION").expect("write stray");

        let hash = write_test_object(&objects_root, b"NEW SAVE");
        let game = restore_game("g1");
        let scope = SaveScope::new_manual(save_root.to_string_lossy().to_string());
        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope.clone()],
            100,
            "0".to_string(),
        );
        let version = restore_version("g1", &scope, "save.dat", &hash);

        let receipt = restore_expecting_success(&objects_root, &game, &profile, &version);
        assert_eq!(
            std::fs::read(save_root.join("save.dat")).expect("read installed"),
            b"NEW SAVE"
        );

        SaveRepository::rollback_restore(receipt).expect("回滚应当成功");

        assert_eq!(
            std::fs::read(save_root.join("save.dat")).expect("read rolled back"),
            b"OLD SAVE",
            "回滚后用户原来的存档必须原样回来"
        );
        assert_eq!(
            work_dir_count(&save_root, ".gamesaver-restore-"),
            0,
            "回滚成功后不该留下暂存目录"
        );
        assert_eq!(
            work_dir_count(&save_root, ".gamesaver-rollback-"),
            0,
            "回滚成功后不该留下回滚目录"
        );
        // 被恢复移走的受保护文件也必须回到原位 —— 回滚要能撤销「删除」这一半，不只是覆盖。
        assert_eq!(
            std::fs::read(save_root.join("stray.dat")).expect("stray should be back"),
            b"NOT IN VERSION",
            "回滚必须把被移走的受保护文件放回原处"
        );
    }

    /// 对象缺失或损坏时，恢复必须在**碰用户存档之前**失败。
    ///
    /// 这是「先全部校验、再动用户文件」这个设计的核心保证：如果实现改成边校验边写，用户
    /// 存档就会在半途被改坏，而报错信息只会说对象有问题 —— 用户不会意识到自己的存档已经
    /// 被动过。所以这里断言的重点不是报错文本，而是 `save.dat` **一个字节都没变**。
    #[test]
    fn restore_refuses_a_broken_object_without_touching_the_users_save() {
        let workspace = temp_root("restore-exec-broken-object");
        let objects_root = workspace.join("objects").join("sha256");
        let save_root = workspace.join("saves");
        std::fs::create_dir_all(&save_root).expect("create save root");
        std::fs::write(save_root.join("save.dat"), b"OLD SAVE").expect("write old save");

        let hash = super::sha256_bytes(b"NEW SAVE");
        let game = restore_game("g1");
        let scope = SaveScope::new_manual(save_root.to_string_lossy().to_string());
        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope.clone()],
            100,
            "0".to_string(),
        );
        let version = restore_version("g1", &scope, "save.dat", &hash);

        // 情形一：对象文件根本不存在。
        let error = restore_expecting_error(&objects_root, &game, &profile, &version);
        assert!(
            error.contains("存档对象校验失败"),
            "应当报对象校验失败：{error}"
        );

        // 情形二：对象文件在，但内容与哈希不符。
        let object_file = test_object_file(&objects_root, &hash);
        std::fs::create_dir_all(object_file.parent().expect("object dir")).expect("create dir");
        std::fs::write(&object_file, b"CORRUPTED").expect("write corrupt object");
        let error = restore_expecting_error(&objects_root, &game, &profile, &version);
        assert!(
            error.contains("存档对象校验失败"),
            "应当报对象校验失败：{error}"
        );

        assert_eq!(
            std::fs::read(save_root.join("save.dat")).expect("read untouched save"),
            b"OLD SAVE",
            "校验失败时用户的存档一个字节都不该被动"
        );
        assert_eq!(
            work_dir_count(&save_root, ".gamesaver-restore-"),
            0,
            "失败路径应当清掉自己建的暂存目录"
        );
        assert_eq!(
            work_dir_count(&save_root, ".gamesaver-rollback-"),
            0,
            "失败路径应当清掉自己建的回滚目录"
        );
    }

    /// 版本属于别的游戏时必须拒绝 —— 否则会把 A 游戏的存档写进 B 游戏的目录。
    #[test]
    fn restore_rejects_a_version_belonging_to_another_game() {
        let workspace = temp_root("restore-exec-wrong-game");
        let objects_root = workspace.join("objects").join("sha256");
        let save_root = workspace.join("saves");
        std::fs::create_dir_all(&save_root).expect("create save root");
        std::fs::write(save_root.join("save.dat"), b"OLD SAVE").expect("write old save");

        let hash = write_test_object(&objects_root, b"OTHER GAME SAVE");
        let game = restore_game("g1");
        let scope = SaveScope::new_manual(save_root.to_string_lossy().to_string());
        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope.clone()],
            100,
            "0".to_string(),
        );
        let version = restore_version("g2", &scope, "save.dat", &hash);

        let error = restore_expecting_error(&objects_root, &game, &profile, &version);
        assert_eq!(error, "保存版本不属于当前游戏");
        assert_eq!(
            std::fs::read(save_root.join("save.dat")).expect("read untouched save"),
            b"OLD SAVE",
            "拒绝时不得动用户的存档"
        );
    }

    /// `restore` 的语义是**精确回到该版本**：范围里多出来、不属于目标版本的受保护文件会被移走，
    /// 并在 `finalize_restore` 之后真正从磁盘上消失。
    ///
    /// 这是恢复里最具破坏性的一半 —— 它会**删用户自己的文件**。此前只有 `removed_relative_paths`
    /// 的单元测试（针对手工构造的 `RestoreUndo`），没有端到端验证过「文件真的没了」。
    #[test]
    fn restore_removes_protected_files_that_are_not_in_the_target_version() {
        let workspace = temp_root("restore-exec-removal");
        let objects_root = workspace.join("objects").join("sha256");
        let save_root = workspace.join("saves");
        std::fs::create_dir_all(&save_root).expect("create save root");
        std::fs::write(save_root.join("save.dat"), b"OLD SAVE").expect("write old save");
        std::fs::write(save_root.join("stray.dat"), b"NOT IN VERSION").expect("write stray");

        let hash = write_test_object(&objects_root, b"NEW SAVE");
        let game = restore_game("g1");
        let scope = SaveScope::new_manual(save_root.to_string_lossy().to_string());
        let profile = SaveProfile::new(
            "g1".to_string(),
            "hash".to_string(),
            vec![scope.clone()],
            100,
            "0".to_string(),
        );
        let version = restore_version("g1", &scope, "save.dat", &hash);

        let receipt = restore_expecting_success(&objects_root, &game, &profile, &version);

        assert!(
            !save_root.join("stray.dat").exists(),
            "不在目标版本里的受保护文件必须被移出存档目录"
        );
        assert!(
            receipt.removed_paths().contains(&"stray.dat".to_string()),
            "被移走的受保护文件应当记进 removed_paths：{:?}",
            receipt.removed_paths()
        );

        SaveRepository::finalize_restore(receipt, &mut AppStore::default());

        assert!(
            !save_root.join("stray.dat").exists(),
            "finalize 之后被移走的文件不该回来"
        );
        assert_eq!(
            std::fs::read(save_root.join("save.dat")).expect("read restored"),
            b"NEW SAVE",
            "目标版本里的文件应当正常就位"
        );
    }

    #[test]
    fn restore_matches_legacy_misclassified_custom_and_local_app_data_locallow_entries() {
        let workspace = crate::test_support::TempWorkspace::new("restore-legacy-locallow-compat");
        let objects_root = workspace.join("objects");
        let target_root = workspace.join("target_locallow");
        std::fs::create_dir_all(&target_root).unwrap();

        let hash_custom = write_test_object(&objects_root, b"FROM CUSTOM");
        let hash_local = write_test_object(&objects_root, b"FROM LOCALAPPDATA");
        let game = restore_game("g-legacy");
        let mut scope = SaveScope::new_manual(target_root.to_string_lossy().to_string());
        scope.root_type = SaveRootType::LocalLow;
        let profile = SaveProfile::new(
            "g-legacy".to_string(),
            "hash".to_string(),
            vec![scope],
            100,
            "0".to_string(),
        );
        // 模拟旧云端存档快照：entry.root_type 仍是历史错标的 Custom / LocalAppData，
        // 但 root_path 来自另一台机器的 AppData\LocalLow。
        let version = SaveVersion {
            version_id: "v-cloud-legacy".to_string(),
            game_uid: "g-legacy".to_string(),
            created_at: "100".to_string(),
            files: vec![
                SaveFileEntry {
                    root_type: SaveRootType::Custom,
                    root_path: Some(r"C:\Users\OldMachine\AppData\LocalLow\Studio\Title".to_string()),
                    relative_path: "slot1.sav".to_string(),
                    object_hash: Some(hash_custom),
                    size: 11,
                    deleted: false,
                    mtime_ms: None,
                },
                SaveFileEntry {
                    root_type: SaveRootType::LocalAppData,
                    root_path: Some(r"C:\Users\OldMachine\AppData\LocalLow\Studio\Title".to_string()),
                    relative_path: "slot2.sav".to_string(),
                    object_hash: Some(hash_local),
                    size: 17,
                    deleted: false,
                    mtime_ms: None,
                },
            ],
            total_bytes: 28,
            parent_version_id: None,
        };

        let receipt = restore_expecting_success(&objects_root, &game, &profile, &version);
        SaveRepository::finalize_restore(receipt, &mut AppStore::default());

        assert_eq!(std::fs::read(target_root.join("slot1.sav")).unwrap(), b"FROM CUSTOM");
        assert_eq!(std::fs::read(target_root.join("slot2.sav")).unwrap(), b"FROM LOCALAPPDATA");
    }

    #[test]
    fn same_entries_matches_unsorted_and_legacy_misclassified_entries() {
        let hash_a = Some("a".repeat(64));
        let hash_b = Some("b".repeat(64));
        let legacy_unsorted = vec![
            SaveFileEntry {
                root_type: SaveRootType::LocalAppData,
                root_path: Some(r"C:\Users\Alice\AppData\LocalLow\Studio\Game".to_string()),
                relative_path: "slot2.sav".to_string(),
                object_hash: hash_b.clone(),
                size: 20,
                deleted: false,
                mtime_ms: Some(100),
            },
            SaveFileEntry {
                root_type: SaveRootType::Custom,
                root_path: Some(r"C:\Users\Alice\AppData\LocalLow\Studio\Game".to_string()),
                relative_path: "slot1.sav".to_string(),
                object_hash: hash_a.clone(),
                size: 10,
                deleted: false,
                mtime_ms: Some(100),
            },
        ];
        let normalized_sorted = vec![
            SaveFileEntry {
                root_type: SaveRootType::LocalLow,
                root_path: Some(r"c:\users\alice\appdata\locallow\studio\game".to_string()),
                relative_path: "slot1.sav".to_string(),
                object_hash: hash_a,
                size: 10,
                deleted: false,
                mtime_ms: Some(200),
            },
            SaveFileEntry {
                root_type: SaveRootType::LocalLow,
                root_path: Some(r"c:\users\alice\appdata\locallow\studio\game".to_string()),
                relative_path: "slot2.sav".to_string(),
                object_hash: hash_b,
                size: 20,
                deleted: false,
                mtime_ms: Some(200),
            },
        ];
        assert!(super::same_entries(&legacy_unsorted, &normalized_sorted));
    }

    #[test]
    fn read_stable_file_retries_transient_change_and_succeeds_once_stable() {
        let workspace = crate::test_support::TempWorkspace::new("stable-read-retry");
        let file = workspace.join("slot1.sav");
        std::fs::write(&file, b"v1").unwrap();

        let mut retries = 0usize;
        let (bytes, size) = super::read_stable_file_with_retry(
            &file,
            3,
            |_| retries += 1,
            |attempt| {
                // 第 1 次读取后模拟并发写盘导致长度变化，第 2 次保持稳定
                if attempt == 0 {
                    std::fs::write(&file, b"v2-longer").unwrap();
                }
            },
        )
        .expect("第 2 次稳定后应读取成功");

        assert_eq!(retries, 1);
        assert_eq!(bytes, b"v2-longer");
        assert_eq!(size, 9);

        // 连续 3 次都变化时必须报错，不能返回半写完数据
        let err = super::read_stable_file_with_retry(
            &file,
            3,
            |_| {},
            |attempt| {
                std::fs::write(&file, format!("changing-{attempt}-{}", "x".repeat(attempt + 1))).unwrap();
            },
        )
        .expect_err("持续变化的文件必须拒绝提交");
        assert!(err.contains("发生变化"));
    }
}
