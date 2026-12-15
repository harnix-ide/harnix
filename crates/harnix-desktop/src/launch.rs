//! 桌面端启动参数解析（含 D69 轻量/完整模式、多标签直开与 M1 性能探针）。

use std::path::{Path, PathBuf};

/// 应用启动后的工作模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    FullWorkspace,
    LiteSingleFile,
}

/// 命令行解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOptions {
    pub mode: AppMode,
    pub targets: Vec<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
    pub server_bin: Option<PathBuf>,
    pub ssh_host: Option<String>,
    pub ssh_config: Option<PathBuf>,
    pub remote_runtime_dir: Option<String>,
    pub remote_server_bin: Option<String>,
    pub sftp_only: bool,
    pub check_connect: bool,
    pub measure_startup: bool,
    pub bench_open_100mb: Option<PathBuf>,
}

/// 按 D69 与 FR-A17 规则解析命令行参数。
pub fn parse_launch_args<I, S>(args: I) -> Result<LaunchOptions, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let raw: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let mut force_lite = false;
    let mut force_full = false;
    let mut sftp_only = false;
    let mut check_connect = false;
    let mut measure_startup = false;
    let mut runtime_dir: Option<PathBuf> = None;
    let mut server_bin: Option<PathBuf> = None;
    let mut ssh_host: Option<String> = None;
    let mut ssh_config: Option<PathBuf> = None;
    let mut remote_runtime_dir: Option<String> = None;
    let mut remote_server_bin: Option<String> = None;
    let mut bench_open_100mb: Option<PathBuf> = None;
    let mut targets: Vec<PathBuf> = Vec::new();

    let mut i = 1;
    while i < raw.len() {
        match raw[i].as_str() {
            "--lite" => {
                force_lite = true;
                i += 1;
            }
            "--full" => {
                force_full = true;
                i += 1;
            }
            "--check-connect" => {
                check_connect = true;
                i += 1;
            }
            "--measure-startup" => {
                measure_startup = true;
                i += 1;
            }
            "--runtime-dir" => {
                if i + 1 >= raw.len() {
                    return Err("缺少 --runtime-dir 参数值".to_string());
                }
                runtime_dir = Some(PathBuf::from(&raw[i + 1]));
                i += 2;
            }
            "--server-bin" => {
                if i + 1 >= raw.len() {
                    return Err("缺少 --server-bin 参数值".to_string());
                }
                server_bin = Some(PathBuf::from(&raw[i + 1]));
                i += 2;
            }
            "--ssh" => {
                if i + 1 >= raw.len() {
                    return Err("缺少 --ssh 参数值".to_string());
                }
                ssh_host = Some(raw[i + 1].clone());
                i += 2;
            }
            "--ssh-config" => {
                if i + 1 >= raw.len() {
                    return Err("缺少 --ssh-config 参数值".to_string());
                }
                ssh_config = Some(PathBuf::from(&raw[i + 1]));
                i += 2;
            }
            "--remote-runtime-dir" => {
                if i + 1 >= raw.len() {
                    return Err("缺少 --remote-runtime-dir 参数值".to_string());
                }
                remote_runtime_dir = Some(raw[i + 1].clone());
                i += 2;
            }
            "--remote-server-bin" => {
                if i + 1 >= raw.len() {
                    return Err("缺少 --remote-server-bin 参数值".to_string());
                }
                remote_server_bin = Some(raw[i + 1].clone());
                i += 2;
            }
            "--sftp-only" => {
                sftp_only = true;
                i += 1;
            }
            "--bench-open-100mb" => {
                if i + 1 >= raw.len() {
                    return Err("缺少 --bench-open-100mb 参数值".to_string());
                }
                bench_open_100mb = Some(PathBuf::from(&raw[i + 1]));
                i += 2;
            }
            "-h" | "--help" => {
                return Err("help".to_string());
            }
            other if other.starts_with('-') => {
                return Err(format!("未知参数: {other}"));
            }
            path_arg => {
                targets.push(PathBuf::from(path_arg));
                i += 1;
            }
        }
    }

    if force_lite && (force_full || ssh_host.is_some()) {
        return Err("--lite 与 --full / --ssh 不能同时指定".to_string());
    }

    let mode = if ssh_host.is_some() {
        AppMode::FullWorkspace
    } else {
        resolve_mode(force_lite, force_full, &targets)?
    };
    Ok(LaunchOptions {
        mode,
        targets,
        runtime_dir,
        server_bin,
        ssh_host,
        ssh_config,
        remote_runtime_dir,
        remote_server_bin,
        sftp_only,
        check_connect,
        measure_startup,
        bench_open_100mb,
    })
}

fn resolve_mode(
    force_lite: bool,
    force_full: bool,
    targets: &[PathBuf],
) -> Result<AppMode, String> {
    let dir_target = targets.iter().find(|p| p.is_dir());
    if let Some(dir) = dir_target {
        if force_lite {
            return Err(format!(
                "轻量模式不支持目录参数，请改用完整模式: {}",
                dir.display()
            ));
        }
        return Ok(AppMode::FullWorkspace);
    }

    if force_full {
        return Ok(AppMode::FullWorkspace);
    }
    if force_lite || !targets.is_empty() {
        return Ok(AppMode::LiteSingleFile);
    }
    Ok(AppMode::FullWorkspace)
}

/// 从参数列表定位项目根目录（仅完整模式使用）。
pub fn resolve_workspace_root(targets: &[PathBuf]) -> PathBuf {
    if let Some(dir) = targets.iter().find(|p| p.is_dir()) {
        return dir.clone();
    }
    if let Some(first) = targets.first()
        && let Some(parent) = first.parent()
        && !parent.as_os_str().is_empty()
    {
        return parent.to_path_buf();
    }
    std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_args_opens_full_workspace() {
        let opts = parse_launch_args(["harnix"]).expect("parse");
        assert_eq!(opts.mode, AppMode::FullWorkspace);
        assert!(opts.targets.is_empty());
    }

    #[test]
    fn single_and_multiple_files_default_to_lite_and_full_overrides() {
        let opts = parse_launch_args(["harnix", "README.md"]).expect("parse file");
        assert_eq!(opts.mode, AppMode::LiteSingleFile);

        let multi = parse_launch_args(["harnix", "a.md", "b.rs"]).expect("parse multiple");
        assert_eq!(multi.mode, AppMode::LiteSingleFile);
        assert_eq!(multi.targets.len(), 2);

        let full = parse_launch_args(["harnix", "--full", "README.md"]).expect("parse full");
        assert_eq!(full.mode, AppMode::FullWorkspace);
    }

    #[test]
    fn lite_with_directory_is_rejected() {
        let tmp = std::env::temp_dir();
        let err = parse_launch_args(["harnix", "--lite", &tmp.to_string_lossy()])
            .expect_err("lite + dir must error");
        assert!(err.contains("目录"));
    }

    #[test]
    fn lite_and_full_are_mutually_exclusive() {
        let err = parse_launch_args(["harnix", "--lite", "--full"]).expect_err("conflict");
        assert!(err.contains("--lite"));
    }

    #[test]
    fn ssh_args_parse_into_full_workspace_remote_options() {
        let opts = parse_launch_args([
            "harnix",
            "--ssh",
            "gpu-dev-01",
            "--ssh-config",
            "/tmp/ssh_cfg",
            "--remote-runtime-dir",
            "/tmp/hx-rt",
            "--remote-server-bin",
            "/usr/local/bin/harnixd",
            "/srv/repo",
        ])
        .expect("parse ssh");
        assert_eq!(opts.mode, AppMode::FullWorkspace);
        assert_eq!(opts.ssh_host.as_deref(), Some("gpu-dev-01"));
        assert_eq!(opts.ssh_config, Some(PathBuf::from("/tmp/ssh_cfg")));
        assert_eq!(opts.remote_runtime_dir.as_deref(), Some("/tmp/hx-rt"));
        assert_eq!(
            opts.remote_server_bin.as_deref(),
            Some("/usr/local/bin/harnixd")
        );
        assert_eq!(opts.targets, vec![PathBuf::from("/srv/repo")]);
    }
}
