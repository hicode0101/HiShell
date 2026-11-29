//! Linux 下打开网址 / 文件 / 目录的静默回退链。
//!
//! 不直接用 xdg-open：它在 Xfce 下转调 exo-open，默认应用配置损坏时会弹
//! "Failed to execute default Web Browser" 系统报错框（HiNote 同款问题）。
//! gio / kde-open 失败只返回非零退出码，不会弹系统报错框，因此作首选并按
//! 退出码判断成败；xdg-open 仅作前几级都不可用的极简系统下的最后兜底。
//! OS 调用失败一律不弹系统报错框，错误通过返回值交给前端 toast 提示。

use std::path::Path;
use std::process::{Command, Stdio};

/// 简版 which：PATH 下存在同名文件即视为可用（spawn 时再兜底校验）。
fn which(prog: &str) -> bool {
    match std::env::var_os("PATH") {
        Some(path) => std::env::split_paths(&path).any(|dir| dir.join(prog).is_file()),
        None => false,
    }
}

/// gio / kde-open 候选列表：失败只返回非零退出码，不会弹系统报错框。
fn launchers(target: &str) -> Vec<Command> {
    let mut gio = Command::new("gio");
    gio.args(["open", target]);
    let mut list = vec![gio];
    for kde in ["kde-open6", "kde-open5", "kde-open"] {
        let mut cmd = Command::new(kde);
        cmd.arg(target);
        list.push(cmd);
    }
    list
}

/// 依次尝试 gio → kde-open，任一成功即返回 true。
fn try_launchers(target: &str) -> bool {
    for mut cmd in launchers(target) {
        match cmd.stdout(Stdio::null()).stderr(Stdio::null()).status() {
            Ok(status) if status.success() => return true,
            _ => continue,
        }
    }
    false
}

/// 最后兜底 xdg-open：正常配置下无副作用；Xfce 配置损坏时最多弹一次
/// exo 报错框——此时系统本来就打不开任何东西。
fn try_xdg_open(target: &str) -> bool {
    if !which("xdg-open") {
        return false;
    }
    matches!(
        Command::new("xdg-open")
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
        Ok(status) if status.success()
    )
}

/// 在系统浏览器中打开 http/https 链接。
pub fn open_url(url: &str) -> Result<(), String> {
    if try_launchers(url) {
        return Ok(());
    }

    // 常见浏览器直接探测：命中即分离启动（后台线程回收子进程避免僵尸）。
    const BROWSERS: &[&str] = &[
        "firefox",
        "firefox-esr",
        "librewolf",
        "chromium",
        "chromium-browser",
        "google-chrome-stable",
        "google-chrome",
        "brave-browser",
        "microsoft-edge-stable",
        "microsoft-edge",
        "vivaldi-stable",
        "opera",
        "epiphany",
        "falkon",
        "qutebrowser",
    ];
    for prog in BROWSERS {
        if !which(prog) {
            continue;
        }
        if let Ok(child) = Command::new(prog)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            std::thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
            return Ok(());
        }
    }

    if try_xdg_open(url) {
        return Ok(());
    }

    Err("未找到可用的浏览器，请安装浏览器或设置系统默认打开方式".to_string())
}

/// 用系统默认程序打开本地文件 / 目录（文件双击、配置目录）。
pub fn open_path(path: &Path) -> Result<(), String> {
    let target = path.to_string_lossy();
    if try_launchers(&target) || try_xdg_open(&target) {
        return Ok(());
    }
    Err("未找到可用的程序打开该文件，请安装文件管理器或设置系统默认打开方式".to_string())
}
