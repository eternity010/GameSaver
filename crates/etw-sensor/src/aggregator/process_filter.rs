/// 非阻塞辅助进程（即使位于游戏安装目录内，也不应阻塞游戏会话退出，如崩溃上报器）
const NON_BLOCKING_HELPER_EXES: &[&str] = &[
    "werfault.exe",
    "wermgr.exe",
    "conhost.exe",
    "crashpad_handler.exe",
    "unitycrashhandler64.exe",
    "unitycrashhandler32.exe",
    "crashreportclient.exe",
    "bugsplathd.exe",
    "bugsplathd64.exe",
    "bsgbugreporter.exe",
    "ue4prereqsetup_x64.exe",
    "ueprereqsetup_x64.exe",
    "notification_helper.exe",
];

/// 游戏目录之外的已知合法外部运行时（例如外部 Java / Python / 模拟器启动的游戏）
const ALLOWED_EXTERNAL_RUNTIME_EXES: &[&str] = &[
    "java.exe",
    "javaw.exe",
    "dotnet.exe",
    "python.exe",
    "pythonw.exe",
    "node.exe",
    "nw.exe",
    "retroarch.exe",
    "dosbox.exe",
    "dosbox-x.exe",
    "scummvm.exe",
    "renpy.exe",
];

/// 会触发二次重启接管（Launcher Handoff）的主流平台客户端可执行名
const PLATFORM_LAUNCHER_EXES: &[&str] = &[
    "steam.exe",
    "epicgameslauncher.exe",
    "eadesktop.exe",
    "ealauncher.exe",
    "origin.exe",
    "upc.exe",
    "ubisoftconnect.exe",
    "galaxyclient.exe",
    "goggalaxy.exe",
    "battle.net.exe",
    "riotclientservices.exe",
    "xboxapp.exe",
];

/// 平台客户端、覆盖层、浏览器与系统工具（绝不可纳入游戏进程树，也绝不可阻塞游戏退出）
const IGNORED_EXTERNAL_EXES: &[&str] = &[
    // 游戏平台与覆盖层（SteamAPI_RestartAppIfNecessary 等会以游戏为父进程拉起 Steam）
    "steam.exe",
    "steamwebhelper.exe",
    "steamservice.exe",
    "steamerrorreporter.exe",
    "gameoverlayui.exe",
    "gameoverlayui64.exe",
    "epicgameslauncher.exe",
    "epicwebhelper.exe",
    "eosoverlayrenderer-win64-shipping.exe",
    "eosoverlayrenderer-win32-shipping.exe",
    "eadesktop.exe",
    "eabackgroundservice.exe",
    "ealauncher.exe",
    "origin.exe",
    "upc.exe",
    "ubisoftconnect.exe",
    "uplaywebcore.exe",
    "galaxyclient.exe",
    "galaxyclientservice.exe",
    "goggalaxy.exe",
    "battle.net.exe",
    "agent.exe",
    "riotclientservices.exe",
    "riotclientux.exe",
    "riotclientuxrender.exe",
    "xboxapp.exe",
    "gamingservices.exe",
    "discord.exe",
    "playnite.desktopapp.exe",
    "playnite.fullscreenapp.exe",
    // 浏览器与 WebView
    "msedge.exe",
    "msedgewebview2.exe",
    "chrome.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "arc.exe",
    "iexplore.exe",
    "qqbrowser.exe",
    "360se.exe",
    // Windows Shell 与常见系统工具
    "explorer.exe",
    "svchost.exe",
    "dllhost.exe",
    "rundll32.exe",
    "regsvr32.exe",
    "conhost.exe",
    "openconsole.exe",
    "windowsterminal.exe",
    "werfault.exe",
    "wermgr.exe",
    "consent.exe",
    "smartscreen.exe",
    "runtimebroker.exe",
    "backgroundtaskhost.exe",
    "taskhostw.exe",
    "msiexec.exe",
    "notepad.exe",
    "calc.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "wscript.exe",
    "cscript.exe",
    "sc.exe",
    "net.exe",
    "net1.exe",
    "taskkill.exe",
    "wmic.exe",
    "timeout.exe",
    "ping.exe",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildProcessRole {
    /// 纳入进程树且阻塞会话退出（游戏本体/真实子进程）
    Blocking,
    /// 纳入遥测进程树但不阻塞会话退出（如同目录内的崩溃上报器）
    NonBlockingTracked,
    /// 完全忽略（既不阻塞退出也不污染游戏文件/注册表遥测，如 Steam 客户端、浏览器、系统工具）
    Ignore,
}

pub(super) fn normalize_dos_lower(path: &str) -> String {
    path.trim()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

pub(super) fn path_is_under(path_lower: &str, root_lower: &str) -> bool {
    if root_lower.is_empty() {
        return false;
    }
    path_lower == root_lower || path_lower.starts_with(&format!("{root_lower}\\"))
}

pub(super) fn exe_basename(dos_lower: &str) -> &str {
    dos_lower.rsplit('\\').next().unwrap_or(dos_lower)
}

pub(super) fn is_non_blocking_helper_exe(dos_lower: &str) -> bool {
    NON_BLOCKING_HELPER_EXES.contains(&exe_basename(dos_lower))
}

fn is_ignored_external_exe(dos_lower: &str) -> bool {
    IGNORED_EXTERNAL_EXES.contains(&exe_basename(dos_lower))
}

pub(super) fn is_platform_launcher_exe(dos_lower: &str) -> bool {
    PLATFORM_LAUNCHER_EXES.contains(&exe_basename(dos_lower))
}

/// 判断可执行文件名是否属于典型引导器/启动器（退出后可能延迟拉起真实游戏主程序）
pub(super) fn is_launcher_like_executable(dos_lower: &str) -> bool {
    let base = exe_basename(dos_lower);
    let stem = base.strip_suffix(".exe").unwrap_or(base);
    [
        "launcher",
        "bootstrap",
        "updater",
        "patcher",
        "preloader",
        "startgame",
        "playgame",
    ]
    .iter()
    .any(|kw| stem.contains(kw))
}

/// 判断安装根目录是否位于常见平台商店库下（存在 SteamAPI_RestartAppIfNecessary 等长窗口重启转交）
pub(super) fn is_platform_library_path(install_root_lower: &str) -> bool {
    [
        "\\steamapps\\",
        "\\epic games\\",
        "\\gog galaxy\\games\\",
        "\\ubisoft game launcher\\",
        "\\ea games\\",
        "\\origin games\\",
    ]
    .iter()
    .any(|seg| install_root_lower.contains(seg))
}

fn is_allowed_external_runtime_exe(dos_lower: &str) -> bool {
    ALLOWED_EXTERNAL_RUNTIME_EXES.contains(&exe_basename(dos_lower))
}

fn is_windows_system_path(dos_lower: &str) -> bool {
    dos_lower.contains(":\\windows\\")
}

/// 识别用户临时目录（如 `%TEMP%` / `AppData\Local\Temp`），覆盖 NSIS 便携版 / electron-builder portable /
/// PyInstaller `_MEI*` / 7z SFX 等自解压单文件游戏把真实可执行体解包到临时目录再拉起的场景。
pub(super) fn is_user_temp_path(dos_lower: &str) -> bool {
    dos_lower.contains("\\appdata\\local\\temp\\") || dos_lower.contains("\\local\\temp\\")
}

/// 从用户临时目录内启动的子进程路径中提取其专属解包目录（绝不返回裸 `temp` 根目录），
/// 供后续 Electron/多进程孙进程与 Launcher Handoff 续接识别。
pub(super) fn extract_temp_unpack_root(dos_lower: &str) -> Option<String> {
    let marker = if dos_lower.contains("\\appdata\\local\\temp\\") {
        "\\appdata\\local\\temp\\"
    } else if dos_lower.contains("\\local\\temp\\") {
        "\\local\\temp\\"
    } else {
        return None;
    };
    let idx = dos_lower.find(marker)?;
    let prefix_end = idx + marker.len();
    let rest = &dos_lower[prefix_end..];
    // 至少包含一层子目录（如 `2z8kx...\DokiDoki Massage.exe`），防止把整个 Temp 根目录加入追踪
    let first_sep = rest.find('\\')?;
    if first_sep == 0 {
        return None;
    }
    Some(dos_lower[..prefix_end + first_sep].to_string())
}

/// 对会话内游戏进程派生的子进程进行角色判定：
/// 1. 位于 `install_root` 或动态解包目录 `extra_runtime_roots` 内的子进程默认纳入追踪（崩溃上报器类助手降级为非阻塞）；
/// 2. 显式命中该游戏配置可执行路径的进程纳入追踪；
/// 3. 平台客户端/浏览器/Windows 系统程序始终直接忽略，防止劫持会话寿命与污染遥测；
/// 4. 位于用户临时目录（`AppData\Local\Temp`）内的非黑名单自解压子进程纳入追踪（覆盖 Portable SFX 封装游戏）；
/// 5. 其余 `install_root` 之外的子进程仅放行常见外部运行时（Java/Python/模拟器等）。
pub(super) fn classify_child_process(
    dos_lower: &str,
    install_root_lower: &str,
    extra_runtime_roots: &[String],
    game_executables: &[String],
) -> ChildProcessRole {
    if !install_root_lower.is_empty() && path_is_under(dos_lower, install_root_lower) {
        return if is_non_blocking_helper_exe(dos_lower) {
            ChildProcessRole::NonBlockingTracked
        } else {
            ChildProcessRole::Blocking
        };
    }

    if game_executables.iter().any(|p| p == dos_lower) {
        return if is_non_blocking_helper_exe(dos_lower) {
            ChildProcessRole::NonBlockingTracked
        } else {
            ChildProcessRole::Blocking
        };
    }

    if is_ignored_external_exe(dos_lower) || is_windows_system_path(dos_lower) {
        return ChildProcessRole::Ignore;
    }

    if extra_runtime_roots
        .iter()
        .any(|r| path_is_under(dos_lower, r))
    {
        return if is_non_blocking_helper_exe(dos_lower) {
            ChildProcessRole::NonBlockingTracked
        } else {
            ChildProcessRole::Blocking
        };
    }

    if is_allowed_external_runtime_exe(dos_lower) {
        return ChildProcessRole::Blocking;
    }

    if is_user_temp_path(dos_lower) {
        return if is_non_blocking_helper_exe(dos_lower) {
            ChildProcessRole::NonBlockingTracked
        } else {
            ChildProcessRole::Blocking
        };
    }

    if install_root_lower.is_empty() {
        // 无安装目录元数据（如纯 PID 附加的测试场景）回退为按黑名单过滤后的默认行为
        return if is_non_blocking_helper_exe(dos_lower) {
            ChildProcessRole::NonBlockingTracked
        } else {
            ChildProcessRole::Blocking
        };
    }

    // 已知游戏安装目录的情况下，目录外的任意第三方程序（如外部聊天软件/自定义浏览器/平台更新器）不纳入守护树
    ChildProcessRole::Ignore
}

/// 在 `FullLearning` 与 `GuardAndAdapt` 下均应直接前置丢弃的确定性高频噪声路径：
/// 防止 Portable SFX 向 `AppData\Local\Temp` 释放数百个 `.dll/.pak/.asar` 或 Chromium 狂写 GPU/Code 缓存
/// 冲爆有界事件队列、挤掉真实存档写入。
pub(super) fn is_unconditional_sensor_noise(dos_lower: &str) -> bool {
    dos_lower.contains("\\windows\\")
        || dos_lower.contains("\\appdata\\local\\temp\\")
        || dos_lower.contains("\\shadercache\\")
        || dos_lower.contains("\\gpucache\\")
        || dos_lower.contains("\\dxcache\\")
        || dos_lower.contains("\\code cache\\")
        || dos_lower.contains("\\dawncache\\")
        || dos_lower.contains("\\graphite_dawn_cache\\")
        || dos_lower.contains("\\grshadercache\\")
        || dos_lower.contains("\\cache\\cache_data\\")
        || dos_lower.contains("\\blob_storage\\")
        || dos_lower.contains("\\shared dictionary\\")
        || dos_lower.contains("\\session storage\\")
        || dos_lower.contains("\\videodecodestats\\")
        || dos_lower.contains("\\crashpad\\")
        || dos_lower.contains("\\tencent\\wetype\\")
        || dos_lower.contains("\\sogoupy\\")
        || dos_lower.contains("\\sogouinput\\")
        || dos_lower.contains("\\baiduinput\\")
        || dos_lower.contains("\\data_reduction_proxy_leveldb\\")
        || dos_lower.contains("\\shared_proto_db\\")
        || dos_lower.contains("\\web applications\\")
        || dos_lower.ends_with(".xlog")
        || dos_lower.ends_with(".etl")
        || dos_lower.ends_with(".dll")
        || dos_lower.ends_with(".exe")
        || dos_lower.ends_with(".pak")
        || dos_lower.ends_with(".asar")
        || dos_lower.ends_with(".pdb")
        || dos_lower.ends_with(".dmp")
}

pub(super) fn is_obvious_sensor_noise(dos_lower: &str) -> bool {
    is_unconditional_sensor_noise(dos_lower) || dos_lower.ends_with(".log")
}
