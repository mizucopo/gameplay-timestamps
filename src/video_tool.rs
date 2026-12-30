#[cfg(any(target_os = "macos", all(test, unix)))]
use std::path::PathBuf;
use std::{
    io::{Read, Seek},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};

pub(crate) fn background_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        // The desktop app has no console for these command-line tools to inherit.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new(program);
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    Command::new(program)
}

pub(crate) fn command(configured: Option<&Path>, name: &str) -> Command {
    if let Some(path) = configured {
        return background_command(path);
    }

    #[cfg(target_os = "macos")]
    {
        let bin = if cfg!(target_arch = "aarch64") {
            Path::new("/opt/homebrew/bin")
        } else {
            Path::new("/usr/local/bin")
        };
        let path = std::env::var_os("PATH");
        // Darwin uses /usr/bin:/bin when PATH is unset.
        let search = path
            .as_deref()
            .unwrap_or(std::ffi::OsStr::new("/usr/bin:/bin"));
        if let Some(candidate) = homebrew_fallback(name, search, bin) {
            return background_command(candidate);
        }
    }

    background_command(name)
}

pub(crate) fn version(configured: Option<&Path>, name: &str) -> Result<String> {
    // A wrapper can inherit stdout in a subprocess. Avoid waiting for pipe EOF.
    let mut output = tempfile::tempfile()?;
    let mut child = command(configured, name)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("{name} を起動できません"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "{name} の実行に失敗しました（{status}）");
            break;
        }
        if start.elapsed() >= Duration::from_secs(5) {
            let _ = child.kill();
            child.wait()?;
            bail!("{name} の実行確認がタイムアウトしました");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    output.rewind()?;
    let mut bytes = Vec::new();
    output.take(512).read_to_end(&mut bytes)?;
    let banner = String::from_utf8_lossy(&bytes);
    let version = banner
        .strip_prefix(&format!("{name} version "))
        .and_then(|line| line.split_ascii_whitespace().next())
        .filter(|version| version.len() <= 128 && version.bytes().all(|b| b.is_ascii_graphic()))
        .with_context(|| {
            format!("{name} のバージョン情報を確認できません。実行ファイルを確認してください")
        })?;
    Ok(version.to_owned())
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn homebrew_fallback(name: &str, search: &std::ffi::OsStr, bin: &Path) -> Option<PathBuf> {
    use std::{io::ErrorKind, os::unix::fs::PermissionsExt};

    // Leave PATH lookup to Command unless every entry is absent. A present
    // file can still fail to start, even with NotFound for a missing interpreter.
    let absent = std::env::split_paths(search).all(|dir| {
        dir.join(name)
            .symlink_metadata()
            .is_err_and(|err| matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory))
    });
    if !absent {
        return None;
    }

    let candidate = bin.join(name);
    let metadata = candidate.metadata().ok()?;
    (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0).then_some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::VideoTools;
    #[cfg(unix)]
    use std::fs;

    #[cfg(windows)]
    #[test]
    fn tools_start_without_a_console_window() -> Result<()> {
        use std::os::windows::process::CommandExt;

        const STAGE: &str = "GAMEPLAY_TEST_CONSOLE_STAGE";
        const TEST: &str = "tools_start_without_a_console_window";
        let exe = std::env::current_exe()?;
        let stage = std::env::var(STAGE).unwrap_or_default();
        if stage == "tool" {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetConsoleWindow() -> *mut std::ffi::c_void;
            }
            // SAFETY: GetConsoleWindow takes no arguments and the handle is only compared.
            assert!(unsafe { GetConsoleWindow() }.is_null());
            println!("no console");
            return Ok(());
        }

        // Start the parent without a console, just like the Windows GUI.
        if stage != "gui" {
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            let output = Command::new(exe)
                .creation_flags(DETACHED_PROCESS)
                .env(STAGE, "gui")
                .arg(TEST)
                .output()?;
            assert!(output.status.success(), "{output:?}");
            return Ok(());
        }

        // Reuse the test executable as a console tool, by name and by full path.
        let name = exe.file_name().unwrap().to_str().unwrap();
        for path in [None, Some(exe.as_path())] {
            let output = command(path, name)
                .env(STAGE, "tool")
                .args([TEST, "--nocapture"])
                .output()?;
            assert!(output.status.success(), "{output:?}");
            assert!(String::from_utf8(output.stdout)?.contains("no console"));
        }
        Ok(())
    }

    #[test]
    fn automatic_version_checks_identify_both_installed_tools() -> Result<()> {
        let tools = VideoTools::default();
        assert!(!tools.ffmpeg_version()?.is_empty());
        assert!(!tools.ffprobe_version()?.is_empty());
        Ok(())
    }

    #[test]
    fn configured_tools_keep_their_paths_and_report_missing_executables() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ffmpeg = dir.path().join("custom-ffmpeg");
        let ffprobe = dir.path().join("custom-ffprobe");
        let tools = VideoTools {
            ffmpeg: Some(ffmpeg.clone()),
            ffprobe: Some(ffprobe.clone()),
        };
        for (mut command, path) in [(tools.ffmpeg(), ffmpeg), (tools.ffprobe(), ffprobe)] {
            assert_eq!(command.get_program(), path.as_os_str());
            assert_eq!(
                command.output().unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn unconfigured_tools_on_other_platforms_use_native_path_lookup() {
        let tools = VideoTools::default();
        assert_eq!(tools.ffmpeg().get_program(), "ffmpeg");
        assert_eq!(tools.ffprobe().get_program(), "ffprobe");
    }

    #[cfg(unix)]
    #[test]
    fn homebrew_fallback_preserves_path_candidates_and_launch_errors() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let path = tempfile::tempdir()?;
        let bin = tempfile::tempdir()?;
        let target = bin.path().join("cellar-executable");
        fs::write(&target, "#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
        for name in ["ffmpeg", "ffprobe"] {
            let from_path = path.path().join(name);
            let from_homebrew = bin.path().join(name);
            let search = path.path().as_os_str();

            assert_eq!(homebrew_fallback(name, search, bin.path()), None);
            symlink(&target, &from_homebrew)?;
            assert_eq!(
                homebrew_fallback(name, search, bin.path()),
                Some(from_homebrew)
            );

            fs::write(&from_path, "#!/bin/sh\nexit 42\n")?;
            fs::set_permissions(&from_path, fs::Permissions::from_mode(0o755))?;
            assert_eq!(homebrew_fallback(name, search, bin.path()), None);
            assert_eq!(
                Command::new(name)
                    .env("PATH", search)
                    .output()?
                    .status
                    .code(),
                Some(42)
            );

            fs::set_permissions(&from_path, fs::Permissions::from_mode(0o644))?;
            assert_eq!(homebrew_fallback(name, search, bin.path()), None);
            assert_eq!(
                Command::new(name)
                    .env("PATH", search)
                    .output()
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );

            let missing_interpreter = path.path().join("missing-interpreter");
            fs::write(&from_path, format!("#!{}\n", missing_interpreter.display()))?;
            fs::set_permissions(&from_path, fs::Permissions::from_mode(0o755))?;
            assert_eq!(homebrew_fallback(name, search, bin.path()), None);
            assert_eq!(
                Command::new(name)
                    .env("PATH", search)
                    .output()
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::NotFound
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn homebrew_fallback_requires_an_executable_file() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let path = tempfile::tempdir()?;
        let bin = tempfile::tempdir()?;
        for name in ["ffmpeg", "ffprobe"] {
            let candidate = bin.path().join(name);
            let search = path.path().as_os_str();
            fs::create_dir(&candidate)?;
            assert_eq!(homebrew_fallback(name, search, bin.path()), None);
            fs::remove_dir(&candidate)?;
            fs::write(&candidate, [])?;
            fs::set_permissions(&candidate, fs::Permissions::from_mode(0o644))?;
            assert_eq!(homebrew_fallback(name, search, bin.path()), None);
        }
        Ok(())
    }
}
