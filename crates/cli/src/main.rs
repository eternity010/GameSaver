use clap::{Parser, Subcommand};
use gamesaver_rule_engine::{
    discover_games_in_dir, inspect_single_game_dir, DefaultPathResolver, GameProbeInput,
    LudusaviCodec, PlatformSource, RecognitionEngine,
};
use gamesaver_save_vault::{
    CommitSnapshotRequest, RegisterGameRequest, RetentionPolicy, SnapshotKind, Vault,
};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

#[derive(Parser, Debug)]
#[command(
    name = "gamesaver-cli",
    version,
    about = "GameSaver v2 Phase 1 无头存档识别与版本库验收 CLI"
)]
struct Cli {
    /// Vault 根目录（默认 %LOCALAPPDATA%\GameSaverV2 或当前目录 .gamesaver-vault）
    #[arg(long, global = true)]
    vault: Option<PathBuf>,

    /// 以 JSON 格式输出结果（便于脚本与自动化验收）
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 零拷贝扫描目录（支持 Steam 库或任意游戏文件夹）并运行 L0/L1 存档识别
    Scan {
        dir: PathBuf,
    },
    /// 零拷贝注册游戏并自动绑定高置信 L0/L1 存档规则
    Register {
        /// 游戏目录或主程序 exe 路径
        target: PathBuf,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        name: Option<String>,
    },
    /// 提交当前工作区（文件 + 注册表）快照
    Snapshot {
        game_id: String,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        pin: bool,
    },
    /// 查看当前工作区相对 head 快照的未提交差异
    Diff {
        game_id: String,
    },
    /// 多周目 / 多槽位分支管理
    Branch {
        game_id: String,
        #[command(subcommand)]
        action: BranchAction,
    },
    /// 原子恢复指定历史快照（自动生成 pre_restore 保护点）
    Restore {
        game_id: String,
        snapshot_id: String,
    },
    /// 校验本地 CAS 完整性，可选执行剪枝与孤儿对象 GC
    Verify {
        #[arg(long)]
        game_id: Option<String>,
        #[arg(long)]
        gc: bool,
        #[arg(long, default_value_t = 20)]
        keep_versions: usize,
        #[arg(long, default_value_t = 2)]
        keep_autosaves: usize,
    },
    /// 导出游戏生效规则为 Ludusavi 兼容 YAML
    ExportRule {
        game_id: String,
    },
}

#[derive(Subcommand, Debug)]
enum BranchAction {
    List,
    Create {
        name: String,
        #[arg(long)]
        from: Option<String>,
    },
    Switch {
        name: String,
    },
}

fn default_vault_root() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(local).join("GameSaverV2")
    } else {
        PathBuf::from(".gamesaver-vault")
    }
}

fn derive_game_id(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let compact: Vec<&str> = slug.split('-').filter(|s| !s.is_empty()).collect();
    if compact.is_empty() {
        "game".to_string()
    } else {
        compact.join("-")
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let resolver = Arc::new(DefaultPathResolver::host());
    let engine = RecognitionEngine::with_defaults(resolver.clone())?;
    let vault_root = cli.vault.unwrap_or_else(default_vault_root);

    match cli.command {
        Commands::Scan { dir } => {
            let discovered = discover_games_in_dir(&dir)?;
            let mut report = Vec::new();
            for game in discovered {
                let game_id = derive_game_id(&game.display_name);
                let probe_input = GameProbeInput {
                    game_id: game_id.clone(),
                    install_root: game.install_root.clone(),
                    executable_rel: game.executable_rel.clone(),
                    display_name: Some(game.display_name.clone()),
                    platform_source: game.platform_source,
                    platform_app_id: game.platform_app_id.clone(),
                };
                let outcome = engine.probe(&probe_input)?;
                report.push(serde_json::json!({
                    "gameId": game_id,
                    "displayName": game.display_name,
                    "installRoot": game.install_root,
                    "executableRel": game.executable_rel,
                    "platformSource": game.platform_source,
                    "platformAppId": game.platform_app_id,
                    "recognition": outcome,
                }));
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if report.is_empty() {
                println!("未在 {} 中发现可执行游戏目录。", dir.display());
            } else {
                for item in &report {
                    println!(
                        "- {} ({}) | tier={} confidence={} | {}",
                        item["displayName"].as_str().unwrap_or(""),
                        item["executableRel"].as_str().unwrap_or(""),
                        item["recognition"]["tier"].as_str().unwrap_or(""),
                        item["recognition"]["confidence"].as_u64().unwrap_or(0),
                        item["recognition"]["explanations"]
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                    );
                }
            }
        }
        Commands::Register { target, id, name } => {
            let vault = Vault::open(vault_root, resolver)?;
            let (install_root, exe_rel, discovered) = if target.is_file() {
                let root = target
                    .parent()
                    .ok_or("无法解析可执行文件所在目录")?
                    .to_path_buf();
                let rel = PathBuf::from(target.file_name().ok_or("无效 exe 文件名")?);
                let disc = inspect_single_game_dir(&root, name.clone(), None)?;
                (root, rel, disc)
            } else {
                let disc = inspect_single_game_dir(&target, name.clone(), None)?
                    .ok_or("目录内未找到游戏可执行文件")?;
                (disc.install_root.clone(), disc.executable_rel.clone(), Some(disc))
            };

            let display_name = name
                .or_else(|| discovered.as_ref().map(|d| d.display_name.clone()))
                .unwrap_or_else(|| "Unknown Game".to_string());
            let game_id = id.unwrap_or_else(|| derive_game_id(&display_name));
            let platform_source = discovered
                .as_ref()
                .map(|d| d.platform_source)
                .unwrap_or(PlatformSource::Local);
            let platform_app_id = discovered.and_then(|d| d.platform_app_id);

            let record = vault.register_game(RegisterGameRequest {
                game_id: game_id.clone(),
                display_name: display_name.clone(),
                install_root: install_root.clone(),
                executable_rel: exe_rel.clone(),
                platform_source,
                platform_app_id: platform_app_id.clone(),
            })?;

            let outcome = engine.probe(&GameProbeInput {
                game_id: game_id.clone(),
                install_root,
                executable_rel: exe_rel,
                display_name: Some(display_name),
                platform_source,
                platform_app_id,
            })?;

            let mut rule_id = None;
            if let Some(rule) = &outcome.rule {
                rule_id = Some(vault.set_active_rule(&game_id, rule.clone())?);
            }

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "game": record,
                        "ruleId": rule_id,
                        "recognition": outcome,
                    }))?
                );
            } else {
                println!(
                    "已注册游戏 `{}` ({})，识别层级={:?}，置信度={}",
                    record.display_name, record.game_id, outcome.tier, outcome.confidence
                );
                if let Some(rid) = rule_id {
                    println!("已激活存档规则：{rid}");
                }
            }
        }
        Commands::Snapshot {
            game_id,
            note,
            force,
            pin,
        } => {
            let vault = Vault::open(vault_root, resolver)?;
            let summary = vault.commit_snapshot(CommitSnapshotRequest {
                game_id,
                kind: SnapshotKind::Manual,
                device_id: hostname_or_local(),
                note,
                skip_if_unchanged: !force,
                pinned: pin,
            })?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                match summary {
                    Some(s) => println!(
                        "快照已提交：{} (branch={}, files={}, regs={}, logical={}B, new_stored={}B)",
                        s.snapshot_id,
                        s.branch_name,
                        s.file_count,
                        s.registry_count,
                        s.logical_bytes,
                        s.stored_bytes
                    ),
                    None => println!("工作区无内容变化，已跳过重复快照（加 --force 可强制提交）。"),
                }
            }
        }
        Commands::Diff { game_id } => {
            let vault = Vault::open(vault_root, resolver)?;
            let diff = vault.inspect_workspace_diff(&game_id)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&diff)?);
            } else if !diff.has_changes {
                println!("工作区干净，与基线快照一致。");
            } else {
                println!(
                    "存在未提交改动：新增 {}、修改 {}、删除 {}、注册表变更 {}",
                    diff.diff.added_files.len(),
                    diff.diff.modified_files.len(),
                    diff.diff.removed_files.len(),
                    diff.diff.changed_registries.len()
                );
            }
        }
        Commands::Branch { game_id, action } => {
            let vault = Vault::open(vault_root, resolver)?;
            match action {
                BranchAction::List => {
                    let branches = vault.list_branches(&game_id)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&branches)?);
                    } else {
                        for b in branches {
                            let mark = if b.is_active { "*" } else { " " };
                            println!("{mark} {} -> {}", b.branch_name, b.tip_snapshot_id);
                        }
                    }
                }
                BranchAction::Create { name, from } => {
                    vault.create_branch(&game_id, &name, from.as_deref())?;
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "created": name
                            }))?
                        );
                    } else {
                        println!("已创建分支 `{name}`。");
                    }
                }
                BranchAction::Switch { name } => {
                    let report = vault.switch_branch(&game_id, &name)?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&report)?);
                    } else {
                        println!(
                            "已切换至分支 `{}` (pre_restore={}, written={}, removed={}, regs={})",
                            report.active_branch,
                            report.pre_restore_snapshot_id,
                            report.files_written,
                            report.files_removed,
                            report.registries_restored
                        );
                    }
                }
            }
        }
        Commands::Restore {
            game_id,
            snapshot_id,
        } => {
            let vault = Vault::open(vault_root, resolver)?;
            let report = vault.restore_snapshot(&game_id, &snapshot_id)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "已恢复快照 {} (pre_restore={}, written={}, removed={}, regs={})",
                    report.restored_snapshot_id,
                    report.pre_restore_snapshot_id,
                    report.files_written,
                    report.files_removed,
                    report.registries_restored
                );
            }
        }
        Commands::Verify {
            game_id,
            gc,
            keep_versions,
            keep_autosaves,
        } => {
            let vault = Vault::open(vault_root, resolver)?;
            let gc_report = if gc {
                Some(vault.prune_and_gc(RetentionPolicy {
                    keep_versions_per_branch: keep_versions,
                    keep_autosaves_per_game: keep_autosaves,
                })?)
            } else {
                None
            };
            let scrub = vault.scrub_verify(game_id.as_deref())?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "gc": gc_report,
                        "scrub": scrub,
                    }))?
                );
            } else {
                if let Some(g) = gc_report {
                    println!(
                        "GC 完成：剪枝快照 {} 个，回收对象 {} 个（释放 {} B）",
                        g.pruned_snapshots, g.removed_cas_objects, g.reclaimed_bytes
                    );
                }
                println!(
                    "完整性校验：快照 {} 个，对象 {} 个，损坏 {} 个，缺失 {} 个",
                    scrub.checked_snapshots,
                    scrub.checked_objects,
                    scrub.corrupted_objects.len(),
                    scrub.missing_objects.len()
                );
            }
            if !scrub.is_healthy() {
                return Err("CAS 完整性校验发现损坏或缺失对象".into());
            }
        }
        Commands::ExportRule { game_id } => {
            let vault = Vault::open(vault_root, resolver)?;
            let game = vault.get_game(&game_id)?;
            let rule = vault.get_active_rule(&game_id)?;
            let yaml = LudusaviCodec::to_ludusavi_yaml(&game.display_name, &rule)?;
            print!("{yaml}");
        }
    }
    Ok(())
}

fn hostname_or_local() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "local-pc".to_string())
}
