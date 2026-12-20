use clap::Parser;
use gamesaver_daemon::DaemonServerConfig;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Parser, Debug)]
#[command(
    name = "gamesaver-daemon",
    version,
    about = "GameSaver v2 只读内核 ETW 遥测 Windows Service"
)]
struct Args {
    /// 以控制台前台模式运行（供本地提权调试使用，不经 SCM）
    #[arg(long)]
    console: bool,

    /// 自定义 Named Pipe 名称（默认 \\.\pipe\GameSaverNext.Telemetry.v1）
    #[arg(long)]
    pipe: Option<String>,

    /// 注册为自动启动 Windows Service（需要管理员权限）
    #[arg(long)]
    install: bool,

    /// 停止并卸载 Windows Service（需要管理员权限）
    #[arg(long)]
    uninstall: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    if let Err(err) = run(args) {
        eprintln!("gamesaver-daemon error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    {
        if args.install {
            let exe = std::env::current_exe()?;
            gamesaver_daemon::install_windows_service(exe)?;
            println!("已注册 Windows Service：{}", gamesaver_daemon::WINDOWS_SERVICE_NAME);
            return Ok(());
        }
        if args.uninstall {
            gamesaver_daemon::uninstall_windows_service()?;
            println!("已卸载 Windows Service：{}", gamesaver_daemon::WINDOWS_SERVICE_NAME);
            return Ok(());
        }
        if args.console {
            let mut cfg = DaemonServerConfig::default();
            if let Some(p) = args.pipe {
                cfg.pipe_name = p;
            }
            println!("gamesaver-daemon 控制台模式监听：{}", cfg.pipe_name);
            gamesaver_daemon::serve_named_pipe_loop(
                cfg,
                || Box::new(gamesaver_etw_sensor::WindowsLiveEtwSource::new()),
                Arc::new(AtomicBool::new(false)),
            )?;
            return Ok(());
        }
        gamesaver_daemon::run_as_windows_service()?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        Err("gamesaver-daemon 仅支持在 Windows 上运行".into())
    }
}
