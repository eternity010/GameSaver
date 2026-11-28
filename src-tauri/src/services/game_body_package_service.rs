use crate::{
    domain::{is_safe_path_segment, GameBodyVersion},
    services::disk_space,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{BufReader, BufWriter, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use uuid::Uuid;
use walkdir::WalkDir;
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

const MANIFEST_PATH: &str = ".gamesaver/body-manifest.json";
const PACKAGE_FORMAT_VERSION: u32 = 1;
/// 云端安装游戏时用的暂存目录名前缀与后缀，目录名形如 `.{game_uid}.cloud-installing`。
///
/// 由 `baidu_commands::download_game_body_package` 创建，由本服务的
/// `cleanup_interrupted_cloud_installs` 清理 —— 两边共用这两个常量，改一处不会漏另一处。
pub const CLOUD_INSTALL_STAGING_PREFIX: &str = ".";
pub const CLOUD_INSTALL_STAGING_SUFFIX: &str = ".cloud-installing";
/// 单个 ZIP 条目在包里的固定开销（本地头 + 中央目录 + 文件名），用于把「包最多多大」估得保守些。
const ZIP_ENTRY_OVERHEAD_BYTES: u64 = 256;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyPackageFile {
    pub relative_path: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyPackageManifest {
    pub format_version: u32,
    pub game_uid: String,
    pub version_id: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub excluded_items: Vec<String>,
    pub files: Vec<BodyPackageFile>,
}

pub struct BodyPackageResult {
    pub package_path: PathBuf,
    pub manifest: BodyPackageManifest,
    pub sha256: String,
}

/// 一次打包的全部输入。由 `BodyPackageService::plan_package` 算好，两条打包路径（7-Zip /
/// Rust zip 回退）共用同一份 —— 「发现文件 + 定位包路径 + 磁盘预检」因此只有一个入口，
/// 不会出现「主路径没查、回退路径查了」这种不对称。
struct PackagePlan {
    source_root: PathBuf,
    files: Vec<BodyPackageFile>,
    package_path: PathBuf,
    parent: PathBuf,
    game_uid: String,
    version_id: String,
    protected_paths: Vec<String>,
}

pub struct BodyPackageService;

impl BodyPackageService {
    /// 本地本体包缓存路径。
    ///
    /// **两个入参都必须校验**：`version_id` 有一路来自**网盘下载的 `manifest.json`**
    /// （`CloudManifestService::project` 从清单条目取 `version_id`），而这里原先只是纯
    /// `join` —— 一个 `version_id = "../../.."` 就能让结果落到缓存根之外，而调用方紧接着
    /// 会对结果 `remove_file` 与下载写入（`install_cloud_game_task`）。那就是 F1 在存档侧
    /// 那个远端 `package_path` 出口的**本地镜像**，且本地文件系统对 `..` 的解析是确定的，
    /// 不必赌服务端行为。
    ///
    /// 返回 `Result` 而不是在函数内部 `sanitize`：两个入参都必须是**单层**名字，静默改写会把
    /// 「攻击」变成「写到别的名字」，报错才是正确的失败方式。这同时让新调用方无法绕过校验。
    ///
    /// 路径构造仍用原值（不 `trim`）以保证合法入参下的行为与收窄前逐字节一致；`trim` 只发生
    /// 在判定内部。
    pub fn package_path(
        cache_root: &Path,
        game_uid: &str,
        version_id: &str,
    ) -> Result<PathBuf, String> {
        for (label, value) in [("游戏标识", game_uid), ("本体版本标识", version_id)] {
            if !is_safe_path_segment(value) {
                return Err(format!(
                    "{label}包含不安全的路径字符，已拒绝本体包操作：{value:?}"
                ));
            }
        }
        Ok(cache_root.join(game_uid).join(format!("{version_id}.zip")))
    }

    pub fn cleanup_temporary_packages(cache_root: &Path) -> Result<usize, String> {
        if !cache_root.is_dir() {
            return Ok(0);
        }
        let mut candidates = Vec::new();
        for entry in WalkDir::new(cache_root).follow_links(false) {
            let entry = entry.map_err(|err| format!("扫描本体包临时文件失败：{err}"))?;
            let name = entry.file_name().to_string_lossy();
            let is_temporary_file = entry.file_type().is_file()
                && name.starts_with('.')
                && (name.contains(".tmp") || name.starts_with(".download-"));
            let is_temporary_manifest =
                entry.file_type().is_dir() && name.starts_with('.') && name.contains(".manifest-");
            if is_temporary_file || is_temporary_manifest {
                candidates.push((entry.path().to_path_buf(), entry.file_type().is_dir()));
            }
        }
        candidates.sort_by_key(|(path, _)| std::cmp::Reverse(path.components().count()));
        let mut removed = 0;
        for (path, is_directory) in candidates {
            if is_directory {
                fs::remove_dir_all(&path).map_err(|err| {
                    format!("清理本体包临时目录失败（{}）：{err}", path.display())
                })?;
            } else {
                fs::remove_file(&path).map_err(|err| {
                    format!("清理本体包临时文件失败（{}）：{err}", path.display())
                })?;
            }
            removed += 1;
        }
        Ok(removed)
    }

    /// 清理云端安装游戏时留下的暂存目录（`games_root/.{game_uid}.cloud-installing`）。
    ///
    /// 这些目录由 `baidu_commands::download_game_body_package` 在把包解到受管目录之前创建，
    /// 成功路径靠 `fs::rename` 原子提交成受管目录。问题在于**失败路径**：解包中途出错、
    /// 应用在解包与提交之间被关闭/崩溃，都会把这个目录留下；而重装时那条「暂存目录已存在
    /// 就拒绝」的判据会让该游戏**永久装不上**，报错还让用户「重启应用」——重启原本并不清理。
    ///
    /// 因此由启动恢复来收尾，调用点紧挨 `SaveRepository::recover_interrupted_restores`：
    /// 此刻还没进入运行期、没有任何安装任务在跑，所以只可能清到上一次进程的残留，不存在
    /// 与进行中的安装抢文件。
    pub fn cleanup_interrupted_cloud_installs(games_root: &Path) -> Result<usize, String> {
        if !games_root.is_dir() {
            return Ok(0);
        }
        let mut candidates = Vec::new();
        for entry in fs::read_dir(games_root).map_err(|err| format!("扫描游戏库目录失败：{err}"))?
        {
            let entry = entry.map_err(|err| format!("读取游戏库目录项失败：{err}"))?;
            if !entry
                .file_type()
                .map_err(|err| format!("读取目录项类型失败：{err}"))?
                .is_dir()
            {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(uid) = name
                .strip_prefix(CLOUD_INSTALL_STAGING_PREFIX)
                .and_then(|rest| rest.strip_suffix(CLOUD_INSTALL_STAGING_SUFFIX))
            else {
                continue;
            };
            // 要求中间确实是一个 game_uid：形如 `.cloud-installing` 或 `..cloud-installing`
            // 这种退化名字不该被当成暂存目录。
            if uid.is_empty() || uid.contains('.') {
                continue;
            }
            candidates.push(entry.path());
        }
        let mut removed = 0;
        for path in candidates {
            fs::remove_dir_all(&path).map_err(|err| {
                format!(
                    "清理未完成的云端游戏安装暂存目录失败（{}）：{err}",
                    path.display()
                )
            })?;
            removed += 1;
        }
        Ok(removed)
    }

    pub fn cleanup_orphan_packages(
        cache_root: &Path,
        referenced_paths: &HashSet<String>,
    ) -> Result<usize, String> {
        if !cache_root.is_dir() {
            return Ok(0);
        }
        let mut removed = 0;
        for entry in WalkDir::new(cache_root).follow_links(false) {
            let entry = entry.map_err(|err| format!("扫描孤立本体包失败：{err}"))?;
            if !entry.file_type().is_file()
                || entry
                    .path()
                    .extension()
                    .is_none_or(|extension| !extension.eq_ignore_ascii_case("zip"))
            {
                continue;
            }
            if referenced_paths.contains(&path_key(entry.path())) {
                continue;
            }
            fs::remove_file(entry.path()).map_err(|err| {
                format!("清理孤立本体包失败（{}）：{err}", entry.path().display())
            })?;
            removed += 1;
        }
        Ok(removed)
    }

    pub fn create_package_with_exclusions(
        source_root: &Path,
        cache_root: &Path,
        game_uid: &str,
        version_id: &str,
        executable_relative_path: &str,
        protected_paths: &[String],
        on_progress: impl Fn(u8, &str),
        is_cancelled: impl Fn() -> bool + Sync,
    ) -> Result<BodyPackageResult, String> {
        let plan = Self::plan_package(
            source_root,
            cache_root,
            game_uid,
            version_id,
            executable_relative_path,
            protected_paths,
            &on_progress,
        )?;
        match find_bundled_7zip() {
            Some(archiver) => {
                Self::create_package_with_7zip(&plan, &archiver, &on_progress, &is_cancelled)
            }
            None => Self::create_package_with_rust_zip(&plan, &on_progress, &is_cancelled),
        }
    }

    /// 打包前的一次性准备：定位源目录与包路径、算出「包最多会占多大」并做磁盘预检。
    ///
    /// 预检必须发生在创建缓存目录与临时文件**之前** —— 磁盘满时 7z 会先把 `.tmp` 写坏，
    /// 然后报一个离真实原因很远的错（代码审查 P2-1）。判定交给
    /// `disk_space::ensure_available_space`，这里只负责算出「要多少」。
    fn plan_package(
        source_root: &Path,
        cache_root: &Path,
        game_uid: &str,
        version_id: &str,
        executable_relative_path: &str,
        protected_paths: &[String],
        on_progress: &impl Fn(u8, &str),
    ) -> Result<PackagePlan, String> {
        let source_root = source_root
            .canonicalize()
            .map_err(|err| format!("解析游戏本体目录失败：{err}"))?;
        if !source_root.is_dir() {
            return Err("游戏本体目录不存在或不可访问".to_string());
        }
        let files = collect_files(&source_root, protected_paths)?;
        if files.is_empty() {
            return Err("游戏本体目录中没有可打包的文件".to_string());
        }
        let executable = normalize_relative(executable_relative_path)?;
        if !files.iter().any(|file| file.relative_path == executable) {
            return Err("游戏启动程序被排除或不存在，无法创建本体包".to_string());
        }
        on_progress(5, &format!("已发现 {} 个本体文件", files.len()));

        let package_path = Self::package_path(cache_root, game_uid, version_id)?;
        let parent = package_path
            .parent()
            .ok_or_else(|| "本体包路径无父目录".to_string())?
            .to_path_buf();
        let existing = fs::metadata(&package_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        disk_space::ensure_available_space(&parent, package_space_requirement(&files, existing))?;
        Ok(PackagePlan {
            source_root,
            files,
            package_path,
            parent,
            game_uid: game_uid.to_string(),
            version_id: version_id.to_string(),
            protected_paths: protected_paths.to_vec(),
        })
    }

    fn create_package_with_7zip(
        plan: &PackagePlan,
        archiver: &Path,
        on_progress: &impl Fn(u8, &str),
        is_cancelled: &(impl Fn() -> bool + Sync),
    ) -> Result<BodyPackageResult, String> {
        let PackagePlan {
            source_root,
            files,
            package_path,
            parent,
            version_id,
            ..
        } = plan;
        fs::create_dir_all(parent).map_err(|err| format!("创建本体包缓存目录失败：{err}"))?;
        let temporary = parent.join(format!(".{version_id}.zip.tmp-{}", Uuid::new_v4().simple()));
        let list_path = parent.join(format!(
            ".{version_id}.files.tmp-{}",
            Uuid::new_v4().simple()
        ));
        let manifest_root = parent.join(format!(
            ".{version_id}.manifest-{}",
            Uuid::new_v4().simple()
        ));
        let result = (|| -> Result<BodyPackageResult, String> {
            if is_cancelled() {
                return Err("任务已取消".to_string());
            }
            for file in files {
                if file.relative_path.contains(['\r', '\n']) {
                    return Err(format!(
                        "游戏文件路径包含不支持的换行符：{}",
                        file.relative_path
                    ));
                }
            }
            let list_bytes = format!(
                "{}\n",
                files
                    .iter()
                    .map(|file| file.relative_path.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            fs::write(&list_path, list_bytes.as_bytes())
                .map_err(|err| format!("写入 7-Zip 文件清单失败：{err}"))?;

            on_progress(8, "正在使用 7-Zip 压缩游戏本体");
            // `-mx=5` 是「打包耗时 ↔ 包体积」的取舍，此前是 1（7-Zip 最快档）。
            // 取 5 的理由：包体积直接决定用户上传/下载要等多久、以及占多少网盘空间，
            // 而 1→5 的耗时差距在几 GB 的包上通常是几十秒量级，比多传几 GB 划算。
            // 没有继续拉到 9：现代游戏文件（贴图/音频/视频）多已是压缩格式，再压几乎
            // 不掉体积，只多花时间 —— 收益要看游戏的文件构成，不是单调的。
            //
            // 两处不受这里影响的：追加清单那步仍用 `-mx=0`（见下，小 JSON 压了纯亏时间）；
            // 磁盘预检 `package_space_requirement` 按**未压缩**源文件总量估算，是无条件
            // 上界，压缩只会让实际占用更小，所以调这里不需要同步改它。
            run_7zip(
                archiver,
                source_root,
                [
                    "a".to_string(),
                    "-tzip".to_string(),
                    "-mx=5".to_string(),
                    "-mmt=on".to_string(),
                    "-bso0".to_string(),
                    "-bsp1".to_string(),
                    "-bse2".to_string(),
                    "-y".to_string(),
                    temporary.to_string_lossy().to_string(),
                    format!("@{}", list_path.display()),
                    "-scsUTF-8".to_string(),
                ]
                .to_vec(),
                |percent| {
                    let progress = 8 + (u16::from(percent) * 80 / 100) as u8;
                    on_progress(progress.min(88), &format!("正在压缩游戏本体 {percent}%"));
                },
                is_cancelled,
            )?;
            if is_cancelled() {
                return Err("任务已取消".to_string());
            }
            on_progress(90, "正在生成本体包清单");
            let manifest_files = read_archive_file_index(&temporary)?;
            if !same_relative_paths(files, &manifest_files) {
                return Err("7-Zip 输出的文件列表与源目录不一致".to_string());
            }
            let total_bytes = manifest_files
                .iter()
                .fold(0u64, |total, file| total.saturating_add(file.size));
            let manifest = BodyPackageManifest {
                format_version: PACKAGE_FORMAT_VERSION,
                game_uid: plan.game_uid.clone(),
                version_id: plan.version_id.clone(),
                file_count: manifest_files.len(),
                total_bytes,
                excluded_items: plan
                    .protected_paths
                    .iter()
                    .map(|path| format!("存档范围：{path}"))
                    .collect(),
                files: manifest_files,
            };
            let manifest_bytes = serde_json::to_vec(&manifest)
                .map_err(|err| format!("序列化本体包清单失败：{err}"))?;
            fs::create_dir_all(manifest_root.join(".gamesaver"))
                .map_err(|err| format!("创建本体包清单暂存目录失败：{err}"))?;
            fs::write(manifest_root.join(MANIFEST_PATH), manifest_bytes)
                .map_err(|err| format!("写入本体包清单暂存文件失败：{err}"))?;

            sync_file(&temporary, "刷新 7-Zip 本体包")?;
            on_progress(92, "正在写入本体包清单");
            // `-mx=0`（不压缩）：只把这一个清单文件追加进已压好的包。它是小 JSON，
            // 压不出体积收益，却会给整个包多付一次压缩开销。
            run_7zip(
                archiver,
                &manifest_root,
                [
                    "a".to_string(),
                    "-tzip".to_string(),
                    "-mx=0".to_string(),
                    "-bso0".to_string(),
                    "-bsp1".to_string(),
                    "-bse2".to_string(),
                    "-y".to_string(),
                    temporary.to_string_lossy().to_string(),
                    MANIFEST_PATH.to_string(),
                ]
                .to_vec(),
                |percent| {
                    let progress = 92 + (u16::from(percent) * 6 / 100) as u8;
                    on_progress(progress.min(98), &format!("正在写入本体包清单 {percent}%"));
                },
                is_cancelled,
            )?;
            sync_file(&temporary, "刷新本体包清单")?;
            on_progress(98, "正在校验本体 ZIP");
            let package_hash = hash_file(&temporary)?;
            fs::rename(&temporary, package_path)
                .map_err(|err| format!("提交本体 ZIP 缓存失败：{err}"))?;
            on_progress(
                100,
                &format!("本体 ZIP 已生成，{} 个文件", manifest.file_count),
            );
            Ok(BodyPackageResult {
                package_path: package_path.clone(),
                manifest,
                sha256: package_hash,
            })
        })();
        let _ = fs::remove_file(&list_path);
        let _ = fs::remove_dir_all(&manifest_root);
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    fn create_package_with_rust_zip(
        plan: &PackagePlan,
        on_progress: impl Fn(u8, &str),
        is_cancelled: impl Fn() -> bool,
    ) -> Result<BodyPackageResult, String> {
        let PackagePlan {
            source_root,
            files,
            package_path,
            parent,
            version_id,
            ..
        } = plan;
        fs::create_dir_all(parent).map_err(|err| format!("创建本体包缓存目录失败：{err}"))?;
        let temporary = parent.join(format!(".{version_id}.zip.tmp-{}", Uuid::new_v4().simple()));
        let result = (|| -> Result<BodyPackageResult, String> {
            let file = fs::File::create(&temporary)
                .map_err(|err| format!("创建本体 ZIP 临时文件失败：{err}"))?;
            let writer = BufWriter::with_capacity(1024 * 1024, file);
            let mut writer = ZipWriter::new(writer);
            let options =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            let mut manifest_files = Vec::with_capacity(files.len());
            let mut total_bytes = 0u64;
            for (index, file) in files.iter().enumerate() {
                if is_cancelled() {
                    return Err("任务已取消".to_string());
                }
                let source = source_root.join(
                    file.relative_path
                        .replace('/', std::path::MAIN_SEPARATOR_STR),
                );
                let mut input = fs::File::open(&source)
                    .map_err(|err| format!("读取游戏文件失败（{}）：{err}", file.relative_path))?;
                let mut size = 0u64;
                writer
                    .start_file(&file.relative_path, options)
                    .map_err(|err| {
                        format!("写入本体 ZIP 条目失败（{}）：{err}", file.relative_path)
                    })?;
                let mut buffer = vec![0u8; 1024 * 1024];
                loop {
                    let read = input.read(&mut buffer).map_err(|err| {
                        format!("读取游戏文件失败（{}）：{err}", file.relative_path)
                    })?;
                    if read == 0 {
                        break;
                    }
                    writer.write_all(&buffer[..read]).map_err(|err| {
                        format!("写入本体 ZIP 数据失败（{}）：{err}", file.relative_path)
                    })?;
                    size = size.saturating_add(read as u64);
                }
                if size != file.size {
                    return Err(format!(
                        "游戏文件在打包过程中发生变化：{}",
                        file.relative_path
                    ));
                }
                total_bytes = total_bytes.saturating_add(size);
                manifest_files.push(BodyPackageFile {
                    relative_path: file.relative_path.clone(),
                    size,
                });
                let progress = 8 + (((index + 1) * 82) / files.len().max(1)) as u8;
                on_progress(
                    progress.min(90),
                    &format!("正在压缩本体文件 {}/{}", index + 1, files.len()),
                );
            }
            let manifest = BodyPackageManifest {
                format_version: PACKAGE_FORMAT_VERSION,
                game_uid: plan.game_uid.clone(),
                version_id: plan.version_id.clone(),
                file_count: manifest_files.len(),
                total_bytes,
                excluded_items: plan
                    .protected_paths
                    .iter()
                    .map(|path| format!("存档范围：{path}"))
                    .collect(),
                files: manifest_files,
            };
            let manifest_bytes = serde_json::to_vec(&manifest)
                .map_err(|err| format!("序列化本体包清单失败：{err}"))?;
            writer
                .start_file(MANIFEST_PATH, options)
                .map_err(|err| format!("写入本体包清单失败：{err}"))?;
            writer
                .write_all(&manifest_bytes)
                .map_err(|err| format!("写入本体包清单失败：{err}"))?;
            let mut output = writer
                .finish()
                .map_err(|err| format!("完成本体 ZIP 失败：{err}"))?;
            output
                .flush()
                .map_err(|err| format!("刷新本体 ZIP 失败：{err}"))?;
            output
                .get_ref()
                .sync_all()
                .map_err(|err| format!("同步本体 ZIP 失败：{err}"))?;
            drop(output);
            on_progress(98, "正在校验本体 ZIP");
            let package_hash = hash_file(&temporary)?;
            fs::rename(&temporary, package_path)
                .map_err(|err| format!("提交本体 ZIP 缓存失败：{err}"))?;
            on_progress(
                100,
                &format!("本体 ZIP 已生成，{} 个文件", manifest.file_count),
            );
            Ok(BodyPackageResult {
                package_path: package_path.clone(),
                manifest,
                sha256: package_hash,
            })
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    pub fn validate_package_with_known_hash(
        package_path: &Path,
        game_uid: &str,
        executable_relative_path: &str,
        expected_package_sha256: Option<&str>,
        known_package_sha256: Option<&str>,
    ) -> Result<BodyPackageManifest, String> {
        let actual_hash = match known_package_sha256 {
            Some(known) if !known.is_empty() => known.to_string(),
            _ => hash_file(package_path)?,
        };
        if let Some(expected) = expected_package_sha256 {
            if actual_hash != expected {
                return Err("本体 ZIP 哈希校验失败".to_string());
            }
        }
        Self::validate_package_contents(
            package_path,
            Some(game_uid),
            None,
            executable_relative_path,
        )
    }

    /// 只校验 ZIP 结构与清单，不重复读取整个包计算哈希。
    ///
    /// 上传前的 SHA-256 会和百度分片 MD5 在同一次顺序读取中完成；结构校验仍然保留，
    /// 这样既不会把损坏 ZIP 送上云端，也不会因为重复哈希让上传迟迟不开始。
    pub fn validate_package_structure_for_upload(
        package_path: &Path,
        version: &GameBodyVersion,
        executable_relative_path: &str,
    ) -> Result<(), String> {
        let verified_remote_package = version.remote_path.is_some()
            && version.remote_fs_id.is_some()
            && version.sha256.as_ref().is_some_and(|hash| {
                hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            });
        Self::validate_package_contents(
            package_path,
            (!verified_remote_package).then_some(version.game_uid.as_str()),
            Some(&version.version_id),
            executable_relative_path,
        )
        .map(|_| ())
    }

    fn validate_package_contents(
        package_path: &Path,
        game_uid: Option<&str>,
        version_id: Option<&str>,
        executable_relative_path: &str,
    ) -> Result<BodyPackageManifest, String> {
        let file =
            fs::File::open(package_path).map_err(|err| format!("打开本体 ZIP 失败：{err}"))?;
        let reader = BufReader::with_capacity(512 * 1024, file);
        let mut archive =
            ZipArchive::new(reader).map_err(|err| format!("读取本体 ZIP 失败：{err}"))?;
        let manifest = read_manifest(&mut archive)?;
        if manifest.format_version != PACKAGE_FORMAT_VERSION {
            return Err(format!("不支持的本体包格式：{}", manifest.format_version));
        }
        if !is_safe_path_segment(&manifest.game_uid)
            || game_uid.is_some_and(|uid| manifest.game_uid != uid)
        {
            return Err("本体包不属于当前游戏".to_string());
        }
        if !is_safe_path_segment(&manifest.version_id)
            || version_id.is_some_and(|version| manifest.version_id != version)
        {
            return Err("本体包版本与本地版本记录不一致".to_string());
        }
        let executable = normalize_relative(executable_relative_path)?;
        if manifest.file_count != manifest.files.len() || manifest.file_count == 0 {
            return Err("本体包清单中的文件数量无效".to_string());
        }
        if !manifest
            .files
            .iter()
            .any(|item| item.relative_path == executable)
        {
            return Err("本体包缺少游戏启动程序".to_string());
        }
        validate_archive_entries(&archive, &manifest)?;
        Ok(manifest)
    }

    #[allow(dead_code)]
    pub fn extract_package(
        package_path: &Path,
        staging_root: &Path,
        game_uid: &str,
        executable_relative_path: &str,
        expected_package_sha256: Option<&str>,
        on_progress: impl Fn(u8, &str),
        is_cancelled: impl Fn() -> bool,
    ) -> Result<BodyPackageManifest, String> {
        Self::extract_package_with_known_hash(
            package_path,
            staging_root,
            game_uid,
            executable_relative_path,
            expected_package_sha256,
            None,
            on_progress,
            is_cancelled,
        )
    }

    pub fn extract_package_with_known_hash(
        package_path: &Path,
        staging_root: &Path,
        game_uid: &str,
        executable_relative_path: &str,
        expected_package_sha256: Option<&str>,
        known_package_sha256: Option<&str>,
        on_progress: impl Fn(u8, &str),
        is_cancelled: impl Fn() -> bool,
    ) -> Result<BodyPackageManifest, String> {
        Self::extract_checked_package(
            package_path,
            staging_root,
            Some(game_uid),
            None,
            executable_relative_path,
            expected_package_sha256,
            known_package_sha256,
            on_progress,
            is_cancelled,
        )
    }

    pub fn extract_cloud_package(
        package_path: &Path,
        staging_root: &Path,
        version_id: &str,
        executable_relative_path: &str,
        expected_sha256: &str,
        downloaded_sha256: &str,
        on_progress: impl Fn(u8, &str),
        is_cancelled: impl Fn() -> bool,
    ) -> Result<BodyPackageManifest, String> {
        if expected_sha256.len() != 64
            || !expected_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("云端本体包缺少有效的 SHA-256，无法安全安装".to_string());
        }
        Self::extract_checked_package(
            package_path,
            staging_root,
            None,
            Some(version_id),
            executable_relative_path,
            Some(expected_sha256),
            Some(downloaded_sha256),
            on_progress,
            is_cancelled,
        )
    }

    fn extract_checked_package(
        package_path: &Path,
        staging_root: &Path,
        game_uid: Option<&str>,
        version_id: Option<&str>,
        executable_relative_path: &str,
        expected_package_sha256: Option<&str>,
        known_package_sha256: Option<&str>,
        on_progress: impl Fn(u8, &str),
        is_cancelled: impl Fn() -> bool,
    ) -> Result<BodyPackageManifest, String> {
        let expected_executable = normalize_relative(executable_relative_path)?;
        if staging_root.exists() {
            return Err("本体恢复暂存目录已存在".to_string());
        }
        let result = (|| -> Result<BodyPackageManifest, String> {
            if is_cancelled() {
                return Err("任务已取消".to_string());
            }
            let actual_package_hash = match known_package_sha256 {
                Some(known) if !known.is_empty() => known.to_string(),
                _ => hash_file(package_path)?,
            };
            if actual_package_hash.is_empty() {
                return Err("本体 ZIP 哈希为空".to_string());
            }
            if let Some(expected) = expected_package_sha256 {
                if !actual_package_hash.eq_ignore_ascii_case(expected) {
                    return Err("本体 ZIP 哈希校验失败".to_string());
                }
            }
            let file =
                fs::File::open(package_path).map_err(|err| format!("打开本体 ZIP 失败：{err}"))?;
            let reader = BufReader::with_capacity(512 * 1024, file);
            let mut archive =
                ZipArchive::new(reader).map_err(|err| format!("读取本体 ZIP 失败：{err}"))?;
            let manifest = read_manifest(&mut archive)?;
            if manifest.format_version != PACKAGE_FORMAT_VERSION {
                return Err(format!("不支持的本体包格式：{}", manifest.format_version));
            }
            if !is_safe_path_segment(&manifest.game_uid)
                || game_uid.is_some_and(|uid| manifest.game_uid != uid)
            {
                return Err("本体包不属于当前游戏".to_string());
            }
            if !is_safe_path_segment(&manifest.version_id)
                || version_id.is_some_and(|id| manifest.version_id != id)
            {
                return Err("本体包版本与云端版本清单不一致".to_string());
            }
            if manifest.file_count != manifest.files.len() || manifest.file_count == 0 {
                return Err("本体包清单中的文件数量无效".to_string());
            }
            if !manifest
                .files
                .iter()
                .any(|item| item.relative_path == expected_executable)
            {
                return Err("本体包缺少游戏启动程序".to_string());
            }
            validate_archive_entries(&archive, &manifest)?;
            let declared_bytes = manifest.files.iter().try_fold(0u64, |total, item| {
                total
                    .checked_add(item.size)
                    .ok_or_else(|| "本体包总大小无效".to_string())
            })?;
            if declared_bytes != manifest.total_bytes {
                return Err("本体包总大小校验失败".to_string());
            }
            for expected in &manifest.files {
                let entry = archive
                    .by_name(&expected.relative_path)
                    .map_err(|error| format!("读取本体 ZIP 条目失败：{error}"))?;
                if entry.size() != expected.size {
                    return Err(format!("本体文件大小不一致：{}", expected.relative_path));
                }
            }
            disk_space::ensure_available_space(staging_root, manifest.total_bytes)?;
            fs::create_dir_all(staging_root)
                .map_err(|err| format!("创建本体恢复暂存目录失败：{err}"))?;
            let extract_result = (|| -> Result<(), String> {
                let mut written_bytes = 0u64;
                let mut last_progress = 8u8;
                for (index, expected) in manifest.files.iter().enumerate() {
                    if is_cancelled() {
                        return Err("任务已取消".to_string());
                    }
                    let target = safe_join(staging_root, &expected.relative_path)?;
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)
                            .map_err(|err| format!("创建本体恢复目录失败：{err}"))?;
                    }
                    let temporary = target.with_file_name(format!(
                        ".{}.part-{}",
                        target.file_name().unwrap_or_default().to_string_lossy(),
                        Uuid::new_v4().simple()
                    ));
                    let mut input = archive.by_name(&expected.relative_path).map_err(|err| {
                        format!("读取本体 ZIP 条目失败（{}）：{err}", expected.relative_path)
                    })?;
                    let mut output = fs::File::create(&temporary).map_err(|err| {
                        format!("创建本体恢复文件失败（{}）：{err}", expected.relative_path)
                    })?;
                    let mut size = 0u64;
                    let mut buffer = vec![0u8; 1024 * 1024];
                    loop {
                        if is_cancelled() {
                            return Err("任务已取消".to_string());
                        }
                        let read = input.read(&mut buffer).map_err(|err| {
                            format!("解压本体文件失败（{}）：{err}", expected.relative_path)
                        })?;
                        if read == 0 {
                            break;
                        }
                        output.write_all(&buffer[..read]).map_err(|err| {
                            format!("写入本体恢复文件失败（{}）：{err}", expected.relative_path)
                        })?;
                        size = size.saturating_add(read as u64);
                        if size > expected.size {
                            return Err(format!("本体文件大小不一致：{}", expected.relative_path));
                        }
                        let completed = written_bytes.saturating_add(size);
                        let progress = 8
                            + ((u128::from(completed) * 90)
                                / u128::from(manifest.total_bytes.max(1)))
                                as u8;
                        if progress > last_progress {
                            last_progress = progress;
                            on_progress(
                                progress.min(98),
                                &format!(
                                    "正在解压本体文件 {}/{}（{} / {} MB）",
                                    index + 1,
                                    manifest.files.len(),
                                    completed / 1024 / 1024,
                                    manifest.total_bytes / 1024 / 1024,
                                ),
                            );
                        }
                    }
                    output.sync_all().map_err(|err| {
                        format!("刷新本体恢复文件失败（{}）：{err}", expected.relative_path)
                    })?;
                    if size != expected.size {
                        let _ = fs::remove_file(&temporary);
                        return Err(format!("本体文件大小不一致：{}", expected.relative_path));
                    }
                    fs::rename(&temporary, &target).map_err(|err| {
                        format!("提交本体恢复文件失败（{}）：{err}", expected.relative_path)
                    })?;
                    written_bytes = written_bytes.saturating_add(size);
                    let progress = if manifest.total_bytes == 0 {
                        8 + (((index + 1) * 90) / manifest.files.len().max(1)) as u8
                    } else {
                        last_progress
                    };
                    on_progress(
                        progress.min(98),
                        &format!("正在解压本体文件 {}/{}", index + 1, manifest.files.len()),
                    );
                }
                if written_bytes != manifest.total_bytes {
                    return Err("本体包总大小校验失败".to_string());
                }
                Ok(())
            })();
            if extract_result.is_err() {
                let _ = fs::remove_dir_all(staging_root);
            }
            extract_result?;
            on_progress(100, "本体 ZIP 校验并解压完成");
            Ok(manifest)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(staging_root);
        }
        result
    }
}

fn find_bundled_7zip() -> Option<PathBuf> {
    let current_exe = std::env::current_exe().ok();
    let exe_parent = current_exe.as_deref().and_then(Path::parent);
    let mut candidates = Vec::new();
    if let Some(parent) = exe_parent {
        candidates.extend([
            parent.join("7z.exe"),
            parent.join("bin/7z.exe"),
            parent.join("resources/7z.exe"),
            parent.join("resources/bin/7z.exe"),
        ]);
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin/7z.exe"));
    candidates.into_iter().find(|path| {
        path.is_file()
            && path
                .parent()
                .map(|parent| parent.join("7z.dll").is_file())
                .unwrap_or(false)
    })
}

fn run_7zip(
    archiver: &Path,
    working_directory: &Path,
    args: Vec<String>,
    on_progress: impl Fn(u8),
    is_cancelled: &impl Fn() -> bool,
) -> Result<(), String> {
    if is_cancelled() {
        return Err("任务已取消".to_string());
    }
    let mut command = Command::new(archiver);
    command
        .current_dir(working_directory)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .map_err(|err| format!("启动内置 7-Zip 失败：{err}"))?;
    #[cfg(target_os = "windows")]
    let _cleanup_job = match assign_child_to_cleanup_job(&child) {
        Ok(job) => job,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("配置 7-Zip 异常退出清理失败：{error}"));
        }
    };
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("读取 7-Zip 进度输出失败".to_string());
        }
    };
    let (progress_sender, progress_receiver) = mpsc::channel::<Vec<u8>>();
    let progress_reader = thread::spawn(move || {
        let mut reader = stdout;
        let mut buffer = [0u8; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(size) => {
                    if progress_sender.send(buffer[..size].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let stderr = match child.stderr.take() {
        Some(stderr) => stderr,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = progress_reader.join();
            return Err("读取 7-Zip错误输出失败".to_string());
        }
    };
    let error_reader = thread::spawn(move || {
        let mut reader = stderr;
        let mut bytes = Vec::new();
        let _ = reader.read_to_end(&mut bytes);
        bytes
    });
    let mut output_buffer = Vec::new();
    let mut last_percent = None;
    let mut handle_progress = |chunk: Vec<u8>| {
        output_buffer.extend_from_slice(&chunk);
        if output_buffer.len() > 512 {
            let keep_from = output_buffer.len() - 512;
            output_buffer.drain(..keep_from);
        }
        if let Some(percent) = latest_7zip_percent(&output_buffer) {
            if last_percent != Some(percent) {
                last_percent = Some(percent);
                on_progress(percent);
            }
        }
    };
    loop {
        while let Ok(chunk) = progress_receiver.try_recv() {
            handle_progress(chunk);
        }
        if is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = progress_reader.join();
            let _ = error_reader.join();
            return Err("任务已取消".to_string());
        }
        let status = match child.try_wait() {
            Ok(status) => status,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = progress_reader.join();
                let _ = error_reader.join();
                return Err(format!("等待 7-Zip 完成失败：{error}"));
            }
        };
        match status {
            Some(status) => {
                while let Ok(chunk) = progress_receiver.recv() {
                    handle_progress(chunk);
                }
                let _ = progress_reader.join();
                let stderr = error_reader.join().unwrap_or_default();
                if status.success() {
                    on_progress(100);
                    return Ok(());
                }
                let detail = String::from_utf8_lossy(&stderr).trim().to_string();
                return Err(if detail.is_empty() {
                    format!("7-Zip 压缩失败，退出码：{}", status.code().unwrap_or(-1))
                } else {
                    format!(
                        "7-Zip 压缩失败，退出码：{}：{detail}",
                        status.code().unwrap_or(-1)
                    )
                });
            }
            None => thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn sync_file(path: &Path, operation: &str) -> Result<(), String> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("{operation}失败：{error}"))?
        .sync_all()
        .map_err(|error| format!("{operation}失败：{error}"))
}

#[cfg(target_os = "windows")]
struct ChildCleanupJob {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(target_os = "windows")]
impl Drop for ChildCleanupJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(target_os = "windows")]
fn assign_child_to_cleanup_job(child: &std::process::Child) -> Result<ChildCleanupJob, String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::HANDLE,
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
    };

    let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let configured = unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&limits) as u32,
        ) != 0
    };
    if !configured {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(handle);
        }
        return Err(std::io::Error::last_os_error().to_string());
    }
    let assigned =
        unsafe { AssignProcessToJobObject(handle, child.as_raw_handle() as HANDLE) != 0 };
    if !assigned {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(handle);
        }
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(ChildCleanupJob { handle })
}

fn latest_7zip_percent(bytes: &[u8]) -> Option<u8> {
    let mut result = None;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'%' || index == 0 {
            continue;
        }
        let mut start = index;
        while start > 0 && bytes[start - 1].is_ascii_digit() {
            start -= 1;
        }
        if start == index {
            continue;
        }
        if start > 0 && !bytes[start - 1].is_ascii_whitespace() {
            continue;
        }
        if index + 1 < bytes.len() && !bytes[index + 1].is_ascii_whitespace() {
            continue;
        }
        let percent = match std::str::from_utf8(&bytes[start..index])
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
        {
            Some(percent) => percent,
            None => continue,
        };
        if percent <= 100 {
            result = Some(percent as u8);
        }
    }
    result
}

/// 打包需要预留的字节数上界。
///
/// 压缩只会让体积变小，所以「源文件总量」本身已经是一个上界；另外两项是让这个上界在两种情形下
/// 依然成立：几十万个小文件（每个条目在 ZIP 里还有固定开销），以及同一版本重复打包（上一次的包
/// 还在原处，新的临时包要并排写到它旁边）。
fn package_space_requirement(files: &[BodyPackageFile], existing_package_bytes: u64) -> u64 {
    files.iter().fold(existing_package_bytes, |total, file| {
        total
            .saturating_add(file.size)
            .saturating_add(ZIP_ENTRY_OVERHEAD_BYTES)
    })
}

fn collect_files(root: &Path, protected_paths: &[String]) -> Result<Vec<BodyPackageFile>, String> {
    let mut files = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|err| format!("扫描游戏本体失败：{err}"))?;
        if entry.file_type().is_symlink() {
            return Err(format!(
                "游戏本体包含不支持的符号链接：{}",
                entry.path().display()
            ));
        }
        let relative = entry
            .path()
            .strip_prefix(root)
            .map_err(|err| format!("计算本体相对路径失败：{err}"))?;
        if is_protected_path(
            &relative.to_string_lossy().replace('\\', "/"),
            protected_paths,
        ) {
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = normalize_relative(&relative.to_string_lossy())?;
        let size = entry
            .metadata()
            .map_err(|err| format!("读取游戏文件信息失败（{}）：{err}", entry.path().display()))?
            .len();
        files.push(BodyPackageFile {
            relative_path: relative,
            size,
        });
    }
    files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(files)
}

fn read_archive_file_index(package_path: &Path) -> Result<Vec<BodyPackageFile>, String> {
    let file = fs::File::open(package_path).map_err(|err| format!("打开本体 ZIP 失败：{err}"))?;
    let reader = BufReader::with_capacity(512 * 1024, file);
    let mut archive = ZipArchive::new(reader).map_err(|err| format!("读取本体 ZIP 失败：{err}"))?;
    let mut files = Vec::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|err| format!("读取本体 ZIP 条目失败：{err}"))?;
        if entry.is_dir() {
            continue;
        }
        let relative_path = normalize_relative(entry.name())?;
        if relative_path == MANIFEST_PATH {
            return Err("本体 ZIP 包含保留清单路径".to_string());
        }
        files.push(BodyPackageFile {
            relative_path,
            size: entry.size(),
        });
    }
    files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(files)
}

fn same_relative_paths(
    source_files: &[BodyPackageFile],
    archive_files: &[BodyPackageFile],
) -> bool {
    source_files.len() == archive_files.len()
        && source_files
            .iter()
            .zip(archive_files)
            .all(|(source, archive)| source.relative_path == archive.relative_path)
}

fn is_protected_path(relative: &str, protected_paths: &[String]) -> bool {
    protected_paths.iter().any(|protected| {
        let protected = protected.replace('\\', "/").trim_matches('/').to_string();
        protected == "."
            || relative.eq_ignore_ascii_case(&protected)
            || relative
                .to_ascii_lowercase()
                .starts_with(&(protected.to_ascii_lowercase() + "/"))
    })
}

fn normalize_relative(value: &str) -> Result<String, String> {
    let value = value.replace('\\', "/");
    if value.trim().is_empty() || value.contains('\0') {
        return Err("本体包包含无效相对路径".to_string());
    }
    let path = Path::new(&value);
    if path.is_absolute() {
        return Err(format!("本体包路径不是相对路径：{value}"));
    }
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().to_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("本体包路径包含非法跳转：{value}"))
            }
        }
    }
    if parts.is_empty() {
        return Err(format!("本体包路径无效：{value}"));
    }
    Ok(parts.join("/"))
}

fn safe_join(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative = normalize_relative(relative)?;
    Ok(root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR)))
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|err| format!("读取本体包失败：{err}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|err| format!("计算本体包哈希失败：{err}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn read_manifest<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<BodyPackageManifest, String> {
    let mut file = archive
        .by_name(MANIFEST_PATH)
        .map_err(|err| format!("本体 ZIP 缺少清单：{err}"))?;
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)
        .map_err(|err| format!("读取本体包清单失败：{err}"))?;
    serde_json::from_slice(&raw).map_err(|err| format!("解析本体包清单失败：{err}"))
}

fn validate_archive_entries<R: Read + Seek>(
    archive: &ZipArchive<R>,
    manifest: &BodyPackageManifest,
) -> Result<(), String> {
    let expected = manifest
        .files
        .iter()
        .map(|file| file.relative_path.clone())
        .collect::<HashSet<_>>();
    if expected.len() != manifest.files.len() {
        return Err("本体包清单包含重复文件".to_string());
    }
    let mut actual = HashSet::new();
    for name in archive.file_names() {
        if name == MANIFEST_PATH || name.ends_with('/') {
            continue;
        }
        let normalized = normalize_relative(name)?;
        if !actual.insert(normalized.clone()) || !expected.contains(&normalized) {
            return Err(format!("本体 ZIP 包含未登记文件：{normalized}"));
        }
    }
    if actual != expected {
        return Err("本体 ZIP 文件与清单不一致".to_string());
    }
    Ok(())
}

use std::io::Seek;

#[cfg(test)]
mod tests {
    use super::{
        latest_7zip_percent, normalize_relative, package_space_requirement, path_key,
        BodyPackageFile, BodyPackageService, ZIP_ENTRY_OVERHEAD_BYTES,
    };
    use std::{collections::HashSet, fs, path::PathBuf};

    /// 建一棵带 `Drop` 清理的测试目录树，理由见 `crate::test_support::TempWorkspace`。
    ///
    /// 这些用例都要真实目录（打包、解压、清理都要落盘）。此前清理靠各测试末尾
    /// `remove_dir_all(root).expect("cleanup")`，`assert!` 一失败就执行不到。
    ///
    /// `label` 保留各用例原本的语义（`body-package` / `body-space` / …）。
    fn temp_workspace(label: &str) -> crate::test_support::TempWorkspace {
        crate::test_support::TempWorkspace::new(label)
    }

    fn cloud_extraction_fixture(root: &std::path::Path) -> (PathBuf, String) {
        use std::io::Write;
        let path = root.join("cloud-package.zip");
        let resource = vec![42u8; 4 * 1024 * 1024];
        let manifest = super::BodyPackageManifest {
            format_version: 1,
            game_uid: "uploader-game".to_string(),
            version_id: "version-1".to_string(),
            file_count: 2,
            total_bytes: 3 + resource.len() as u64,
            excluded_items: Vec::new(),
            files: vec![
                BodyPackageFile {
                    relative_path: "game.exe".to_string(),
                    size: 3,
                },
                BodyPackageFile {
                    relative_path: "large-resource.pak".to_string(),
                    size: resource.len() as u64,
                },
            ],
        };
        let mut writer = zip::ZipWriter::new(fs::File::create(&path).expect("zip"));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer
            .start_file("game.exe", options)
            .expect("executable entry");
        writer.write_all(b"exe").expect("executable");
        writer
            .start_file("large-resource.pak", options)
            .expect("resource entry");
        writer.write_all(&resource).expect("resource");
        writer
            .start_file(super::MANIFEST_PATH, options)
            .expect("manifest entry");
        writer
            .write_all(&serde_json::to_vec(&manifest).expect("manifest json"))
            .expect("manifest");
        writer.finish().expect("finish zip");
        let hash = super::hash_file(&path).expect("zip hash");
        (path, hash)
    }

    #[test]
    fn cloud_extraction_binds_to_the_verified_version_instead_of_a_local_uid() {
        let root = temp_workspace("cloud-extraction-source-identity");
        let (path, hash) = cloud_extraction_fixture(&root);
        let staging = root.join("staging");
        let manifest = BodyPackageService::extract_cloud_package(
            &path,
            &staging,
            "version-1",
            "game.exe",
            &hash,
            &hash,
            |_, _| {},
            || false,
        )
        .expect("cloud extraction");
        assert_eq!(manifest.game_uid, "uploader-game");
        assert_eq!(
            fs::read(staging.join("game.exe")).expect("installed executable"),
            b"exe"
        );
        let error = BodyPackageService::extract_package_with_known_hash(
            &path,
            &root.join("strict"),
            "local-game",
            "game.exe",
            Some(&hash),
            Some(&hash),
            |_, _| {},
            || false,
        )
        .expect_err("local validation stays strict");
        assert!(error.contains("不属于当前游戏"));
    }

    #[test]
    fn cloud_extraction_rejects_hash_and_version_mismatches() {
        let root = temp_workspace("cloud-extraction-verified-version");
        let (path, hash) = cloud_extraction_fixture(&root);
        for (version, expected_hash) in [
            ("version-1", String::new()),
            ("version-1", "00".repeat(32)),
            ("version-2", hash.clone()),
        ] {
            let staging = root.join("staging");
            assert!(BodyPackageService::extract_cloud_package(
                &path,
                &staging,
                version,
                "game.exe",
                &expected_hash,
                &hash,
                |_, _| {},
                || false
            )
            .is_err());
            assert!(!staging.exists());
        }
    }

    #[test]
    fn a_verified_cloud_package_can_be_reuploaded_after_local_uid_rebinding() {
        let root = temp_workspace("cloud-package-reupload-identity");
        let (path, hash) = cloud_extraction_fixture(&root);
        let mut version = crate::domain::GameBodyVersion {
            version_id: "version-1".to_string(),
            game_uid: "local-game".to_string(),
            created_at: "1".to_string(),
            archive_path: String::new(),
            file_count: 2,
            total_bytes: 4 * 1024 * 1024 + 3,
            package_path: Some(path.to_string_lossy().into_owned()),
            sha256: Some(hash),
            excluded_items: Vec::new(),
            upload_status: Some("synced".to_string()),
            remote_path: Some("/games/stable-key/body/version-1.zip".to_string()),
            remote_fs_id: Some(1),
            remote_size: Some(fs::metadata(&path).expect("zip metadata").len()),
        };
        BodyPackageService::validate_package_structure_for_upload(&path, &version, "game.exe")
            .expect("reupload known cloud package");
        version.version_id = "different-version".to_string();
        assert!(BodyPackageService::validate_package_structure_for_upload(
            &path, &version, "game.exe"
        )
        .is_err());
        version.version_id = "version-1".to_string();
        version.remote_path = None;
        assert!(BodyPackageService::validate_package_structure_for_upload(
            &path, &version, "game.exe"
        )
        .is_err());
    }

    #[test]
    fn cancellation_during_a_single_large_file_removes_partial_extraction() {
        let root = temp_workspace("cloud-extraction-mid-file-cancel");
        let (path, hash) = cloud_extraction_fixture(&root);
        let staging = root.join("staging");
        let cancelled = std::cell::Cell::new(false);
        let observed = std::cell::RefCell::new(Vec::new());
        let error = BodyPackageService::extract_cloud_package(
            &path,
            &staging,
            "version-1",
            "game.exe",
            &hash,
            &hash,
            |progress, _| {
                observed.borrow_mut().push(progress);
                if progress > 8 && progress < 98 {
                    cancelled.set(true);
                }
            },
            || cancelled.get(),
        )
        .expect_err("mid-file cancellation");
        assert_eq!(error, "任务已取消");
        assert!(cancelled.get());
        assert!(!observed.borrow().contains(&100));
        assert!(!staging.exists());
    }

    #[test]
    fn corrupt_zip_entry_during_cloud_extraction_leaves_existing_install_intact() {
        let root = temp_workspace("cloud-extraction-corrupt-entry");
        let (path, _) = cloud_extraction_fixture(&root);
        let mut bytes = fs::read(&path).expect("read zip");
        let offset = bytes
            .windows(64)
            .position(|window| window == [42; 64])
            .expect("stored resource payload");
        bytes[offset] ^= 1;
        fs::write(&path, bytes).expect("write corrupt entry");
        let hash = super::hash_file(&path).expect("hash of shipped ZIP");
        let managed = root.join("managed-game");
        fs::create_dir_all(managed.join("SaveData")).expect("existing save directory");
        fs::write(managed.join("game.exe"), b"old game").expect("existing game");
        fs::write(managed.join("SaveData/slot.dat"), b"current save").expect("existing save");
        let staging = root.join("staging");
        let error = BodyPackageService::extract_cloud_package(
            &path,
            &staging,
            "version-1",
            "game.exe",
            &hash,
            &hash,
            |_, _| {},
            || false,
        )
        .expect_err("corrupt entry must fail even with a matching outer hash");
        assert!(error.contains("解压本体文件失败（large-resource.pak）"), "{error}");
        assert!(!staging.exists());
        assert_eq!(fs::read(managed.join("game.exe")).unwrap(), b"old game");
        assert_eq!(
            fs::read(managed.join("SaveData/slot.dat")).unwrap(),
            b"current save"
        );
    }

    #[test]
    fn a_preexisting_staging_directory_is_never_deleted_on_validation_failure() {
        let root = temp_workspace("cloud-extraction-existing-staging");
        let staging = root.join("staging");
        fs::create_dir_all(&staging).expect("existing staging");
        fs::write(staging.join("keep.dat"), b"existing").expect("existing file");
        assert!(BodyPackageService::extract_package_with_known_hash(
            &root.join("missing.zip"),
            &staging,
            "game",
            "game.exe",
            None,
            None,
            |_, _| {},
            || false
        )
        .is_err());
        assert_eq!(
            fs::read(staging.join("keep.dat")).expect("kept file"),
            b"existing"
        );
    }

    #[test]
    fn package_keeps_game_files_without_name_or_suffix_filters() {
        let root = temp_workspace("gamesaver-body-package");
        let source = root.join("source");
        let cache = root.join("cache");
        fs::create_dir_all(source.join("localization_work")).expect("create excluded directory");
        fs::create_dir_all(source.join("存档说明")).expect("create unicode directory");
        fs::write(source.join("game.exe"), b"exe").expect("write executable");
        fs::write(source.join("readme.txt"), "日文パス").expect("write unicode file");
        fs::write(source.join("localization_work\u{005c}draft.txt"), b"draft")
            .expect("write excluded file");
        fs::write(source.join("debug.log"), b"log").expect("write excluded log");

        let result = BodyPackageService::create_package_with_exclusions(
            &source,
            &cache,
            "game-1",
            "version-1",
            "game.exe",
            &[],
            |_, _| {},
            || false,
        )
        .expect("create package");
        let staging = root.join("staging");
        let manifest = BodyPackageService::extract_package(
            &result.package_path,
            &staging,
            "game-1",
            "game.exe",
            Some(&result.sha256),
            |_, _| {},
            || false,
        )
        .expect("extract package");
        assert_eq!(manifest.file_count, 4);
        assert!(staging.join("readme.txt").is_file());
        assert!(staging.join("debug.log").is_file());
        assert!(staging.join("localization_work/draft.txt").is_file());
    }

    #[test]
    fn archive_paths_reject_traversal_and_absolute_paths() {
        assert!(normalize_relative("../escape.txt").is_err());
        assert!(normalize_relative("C:/escape.txt").is_err());
        assert_eq!(
            normalize_relative("存档\\slot.dat").expect("normalize unicode path"),
            "存档/slot.dat"
        );
    }

    #[test]
    fn orphan_packages_are_removed_but_referenced_packages_are_kept() {
        let root = temp_workspace("gamesaver-body-package-orphans");
        let cache = root.join("cache");
        fs::create_dir_all(cache.join("game-1")).expect("create cache");
        let kept = cache.join("game-1/kept.zip");
        let orphan = cache.join("game-1/orphan.zip");
        fs::write(&kept, b"kept").expect("write kept package");
        fs::write(&orphan, b"orphan").expect("write orphan package");

        let referenced = HashSet::from([path_key(&kept)]);
        let removed = BodyPackageService::cleanup_orphan_packages(&cache, &referenced)
            .expect("cleanup orphan packages");

        assert_eq!(removed, 1);
        assert!(kept.is_file());
        assert!(!orphan.exists());
    }

    #[test]
    fn corrupted_package_is_rejected_before_extraction() {
        let root = temp_workspace("gamesaver-body-package-corrupt");
        let source = root.join("source");
        let cache = root.join("cache");
        fs::create_dir_all(&source).expect("create source");
        fs::write(source.join("game.exe"), b"exe").expect("write executable");
        let result = BodyPackageService::create_package_with_exclusions(
            &source,
            &cache,
            "game-1",
            "version-1",
            "game.exe",
            &[],
            |_, _| {},
            || false,
        )
        .expect("create package");
        fs::write(&result.package_path, b"corrupted").expect("corrupt package");
        let staging = root.join("staging");
        let error = BodyPackageService::extract_package(
            &result.package_path,
            &staging,
            "game-1",
            "game.exe",
            Some(&result.sha256),
            |_, _| {},
            || false,
        )
        .expect_err("corruption should fail");
        assert!(error.contains("哈希校验失败"));
        assert!(!staging.exists());
    }

    #[test]
    fn cancelled_extraction_removes_staging_directory() {
        let root = temp_workspace("gamesaver-body-package-cancel");
        let source = root.join("source");
        let cache = root.join("cache");
        fs::create_dir_all(&source).expect("create source");
        fs::write(source.join("game.exe"), b"exe").expect("write executable");
        let result = BodyPackageService::create_package_with_exclusions(
            &source,
            &cache,
            "game-1",
            "version-1",
            "game.exe",
            &[],
            |_, _| {},
            || false,
        )
        .expect("create package");
        let staging = root.join("staging");
        let error = BodyPackageService::extract_package(
            &result.package_path,
            &staging,
            "game-1",
            "game.exe",
            Some(&result.sha256),
            |_, _| {},
            || true,
        )
        .expect_err("cancellation should fail");
        assert_eq!(error, "任务已取消");
        assert!(!staging.exists());
    }

    #[test]
    fn parses_latest_7zip_progress_percentage() {
        assert_eq!(
            latest_7zip_percent(b"\r  0% 1 - file\r 42% 1 - file"),
            Some(42)
        );
        assert_eq!(latest_7zip_percent("\r 100% 完成".as_bytes()), Some(100));
        assert_eq!(latest_7zip_percent(b"no progress"), None);
        assert_eq!(latest_7zip_percent(b"\r 101% invalid"), None);
        assert_eq!(latest_7zip_percent(b"file-99%.txt"), None);
    }

    #[test]
    fn temporary_package_cleanup_removes_manifest_directories() {
        let root = temp_workspace("gamesaver-body-package-temp");
        let cache = root.join("cache");
        let manifest_root = cache.join("game-1/.version.manifest-test/.gamesaver");
        fs::create_dir_all(&manifest_root).expect("create manifest temp directory");
        fs::write(manifest_root.join("body-manifest.json"), b"{}").expect("write manifest");
        fs::write(cache.join("game-1/.version.zip.tmp-test"), b"partial")
            .expect("write package temp file");
        fs::write(cache.join("game-1/real.zip"), b"package").expect("write real package");

        let removed = BodyPackageService::cleanup_temporary_packages(&cache)
            .expect("cleanup temporary package artifacts");

        assert_eq!(removed, 2);
        assert!(!cache.join("game-1/.version.manifest-test").exists());
        assert!(!cache.join("game-1/.version.zip.tmp-test").exists());
        assert!(cache.join("game-1/real.zip").is_file());
    }

    /// 中断的云端安装会在 games_root 下留下 `.{uid}.cloud-installing`，而重装时那条
    /// 「暂存目录已存在就拒绝」的判据会让该游戏永久装不上 —— 这个清理就是它的解药。
    #[test]
    fn interrupted_cloud_install_staging_directories_are_removed() {
        let root = temp_workspace("gamesaver-cloud-install-staging");
        let games = root.join("games");
        let stale = games.join(".game-1.cloud-installing");
        fs::create_dir_all(&stale).expect("create stale staging");
        fs::write(stale.join("game.exe"), b"half-extracted").expect("write partial file");
        // 已提交成受管目录的、以及碰巧同前缀的无关目录都必须留着。
        let installed = games.join("game-2");
        fs::create_dir_all(&installed).expect("create installed game");
        fs::write(installed.join("game.exe"), b"real").expect("write real game");
        let unrelated = games.join(".something-else");
        fs::create_dir_all(&unrelated).expect("create unrelated dotted directory");

        let removed = BodyPackageService::cleanup_interrupted_cloud_installs(&games)
            .expect("cleanup staging");

        assert_eq!(removed, 1);
        assert!(!stale.exists());
        assert!(installed.join("game.exe").is_file());
        assert!(unrelated.is_dir());
    }

    /// 退化名字不该被当成暂存目录：`{uid}` 段必须是真实的 uid。
    #[test]
    fn cloud_install_staging_cleanup_ignores_degenerate_names() {
        let root = temp_workspace("gamesaver-cloud-install-degenerate");
        let games = root.join("games");
        for name in [
            ".cloud-installing",
            "..cloud-installing",
            ".a.b.cloud-installing",
        ] {
            fs::create_dir_all(games.join(name)).expect("create degenerate directory");
        }

        let removed = BodyPackageService::cleanup_interrupted_cloud_installs(&games)
            .expect("cleanup staging");

        assert_eq!(removed, 0);
        assert!(games.join(".cloud-installing").is_dir());
        assert!(games.join("..cloud-installing").is_dir());
        assert!(games.join(".a.b.cloud-installing").is_dir());
    }

    #[test]
    fn cloud_install_staging_cleanup_tolerates_a_missing_games_root() {
        let root = temp_workspace("gamesaver-cloud-install-missing-root");
        let removed = BodyPackageService::cleanup_interrupted_cloud_installs(&root.join("nope"))
            .expect("missing games root is not an error");
        assert_eq!(removed, 0);
    }

    #[test]
    fn space_requirement_covers_source_bytes_entry_overhead_and_existing_package() {
        let files = vec![
            BodyPackageFile {
                relative_path: "game.exe".to_string(),
                size: 10,
            },
            BodyPackageFile {
                relative_path: "data/big.bin".to_string(),
                size: 5,
            },
        ];
        // 源文件总量 + 每条目的 ZIP 固定开销 + 已存在的同版本包。
        assert_eq!(
            package_space_requirement(&files, 7),
            10 + 5 + 7 + 2 * ZIP_ENTRY_OVERHEAD_BYTES
        );
        // 空目录也要求预留旧包与余量，不能算出 0。
        assert_eq!(package_space_requirement(&[], 7), 7);
    }

    /// 打包前必须真的查磁盘，而且要查在**创建任何东西之前**。
    ///
    /// 这里把缓存目录放到一个没有映射的盘符上：预检会因「探不到盘」而拒绝，报的是磁盘相关的
    /// 错误；若预检被删掉（或挪到建目录之后），错误就会变成"创建本体包缓存目录失败"。
    #[test]
    fn packaging_checks_free_space_before_writing_anything() {
        let root = temp_workspace("gamesaver-body-space");
        let source = root.join("source");
        fs::create_dir_all(&source).expect("create source");
        fs::write(source.join("game.exe"), b"exe").expect("write executable");

        let error = match BodyPackageService::create_package_with_exclusions(
            &source,
            &unmapped_volume_path(),
            "game-1",
            "version-1",
            "game.exe",
            &[],
            |_, _| {},
            || false,
        ) {
            Ok(_) => panic!("探不到磁盘时必须拒绝打包，而不是硬着头皮写下去"),
            Err(error) => error,
        };

        assert!(error.contains("磁盘"), "实际错误：{error}");
        assert!(
            !error.contains("创建本体包缓存目录失败"),
            "预检必须发生在创建缓存目录之前，实际错误：{error}"
        );
    }

    /// 当前没有映射的盘符下的一个路径 —— 用来稳定复现「探不到磁盘」，不必注入探测。
    fn unmapped_volume_path() -> PathBuf {
        for letter in 'Q'..='Z' {
            let root = PathBuf::from(format!("{letter}:/"));
            if !root.exists() {
                return root.join("gamesaver-probe-cache");
            }
        }
        PathBuf::from("Z:/gamesaver-probe-cache")
    }

    /// 本体包路径必须落在缓存根之内 —— **两个入参都要挡**。
    ///
    /// `version_id` 有一路来自网盘下载的 `manifest.json`，而这个函数原先只是纯 `join`，
    /// 调用方紧接着会对结果 `remove_file` 与下载写入。所以这里钉住两件事：
    /// 合法入参的结果确实在缓存根之下，且任何能移动路径的入参都被拒绝。
    #[test]
    fn package_path_rejects_escapes_and_stays_under_the_cache_root() {
        let root = PathBuf::from(r"E:\lib\body-packages");

        // 合法：结果必须在缓存根之下，且形状不变。
        let ok = BodyPackageService::package_path(&root, "uid-1", "v1").expect("合法标识应通过");
        assert_eq!(ok, root.join("uid-1").join("v1.zip"));
        assert!(ok.starts_with(&root), "结果必须落在缓存根之下：{ok:?}");
        // 含空格与非 ASCII 的合法标识必须仍然可用。
        assert!(BodyPackageService::package_path(&root, "uid 1", "版本 1").is_ok());

        // 逃逸：两个入参都要各自挡住。
        for bad in [
            "..",
            ".",
            "../escape",
            r"..\escape",
            "a/b",
            r"a\b",
            "",
            "   ",
        ] {
            assert!(
                BodyPackageService::package_path(&root, "uid-1", bad).is_err(),
                "接受了不安全的 version_id: {bad:?}"
            );
            assert!(
                BodyPackageService::package_path(&root, bad, "v1").is_err(),
                "接受了不安全的 game_uid: {bad:?}"
            );
        }

        // 绝对路径这一类必须由校验挡住，**不能**指望 `join` 把它限制在根之下。
        // 这条同时把这个语义实测钉死（先前只有「按 std 文档推断」）。
        let absolute = "C:/Windows/Temp/evil.zip";
        assert_eq!(
            root.join(absolute),
            PathBuf::from(absolute),
            "Path::join 遇到绝对路径会替换基路径 —— 这正是绝对路径必须被校验拒绝的原因"
        );
        for absolute in [r"C:\Windows\Temp\evil", "/etc/evil"] {
            assert!(
                BodyPackageService::package_path(&root, "uid-1", absolute).is_err(),
                "接受了绝对 version_id: {absolute:?}"
            );
        }
    }
}
