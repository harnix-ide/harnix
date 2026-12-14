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
    let mut check_connect = false;
    let mut measure_startup = false;
    let mut runtime_dir: Option<PathBuf> = None;
    let mut server_bin: Option<PathBuf> = None;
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

    if force_lite && force_full {
        return Err("--lite 与 --full 不能同时指定".to_string());
    }

    let mode = resolve_mode(force_lite, force_full, &targets)?;
    Ok(LaunchOptions {
        mode,
        targets,
        runtime_dir,
        server_bin,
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
}
