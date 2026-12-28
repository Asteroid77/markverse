//! Borderless interactive chart viewer launcher.
//!
//! Spawns a clean Chromium `--app=file://...?theme=...` window on demand (falling back to
//! the OS default browser when Chromium is unavailable) and reaps the child handle in a
//! lightweight background waiter thread so Unix hosts never accumulate `<defunct>` zombies.

use crate::desktop::pdf_export::find_chromium_binary;
use crate::export::path_to_file_url;
use std::{
    io,
    path::Path,
    process::{Command, Stdio},
};

fn spawn_and_reap(mut cmd: Command) -> io::Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    let _ = std::thread::Builder::new()
        .name("mv-chart-reaper".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// Open `html_path` in a clean borderless Chromium `--app` window (falling back to system browser).
pub(crate) fn open_chart_interactive(html_path: &Path, dark: bool) -> Result<(), String> {
    if !html_path.is_file() {
        return Err("图表 HTML 文件不存在".to_owned());
    }
    let theme_q = if dark { "dark" } else { "light" };
    let url = format!("{}?theme={theme_q}", path_to_file_url(html_path));

    if let Some(browser) = find_chromium_binary() {
        let mut cmd = Command::new(browser);
        cmd.arg(format!("--app={url}"))
            .arg("--window-size=1320,900")
            .arg("--no-first-run")
            .arg("--no-default-browser-check");
        if spawn_and_reap(cmd).is_ok() {
            return Ok(());
        }
    }

    // Platform fallback: open via OS default browser.
    #[cfg(target_os = "macos")]
    let fallback = {
        let mut c = Command::new("open");
        c.arg(&url);
        c
    };

    #[cfg(target_os = "windows")]
    let fallback = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", &url])
            .creation_flags(CREATE_NO_WINDOW);
        c
    };

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let fallback = {
        let mut c = Command::new("xdg-open");
        c.arg(&url);
        c
    };

    spawn_and_reap(fallback).map_err(|e| format!("无法启动浏览器查看图表: {e}"))
}
